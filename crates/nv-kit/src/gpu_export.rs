//! GPU-accelerated image (JPEG) and video (MP4 H.264 SDR / HEVC PQ10 HDR10) export from CUDA buffers.
//!
//! **What.**
//! - [`JpegExporter`] — caller-owned GPU JPEG exporter that converts pitched device images
//!   (`RGBA8`, `BGRA8`, `scRGB F16`) to interleaved `RGB8` via an NVRTC CUDA kernel, encodes
//!   with reusable `nvjpeg` state/params, and writes atomically to disk.
//! - [`VideoRecorder`] — converts each rendered frame on the GPU (`RGBA8 -> NV12` BT.709 for
//!   [`VideoProfile::SdrH264`], or linear HDR `float4 -> P010` BT.2020 SMPTE ST 2084 PQ for
//!   [`VideoProfile::Hdr10Pq`]), encodes zero-copy with `nvenc`, and muxes into an
//!   iPhone/QuickTime-compatible `.mp4` container with per-frame `stts` timing.
//!
//! **Error handling.** All functions return `Result<_, String>` with descriptive messages (for
//! example when `nvjpeg` or `nvenc` is unavailable on the host system) and never panic.

use std::collections::HashSet;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use cuda_core::{
    Context as CudaContext, DeviceBuffer, Function, Module, Stream, launch_kernel_on_stream,
};
use nv_cuda_ext::{CaptureMode, Graph, GraphExec};
use nv_enc::{
    BufferFormat, Codec, EncodeFlags, EncodeInput, EncodeOutcome, EncodeSession, OutputBitstream,
    Preset, RegisteredResource, SessionConfig, Tuning,
};
use nv_jpeg::{
    ChromaSubsampling, EncoderParams, EncoderState, Handle as NvjpegHandle, ImagePlanes,
    InputFormat,
};

pub use crate::mp4_muxer::VideoProfile;
use crate::mp4_muxer::{MP4_TIMESCALE, Mp4Muxer};

/// Pixel format of a CUDA device buffer passed into still image or video export pipelines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourcePixelFormat {
    /// 8-bit UNORM / sRGB `R, G, B, A` (4 bytes/pixel).
    Rgba8,
    /// 8-bit UNORM / sRGB `B, G, R, A` (4 bytes/pixel, typical Windows Vulkan swapchain).
    Bgra8,
    /// 16-bit float linear scRGB Rec.709 (`1.0 = 80 nits`, 8 bytes/pixel).
    ScrgbF16,
    /// 32-bit float linear Rec.709 HDR (`1.0 = 80 nits`, 16 bytes/pixel, `float4`).
    LinearRgbaF32,
}

impl SourcePixelFormat {
    /// Byte stride of a single pixel in this format.
    #[inline]
    pub const fn bytes_per_pixel(self) -> u32 {
        match self {
            Self::Rgba8 | Self::Bgra8 => 4,
            Self::ScrgbF16 => 8,
            Self::LinearRgbaF32 => 16,
        }
    }

    /// Maps a `wgpu::TextureFormat` to its matching [`SourcePixelFormat`], if supported.
    #[cfg(feature = "wgpu")]
    #[inline]
    pub const fn from_wgpu(fmt: wgpu::TextureFormat) -> Option<Self> {
        match fmt {
            wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb => {
                Some(Self::Rgba8)
            }
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => {
                Some(Self::Bgra8)
            }
            wgpu::TextureFormat::Rgba16Float => Some(Self::ScrgbF16),
            wgpu::TextureFormat::Rgba32Float => Some(Self::LinearRgbaF32),
            _ => None,
        }
    }
}

/// Rounds dimensions down to the largest even pair required by 4:2:0 video codecs (H.264/HEVC).
///
/// Returns `None` if either dimension is smaller than 2.
#[inline]
pub const fn align_even_dims(w: u32, h: u32) -> Option<(u32, u32)> {
    let ew = w & !1;
    let eh = h & !1;
    if ew == 0 || eh == 0 {
        None
    } else {
        Some((ew, eh))
    }
}

/// Computes the 256-byte-aligned row stride `(bytes_per_row, pitch_pixels)` required by
/// `wgpu::CommandEncoder::copy_texture_to_buffer` (`COPY_BYTES_PER_ROW_ALIGNMENT = 256`).
#[inline]
pub fn copy_pitch_for_width(w: u32, bpp: u32) -> Option<(u32, u32)> {
    if w == 0 || bpp == 0 {
        return None;
    }
    let raw_bpr = w.checked_mul(bpp)?;
    let aligned_bpr = raw_bpr.checked_next_multiple_of(256)?;
    if !aligned_bpr.is_multiple_of(bpp) {
        return None;
    }
    Some((aligned_bpr, aligned_bpr / bpp))
}

/// Converts an IEEE-754 binary16 bit pattern to `f32` without extra crate dependencies.
#[inline]
fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1f);
    let frac = u32::from(bits & 0x03ff);
    let f32_bits = if exp == 0 {
        if frac == 0 {
            sign
        } else {
            // Subnormal half -> normalize into f32
            let mut m = frac;
            let mut e = 127i32 - 14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03ff;
            sign | ((e as u32) << 23) | (m << 13)
        }
    } else if exp == 31 {
        sign | (0xff << 23) | (frac << 13)
    } else {
        sign | ((exp + (127 - 15)) << 23) | (frac << 13)
    };
    f32::from_bits(f32_bits)
}

/// Maps linear scRGB (`1.0 = 80 nits`, `203/80 = 2.5375` paper white) to 8-bit sRGB without
/// double-tonemapping.
#[inline]
fn scrgb_channel_to_srgb_u8(v: f32) -> u8 {
    if !v.is_finite() || v <= 0.0 {
        return 0;
    }
    const INV_PAPER_WHITE: f32 = 80.0 / 203.0;
    let lin = (v * INV_PAPER_WHITE).clamp(0.0, 1.0);
    let srgb = lin.powf(1.0 / 2.2);
    (srgb * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

/// Unpacks a pitched host buffer in [`SourcePixelFormat`] into tightly packed `RGBA8` (`w * h * 4`)
/// inside `dst`, reusing `dst`'s heap allocation across calls.
pub fn unpack_pitched_to_rgba8(
    src: &[u8],
    dst: &mut Vec<u8>,
    w: u32,
    h: u32,
    src_pitch_px: u32,
    fmt: SourcePixelFormat,
) -> Result<(), String> {
    if w == 0 || h == 0 {
        return Err("image dimensions must be non-zero".to_string());
    }
    if src_pitch_px < w {
        return Err(format!("source pitch ({src_pitch_px}) < width ({w})"));
    }
    let bpp = fmt.bytes_per_pixel() as usize;
    let row_stride = (src_pitch_px as usize)
        .checked_mul(bpp)
        .ok_or_else(|| "source row stride overflow".to_string())?;
    let required_src = row_stride
        .checked_mul(h as usize)
        .ok_or_else(|| "source byte length overflow".to_string())?;
    if src.len() < required_src {
        return Err(format!(
            "source buffer too small ({} B < required {required_src} B)",
            src.len()
        ));
    }
    let out_len = (w as usize)
        .checked_mul(h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "RGBA8 output size overflow".to_string())?;
    dst.clear();
    dst.reserve(out_len);

    let w_usize = w as usize;
    match fmt {
        SourcePixelFormat::Rgba8 => {
            let row_bytes = w_usize * 4;
            for y in 0..(h as usize) {
                let s0 = y * row_stride;
                let d0 = y * row_bytes;
                dst.extend_from_slice(&src[s0..s0 + row_bytes]);
                // Force opaque alpha so PNG viewers never show semi-transparent UI chrome.
                for px in dst[d0..d0 + row_bytes].as_chunks_mut::<4>().0 {
                    px[3] = 255;
                }
            }
        }
        SourcePixelFormat::Bgra8 => {
            let row_bytes = w_usize * 4;
            for y in 0..(h as usize) {
                let s_row = &src[y * row_stride..y * row_stride + row_bytes];
                for s_px in s_row.as_chunks::<4>().0 {
                    dst.extend_from_slice(&[s_px[2], s_px[1], s_px[0], 255]);
                }
            }
        }
        SourcePixelFormat::ScrgbF16 => {
            let row_bytes_in = w_usize * 8;
            for y in 0..(h as usize) {
                let s_row = &src[y * row_stride..y * row_stride + row_bytes_in];
                for s_px in s_row.as_chunks::<8>().0 {
                    let r = f16_bits_to_f32(u16::from_le_bytes([s_px[0], s_px[1]]));
                    let g = f16_bits_to_f32(u16::from_le_bytes([s_px[2], s_px[3]]));
                    let b = f16_bits_to_f32(u16::from_le_bytes([s_px[4], s_px[5]]));
                    dst.extend_from_slice(&[
                        scrgb_channel_to_srgb_u8(r),
                        scrgb_channel_to_srgb_u8(g),
                        scrgb_channel_to_srgb_u8(b),
                        255,
                    ]);
                }
            }
        }
        SourcePixelFormat::LinearRgbaF32 => {
            let row_bytes_in = w_usize * 16;
            for y in 0..(h as usize) {
                let s_row = &src[y * row_stride..y * row_stride + row_bytes_in];
                for s_px in s_row.as_chunks::<16>().0 {
                    let r = f32::from_le_bytes([s_px[0], s_px[1], s_px[2], s_px[3]]);
                    let g = f32::from_le_bytes([s_px[4], s_px[5], s_px[6], s_px[7]]);
                    let b = f32::from_le_bytes([s_px[8], s_px[9], s_px[10], s_px[11]]);
                    dst.extend_from_slice(&[
                        scrgb_channel_to_srgb_u8(r),
                        scrgb_channel_to_srgb_u8(g),
                        scrgb_channel_to_srgb_u8(b),
                        255,
                    ]);
                }
            }
        }
    }
    Ok(())
}

const RGBA8_TO_RGB8_CU: &str = r#"
extern "C" __global__ void rgba8_to_rgb8(
    const unsigned char* __restrict__ rgba,
    unsigned char* __restrict__ rgb,
    unsigned int w,
    unsigned int h,
    unsigned int src_pitch_px,
    unsigned int swap_rb
) {
    unsigned int x = blockIdx.x * blockDim.x + threadIdx.x;
    unsigned int y = blockIdx.y * blockDim.y + threadIdx.y;
    if (x >= w || y >= h) return;
    size_t s = (static_cast<size_t>(y) * src_pitch_px + x) * 4u;
    size_t d = (static_cast<size_t>(y) * w + x) * 3u;
    unsigned int r_ch = (swap_rb != 0u) ? 2u : 0u;
    unsigned int b_ch = (swap_rb != 0u) ? 0u : 2u;
    rgb[d + 0u] = rgba[s + r_ch];
    rgb[d + 1u] = rgba[s + 1u];
    rgb[d + 2u] = rgba[s + b_ch];
}
"#;

const SCRGB_F16_TO_RGB8_CU: &str = r#"
__device__ __forceinline__ float f16_to_f32(unsigned short h) {
    float v;
    asm("cvt.f32.f16 %0, %1;" : "=f"(v) : "h"(h));
    return v;
}

__device__ __forceinline__ unsigned char scrgb_to_srgb_u8(float v) {
    if (!(v > 0.0f)) return 0u;
    float lin = v * (80.0f / 203.0f);
    if (lin > 1.0f) lin = 1.0f;
    float s = powf(lin, 1.0f / 2.2f) * 255.0f + 0.5f;
    if (s > 255.0f) s = 255.0f;
    return static_cast<unsigned char>(s);
}

extern "C" __global__ void scrgb_f16_to_rgb8(
    const ushort4* __restrict__ scrgb,
    unsigned char* __restrict__ rgb,
    unsigned int w,
    unsigned int h,
    unsigned int src_pitch_px,
    unsigned int /*swap_rb*/
) {
    unsigned int x = blockIdx.x * blockDim.x + threadIdx.x;
    unsigned int y = blockIdx.y * blockDim.y + threadIdx.y;
    if (x >= w || y >= h) return;
    ushort4 px = scrgb[static_cast<size_t>(y) * src_pitch_px + x];
    size_t d = (static_cast<size_t>(y) * w + x) * 3u;
    rgb[d + 0u] = scrgb_to_srgb_u8(f16_to_f32(px.x));
    rgb[d + 1u] = scrgb_to_srgb_u8(f16_to_f32(px.y));
    rgb[d + 2u] = scrgb_to_srgb_u8(f16_to_f32(px.z));
}
"#;

const RGBA8_TO_NV12_CU: &str = r#"
__device__ __forceinline__ unsigned char clamp_u8(float v) {
    if (!(v >= 0.0f)) return 0u;
    if (v > 255.0f) return 255u;
    return static_cast<unsigned char>(v + 0.5f);
}

extern "C" __global__ void rgba8_to_nv12(
    const unsigned char* __restrict__ rgba,
    unsigned char* __restrict__ nv12,
    unsigned int w,
    unsigned int h,
    unsigned int src_pitch_px,
    unsigned int nv12_pitch,
    unsigned int swap_rb
) {
    unsigned int x = blockIdx.x * blockDim.x + threadIdx.x;
    unsigned int y = blockIdx.y * blockDim.y + threadIdx.y;
    if (x >= w || y >= h) return;

    unsigned int r_ch = (swap_rb != 0u) ? 2u : 0u;
    unsigned int b_ch = (swap_rb != 0u) ? 0u : 2u;

    size_t s = (static_cast<size_t>(y) * src_pitch_px + x) * 4u;
    float r = static_cast<float>(rgba[s + r_ch]);
    float g = static_cast<float>(rgba[s + 1u]);
    float b = static_cast<float>(rgba[s + b_ch]);

    // BT.709 limited-range luma (Y in [16, 235]).
    float y_val = 16.0f + (0.182586f * r + 0.614231f * g + 0.062007f * b);
    nv12[static_cast<size_t>(y) * nv12_pitch + x] = clamp_u8(y_val);

    // Subsampled 4:2:0 chroma (2x2 box filter) on even coordinates.
    if ((x & 1u) == 0u && (y & 1u) == 0u) {
        size_t s01 = (static_cast<size_t>(y) * src_pitch_px + (x + 1u)) * 4u;
        size_t s10 = (static_cast<size_t>(y + 1u) * src_pitch_px + x) * 4u;
        size_t s11 = (static_cast<size_t>(y + 1u) * src_pitch_px + (x + 1u)) * 4u;

        float r_avg = 0.25f * (r + static_cast<float>(rgba[s01 + r_ch])
            + static_cast<float>(rgba[s10 + r_ch]) + static_cast<float>(rgba[s11 + r_ch]));
        float g_avg = 0.25f * (g + static_cast<float>(rgba[s01 + 1u])
            + static_cast<float>(rgba[s10 + 1u]) + static_cast<float>(rgba[s11 + 1u]));
        float b_avg = 0.25f * (b + static_cast<float>(rgba[s01 + b_ch])
            + static_cast<float>(rgba[s10 + b_ch]) + static_cast<float>(rgba[s11 + b_ch]));

        float u_val = 128.0f + (-0.100644f * r_avg - 0.338572f * g_avg + 0.439216f * b_avg);
        float v_val = 128.0f + (0.439216f * r_avg - 0.398942f * g_avg - 0.040274f * b_avg);

        unsigned char* uv_plane = nv12 + static_cast<size_t>(h) * nv12_pitch;
        size_t uv_idx = static_cast<size_t>(y >> 1u) * nv12_pitch + x;
        uv_plane[uv_idx + 0u] = clamp_u8(u_val);
        uv_plane[uv_idx + 1u] = clamp_u8(v_val);
    }
}
"#;

const SCRGB_F16_TO_NV12_CU: &str = r#"
__device__ __forceinline__ float f16_to_f32(unsigned short h) {
    float v;
    asm("cvt.f32.f16 %0, %1;" : "=f"(v) : "h"(h));
    return v;
}

__device__ __forceinline__ unsigned char clamp_u8(float v) {
    if (!(v >= 0.0f)) return 0u;
    if (v > 255.0f) return 255u;
    return static_cast<unsigned char>(v + 0.5f);
}

__device__ __forceinline__ float scrgb_ch_to_srgb255(unsigned short h) {
    float v = f16_to_f32(h);
    if (!(v > 0.0f)) return 0.0f;
    float lin = v * (80.0f / 203.0f);
    if (lin > 1.0f) lin = 1.0f;
    return powf(lin, 1.0f / 2.2f) * 255.0f;
}

__device__ __forceinline__ float3 scrgb_to_srgb255(ushort4 px) {
    return make_float3(
        scrgb_ch_to_srgb255(px.x),
        scrgb_ch_to_srgb255(px.y),
        scrgb_ch_to_srgb255(px.z)
    );
}

extern "C" __global__ void scrgb_f16_to_nv12(
    const ushort4* __restrict__ scrgb,
    unsigned char* __restrict__ nv12,
    unsigned int w,
    unsigned int h,
    unsigned int src_pitch_px,
    unsigned int nv12_pitch,
    unsigned int /*swap_rb*/
) {
    unsigned int x = blockIdx.x * blockDim.x + threadIdx.x;
    unsigned int y = blockIdx.y * blockDim.y + threadIdx.y;
    if (x >= w || y >= h) return;

    float3 c00 = scrgb_to_srgb255(scrgb[static_cast<size_t>(y) * src_pitch_px + x]);
    float y_val = 16.0f + (0.182586f * c00.x + 0.614231f * c00.y + 0.062007f * c00.z);
    nv12[static_cast<size_t>(y) * nv12_pitch + x] = clamp_u8(y_val);

    if ((x & 1u) == 0u && (y & 1u) == 0u) {
        float3 c01 = scrgb_to_srgb255(scrgb[static_cast<size_t>(y) * src_pitch_px + (x + 1u)]);
        float3 c10 = scrgb_to_srgb255(scrgb[static_cast<size_t>(y + 1u) * src_pitch_px + x]);
        float3 c11 = scrgb_to_srgb255(scrgb[static_cast<size_t>(y + 1u) * src_pitch_px + (x + 1u)]);
        float r_avg = 0.25f * (c00.x + c01.x + c10.x + c11.x);
        float g_avg = 0.25f * (c00.y + c01.y + c10.y + c11.y);
        float b_avg = 0.25f * (c00.z + c01.z + c10.z + c11.z);

        float u_val = 128.0f + (-0.100644f * r_avg - 0.338572f * g_avg + 0.439216f * b_avg);
        float v_val = 128.0f + (0.439216f * r_avg - 0.398942f * g_avg - 0.040274f * b_avg);

        unsigned char* uv_plane = nv12 + static_cast<size_t>(h) * nv12_pitch;
        size_t uv_idx = static_cast<size_t>(y >> 1u) * nv12_pitch + x;
        uv_plane[uv_idx + 0u] = clamp_u8(u_val);
        uv_plane[uv_idx + 1u] = clamp_u8(v_val);
    }
}
"#;

const P010_PQ_KERNELS_CU: &str = r#"
__device__ __forceinline__ float f16_to_f32(unsigned short h) {
    float v;
    asm("cvt.f32.f16 %0, %1;" : "=f"(v) : "h"(h));
    return v;
}

__device__ __forceinline__ unsigned short pack_p010(float v10) {
    float c = !(v10 >= 0.0f) ? 0.0f : (v10 > 1023.0f ? 1023.0f : v10);
    unsigned int q = static_cast<unsigned int>(c + 0.5f);
    return static_cast<unsigned short>((q & 1023u) << 6u);
}

__device__ __forceinline__ float pq_oetf(float nits) {
    float L = nits * 0.0001f; // normalized to 10,000 nits
    if (!(L > 0.0f)) return 0.0f;
    if (L > 1.0f) L = 1.0f;
    const float m1 = 0.1593017578125f;
    const float m2 = 78.84375f;
    const float c1 = 0.8359375f;
    const float c2 = 18.8515625f;
    const float c3 = 18.6875f;
    float lm1 = powf(L, m1);
    float num = c1 + c2 * lm1;
    float den = 1.0f + c3 * lm1;
    return powf(num / den, m2);
}

__device__ __forceinline__ float3 linear_rec709_to_pq2020(float r, float g, float b) {
    // Linear Rec.709 (1.0 = 80 nits) -> nits -> Linear Rec.2020 -> SMPTE ST 2084 PQ.
    float rn = (isfinite(r) && r > 0.0f) ? (r * 80.0f) : 0.0f;
    float gn = (isfinite(g) && g > 0.0f) ? (g * 80.0f) : 0.0f;
    float bn = (isfinite(b) && b > 0.0f) ? (b * 80.0f) : 0.0f;
    float r2020 = fmaxf(0.0f, 0.6274039f * rn + 0.3292830f * gn + 0.0433131f * bn);
    float g2020 = fmaxf(0.0f, 0.0690973f * rn + 0.9195404f * gn + 0.0113623f * bn);
    float b2020 = fmaxf(0.0f, 0.0163914f * rn + 0.0880133f * gn + 0.8955953f * bn);
    return make_float3(pq_oetf(r2020), pq_oetf(g2020), pq_oetf(b2020));
}

__device__ __forceinline__ float3 scrgb_to_pq2020(ushort4 px) {
    return linear_rec709_to_pq2020(f16_to_f32(px.x), f16_to_f32(px.y), f16_to_f32(px.z));
}

__device__ __forceinline__ float3 rgba_f32_to_pq2020(float4 px) {
    return linear_rec709_to_pq2020(px.x, px.y, px.z);
}

__device__ __forceinline__ void write_p010_pq_planes(
    unsigned short* __restrict__ p010,
    unsigned int x,
    unsigned int y,
    unsigned int h,
    unsigned int p010_pitch_u16,
    float3 pq00,
    bool write_uv,
    float3 pq01,
    float3 pq10,
    float3 pq11
) {
    // BT.2020 NCL luma (10-bit limited range: Y in [64, 940]).
    float yn = 0.2627f * pq00.x + 0.6780f * pq00.y + 0.0593f * pq00.z;
    p010[static_cast<size_t>(y) * p010_pitch_u16 + x] = pack_p010(64.0f + 876.0f * yn);

    if (write_uv) {
        float r_avg = 0.25f * (pq00.x + pq01.x + pq10.x + pq11.x);
        float g_avg = 0.25f * (pq00.y + pq01.y + pq10.y + pq11.y);
        float b_avg = 0.25f * (pq00.z + pq01.z + pq10.z + pq11.z);
        float y_avg = 0.2627f * r_avg + 0.6780f * g_avg + 0.0593f * b_avg;
        float cb = 512.0f + 896.0f * ((b_avg - y_avg) / 1.8814f);
        float cr = 512.0f + 896.0f * ((r_avg - y_avg) / 1.4746f);

        unsigned short* uv_plane = p010 + static_cast<size_t>(h) * p010_pitch_u16;
        size_t uv_idx = static_cast<size_t>(y >> 1u) * p010_pitch_u16 + x;
        uv_plane[uv_idx + 0u] = pack_p010(cb);
        uv_plane[uv_idx + 1u] = pack_p010(cr);
    }
}

extern "C" __global__ void scrgb_f16_to_p010_pq(
    const ushort4* __restrict__ scrgb,
    unsigned short* __restrict__ p010,
    unsigned int w,
    unsigned int h,
    unsigned int src_pitch_px,
    unsigned int p010_pitch_u16,
    unsigned int /*swap_rb*/
) {
    unsigned int x = blockIdx.x * blockDim.x + threadIdx.x;
    unsigned int y = blockIdx.y * blockDim.y + threadIdx.y;
    if (x >= w || y >= h) return;

    float3 pq00 = scrgb_to_pq2020(scrgb[static_cast<size_t>(y) * src_pitch_px + x]);
    bool write_uv = ((x & 1u) == 0u && (y & 1u) == 0u);
    float3 pq01 = write_uv ? scrgb_to_pq2020(scrgb[static_cast<size_t>(y) * src_pitch_px + (x + 1u)]) : pq00;
    float3 pq10 = write_uv ? scrgb_to_pq2020(scrgb[static_cast<size_t>(y + 1u) * src_pitch_px + x]) : pq00;
    float3 pq11 = write_uv ? scrgb_to_pq2020(scrgb[static_cast<size_t>(y + 1u) * src_pitch_px + (x + 1u)]) : pq00;
    write_p010_pq_planes(p010, x, y, h, p010_pitch_u16, pq00, write_uv, pq01, pq10, pq11);
}

extern "C" __global__ void linear_f32_to_p010_pq(
    const float4* __restrict__ rgba,
    unsigned short* __restrict__ p010,
    unsigned int w,
    unsigned int h,
    unsigned int src_pitch_px,
    unsigned int p010_pitch_u16,
    unsigned int /*swap_rb*/
) {
    unsigned int x = blockIdx.x * blockDim.x + threadIdx.x;
    unsigned int y = blockIdx.y * blockDim.y + threadIdx.y;
    if (x >= w || y >= h) return;

    float3 pq00 = rgba_f32_to_pq2020(rgba[static_cast<size_t>(y) * src_pitch_px + x]);
    bool write_uv = ((x & 1u) == 0u && (y & 1u) == 0u);
    float3 pq01 = write_uv ? rgba_f32_to_pq2020(rgba[static_cast<size_t>(y) * src_pitch_px + (x + 1u)]) : pq00;
    float3 pq10 = write_uv ? rgba_f32_to_pq2020(rgba[static_cast<size_t>(y + 1u) * src_pitch_px + x]) : pq00;
    float3 pq11 = write_uv ? rgba_f32_to_pq2020(rgba[static_cast<size_t>(y + 1u) * src_pitch_px + (x + 1u)]) : pq00;
    write_p010_pq_planes(p010, x, y, h, p010_pitch_u16, pq00, write_uv, pq01, pq10, pq11);
}
"#;

/// Returns an isolated per-user cache directory `<cache_root>/<app_name>/<subdir>`.
pub fn app_cache_dir(app_name: &str, subdir: &str) -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_CACHE_HOME")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|s| !s.is_empty())
                .map(|h| PathBuf::from(h).join(".cache"))
        })
        .unwrap_or_else(std::env::temp_dir);
    base.join(app_name).join(subdir)
}

/// Computes a deterministic 128-bit content hash for PTX disk cache keys.
pub fn ptx_cache_key_128(
    unit_name: &str,
    arch: &str,
    driver_ver: i32,
    src: &str,
    extra_hash_blobs: &[&[u8]],
) -> (u64, u64) {
    #[inline]
    fn mix_bytes(mut h0: u64, mut h1: u64, bytes: &[u8]) -> (u64, u64) {
        for &b in bytes {
            h0 ^= u64::from(b);
            h0 = h0.wrapping_mul(0x0100_0000_01b3);
            h1 ^= u64::from(b).wrapping_add(0x9e37_79b9_7f4a_7c15);
            h1 = h1.rotate_left(13).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        }
        // Domain separator after each field to prevent concatenation collisions.
        h0 ^= 0xff;
        h0 = h0.wrapping_mul(0x0100_0000_01b3);
        h1 ^= 0x55aa_55aa_55aa_55aa;
        h1 = h1.rotate_left(7).wrapping_mul(0x94d0_49bb_1331_11eb);
        (h0, h1)
    }
    let (mut h0, mut h1) = (0xcbf2_9ce4_8422_2325u64, 0x8422_2325_cbf2_9ce4u64);
    (h0, h1) = mix_bytes(h0, h1, b"nv_demo_ptx_v1");
    (h0, h1) = mix_bytes(h0, h1, unit_name.as_bytes());
    (h0, h1) = mix_bytes(h0, h1, arch.as_bytes());
    (h0, h1) = mix_bytes(h0, h1, &driver_ver.to_le_bytes());
    (h0, h1) = mix_bytes(h0, h1, src.as_bytes());
    for blob in extra_hash_blobs {
        (h0, h1) = mix_bytes(h0, h1, blob);
    }
    (h0, h1)
}

/// 128-bit content digest of every regular file under `dir` (following symlinks with cycle
/// detection, in sorted path order), used to key the PTX cache on the header set that is actually
/// included (an in-place SDK update changes it, a changed path string alone would not).
pub fn dir_content_digest(dir: &Path) -> Result<[u8; 16], String> {
    let mut files = Vec::new();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    let canonical_root = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    visited_dirs.insert(canonical_root);
    let mut pending = vec![dir.to_path_buf()];
    while let Some(d) = pending.pop() {
        let entries =
            std::fs::read_dir(&d).map_err(|e| format!("read_dir {}: {e}", d.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("read_dir {}: {e}", d.display()))?;
            let path = entry.path();
            let meta = std::fs::metadata(&path)
                .map_err(|e| format!("metadata {}: {e}", path.display()))?;
            if meta.is_dir() {
                let canon = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if visited_dirs.insert(canon) {
                    pending.push(path);
                }
            } else if meta.is_file() {
                files.push(path);
            }
        }
    }
    files.sort();
    let mut acc = (0u64, 0u64);
    for path in &files {
        let bytes = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let rel = path.strip_prefix(dir).unwrap_or(path).to_string_lossy();
        acc = ptx_cache_key_128(
            &rel,
            "dir_content_digest",
            0,
            "",
            &[
                &acc.0.to_le_bytes()[..],
                &acc.1.to_le_bytes()[..],
                &bytes[..],
            ],
        );
    }
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&acc.0.to_le_bytes());
    out[8..].copy_from_slice(&acc.1.to_le_bytes());
    Ok(out)
}

/// Queries the installed CUDA driver version for PTX cache key invalidation across driver upgrades.
///
/// Caches the first positive version once CUDA is initialized rather than permanently latching `0`
/// if called before driver load.
fn cached_cuda_driver_version() -> i32 {
    static DRIVER_VER: AtomicI32 = AtomicI32::new(0);
    let cached = DRIVER_VER.load(Ordering::Relaxed);
    if cached > 0 {
        return cached;
    }
    match nv_cuda_ext::driver::version() {
        Ok(ver) if ver > 0 => {
            DRIVER_VER.store(ver, Ordering::Relaxed);
            ver
        }
        _ => 0,
    }
}

/// Location and NVRTC options of one content-addressed PTX cache entry.
struct PtxCacheEntry {
    dir: PathBuf,
    path: PathBuf,
    tmp_path: PathBuf,
    opts: nv_rtc::CompileOptions,
}

/// Builds the NVRTC options for `unit_name` and the cache entry they key: the key covers
/// `unit_name`, `arch`, the CUDA driver version, the NVRTC version, the full NVRTC option list
/// (including include directories), `src`, and `extra_hash_blobs` (included header bytes such as
/// `csg_eval.cuh`, or OptiX SDK version tags).
fn ptx_cache_entry(
    src: &str,
    unit_name: &str,
    arch: &str,
    include_dirs: &[String],
    extra_hash_blobs: &[&[u8]],
    math_mode: nv_rtc::MathMode,
) -> Result<PtxCacheEntry, String> {
    let mut opts = nv_rtc::CompileOptions::new()
        .arch(arch)
        .std("c++17")
        .math_mode(math_mode);
    for dir in include_dirs {
        opts = opts.include_dir(dir);
    }
    let (nvrtc_major, nvrtc_minor) =
        nv_rtc::version().map_err(|e| format!("NVRTC unavailable for {unit_name}: {e}"))?;
    let nvrtc_ver = [nvrtc_major.to_le_bytes(), nvrtc_minor.to_le_bytes()].concat();
    let opts_blob = opts.args().join("\n");
    let mut blobs: Vec<&[u8]> = Vec::with_capacity(extra_hash_blobs.len() + 2);
    blobs.push(&nvrtc_ver);
    blobs.push(opts_blob.as_bytes());
    blobs.extend_from_slice(extra_hash_blobs);
    let (h0, h1) = ptx_cache_key_128(unit_name, arch, cached_cuda_driver_version(), src, &blobs);
    let safe_stem: String = unit_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    static PTX_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = PTX_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = app_cache_dir("nv-kit", "ptx_cache_v1");
    let path = dir.join(format!("{safe_stem}_{h0:016x}{h1:016x}.ptx"));
    let tmp_path = dir.join(format!(
        "{safe_stem}_{h0:016x}{h1:016x}.tmp.{}.{seq}",
        std::process::id(),
    ));
    Ok(PtxCacheEntry {
        dir,
        path,
        tmp_path,
        opts,
    })
}

/// Reads a cached PTX image (NUL-terminated), or `None` when the entry is absent or empty.
fn read_cached_ptx(entry: &PtxCacheEntry) -> Option<Vec<u8>> {
    let mut cached = std::fs::read(&entry.path).ok()?;
    if cached.is_empty() {
        return None;
    }
    if cached.last() != Some(&0) {
        cached.push(0);
    }
    Some(cached)
}

/// Maximum cumulative size of cached `.ptx` files retained under `ptx_cache_v1` (`512 MiB`).
const PTX_CACHE_MAX_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum number of cached `.ptx` files retained under `ptx_cache_v1`.
const PTX_CACHE_MAX_FILES: usize = 256;

/// Enforces `max_bytes` and `max_files` caps on `.ptx` files inside `dir` via oldest-mtime LRU
/// eviction, skipping `keep_path` and treating all filesystem errors as non-fatal.
fn prune_ptx_cache_dir(dir: &Path, keep_path: &Path, max_bytes: u64, max_files: usize) {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for item in read_dir.flatten() {
        let path = item.path();
        if path.extension().and_then(|e| e.to_str()) != Some("ptx") {
            continue;
        }
        let Ok(meta) = item.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        let mtime = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        total_bytes = total_bytes.saturating_add(len);
        entries.push((path, len, mtime));
    }

    let mut total_files = entries.len();
    if total_bytes <= max_bytes && total_files <= max_files {
        return;
    }

    // Oldest mtime first (deterministic path tiebreak).
    entries.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));

    for (path, len, _) in entries {
        if total_bytes <= max_bytes && total_files <= max_files {
            break;
        }
        if path == keep_path {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            total_bytes = total_bytes.saturating_sub(len);
            total_files = total_files.saturating_sub(1);
        }
    }
}

/// Compiles `src` with NVRTC (supplying virtual in-memory `headers`) and stores the PTX in the
/// cache entry (best effort: a read-only cache directory never fails compilation), enforcing the
/// `512 MiB` / `256-file` mtime-LRU cap.
fn compile_and_store_ptx(
    src: &str,
    unit_name: &str,
    headers: &[(&str, &str)],
    entry: &PtxCacheEntry,
) -> Result<Vec<u8>, String> {
    let mut prog = nv_rtc::Program::new(src, Some(unit_name), headers)
        .map_err(|e| format!("NVRTC program creation failed for {unit_name}: {e}"))?;
    prog.compile(&entry.opts)
        .map_err(|e| format!("NVRTC compile failed for {unit_name}: {e}"))?;
    let mut ptx = prog
        .ptx()
        .map_err(|e| format!("NVRTC PTX retrieval failed for {unit_name}: {e}"))?;
    if ptx.last() != Some(&0) {
        ptx.push(0);
    }

    if std::fs::create_dir_all(&entry.dir).is_ok() {
        match std::fs::write(&entry.tmp_path, &ptx) {
            Ok(()) => match std::fs::rename(&entry.tmp_path, &entry.path) {
                Ok(()) => prune_ptx_cache_dir(
                    &entry.dir,
                    &entry.path,
                    PTX_CACHE_MAX_BYTES,
                    PTX_CACHE_MAX_FILES,
                ),
                Err(_) => {
                    if let Err(rm_err) = std::fs::remove_file(&entry.tmp_path)
                        && rm_err.kind() != std::io::ErrorKind::NotFound
                    {
                        eprintln!(
                            "nv-kit: failed to clean temp PTX cache '{}': {rm_err}",
                            entry.tmp_path.display()
                        );
                    }
                }
            },
            Err(_) => {
                if let Err(rm_err) = std::fs::remove_file(&entry.tmp_path)
                    && rm_err.kind() != std::io::ErrorKind::NotFound
                {
                    eprintln!(
                        "nv-kit: failed to clean partial temp PTX cache '{}': {rm_err}",
                        entry.tmp_path.display()
                    );
                }
            }
        }
    }
    Ok(ptx)
}

/// Compiles CUDA C++ source via NVRTC with a content-addressed on-disk PTX cache (keyed on
/// `unit_name`, `arch`, CUDA driver version, NVRTC version, options, source, and
/// `extra_hash_blobs`). Returns a NUL-terminated PTX byte buffer ready for `cuModuleLoadData` or
/// `optix::Module`.
///
/// Prefer [`load_ptx_cached`] when the caller loads the PTX itself: it evicts a cached image the
/// driver rejects instead of failing on every start.
pub fn compile_ptx_cached(
    src: &str,
    unit_name: &str,
    arch: &str,
    include_dirs: &[String],
    extra_hash_blobs: &[&[u8]],
) -> Result<Vec<u8>, String> {
    static STRICT_F32: OnceLock<bool> = OnceLock::new();
    let strict =
        *STRICT_F32.get_or_init(|| std::env::var("NV_DEMO_STRICT_F32").is_ok_and(|v| v == "1"));
    let math_mode = if strict {
        nv_rtc::MathMode::StrictF32
    } else {
        nv_rtc::MathMode::Fast
    };
    let entry = ptx_cache_entry(
        src,
        unit_name,
        arch,
        include_dirs,
        extra_hash_blobs,
        math_mode,
    )?;
    if let Some(cached) = read_cached_ptx(&entry) {
        return Ok(cached);
    }
    compile_and_store_ptx(src, unit_name, &[], &entry)
}

/// Compilation inputs for [`load_ptx_cached_with_headers`], carrying both external SDK include
/// directories (OptiX/CUDA) and virtual in-memory `(include_name, header_source)` headers supplied
/// directly to NVRTC so shipped binaries never depend on build-machine source-tree paths.
pub struct PtxCompileSpec<'a> {
    /// CUDA C++ source code to compile via NVRTC.
    pub src: &'a str,
    /// Logical translation unit name (used in diagnostics and cache key).
    pub unit_name: &'a str,
    /// Virtual target architecture (e.g. `"compute_75"`).
    pub arch: &'a str,
    /// External SDK include directories passed to NVRTC (`-I`).
    pub include_dirs: &'a [String],
    /// Virtual in-memory `(include_name, header_source)` headers supplied to NVRTC.
    pub headers: &'a [(&'a str, &'a str)],
    /// Additional content blobs hashed into the PTX cache key (e.g. SDK version tags).
    pub extra_hash_blobs: &'a [&'a [u8]],
    /// Floating-point math precision mode (`Fast` vs `StrictF32`).
    pub math_mode: nv_rtc::MathMode,
}

/// Like [`load_ptx_cached_with_headers`] using [`nv_rtc::MathMode::Fast`] and no virtual headers.
pub fn load_ptx_cached<T>(
    src: &str,
    unit_name: &str,
    arch: &str,
    include_dirs: &[String],
    extra_hash_blobs: &[&[u8]],
    load: impl FnMut(&[u8]) -> Result<T, String>,
) -> Result<T, String> {
    load_ptx_cached_with_headers(
        &PtxCompileSpec {
            src,
            unit_name,
            arch,
            include_dirs,
            headers: &[],
            extra_hash_blobs,
            math_mode: nv_rtc::MathMode::Fast,
        },
        load,
    )
}

/// Compiles or loads cached PTX under `spec.math_mode` with virtual in-memory
/// `(include_name, header_source)` pairs supplied directly to NVRTC (avoiding build-machine
/// absolute include paths while automatically hashing every header into the PTX cache key), then
/// hands the PTX to `load`. When a *cached* image fails to load, the entry is deleted, the source
/// is recompiled, and loaded once more.
pub fn load_ptx_cached_with_headers<T>(
    spec: &PtxCompileSpec<'_>,
    mut load: impl FnMut(&[u8]) -> Result<T, String>,
) -> Result<T, String> {
    let mut hash_blobs: Vec<&[u8]> =
        Vec::with_capacity(spec.extra_hash_blobs.len() + spec.headers.len() * 2);
    hash_blobs.extend_from_slice(spec.extra_hash_blobs);
    for &(name, body) in spec.headers {
        hash_blobs.push(name.as_bytes());
        hash_blobs.push(body.as_bytes());
    }
    let entry = ptx_cache_entry(
        spec.src,
        spec.unit_name,
        spec.arch,
        spec.include_dirs,
        &hash_blobs,
        spec.math_mode,
    )?;
    if let Some(cached) = read_cached_ptx(&entry) {
        match load(&cached) {
            Ok(loaded) => return Ok(loaded),
            Err(load_err) => {
                eprintln!(
                    "nv-kit: cached PTX '{}' failed to load ({load_err}); recompiling",
                    entry.path.display()
                );
                if let Err(rm_err) = std::fs::remove_file(&entry.path)
                    && rm_err.kind() != std::io::ErrorKind::NotFound
                {
                    return Err(format!(
                        "cached PTX '{}' failed to load ({load_err}) and could not be removed: {rm_err}",
                        entry.path.display()
                    ));
                }
            }
        }
    }
    let ptx = compile_and_store_ptx(spec.src, spec.unit_name, spec.headers, &entry)?;
    load(&ptx)
}

/// Like [`load_ptx_cached_with_headers`] with no virtual in-memory headers.
pub fn load_ptx_cached_with_math<T>(
    src: &str,
    unit_name: &str,
    arch: &str,
    include_dirs: &[String],
    extra_hash_blobs: &[&[u8]],
    math_mode: nv_rtc::MathMode,
    load: impl FnMut(&[u8]) -> Result<T, String>,
) -> Result<T, String> {
    load_ptx_cached_with_headers(
        &PtxCompileSpec {
            src,
            unit_name,
            arch,
            include_dirs,
            headers: &[],
            extra_hash_blobs,
            math_mode,
        },
        load,
    )
}

/// RAII wrapper for a `cuda_core::Module` and single kernel [`Function`] compiled via NVRTC.
struct CudaKernel {
    _module: Arc<Module>,
    func: Function,
}

impl CudaKernel {
    fn compile(
        cuda: &Arc<CudaContext>,
        src: &str,
        unit_name: &str,
        fn_name: &str,
    ) -> Result<Self, String> {
        let module = load_ptx_cached(src, unit_name, "compute_75", &[], &[], |ptx| {
            cuda.load_module_from_image(ptx)
                .map_err(|e| format!("cuModuleLoadData failed for {unit_name}: {e}"))
        })?;
        let func = module
            .load_function(fn_name)
            .map_err(|e| format!("load_function({fn_name}) failed: {e}"))?;
        Ok(Self {
            _module: module,
            func,
        })
    }
}

/// RAII guard synchronizing a borrowed CUDA [`Stream`] on error/unwind once async GPU work
/// referencing temporary or caller-owned buffers has been enqueued (`BH7-RS-23`).
struct StreamRefSyncOnError<'a> {
    stream: &'a Stream,
    armed: bool,
}

impl<'a> StreamRefSyncOnError<'a> {
    #[inline]
    fn new(stream: &'a Stream) -> Self {
        Self {
            stream,
            armed: true,
        }
    }

    #[inline]
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StreamRefSyncOnError<'_> {
    fn drop(&mut self) {
        if self.armed
            && let Err(err) = self.stream.synchronize()
        {
            eprintln!("nv-kit: gpu_export stream synchronize on error failed: {err}");
        }
    }
}

/// Caller-owned GPU JPEG exporter reusing one `nvjpeg` handle, encoder state/params, color
/// conversion kernels, staging buffer, and bitstream scratch with zero global singletons.
pub struct JpegExporter {
    cuda: Arc<CudaContext>,
    // Drop order: `state` and `params` reference `handle` (held via `Arc`) and drop before `rgb_buf`.
    state: EncoderState,
    params: EncoderParams,
    _handle: Arc<NvjpegHandle>,
    last_quality: u8,
    rgba8_kernel: Option<CudaKernel>,
    scrgb_kernel: Option<CudaKernel>,
    rgb_buf: Option<DeviceBuffer<u8>>,
    rgb_cap_bytes: usize,
    bitstream: Vec<u8>,
}

impl JpegExporter {
    /// Initializes a reusable GPU JPEG encoder bound to `cuda`, configuring 4:2:0 subsampling on
    /// `stream`.
    pub fn new(cuda: &Arc<CudaContext>, stream: &Stream) -> Result<Self, String> {
        if !nv_cuda_ext::same_context(stream.context(), cuda) {
            return Err("JpegExporter stream belongs to a different CUDA context".to_string());
        }
        cuda.bind_to_thread()
            .map_err(|e| format!("CUDA bind failed: {e}"))?;
        let handle = NvjpegHandle::new(cuda).map_err(|e| format!("nvJPEG init failed: {e}"))?;
        let mut params = EncoderParams::new(&handle, stream)
            .map_err(|e| format!("nvJPEG encoder params failed: {e}"))?;
        params
            .set_sampling_factors(ChromaSubsampling::Yuv420, stream)
            .map_err(|e| format!("nvJPEG set_sampling_factors failed: {e}"))?;
        let state = EncoderState::new(&handle, stream)
            .map_err(|e| format!("nvJPEG encoder state failed: {e}"))?;
        Ok(Self {
            cuda: cuda.clone(),
            state,
            params,
            _handle: handle,
            last_quality: 0,
            rgba8_kernel: None,
            scrgb_kernel: None,
            rgb_buf: None,
            rgb_cap_bytes: 0,
            bitstream: Vec::new(),
        })
    }

    /// Converts a tightly packed CUDA `RGBA8` device buffer (`w x h`) to JPEG using `nvjpeg` and
    /// writes it atomically to `path`.
    ///
    /// # Safety
    /// `rgba_dev_ptr` must be a valid CUDA device allocation on `self`'s CUDA context spanning at
    /// least `w * h * 4` bytes and remain live until this call returns.
    pub unsafe fn save_jpeg_from_rgba8(
        &mut self,
        stream: &Stream,
        rgba_dev_ptr: u64,
        w: u32,
        h: u32,
        path: &Path,
        quality: u8,
    ) -> Result<(), String> {
        // SAFETY: forwarded directly from caller's contract with `src_pitch_px == w` and `Rgba8`.
        unsafe {
            self.save_jpeg_from_pitched(
                stream,
                rgba_dev_ptr,
                w,
                h,
                w,
                SourcePixelFormat::Rgba8,
                path,
                quality,
            )
        }
    }

    /// Converts a pitched CUDA device buffer (`src_pitch_px >= w`) in [`SourcePixelFormat`] to JPEG
    /// using `nvjpeg` and writes it atomically to `path`.
    ///
    /// # Safety
    /// `src_dev_ptr` must be a valid device allocation on `self`'s CUDA context aligned to the
    /// pixel type of `fmt` (8 B for `ScrgbF16`), spanning at least
    /// `src_pitch_px * h * fmt.bytes_per_pixel()` bytes, and remain live until this call returns.
    #[expect(
        clippy::too_many_arguments,
        reason = "explicit stream, pitched source descriptor, format, output path, and quality"
    )]
    pub unsafe fn save_jpeg_from_pitched(
        &mut self,
        stream: &Stream,
        src_dev_ptr: u64,
        w: u32,
        h: u32,
        src_pitch_px: u32,
        fmt: SourcePixelFormat,
        path: &Path,
        quality: u8,
    ) -> Result<(), String> {
        if src_dev_ptr == 0 {
            return Err("src_dev_ptr is null".to_string());
        }
        if w == 0 || h == 0 {
            return Err("image dimensions must be non-zero".to_string());
        }
        if src_pitch_px < w {
            return Err(format!("JPEG source pitch ({src_pitch_px}) < width ({w})"));
        }
        if !(1..=100).contains(&quality) {
            return Err(format!("JPEG quality {quality} must be in 1..=100"));
        }
        if matches!(fmt, SourcePixelFormat::LinearRgbaF32) {
            return Err("nvJPEG does not accept raw LinearRgbaF32 directly".to_string());
        }
        if !nv_cuda_ext::same_context(stream.context(), &self.cuda) {
            return Err("JPEG export stream belongs to a different CUDA context".to_string());
        }

        self.cuda
            .bind_to_thread()
            .map_err(|e| format!("CUDA bind failed: {e}"))?;

        let rgb_bytes = (w as usize)
            .checked_mul(h as usize)
            .and_then(|px| px.checked_mul(3))
            .ok_or_else(|| "RGB8 buffer size overflow".to_string())?;
        let pitch = (w as usize)
            .checked_mul(3)
            .ok_or_else(|| "RGB8 pitch overflow".to_string())?;

        if rgb_bytes > self.rgb_cap_bytes || self.rgb_buf.is_none() {
            let alloc_bytes = rgb_bytes.max(4096);
            if self.rgb_buf.is_some() {
                stream
                    .synchronize()
                    .map_err(|e| format!("CUDA stream sync before RGB8 resize failed: {e}"))?;
            }
            // Allocate without eager zeroing (`uninitialized_async` on the context default stream
            // followed by sync so the memory is immediately visible to any caller `stream`).
            let alloc_stream = self.cuda.default_stream();
            // SAFETY: the conversion kernel overwrites every byte of `[0..rgb_bytes)` on `stream`
            // before `nvJPEG` reads it, and `stream.synchronize()` (or `StreamRefSyncOnError`)
            // completes before this call returns so `rgb_buf` is idle before reuse or drop.
            let new_buf =
                unsafe { DeviceBuffer::<u8>::uninitialized_async(&alloc_stream, alloc_bytes) }
                    .map_err(|e| format!("CUDA RGB8 allocation failed: {e}"))?;
            alloc_stream
                .synchronize()
                .map_err(|e| format!("CUDA RGB8 allocation sync failed: {e}"))?;
            self.rgb_buf = Some(new_buf);
            self.rgb_cap_bytes = alloc_bytes;
        }

        let swap_rb: u32 = match fmt {
            SourcePixelFormat::Rgba8 => {
                if self.rgba8_kernel.is_none() {
                    self.rgba8_kernel = Some(CudaKernel::compile(
                        &self.cuda,
                        RGBA8_TO_RGB8_CU,
                        "rgba8_to_rgb8.cu",
                        "rgba8_to_rgb8",
                    )?);
                }
                0
            }
            SourcePixelFormat::Bgra8 => {
                if self.rgba8_kernel.is_none() {
                    self.rgba8_kernel = Some(CudaKernel::compile(
                        &self.cuda,
                        RGBA8_TO_RGB8_CU,
                        "rgba8_to_rgb8.cu",
                        "rgba8_to_rgb8",
                    )?);
                }
                1
            }
            SourcePixelFormat::ScrgbF16 => {
                if self.scrgb_kernel.is_none() {
                    self.scrgb_kernel = Some(CudaKernel::compile(
                        &self.cuda,
                        SCRGB_F16_TO_RGB8_CU,
                        "scrgb_f16_to_rgb8.cu",
                        "scrgb_f16_to_rgb8",
                    )?);
                }
                0
            }
            SourcePixelFormat::LinearRgbaF32 => unreachable!("rejected at entry"),
        };

        if self.last_quality != quality {
            self.params
                .set_quality(quality, stream)
                .map_err(|e| format!("nvJPEG set_quality failed: {e}"))?;
            self.last_quality = quality;
        }

        let kernel_func = match fmt {
            SourcePixelFormat::Rgba8 | SourcePixelFormat::Bgra8 => {
                &self
                    .rgba8_kernel
                    .as_ref()
                    .ok_or_else(|| "rgba8_to_rgb8 kernel missing".to_string())?
                    .func
            }
            SourcePixelFormat::ScrgbF16 => {
                &self
                    .scrgb_kernel
                    .as_ref()
                    .ok_or_else(|| "scrgb_f16_to_rgb8 kernel missing".to_string())?
                    .func
            }
            SourcePixelFormat::LinearRgbaF32 => unreachable!("rejected at entry"),
        };
        let rgb_buf = self
            .rgb_buf
            .as_ref()
            .ok_or_else(|| "CUDA RGB8 staging buffer missing".to_string())?;
        let planes = ImagePlanes::interleaved(rgb_buf, w, h, 3, pitch)
            .map_err(|e| format!("nvJPEG ImagePlanes failed: {e}"))?;

        let mut src_ptr = src_dev_ptr;
        let mut dst_ptr = rgb_buf.cu_deviceptr();
        let mut width = w;
        let mut height = h;
        let mut pitch_px = src_pitch_px;
        let mut swap_arg = swap_rb;
        let mut args: [*mut c_void; 6] = [
            (&raw mut src_ptr).cast(),
            (&raw mut dst_ptr).cast(),
            (&raw mut width).cast(),
            (&raw mut height).cast(),
            (&raw mut pitch_px).cast(),
            (&raw mut swap_arg).cast(),
        ];
        let gx = w.div_ceil(16);
        let gy = h.div_ceil(16);

        // Synchronize `stream` on any error/unwind once GPU work referencing caller-owned
        // `src_dev_ptr` and `self.rgb_buf` has been enqueued (`BH7-RS-23`).
        let mut stream_guard = StreamRefSyncOnError::new(stream);
        // SAFETY: Both `rgba8_to_rgb8` and `scrgb_f16_to_rgb8` take
        // `(const ptr*, u8*, u32 w, u32 h, u32 src_pitch_px, u32 swap_rb)`. Caller guarantees
        // `src_dev_ptr` validity/alignment/extent; `rgb_buf` spans `>= w * h * 3` bytes and lives
        // past `stream.synchronize()`.
        unsafe {
            launch_kernel_on_stream(kernel_func, (gx, gy, 1), (16, 16, 1), 0, stream, &mut args)
        }
        .map_err(|e| format!("RGB8 conversion launch failed: {e}"))?;

        self.state
            .encode_image(&self.params, &planes, InputFormat::Rgbi, w, h, stream)
            .map_err(|e| format!("nvJPEG encode_image failed: {e}"))?;

        self.bitstream.clear();
        self.state
            .retrieve_bitstream_into(&mut self.bitstream, stream)
            .map_err(|e| format!("nvJPEG retrieve_bitstream failed: {e}"))?;

        let sync_res = stream.synchronize();
        if sync_res.is_ok() {
            stream_guard.disarm();
        }
        drop(stream_guard);
        sync_res.map_err(|e| format!("CUDA stream synchronize failed: {e}"))?;

        // Same-directory temp file + flush + sync + rename (creates the parent directory): a crash
        // never leaves a truncated `.jpg`.
        write_bytes_atomic(path, &self.bitstream, "jpg.tmp")
            .map_err(|e| format!("failed to write JPEG '{}': {e}", path.display()))
    }
}

/// Writes `bytes` to `path` atomically via a same-directory temp file, `flush`, `sync_all`, and
/// `rename`, creating parent directories when needed.
pub fn write_bytes_atomic(path: &Path, bytes: &[u8], tmp_ext: &str) -> Result<(), String> {
    use std::io::Write as _;

    let (mut file, mut partial) = crate::mp4_muxer::PartialFile::create(path, tmp_ext)?;
    let tmp = partial.tmp_path();
    let written = file
        .write_all(bytes)
        .map_err(|e| format!("write {} failed: {e}", tmp.display()))
        .and_then(|()| {
            file.flush()
                .map_err(|e| format!("flush {} failed: {e}", tmp.display()))
        })
        .and_then(|()| {
            file.sync_all()
                .map_err(|e| format!("sync_all {} failed: {e}", tmp.display()))
        });
    drop(file);
    written?;
    partial.commit()
}

/// Maximum number of `(src_dev_ptr, src_pitch_px)`-keyed CUDA graphs cached for verified NV12 conversion.
const MAX_NV12_GRAPH_CACHE: usize = 8;

/// Validated byte geometry for launching the Lean 4 verified `rgba8_to_luma_bt709` +
/// `rgba8_to_nv12_uv_row` kernels against a concrete `yuv_buf_len`.
struct VerifiedNv12Layout {
    tightly_packed: bool,
    n_pixels: u32,
    rgba_len: usize,
    row_rgba_len: usize,
    n_pairs: u32,
    uv_base_off: u64,
    src_row_bytes: u64,
    dst_row_bytes: u64,
}

fn validate_verified_nv12_layout(
    yuv_buf_len: usize,
    width: u32,
    height: u32,
    src_pitch_px: u32,
    yuv_pitch_elems: u32,
) -> Result<VerifiedNv12Layout, String> {
    let src_row_bytes = u64::from(src_pitch_px) * 4;
    let dst_row_bytes = u64::from(yuv_pitch_elems);
    let row_rgba_len = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| "video RGBA row byte length overflow".to_string())?;
    let tightly_packed = src_pitch_px == width && yuv_pitch_elems == width;
    let (n_pixels, rgba_len) = if tightly_packed {
        let n_px = width
            .checked_mul(height)
            .ok_or_else(|| "video pixel count overflow".to_string())?;
        let len = (n_px as usize)
            .checked_mul(4)
            .ok_or_else(|| "video RGBA byte length overflow".to_string())?;
        // `src_dev_ptr` bounds (`src_pitch_px * height * 4` B) are caller-proven by `push_frame`;
        // `yuv_buf_len` is the actual `self.yuv_buf.len()` allocation size.
        crate::verified_ptx::check_rgba8_to_luma_contract(len, yuv_buf_len, n_px)?;
        (n_px, len)
    } else {
        let last_y = u64::from(height - 1);
        let last_dst_off = usize::try_from(last_y * dst_row_bytes)
            .map_err(|_| "video luma row offset overflow".to_string())?;
        let luma_rem = yuv_buf_len
            .checked_sub(last_dst_off)
            .ok_or_else(|| "video YUV buffer smaller than luma plane offset".to_string())?;
        crate::verified_ptx::check_rgba8_to_luma_contract(row_rgba_len, luma_rem, width)?;
        (width, row_rgba_len)
    };
    let n_pairs = width / 2;
    let uv_base_off = u64::from(height) * dst_row_bytes;
    let last_pair_y = u64::from(height / 2 - 1);
    let last_uv_off = usize::try_from(uv_base_off + last_pair_y * dst_row_bytes)
        .map_err(|_| "video UV row offset overflow".to_string())?;
    let uv_rem = yuv_buf_len
        .checked_sub(last_uv_off)
        .ok_or_else(|| "video YUV buffer smaller than UV plane offset".to_string())?;
    crate::verified_ptx::check_rgba8_to_nv12_uv_row_contract(
        row_rgba_len,
        row_rgba_len,
        uv_rem,
        n_pairs,
    )?;
    Ok(VerifiedNv12Layout {
        tightly_packed,
        n_pixels,
        rgba_len,
        row_rgba_len,
        n_pairs,
        uv_base_off,
        src_row_bytes,
        dst_row_bytes,
    })
}

/// Launches the verified `rgba8_to_luma_bt709` + `rgba8_to_nv12_uv_row` sequence on `stream`.
///
/// # Safety
/// `layout` must have been validated against the live `dst_base` buffer of size `yuv_buf_len`,
/// and `src_dev_ptr` must satisfy `push_frame`'s safety contract for `src_pitch_px * height * 4`
/// bytes on `stream`'s CUDA context until `stream` completes.
#[expect(
    clippy::too_many_arguments,
    reason = "shares verified Y/UV kernel launch logic across CUDA graph capture and direct fallback"
)]
unsafe fn launch_verified_nv12(
    fn_luma: &Function,
    fn_uv_row: &Function,
    stream: &Stream,
    src_dev_ptr: u64,
    dst_base: u64,
    width: u32,
    height: u32,
    layout: &VerifiedNv12Layout,
) -> Result<(), String> {
    if layout.tightly_packed {
        let mut src_ptr = src_dev_ptr;
        let mut src_len = layout.rgba_len as u64;
        let mut dst_ptr = dst_base;
        let mut dst_len = u64::from(layout.n_pixels);
        let mut n_px = layout.n_pixels;
        let mut args: [*mut c_void; 5] = [
            (&raw mut src_ptr).cast(),
            (&raw mut src_len).cast(),
            (&raw mut dst_ptr).cast(),
            (&raw mut dst_len).cast(),
            (&raw mut n_px).cast(),
        ];
        // SAFETY: Lean 4 `#[launch_contract]` for `rgba8_to_luma_bt709` (block 256x1x1) verified in
        // `validate_verified_nv12_layout`; caller guarantees buffer lifetimes.
        unsafe {
            launch_kernel_on_stream(
                fn_luma,
                (layout.n_pixels.div_ceil(256), 1, 1),
                (256, 1, 1),
                0,
                stream,
                &mut args,
            )
        }
        .map_err(|e| format!("verified rgba8_to_luma_bt709 launch failed: {e}"))?;
    } else {
        let mut src_len = layout.row_rgba_len as u64;
        let mut dst_len = u64::from(width);
        let mut n_px = width;
        let grid = (width.div_ceil(256), 1, 1);
        for y in 0..u64::from(height) {
            let mut src_ptr = src_dev_ptr + y * layout.src_row_bytes;
            let mut dst_ptr = dst_base + y * layout.dst_row_bytes;
            let mut args: [*mut c_void; 5] = [
                (&raw mut src_ptr).cast(),
                (&raw mut src_len).cast(),
                (&raw mut dst_ptr).cast(),
                (&raw mut dst_len).cast(),
                (&raw mut n_px).cast(),
            ];
            // SAFETY: Lean 4 `#[launch_contract]` for `rgba8_to_luma_bt709` verified in
            // `validate_verified_nv12_layout` for the furthest scanline `height - 1`.
            unsafe { launch_kernel_on_stream(fn_luma, grid, (256, 1, 1), 0, stream, &mut args) }
                .map_err(|e| format!("verified rgba8_to_luma_bt709 launch failed: {e}"))?;
        }
    }

    let uv_base = dst_base + layout.uv_base_off;
    let mut r0_len = layout.row_rgba_len as u64;
    let mut r1_len = layout.row_rgba_len as u64;
    let mut uv_len = u64::from(width);
    let mut pairs = layout.n_pairs;
    let uv_grid = (layout.n_pairs.div_ceil(256), 1, 1);
    for pair_y in 0..u64::from(height / 2) {
        let mut r0_ptr = src_dev_ptr + (2 * pair_y) * layout.src_row_bytes;
        let mut r1_ptr = src_dev_ptr + (2 * pair_y + 1) * layout.src_row_bytes;
        let mut uv_ptr = uv_base + pair_y * layout.dst_row_bytes;
        let mut args: [*mut c_void; 7] = [
            (&raw mut r0_ptr).cast(),
            (&raw mut r0_len).cast(),
            (&raw mut r1_ptr).cast(),
            (&raw mut r1_len).cast(),
            (&raw mut uv_ptr).cast(),
            (&raw mut uv_len).cast(),
            (&raw mut pairs).cast(),
        ];
        // SAFETY: Lean 4 `#[launch_contract]` for `rgba8_to_nv12_uv_row` (block 256x1x1) verified
        // in `validate_verified_nv12_layout` for the furthest UV row `height / 2 - 1`.
        unsafe { launch_kernel_on_stream(fn_uv_row, uv_grid, (256, 1, 1), 0, stream, &mut args) }
            .map_err(|e| format!("verified rgba8_to_nv12_uv_row launch failed: {e}"))?;
    }
    Ok(())
}

enum YuvConverter {
    /// Lean 4 formally verified `sm_75` PTX kernels (`rgba8_to_luma_bt709` +
    /// `rgba8_to_nv12_uv_row`) from [`crate::verified_ptx`], eliminating runtime NVRTC compilation
    /// for `SourcePixelFormat::Rgba8` SDR H.264 recording and caching per-`(src_dev_ptr, pitch)`
    /// CUDA graphs so steady-state frames replay in a single `cuGraphLaunch`.
    VerifiedRgba8 {
        // Drop order invariant: cached `GraphExec`s reference functions from `_module` (and
        // `VideoRecorder::yuv_buf`, declared after `converter`), so they must drop first.
        graph_cache: Vec<(u64, u32, GraphExec)>,
        capture_warned: bool,
        _module: Arc<Module>,
        fn_luma: Function,
        fn_uv_row: Function,
    },
    /// Runtime NVRTC conversion kernel for `Bgra8` (R/B swap), `ScrgbF16`, or `LinearRgbaF32`.
    Nvrtc { kernel: CudaKernel, swap_rb: u32 },
}

/// Hardware MP4 video recorder using `nvenc` and zero-copy GPU color conversion kernels.
///
/// Supports both iPhone-compatible 8-bit H.264 SDR (`avc1`, BT.709) and 10-bit HEVC HDR10
/// (`hvc1`, BT.2020 SMPTE ST 2084 PQ) with per-frame `stts` timestamps.
pub struct VideoRecorder {
    cuda: Arc<CudaContext>,
    stream: Arc<Stream>,
    converter: YuvConverter,
    // Drop order invariant: `yuv_res` and `bitstream` must drop before `yuv_buf` and `session`.
    yuv_res: RegisteredResource,
    bitstream: OutputBitstream,
    yuv_buf: DeviceBuffer<u8>,
    session: Arc<EncodeSession>,
    muxer: Mp4Muxer,
    width: u32,
    height: u32,
    /// Row stride in elements (`u8` for NV12, `u16` for P010).
    yuv_pitch_elems: u32,
    frame_idx: u32,
}

impl VideoRecorder {
    /// Opens an NVENC session with an explicit [`SourcePixelFormat`] (`Rgba8`, `Bgra8`, or
    /// `ScrgbF16`) for zero-copy GPU color conversion directly from viewport or full-window targets.
    pub fn start_with_format(
        cuda: &Arc<CudaContext>,
        w: u32,
        h: u32,
        fps: u32,
        profile: VideoProfile,
        src_fmt: SourcePixelFormat,
        path: &Path,
    ) -> Result<Self, String> {
        if w == 0 || h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) {
            return Err(format!(
                "4:2:0 video dimensions ({w}x{h}) must be non-zero and even"
            ));
        }
        if w > u32::from(u16::MAX) || h > u32::from(u16::MAX) {
            return Err(format!(
                "video dimensions ({w}x{h}) exceed MP4 u16::MAX ({})",
                u16::MAX
            ));
        }
        if fps == 0 {
            return Err("video FPS must be non-zero".to_string());
        }

        cuda.bind_to_thread()
            .map_err(|e| format!("CUDA bind failed: {e}"))?;

        let (converter, codec, buf_fmt, bitrate) = match (profile, src_fmt) {
            (VideoProfile::SdrH264, SourcePixelFormat::Rgba8) => {
                let module = crate::verified_ptx::load_verified_module(cuda)?;
                let fn_luma = module.load_function("rgba8_to_luma_bt709").map_err(|e| {
                    format!("load_function verified rgba8_to_luma_bt709 failed: {e}")
                })?;
                let fn_uv_row = module.load_function("rgba8_to_nv12_uv_row").map_err(|e| {
                    format!("load_function verified rgba8_to_nv12_uv_row failed: {e}")
                })?;
                (
                    YuvConverter::VerifiedRgba8 {
                        graph_cache: Vec::with_capacity(MAX_NV12_GRAPH_CACHE),
                        capture_warned: false,
                        _module: module,
                        fn_luma,
                        fn_uv_row,
                    },
                    Codec::H264,
                    BufferFormat::Nv12,
                    16_000_000u32,
                )
            }
            (VideoProfile::SdrH264, SourcePixelFormat::Bgra8) => (
                YuvConverter::Nvrtc {
                    kernel: CudaKernel::compile(
                        cuda,
                        RGBA8_TO_NV12_CU,
                        "rgba8_to_nv12.cu",
                        "rgba8_to_nv12",
                    )?,
                    swap_rb: 1,
                },
                Codec::H264,
                BufferFormat::Nv12,
                16_000_000u32,
            ),
            (VideoProfile::SdrH264, SourcePixelFormat::ScrgbF16) => (
                YuvConverter::Nvrtc {
                    kernel: CudaKernel::compile(
                        cuda,
                        SCRGB_F16_TO_NV12_CU,
                        "scrgb_f16_to_nv12.cu",
                        "scrgb_f16_to_nv12",
                    )?,
                    swap_rb: 0,
                },
                Codec::H264,
                BufferFormat::Nv12,
                16_000_000u32,
            ),
            (VideoProfile::Hdr10Pq, SourcePixelFormat::ScrgbF16) => (
                YuvConverter::Nvrtc {
                    kernel: CudaKernel::compile(
                        cuda,
                        P010_PQ_KERNELS_CU,
                        "p010_pq_kernels.cu",
                        "scrgb_f16_to_p010_pq",
                    )?,
                    swap_rb: 0,
                },
                Codec::Hevc,
                BufferFormat::Yuv420_10Bit,
                24_000_000u32,
            ),
            (VideoProfile::Hdr10Pq, SourcePixelFormat::LinearRgbaF32) => (
                YuvConverter::Nvrtc {
                    kernel: CudaKernel::compile(
                        cuda,
                        P010_PQ_KERNELS_CU,
                        "p010_pq_kernels.cu",
                        "linear_f32_to_p010_pq",
                    )?,
                    swap_rb: 0,
                },
                Codec::Hevc,
                BufferFormat::Yuv420_10Bit,
                24_000_000u32,
            ),
            (VideoProfile::SdrH264, SourcePixelFormat::LinearRgbaF32) => {
                return Err("SDR H.264 recording requires Rgba8, Bgra8, or ScrgbF16".to_string());
            }
            (VideoProfile::Hdr10Pq, SourcePixelFormat::Rgba8 | SourcePixelFormat::Bgra8) => {
                return Err(
                    "PQ10 HDR10 recording requires an HDR ScrgbF16 or LinearRgbaF32 source"
                        .to_string(),
                );
            }
        };

        let mut session = EncodeSession::open(cuda)
            .map_err(|e| format!("NVENC unavailable or session open failed: {e}"))?;

        let mut enc_cfg = session
            .preset_config(codec, Preset::P4, Tuning::HighQuality)
            .map_err(|e| format!("NVENC preset_config ({codec:?}) failed: {e}"))?;
        // IPP GOP with no B-frames so every `encode_picture` yields a packet immediately.
        enc_cfg.set_frame_interval_p(1);
        enc_cfg.set_gop_length(fps);
        enc_cfg.set_average_bitrate(bitrate);
        match profile {
            VideoProfile::SdrH264 => enc_cfg.set_h264_bt709_vui(),
            VideoProfile::Hdr10Pq => enc_cfg.set_hevc_10bit_pq(),
        }

        let mut session_cfg = SessionConfig::new(codec, w, h, fps, 1);
        session_cfg.preset = Preset::P4;
        session_cfg.tuning = Tuning::HighQuality;
        session_cfg.encode_config = Some(enc_cfg);

        session
            .initialize(&session_cfg)
            .map_err(|e| format!("NVENC initialize ({profile:?}) failed: {e}"))?;

        // `RegisteredResource::from_cuda_ptr` requires a 4-byte-aligned byte pitch.
        let (yuv_pitch_elems, yuv_pitch_bytes) = match profile {
            VideoProfile::SdrH264 => {
                let p = w
                    .checked_next_multiple_of(4)
                    .ok_or_else(|| "NV12 pitch overflow".to_string())?;
                (p, p)
            }
            VideoProfile::Hdr10Pq => {
                let p_elems = w
                    .checked_next_multiple_of(2)
                    .ok_or_else(|| "P010 pitch overflow".to_string())?;
                let p_bytes = p_elems
                    .checked_mul(2)
                    .ok_or_else(|| "P010 byte pitch overflow".to_string())?;
                (p_elems, p_bytes)
            }
        };
        let yuv_bytes = (yuv_pitch_bytes as usize)
            .checked_mul(h as usize)
            .and_then(|luma| luma.checked_mul(3))
            .map(|total| total / 2)
            .ok_or_else(|| "YUV buffer size overflow".to_string())?;

        let stream = cuda
            .new_stream()
            .map_err(|e| format!("CUDA stream creation failed: {e}"))?;
        // `DeviceBuffer::zeroed` already synchronizes `stream` before returning.
        let yuv_buf = DeviceBuffer::<u8>::zeroed(&stream, yuv_bytes)
            .map_err(|e| format!("CUDA YUV allocation failed: {e}"))?;

        // SAFETY: `yuv_buf` is allocated on `cuda` with `yuv_pitch_bytes * h * 3 / 2` bytes and is
        // declared after `yuv_res` in `VideoRecorder` so it outlives `yuv_res`.
        let yuv_res = unsafe {
            RegisteredResource::from_cuda_ptr(
                &session,
                yuv_buf.cu_deviceptr(),
                w,
                h,
                yuv_pitch_bytes,
                buf_fmt,
            )
        }
        .map_err(|e| format!("NVENC register YUV resource failed: {e}"))?;

        let bitstream = OutputBitstream::new(&session)
            .map_err(|e| format!("NVENC create bitstream buffer failed: {e}"))?;

        let muxer = Mp4Muxer::create(path, w, h, profile)?;

        Ok(Self {
            cuda: cuda.clone(),
            stream,
            converter,
            yuv_res,
            bitstream,
            yuv_buf,
            session,
            muxer,
            width: w,
            height: h,
            yuv_pitch_elems,
            frame_idx: 0,
        })
    }

    /// Encodes one frame into the MP4 stream with explicit `duration_secs` (real-time or fixed).
    ///
    /// Expects `src_pitch_px * height * bpp` device bytes matching the [`SourcePixelFormat`] passed
    /// to [`Self::start_with_format`].
    ///
    /// # Safety
    /// `src_dev_ptr` must be a valid CUDA device allocation on `self`'s CUDA context aligned to
    /// the pixel type of the configured [`SourcePixelFormat`] (8 B for `ScrgbF16`, 16 B for
    /// `LinearRgbaF32`), spanning at least `src_pitch_px * height * bpp` bytes, and remain live
    /// until this call returns. On the `VerifiedRgba8` path, `(src_dev_ptr, src_pitch_px)` keys a
    /// bounded CUDA graph cache replayed only when the caller passes that exact pair again.
    pub unsafe fn push_frame(
        &mut self,
        src_dev_ptr: u64,
        src_pitch_px: u32,
        duration_secs: f64,
    ) -> Result<(), String> {
        if src_dev_ptr == 0 {
            return Err("video source device pointer is null".to_string());
        }
        if src_pitch_px < self.width {
            return Err(format!(
                "video source pitch ({src_pitch_px}) < width ({})",
                self.width
            ));
        }
        if !duration_secs.is_finite() || duration_secs <= 0.0 {
            return Err(format!(
                "video frame duration {duration_secs} must be finite and positive"
            ));
        }

        self.cuda
            .bind_to_thread()
            .map_err(|e| format!("CUDA bind failed: {e}"))?;

        // Synchronize `self.stream` on any error/unwind once GPU work referencing caller-owned
        // `src_dev_ptr` and `self.yuv_buf` has been enqueued (`BH5-17`).
        let mut stream_guard = StreamRefSyncOnError::new(&self.stream);

        match &mut self.converter {
            YuvConverter::VerifiedRgba8 {
                graph_cache,
                capture_warned,
                fn_luma,
                fn_uv_row,
                ..
            } => {
                let dst_base = self.yuv_buf.cu_deviceptr();
                let yuv_buf_len = self.yuv_buf.len();
                let layout = validate_verified_nv12_layout(
                    yuv_buf_len,
                    self.width,
                    self.height,
                    src_pitch_px,
                    self.yuv_pitch_elems,
                )?;
                if let Some(pos) = graph_cache
                    .iter()
                    .position(|(ptr, pitch, _)| *ptr == src_dev_ptr && *pitch == src_pitch_px)
                {
                    let entry = graph_cache.remove(pos);
                    graph_cache.push(entry);
                    if let Some((_, _, exec)) = graph_cache.last() {
                        exec.launch(&self.stream)
                            .map_err(|e| format!("verified NV12 CUDA graph launch failed: {e}"))?;
                    }
                } else {
                    let captured: Result<GraphExec, String> = if self.stream.cu_stream().is_null() {
                        Err("stream is the legacy default stream".to_string())
                    } else {
                        let mut graph = Graph::new(&self.cuda)
                            .map_err(|e| format!("cuGraphCreate failed: {e}"))?;
                        let cap_res = (|| -> Result<(), String> {
                            let guard = graph
                                .begin_capture_to_graph(&self.stream, &[], CaptureMode::ThreadLocal)
                                .map_err(|e| format!("cuStreamBeginCaptureToGraph failed: {e}"))?;
                            // SAFETY: `layout` verified above against `self.yuv_buf.len()`; caller
                            // guarantees `src_dev_ptr` bounds/lifetime for this call.
                            let launch_res = unsafe {
                                launch_verified_nv12(
                                    fn_luma,
                                    fn_uv_row,
                                    &self.stream,
                                    src_dev_ptr,
                                    dst_base,
                                    self.width,
                                    self.height,
                                    &layout,
                                )
                            };
                            let end_res = guard
                                .end()
                                .map_err(|e| format!("cuStreamEndCapture failed: {e}"));
                            launch_res.and(end_res)
                        })();
                        cap_res.and_then(|()| {
                            graph
                                .instantiate()
                                .map_err(|e| format!("cuGraphInstantiateWithFlags failed: {e}"))
                        })
                    };
                    match captured {
                        Ok(exec) => {
                            exec.launch(&self.stream).map_err(|e| {
                                format!("verified NV12 CUDA graph launch failed: {e}")
                            })?;
                            if graph_cache.len() >= MAX_NV12_GRAPH_CACHE {
                                graph_cache.remove(0);
                            }
                            graph_cache.push((src_dev_ptr, src_pitch_px, exec));
                        }
                        Err(cap_err) => {
                            if !*capture_warned {
                                *capture_warned = true;
                                eprintln!(
                                    "nv-kit: verified NV12 CUDA graph capture unavailable ({cap_err}); falling back to direct launches"
                                );
                            }
                            // SAFETY: `layout` verified above and `stream_guard` remains armed
                            // until `self.stream.synchronize()` succeeds.
                            unsafe {
                                launch_verified_nv12(
                                    fn_luma,
                                    fn_uv_row,
                                    &self.stream,
                                    src_dev_ptr,
                                    dst_base,
                                    self.width,
                                    self.height,
                                    &layout,
                                )
                            }?;
                        }
                    }
                }
            }
            YuvConverter::Nvrtc { kernel, swap_rb } => {
                let gx = self.width.div_ceil(16);
                let gy = self.height.div_ceil(16);
                let mut src_ptr = src_dev_ptr;
                let mut dst_ptr = self.yuv_buf.cu_deviceptr();
                let mut w = self.width;
                let mut h = self.height;
                let mut src_pitch = src_pitch_px;
                let mut dst_pitch = self.yuv_pitch_elems;
                let mut swap = *swap_rb;
                let mut args: [*mut c_void; 7] = [
                    (&raw mut src_ptr).cast(),
                    (&raw mut dst_ptr).cast(),
                    (&raw mut w).cast(),
                    (&raw mut h).cast(),
                    (&raw mut src_pitch).cast(),
                    (&raw mut dst_pitch).cast(),
                    (&raw mut swap).cast(),
                ];
                // SAFETY: All four NVRTC conversion kernels share the exact 7-argument ABI
                // `(const ptr*, dst ptr*, u32 w, u32 h, u32 src_pitch_px, u32 dst_pitch_elems,
                // u32 swap_rb)`. Caller guarantees `src_dev_ptr` validity/alignment/extent;
                // `self.stream.synchronize()` completes before NVENC maps `yuv_buf`.
                unsafe {
                    launch_kernel_on_stream(
                        &kernel.func,
                        (gx, gy, 1),
                        (16, 16, 1),
                        0,
                        &self.stream,
                        &mut args,
                    )
                }
                .map_err(|e| format!("YUV conversion launch failed: {e}"))?;
            }
        }

        let sync_res = self.stream.synchronize();
        if sync_res.is_ok() {
            stream_guard.disarm();
        }
        drop(stream_guard);
        sync_res.map_err(|e| format!("CUDA stream synchronize failed: {e}"))?;

        let mapped = self
            .yuv_res
            .map()
            .map_err(|e| format!("NVENC map input resource failed: {e}"))?;
        let flags = EncodeFlags {
            force_idr: self.frame_idx == 0,
            output_sps_pps: self.frame_idx == 0,
            ..Default::default()
        };
        let outcome = self
            .session
            .encode_picture(
                EncodeInput::Mapped(&mapped),
                &mut self.bitstream,
                self.frame_idx,
                u64::from(self.frame_idx),
                flags,
            )
            .map_err(|e| format!("NVENC encode_picture failed: {e}"))?;
        // One output bitstream and one input surface: holding a reordered frame would need a ring
        // of both. `frameIntervalP = 1` (no B-frames) means NVENC must emit every frame at once.
        if outcome == EncodeOutcome::NeedMoreInput {
            return Err(format!(
                "NVENC buffered frame {} for reordering (NeedMoreInput) although B-frames are disabled",
                self.frame_idx
            ));
        }

        let lock = self
            .bitstream
            .lock()
            .map_err(|e| format!("NVENC lock bitstream failed: {e}"))?;
        let duration_ticks = (duration_secs * f64::from(MP4_TIMESCALE))
            .round()
            .clamp(150.0, f64::from(MP4_TIMESCALE) * 2.0) as u32;
        self.muxer.write_annexb_frame(lock.data(), duration_ticks)?;

        self.frame_idx = self.frame_idx.saturating_add(1);
        Ok(())
    }

    /// Flushes the NVENC encoder and finalizes the MP4 container, returning total frames written.
    ///
    /// Every [`Self::push_frame`] locks and muxes its own packet (`NeedMoreInput` is rejected), so
    /// EOS leaves no pending output bitstream to retrieve before the muxer closes.
    pub fn finish(self) -> Result<u64, String> {
        self.cuda
            .bind_to_thread()
            .map_err(|e| format!("CUDA bind failed: {e}"))?;
        self.session
            .flush_eos()
            .map_err(|e| format!("NVENC flush_eos failed: {e}"))?;
        self.muxer.finish()
    }

    /// Number of frames encoded so far.
    pub fn frame_count(&self) -> u64 {
        self.muxer.frame_count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn align_even_dims_truncates_odd_and_rejects_tiny() {
        assert_eq!(align_even_dims(1920, 1080), Some((1920, 1080)));
        assert_eq!(align_even_dims(1281, 721), Some((1280, 720)));
        assert_eq!(align_even_dims(3, 2), Some((2, 2)));
        assert_eq!(align_even_dims(1, 720), None);
        assert_eq!(align_even_dims(1280, 0), None);
    }

    #[test]
    fn copy_pitch_enforces_256_byte_wgpu_alignment() {
        // 1281 px * 4 B = 5124 B -> next multiple of 256 is 5376 B (1344 px).
        assert_eq!(copy_pitch_for_width(1281, 4), Some((5376, 1344)));
        // 1280 px * 4 B = 5120 B (already multiple of 256).
        assert_eq!(copy_pitch_for_width(1280, 4), Some((5120, 1280)));
        // 1281 px * 8 B = 10248 B -> next multiple of 256 is 10496 B (1312 px).
        assert_eq!(copy_pitch_for_width(1281, 8), Some((10496, 1312)));
        assert_eq!(copy_pitch_for_width(0, 4), None);
        assert_eq!(copy_pitch_for_width(100, 0), None);
    }

    #[test]
    fn unpack_pitched_bgra8_swizzles_channels_and_strips_padding() {
        // 2x2 image with pitch = 4 px (16 B/row)
        let mut src = vec![0u8; 4 * 2 * 4];
        // Row 0: pixel (0,0) = BGRA(10, 20, 30, 128), pixel (1,0) = BGRA(40, 50, 60, 0)
        src[0..4].copy_from_slice(&[10, 20, 30, 128]);
        src[4..8].copy_from_slice(&[40, 50, 60, 0]);
        // Row 1: pixel (0,1) = BGRA(70, 80, 90, 255), pixel (1,1) = BGRA(1, 2, 3, 4)
        src[16..20].copy_from_slice(&[70, 80, 90, 255]);
        src[20..24].copy_from_slice(&[1, 2, 3, 4]);

        let mut dst = Vec::new();
        unpack_pitched_to_rgba8(&src, &mut dst, 2, 2, 4, SourcePixelFormat::Bgra8).expect("bgra");
        assert_eq!(
            dst,
            vec![
                30, 20, 10, 255, 60, 50, 40, 255, // row 0
                90, 80, 70, 255, 3, 2, 1, 255, // row 1
            ]
        );
    }

    #[test]
    fn unpack_pitched_scrgb_f16_maps_paper_white_and_zero_accurately() {
        // IEEE-754 binary16 constants: 0.0 = 0x0000, 2.5375 (~2.5371094) = 0x4113, 0.5 = 0x3800
        let f16_zero: u16 = 0x0000;
        let f16_paper_white: u16 = 0x4113; // 2.5371094 (~203 / 80 nits)
        let f16_half_pw: u16 = 0x3d13; // ~1.26855 (0.5 linear)
        assert!((f16_bits_to_f32(f16_paper_white) - 2.537_109_4).abs() < 1e-3);

        let mut src = Vec::with_capacity(8);
        for bits in [f16_paper_white, f16_half_pw, f16_zero, 0x3c00u16] {
            src.extend_from_slice(&bits.to_le_bytes());
        }
        let mut dst = Vec::new();
        unpack_pitched_to_rgba8(&src, &mut dst, 1, 1, 1, SourcePixelFormat::ScrgbF16)
            .expect("scrgb");
        assert_eq!(dst[0], 255); // paper white -> 255 (no double tonemapping)
        assert!((184..=188).contains(&dst[1])); // 0.5^(1/2.2) * 255 ~= 186
        assert_eq!(dst[2], 0);
        assert_eq!(dst[3], 255);
    }

    #[test]
    fn ptx_cache_key_changes_with_source_arch_driver_and_headers() {
        let base = ptx_cache_key_128("test.cu", "compute_75", 12080, "void f(){}", &[b"hdr_v1"]);
        assert_eq!(
            base,
            ptx_cache_key_128("test.cu", "compute_75", 12080, "void f(){}", &[b"hdr_v1"])
        );
        assert_ne!(
            base,
            ptx_cache_key_128("test.cu", "compute_89", 12080, "void f(){}", &[b"hdr_v1"])
        );
        assert_ne!(
            base,
            ptx_cache_key_128("test.cu", "compute_75", 12090, "void f(){}", &[b"hdr_v1"])
        );
        assert_ne!(
            base,
            ptx_cache_key_128("test.cu", "compute_75", 12080, "void g(){}", &[b"hdr_v1"])
        );
        assert_ne!(
            base,
            ptx_cache_key_128("test.cu", "compute_75", 12080, "void f(){}", &[b"hdr_v2"])
        );
        assert!(app_cache_dir("nv-kit", "ptx_cache_v1").ends_with("ptx_cache_v1"));
    }

    #[test]
    fn prune_ptx_cache_dir_enforces_file_count_and_byte_caps_by_mtime() {
        let root = std::env::temp_dir().join(format!("nv_demo_ptx_prune_{}", std::process::id()));
        if root.exists() {
            std::fs::remove_dir_all(&root).expect("clean stale prune test dir");
        }
        std::fs::create_dir_all(&root).expect("create prune test dir");

        let p0 = root.join("a_oldest.ptx");
        let p1 = root.join("b_mid.ptx");
        let p2 = root.join("c_newest.ptx");
        let keep = root.join("d_keep.ptx");
        let non_ptx = root.join("readme.txt");

        std::fs::write(&p0, vec![0u8; 64]).expect("write p0");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&p1, vec![1u8; 64]).expect("write p1");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&p2, vec![2u8; 64]).expect("write p2");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&keep, vec![3u8; 64]).expect("write keep");
        std::fs::write(&non_ptx, b"untouched").expect("write non-ptx");

        // Cap at 2 files (and generous byte cap) -> oldest two (`p0`, `p1`) evicted, `p2`, `keep`, `non_ptx` kept.
        prune_ptx_cache_dir(&root, &keep, 1024, 2);
        assert!(!p0.exists(), "oldest ptx must be evicted");
        assert!(!p1.exists(), "second-oldest ptx must be evicted");
        assert!(p2.exists(), "newer ptx must survive file-count cap");
        assert!(keep.exists(), "keep_path must never be evicted");
        assert!(non_ptx.exists(), "non-.ptx files must be ignored");

        // Cap at 64 bytes -> `p2` evicted while `keep` survives.
        prune_ptx_cache_dir(&root, &keep, 64, 10);
        assert!(!p2.exists(), "p2 must be evicted to satisfy byte cap");
        assert!(keep.exists(), "keep_path must survive byte cap");

        std::fs::remove_dir_all(&root).expect("cleanup prune test dir");
    }

    #[test]
    #[ignore = "needs the NVRTC runtime library"]
    fn load_ptx_cached_evicts_and_recompiles_a_rejected_cache_entry() {
        let src = "extern \"C\" __global__ void nv_demo_evict_probe() {}";
        let unit = "nv_demo_evict_probe.cu";
        let entry = ptx_cache_entry(src, unit, "compute_75", &[], &[], nv_rtc::MathMode::Fast)
            .expect("cache entry");
        std::fs::create_dir_all(&entry.dir).expect("cache dir");
        std::fs::write(&entry.path, b"corrupt").expect("seed a corrupt cache entry");

        let has_ptx_header = |ptx: &[u8]| ptx.windows(8).any(|w| w == b".version");
        let len = load_ptx_cached(src, unit, "compute_75", &[], &[], |ptx: &[u8]| {
            if has_ptx_header(ptx) {
                Ok(ptx.len())
            } else {
                Err("not a PTX image".to_string())
            }
        })
        .expect("corrupt entry evicted and recompiled");
        assert!(len > 0);
        let stored = std::fs::read(&entry.path).expect("recompiled entry stored");
        assert!(has_ptx_header(&stored));
    }

    #[test]
    fn dir_content_digest_tracks_header_bytes_not_just_paths() {
        let root = std::env::temp_dir().join(format!("nv_demo_digest_{}", std::process::id()));
        let inner = root.join("internal");
        std::fs::create_dir_all(&inner).expect("create digest test tree");
        std::fs::write(
            root.join("optix.h"),
            b"#define OPTIX_VERSION 90000
",
        )
        .expect("write");
        std::fs::write(
            inner.join("types.h"),
            b"typedef int T;
",
        )
        .expect("write");
        let before = dir_content_digest(&root).expect("digest");
        assert_eq!(before, dir_content_digest(&root).expect("digest again"));

        std::fs::write(
            root.join("optix.h"),
            b"#define OPTIX_VERSION 90100
",
        )
        .expect("write");
        let after = dir_content_digest(&root).expect("digest after in-place update");
        assert_ne!(
            before, after,
            "an in-place header update must change the digest"
        );

        assert!(dir_content_digest(&root.join("missing")).is_err());
        std::fs::remove_dir_all(&root).expect("remove digest test tree");
    }

    #[test]
    fn unpack_pitched_linear_rgba_f32_maps_paper_white_and_zero() {
        assert_eq!(SourcePixelFormat::LinearRgbaF32.bytes_per_pixel(), 16);
        #[cfg(feature = "wgpu")]
        assert_eq!(
            SourcePixelFormat::from_wgpu(wgpu::TextureFormat::Rgba32Float),
            Some(SourcePixelFormat::LinearRgbaF32)
        );
        let paper_white = 203.0f32 / 80.0;
        let half_pw = paper_white * 0.5;
        let px: [f32; 4] = [paper_white, half_pw, 0.0, 1.0];
        let src: &[u8] = bytemuck::cast_slice(&px);
        let mut dst = Vec::new();
        unpack_pitched_to_rgba8(src, &mut dst, 1, 1, 1, SourcePixelFormat::LinearRgbaF32)
            .expect("linear f32 unpack");
        assert_eq!(dst[0], 255);
        assert!((184..=188).contains(&dst[1]));
        assert_eq!(dst[2], 0);
        assert_eq!(dst[3], 255);
    }

    #[test]
    fn write_bytes_atomic_creates_and_replaces_target_cleanly() {
        let dir = std::env::temp_dir().join(format!("nv_kit_atomic_{}", std::process::id()));
        let path = dir.join("nested").join("sample.bin");
        write_bytes_atomic(&path, b"first-pass", "tmp").expect("initial atomic write");
        assert_eq!(std::fs::read(&path).expect("read first"), b"first-pass");
        write_bytes_atomic(&path, b"second-pass", "tmp").expect("replace atomic write");
        assert_eq!(std::fs::read(&path).expect("read second"), b"second-pass");
        assert!(write_bytes_atomic(Path::new("nested/dir/"), b"x", "tmp").is_err());
        assert!(write_bytes_atomic(&path, b"x", "").is_err());
        std::fs::remove_dir_all(&dir).expect("cleanup atomic test dir");
    }

    #[test]
    fn bh7_rs23_ptx_cache_entry_generates_unique_temp_paths_across_calls() {
        let e1 = ptx_cache_entry(
            "__global__ void k() {}",
            "unit.cu",
            "compute_75",
            &[],
            &[],
            nv_rtc::MathMode::Fast,
        )
        .expect("ptx_cache_entry 1");
        let e2 = ptx_cache_entry(
            "__global__ void k() {}",
            "unit.cu",
            "compute_75",
            &[],
            &[],
            nv_rtc::MathMode::Fast,
        )
        .expect("ptx_cache_entry 2");
        assert_eq!(
            e1.path, e2.path,
            "final cache path must remain deterministic"
        );
        assert_ne!(
            e1.tmp_path, e2.tmp_path,
            "concurrent calls must use distinct temp files to avoid multi-thread rename races"
        );
    }

    #[test]
    #[ignore = "requires CUDA + NVENC GPU runtime"]
    fn video_recorder_verified_rgba8_to_nv12_encodes_valid_mp4() {
        let cuda = CudaContext::new(0).expect("CUDA device 0");
        let stream = cuda.default_stream();
        let (w, h) = (256u32, 256u32);
        let out_path =
            std::env::temp_dir().join(format!("nv-kit-verified-nv12-{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&out_path);

        let mut rec = VideoRecorder::start_with_format(
            &cuda,
            w,
            h,
            30,
            VideoProfile::SdrH264,
            SourcePixelFormat::Rgba8,
            &out_path,
        )
        .expect("VideoRecorder::start_with_format using verified PTX");

        let mut frame = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                frame[i] = x as u8;
                frame[i + 1] = y as u8;
                frame[i + 2] = 160;
                frame[i + 3] = 255;
            }
        }
        let dev = DeviceBuffer::from_host(&stream, &frame).expect("upload RGBA8 frame");
        for _ in 0..3 {
            // SAFETY: `dev` holds `w * h * 4` RGBA8 bytes on `cuda` and outlives `push_frame`.
            unsafe {
                rec.push_frame(dev.cu_deviceptr(), w, 1.0 / 30.0)
                    .expect("encode RGBA8 frame via verified PTX");
            }
        }
        let frames = rec.finish().expect("finalize MP4");
        assert_eq!(frames, 3);
        let bytes = std::fs::read(&out_path).expect("read MP4");
        let _ = std::fs::remove_file(&out_path);
        assert!(
            bytes.len() > 256,
            "MP4 output unexpectedly small: {}",
            bytes.len()
        );
        assert_eq!(&bytes[4..8], b"ftyp", "MP4 missing ISO BMFF ftyp box");
    }
}
