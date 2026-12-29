//! Real-time 2D FFT diffraction bloom pass powered by `cufft` and NVRTC CUDA kernels.
//!
//! **What.** [`FftBloomPass`] extracts bright pixels above a luminance threshold into a
//! half-resolution 7-smooth (`2^a 3^b 5^c 7^d`) padded 3-channel planar buffer with NaN/+Inf
//! guards, transforms them to the frequency domain with a batched 2D `R2C` cuFFT plan, multiplies
//! by a cached pre-normalized procedural N-blade aperture diffraction PSF spectrum, transforms
//! back with a batched 2D `C2R` cuFFT plan, and bilinearly composites the result onto either a
//! `float4` (`RGBA32F`, [`FftBloomPass::apply`]) or packed `ushort4` (`RGBA16F`,
//! [`FftBloomPass::apply_f16`]) linear HDR device color buffer.
//!
//! **Why.** Simulates physically inspired polygonal aperture starbursts and wide-radius halation
//! in `O(N log N)` time independent of kernel radius, with zero circular wrap-around, 5x+ lower
//! FFT pixel count and VRAM vs full-res power-of-two, identical physical starburst look across
//! `Off`, `OptiX`, `DLSS SR`, and post-upscale `DLSS RR`, and zero per-frame host or device heap
//! allocations after initial sizing.
//!
//! **Used by** `nv-demo`, `csg-render-optix`, and `csg-studio`.

use cuda_core::{
    Context as CudaContext, DeviceBuffer, Function, Module, Stream, launch_kernel_on_stream,
};
use nv_cufft::{Complex32, FftType, ManyDesc, Plan, Scratch};
use std::ffi::c_void;
use std::sync::Arc;

/// Maximum cuFFT workspace budget admitted by [`Scratch`] (512 MiB).
const FFT_SCRATCH_BUDGET_BYTES: usize = 512 * 1024 * 1024;

/// CUDA C++ kernels compiled at runtime via NVRTC for the FFT bloom pipeline.
const FFT_BLOOM_CU: &str = r#"
static __forceinline__ __device__ float sanitize_radiance(float v) {
    unsigned int bits = __float_as_uint(v);
    if ((bits & 0x7F800000u) == 0x7F800000u || !isfinite(v)) {
        return 0.0f;
    }
    return fminf(fmaxf(v, 0.0f), 65504.0f);
}

static __forceinline__ __device__ float sanitize_f16_composite(float v) {
    if (!isfinite(v) || v <= 0.0f) {
        return 0.0f;
    }
    return fminf(v, 65504.0f);
}

static __forceinline__ __device__ float f16_to_f32(unsigned short h) {
    float f;
    asm("cvt.f32.f16 %0, %1;" : "=f"(f) : "h"(h));
    return f;
}

static __forceinline__ __device__ unsigned short f32_to_f16(float v) {
    unsigned short h;
    asm("cvt.rn.f16.f32 %0, %1;" : "=h"(h) : "f"(v));
    return h;
}

static __forceinline__ __device__ void accum_bright_tap(
    float cr,
    float cg,
    float cb,
    float safe_thresh,
    float knee,
    float inv_4knee,
    float& acc_r,
    float& acc_g,
    float& acc_b
) {
    float lum = 0.2126f * cr + 0.7152f * cg + 0.0722f * cb;
    float contrib;
    if (knee > 0.0f) {
        float soft = lum - safe_thresh + knee;
        soft = fminf(fmaxf(soft, 0.0f), 2.0f * knee);
        soft = (soft * soft) * inv_4knee;
        contrib = fmaxf(soft, lum - safe_thresh);
    } else {
        contrib = fmaxf(lum - safe_thresh, 0.0f);
    }
    if (contrib > 0.0f && lum > 1e-6f) {
        float scale = contrib / lum;
        acc_r += cr * scale;
        acc_g += cg * scale;
        acc_b += cb * scale;
    }
}

extern "C" __global__ void bright_pass_extract(
    const float4* __restrict__ color,
    float* __restrict__ real_planes,
    unsigned int w,
    unsigned int h,
    unsigned int bw,
    unsigned int bh,
    unsigned int fft_w,
    unsigned int fft_h,
    float threshold
) {
    unsigned int x = blockIdx.x * blockDim.x + threadIdx.x;
    unsigned int y = blockIdx.y * blockDim.y + threadIdx.y;
    if (x >= fft_w || y >= fft_h) return;

    size_t plane_stride = (size_t)fft_w * (size_t)fft_h;
    size_t dst_idx = (size_t)y * (size_t)fft_w + (size_t)x;

    float r = 0.0f;
    float g = 0.0f;
    float b = 0.0f;
    if (x < bw && y < bh) {
        float safe_thresh = (((__float_as_uint(threshold) & 0x7F800000u) == 0x7F800000u) || !isfinite(threshold))
            ? 1.0f
            : fmaxf(threshold, 0.0f);
        float knee = (safe_thresh > 0.0f) ? fmaxf(safe_thresh * 0.25f, 1e-4f) : 0.0f;
        float inv_4knee = (knee > 0.0f) ? (0.25f / knee) : 0.0f;

        // 2x2 box downsample with per-tap NaN/+Inf guard and soft-knee bright-pass extraction.
        float acc_r = 0.0f;
        float acc_g = 0.0f;
        float acc_b = 0.0f;
        float tap_count = 0.0f;
        unsigned int sx0 = x * 2u;
        unsigned int sy0 = y * 2u;
        for (unsigned int dy = 0u; dy < 2u; ++dy) {
            unsigned int sy = sy0 + dy;
            if (sy >= h) continue;
            size_t row_off = (size_t)sy * (size_t)w;
            for (unsigned int dx = 0u; dx < 2u; ++dx) {
                unsigned int sx = sx0 + dx;
                if (sx >= w) continue;
                float4 c = color[row_off + (size_t)sx];
                accum_bright_tap(
                    sanitize_radiance(c.x),
                    sanitize_radiance(c.y),
                    sanitize_radiance(c.z),
                    safe_thresh,
                    knee,
                    inv_4knee,
                    acc_r,
                    acc_g,
                    acc_b
                );
                tap_count += 1.0f;
            }
        }
        if (tap_count > 0.0f) {
            float inv_taps = 1.0f / tap_count;
            r = acc_r * inv_taps;
            g = acc_g * inv_taps;
            b = acc_b * inv_taps;
        }
    }

    real_planes[dst_idx] = r;
    real_planes[plane_stride + dst_idx] = g;
    real_planes[2 * plane_stride + dst_idx] = b;
}

extern "C" __global__ void bright_pass_extract_f16(
    const ushort4* __restrict__ color,
    float* __restrict__ real_planes,
    unsigned int w,
    unsigned int h,
    unsigned int bw,
    unsigned int bh,
    unsigned int fft_w,
    unsigned int fft_h,
    float threshold
) {
    unsigned int x = blockIdx.x * blockDim.x + threadIdx.x;
    unsigned int y = blockIdx.y * blockDim.y + threadIdx.y;
    if (x >= fft_w || y >= fft_h) return;

    size_t plane_stride = (size_t)fft_w * (size_t)fft_h;
    size_t dst_idx = (size_t)y * (size_t)fft_w + (size_t)x;

    float r = 0.0f;
    float g = 0.0f;
    float b = 0.0f;
    if (x < bw && y < bh) {
        float safe_thresh = (((__float_as_uint(threshold) & 0x7F800000u) == 0x7F800000u) || !isfinite(threshold))
            ? 1.0f
            : fmaxf(threshold, 0.0f);
        float knee = (safe_thresh > 0.0f) ? fmaxf(safe_thresh * 0.25f, 1e-4f) : 0.0f;
        float inv_4knee = (knee > 0.0f) ? (0.25f / knee) : 0.0f;

        // 2x2 box downsample over packed RGBA16F linear HDR pixels with soft-knee bright-pass.
        float acc_r = 0.0f;
        float acc_g = 0.0f;
        float acc_b = 0.0f;
        float tap_count = 0.0f;
        unsigned int sx0 = x * 2u;
        unsigned int sy0 = y * 2u;
        for (unsigned int dy = 0u; dy < 2u; ++dy) {
            unsigned int sy = sy0 + dy;
            if (sy >= h) continue;
            size_t row_off = (size_t)sy * (size_t)w;
            for (unsigned int dx = 0u; dx < 2u; ++dx) {
                unsigned int sx = sx0 + dx;
                if (sx >= w) continue;
                ushort4 c = color[row_off + (size_t)sx];
                accum_bright_tap(
                    sanitize_radiance(f16_to_f32(c.x)),
                    sanitize_radiance(f16_to_f32(c.y)),
                    sanitize_radiance(f16_to_f32(c.z)),
                    safe_thresh,
                    knee,
                    inv_4knee,
                    acc_r,
                    acc_g,
                    acc_b
                );
                tap_count += 1.0f;
            }
        }
        if (tap_count > 0.0f) {
            float inv_taps = 1.0f / tap_count;
            r = acc_r * inv_taps;
            g = acc_g * inv_taps;
            b = acc_b * inv_taps;
        }
    }

    real_planes[dst_idx] = r;
    real_planes[plane_stride + dst_idx] = g;
    real_planes[2 * plane_stride + dst_idx] = b;
}

extern "C" __global__ void generate_aperture_psf(
    float* __restrict__ psf,
    unsigned int bw,
    unsigned int bh,
    unsigned int fft_w,
    unsigned int fft_h,
    unsigned int blades
) {
    unsigned int x = blockIdx.x * blockDim.x + threadIdx.x;
    unsigned int y = blockIdx.y * blockDim.y + threadIdx.y;
    if (x >= fft_w || y >= fft_h) return;

    // Wrap coordinates around (0, 0) so the PSF is zero-phase in the FFT domain.
    float dx = (x <= fft_w / 2u) ? (float)x : (float)((int)x - (int)fft_w);
    float dy = (y <= fft_h / 2u) ? (float)y : (float)((int)y - (int)fft_h);
    float r = sqrtf(dx * dx + dy * dy);

    // Zero-wrap support radius strictly bounded by the actual zero-padding margin.
    unsigned int pad_x = (fft_w > bw) ? (fft_w - bw) : 1u;
    unsigned int pad_y = (fft_h > bh) ? (fft_h - bh) : 1u;
    float r_cut = (float)((pad_x < pad_y) ? pad_x : pad_y);
    if (r >= r_cut) {
        psf[(size_t)y * (size_t)fft_w + (size_t)x] = 0.0f;
        return;
    }

    float min_dim = (float)((bw < bh) ? bw : bh);
    float core_sigma = fmaxf(min_dim * 0.004f, 0.75f);
    float halo_sigma = fmaxf(min_dim * 0.045f, 6.0f);

    // Core + wide halation glow.
    float val = expf(-r / core_sigma) + 0.08f * expf(-r / halo_sigma);

    // Procedural N-blade aperture diffraction starbursts.
    if (blades >= 3u && r > 0.35f) {
        const float PI = 3.14159265358979323846f;
        unsigned int num_rays = ((blades & 1u) == 0u) ? blades : (2u * blades);
        float sector = (2.0f * PI) / (float)num_rays;
        float phi = atan2f(dy, dx) + PI;
        float folded = fabsf(fmodf(phi + 0.5f * sector, sector) - 0.5f * sector);
        float d_perp = r * sinf(folded);
        float spike_width = 0.75f;
        float spike_len = fmaxf(min_dim * 0.14f, 16.0f);
        float spike = expf(-(d_perp * d_perp) / (2.0f * spike_width * spike_width))
                    * expf(-r / spike_len);
        val += 0.65f * spike;
    }

    // Smooth radial window to zero at r_cut so linear convolution has exact zero wrap-around.
    float fade_start = r_cut * 0.75f;
    if (r > fade_start) {
        float t = (r - fade_start) / fmaxf(r_cut - fade_start, 1e-4f);
        t = fminf(fmaxf(t, 0.0f), 1.0f);
        float win = 1.0f - t * t * (3.0f - 2.0f * t);
        val *= win;
    }

    psf[(size_t)y * (size_t)fft_w + (size_t)x] = val;
}

static __forceinline__ __device__ float bilerp_plane(
    const float* __restrict__ plane,
    unsigned int fft_w,
    unsigned int x0,
    unsigned int x1,
    unsigned int y0,
    unsigned int y1,
    float tx,
    float ty
) {
    size_t r0 = (size_t)y0 * (size_t)fft_w;
    size_t r1 = (size_t)y1 * (size_t)fft_w;
    float v00 = __ldg(&plane[r0 + (size_t)x0]);
    float v10 = __ldg(&plane[r0 + (size_t)x1]);
    float v01 = __ldg(&plane[r1 + (size_t)x0]);
    float v11 = __ldg(&plane[r1 + (size_t)x1]);
    float top = v00 + (v10 - v00) * tx;
    float bot = v01 + (v11 - v01) * tx;
    return sanitize_radiance(top + (bot - top) * ty);
}

extern "C" __global__ void composite_bloom(
    float4* __restrict__ color,
    const float* __restrict__ real_planes,
    unsigned int w,
    unsigned int h,
    unsigned int bw,
    unsigned int bh,
    unsigned int fft_w,
    unsigned int fft_h,
    float intensity
) {
    unsigned int x = blockIdx.x * blockDim.x + threadIdx.x;
    unsigned int y = blockIdx.y * blockDim.y + threadIdx.y;
    if (x >= w || y >= h) return;

    float max_fx = (bw > 1u) ? (float)(bw - 1u) : 0.0f;
    float max_fy = (bh > 1u) ? (float)(bh - 1u) : 0.0f;
    float fx = fminf(fmaxf(((float)x + 0.5f) * 0.5f - 0.5f, 0.0f), max_fx);
    float fy = fminf(fmaxf(((float)y + 0.5f) * 0.5f - 0.5f, 0.0f), max_fy);

    unsigned int x0 = (unsigned int)fx;
    unsigned int y0 = (unsigned int)fy;
    unsigned int x1 = (x0 + 1u < bw) ? (x0 + 1u) : x0;
    unsigned int y1 = (y0 + 1u < bh) ? (y0 + 1u) : y0;
    float tx = fx - (float)x0;
    float ty = fy - (float)y0;

    size_t plane_stride = (size_t)fft_w * (size_t)fft_h;
    float br = bilerp_plane(real_planes, fft_w, x0, x1, y0, y1, tx, ty);
    float bg = bilerp_plane(real_planes + plane_stride, fft_w, x0, x1, y0, y1, tx, ty);
    float bb = bilerp_plane(real_planes + 2u * plane_stride, fft_w, x0, x1, y0, y1, tx, ty);

    size_t dst_idx = (size_t)y * (size_t)w + (size_t)x;
    float4 dst = color[dst_idx];
    dst.x = sanitize_radiance(sanitize_radiance(dst.x) + br * intensity);
    dst.y = sanitize_radiance(sanitize_radiance(dst.y) + bg * intensity);
    dst.z = sanitize_radiance(sanitize_radiance(dst.z) + bb * intensity);
    color[dst_idx] = dst;
}

extern "C" __global__ void composite_bloom_f16(
    ushort4* __restrict__ color,
    const float* __restrict__ real_planes,
    unsigned int w,
    unsigned int h,
    unsigned int bw,
    unsigned int bh,
    unsigned int fft_w,
    unsigned int fft_h,
    float intensity
) {
    unsigned int x = blockIdx.x * blockDim.x + threadIdx.x;
    unsigned int y = blockIdx.y * blockDim.y + threadIdx.y;
    if (x >= w || y >= h) return;

    float max_fx = (bw > 1u) ? (float)(bw - 1u) : 0.0f;
    float max_fy = (bh > 1u) ? (float)(bh - 1u) : 0.0f;
    float fx = fminf(fmaxf(((float)x + 0.5f) * 0.5f - 0.5f, 0.0f), max_fx);
    float fy = fminf(fmaxf(((float)y + 0.5f) * 0.5f - 0.5f, 0.0f), max_fy);

    unsigned int x0 = (unsigned int)fx;
    unsigned int y0 = (unsigned int)fy;
    unsigned int x1 = (x0 + 1u < bw) ? (x0 + 1u) : x0;
    unsigned int y1 = (y0 + 1u < bh) ? (y0 + 1u) : y0;
    float tx = fx - (float)x0;
    float ty = fy - (float)y0;

    size_t plane_stride = (size_t)fft_w * (size_t)fft_h;
    float br = bilerp_plane(real_planes, fft_w, x0, x1, y0, y1, tx, ty);
    float bg = bilerp_plane(real_planes + plane_stride, fft_w, x0, x1, y0, y1, tx, ty);
    float bb = bilerp_plane(real_planes + 2u * plane_stride, fft_w, x0, x1, y0, y1, tx, ty);

    size_t dst_idx = (size_t)y * (size_t)w + (size_t)x;
    ushort4 dst = color[dst_idx];
    float r = sanitize_f16_composite(sanitize_radiance(f16_to_f32(dst.x)) + br * intensity);
    float g = sanitize_f16_composite(sanitize_radiance(f16_to_f32(dst.y)) + bg * intensity);
    float b = sanitize_f16_composite(sanitize_radiance(f16_to_f32(dst.z)) + bb * intensity);
    color[dst_idx] = make_ushort4(f32_to_f16(r), f32_to_f16(g), f32_to_f16(b), dst.w);
}
"#;

/// Returns the smallest even 7-smooth integer (`2^a * 3^b * 5^c * 7^d`, `a >= 1`) `>= n.max(2)`,
/// or `None` if it exceeds `u32::MAX`.
pub(crate) fn checked_next_7_smooth_even(n: u32) -> Option<u32> {
    let target = u64::from(n.max(2));
    let mut best = u64::MAX;
    let mut p2 = 2u64;
    while p2 < best {
        let mut p23 = p2;
        while p23 < best {
            let mut p235 = p23;
            while p235 < best {
                let mut v = p235;
                while v < target {
                    v = v.saturating_mul(7);
                }
                if v < best {
                    best = v;
                }
                if p235 >= target {
                    break;
                }
                p235 = p235.saturating_mul(5);
            }
            if p23 >= target {
                break;
            }
            p23 = p23.saturating_mul(3);
        }
        if p2 >= target {
            break;
        }
        p2 = p2.saturating_mul(2);
    }
    u32::try_from(best).ok()
}

/// Computes half-resolution working dimensions `(bw, bh)` and zero-wrap 7-smooth FFT dimensions
/// `(fft_w, fft_h)` covering an input image of size `(w, h)`.
pub(crate) fn compute_bloom_dims(w: u32, h: u32) -> Result<(u32, u32, u32, u32), String> {
    let bw = w.div_ceil(2).max(1);
    let bh = h.div_ceil(2).max(1);
    let min_dim = bw.min(bh);
    let pad = ((min_dim as f32 * 0.25).ceil() as u32).max(32);
    let target_w = bw
        .checked_add(pad)
        .ok_or_else(|| format!("bloom FFT width overflow for w={w}"))?;
    let target_h = bh
        .checked_add(pad)
        .ok_or_else(|| format!("bloom FFT height overflow for h={h}"))?;
    let fft_w = checked_next_7_smooth_even(target_w.max(64))
        .ok_or_else(|| format!("bloom FFT width exceeds u32::MAX for w={w}"))?;
    let fft_h = checked_next_7_smooth_even(target_h.max(64))
        .ok_or_else(|| format!("bloom FFT height exceeds u32::MAX for h={h}"))?;
    Ok((bw, bh, fft_w, fft_h))
}

/// Returns `true` when bloom execution should be skipped (invalid dimensions, null pointer, or
/// non-finite / non-positive intensity).
#[inline]
pub(crate) fn should_skip_bloom(w: u32, h: u32, color_ptr: u64, intensity: f32) -> bool {
    w == 0 || h == 0 || color_ptr == 0 || !intensity.is_finite() || intensity <= 0.0
}

/// Sanitizes bright-pass threshold to a finite non-negative float.
#[inline]
pub(crate) fn sanitize_threshold(threshold: f32) -> f32 {
    if threshold.is_finite() {
        threshold.max(0.0)
    } else {
        1.0
    }
}

/// Cached resolution-dependent cuFFT plans and device buffers for [`FftBloomPass`].
struct BloomState {
    fft_w: u32,
    fft_h: u32,
    half_w: u32,
    r2c_plan: Plan,
    c2r_plan: Plan,
    psf_plan: Plan,
    real_buf: DeviceBuffer<f32>,
    freq_buf: DeviceBuffer<Complex32>,
    psf_spatial: DeviceBuffer<f32>,
    psf_freq: DeviceBuffer<Complex32>,
    cached_psf_key: Option<(u32, u32, u32)>,
}

/// 2D FFT diffraction bloom post-process pass operating on `float4` (`RGBA32F`) or packed
/// `ushort4` (`RGBA16F`) linear HDR device buffers.
pub struct FftBloomPass {
    cuda: Arc<CudaContext>,
    // Declared before `scratch` so cached cuFFT plans drop strictly before their work area.
    state: Option<BloomState>,
    scratch: Scratch,
    _module: Arc<Module>,
    _verified_module: Arc<Module>,
    fn_bright_pass: Function,
    fn_bright_pass_f16: Function,
    fn_gen_psf: Function,
    fn_compute_psf_norm: Function,
    fn_normalize_psf: Function,
    fn_freq_mul_plane: Function,
    fn_composite: Function,
    fn_composite_f16: Function,
}

impl FftBloomPass {
    /// Compiles the 2D NVRTC bloom kernels (through the shared on-disk PTX cache), loads the
    /// Lean 4 formally verified 1D spectrum kernels from [`crate::verified_ptx`], and initializes
    /// the cuFFT workspace scratch pool.
    pub fn new(cuda: &Arc<CudaContext>) -> Result<Self, String> {
        let module = crate::gpu_export::load_ptx_cached(
            FFT_BLOOM_CU,
            "fft_bloom.cu",
            "compute_75",
            &[],
            &[],
            |ptx| {
                cuda.load_module_from_image(ptx)
                    .map_err(|e| format!("cuModuleLoadData(fft_bloom) failed: {e}"))
            },
        )?;
        let verified_module = crate::verified_ptx::load_verified_module(cuda)?;
        let fn_bright_pass = module
            .load_function("bright_pass_extract")
            .map_err(|e| format!("load_function bright_pass_extract failed: {e}"))?;
        let fn_bright_pass_f16 = module
            .load_function("bright_pass_extract_f16")
            .map_err(|e| format!("load_function bright_pass_extract_f16 failed: {e}"))?;
        let fn_gen_psf = module
            .load_function("generate_aperture_psf")
            .map_err(|e| format!("load_function generate_aperture_psf failed: {e}"))?;
        let fn_compute_psf_norm = verified_module
            .load_function("compute_psf_norm")
            .map_err(|e| format!("load_function verified compute_psf_norm failed: {e}"))?;
        let fn_normalize_psf = verified_module
            .load_function("normalize_psf_spectrum")
            .map_err(|e| format!("load_function verified normalize_psf_spectrum failed: {e}"))?;
        let fn_freq_mul_plane = verified_module
            .load_function("freq_mul_psf_plane")
            .map_err(|e| format!("load_function verified freq_mul_psf_plane failed: {e}"))?;
        let fn_composite = module
            .load_function("composite_bloom")
            .map_err(|e| format!("load_function composite_bloom failed: {e}"))?;
        let fn_composite_f16 = module
            .load_function("composite_bloom_f16")
            .map_err(|e| format!("load_function composite_bloom_f16 failed: {e}"))?;

        let scratch = Scratch::new(&cuda.default_stream());

        Ok(Self {
            cuda: cuda.clone(),
            scratch,
            _module: module,
            _verified_module: verified_module,
            fn_bright_pass,
            fn_bright_pass_f16,
            fn_gen_psf,
            fn_compute_psf_norm,
            fn_normalize_psf,
            fn_freq_mul_plane,
            fn_composite,
            fn_composite_f16,
            state: None,
        })
    }

    /// Ensures cuFFT plans and device buffers are allocated for padded 7-smooth dimensions
    /// `(fft_w, fft_h)`.
    fn ensure_size(
        &mut self,
        stream: &Arc<Stream>,
        fft_w: u32,
        fft_h: u32,
    ) -> Result<&mut BloomState, String> {
        let stream_changed = !nv_cuda_ext::same_stream(stream, self.scratch.stream());
        let needs_rebuild = stream_changed
            || match &self.state {
                Some(s) => s.fft_w != fft_w || s.fft_h != fft_h,
                None => true,
            };

        if needs_rebuild {
            if self.state.is_some() {
                // Drain any in-flight cuFFT / bloom kernels on the *previous* stream bound to
                // `self.scratch` before dropping old plans and stream-ordered device buffers.
                self.scratch.stream().synchronize().map_err(|e| {
                    format!("FFT bloom previous-stream synchronize before resize failed: {e}")
                })?;
            }
            // Drop old plans and buffers before allocating new ones so peak VRAM stays bounded.
            self.state = None;
            // Rebind scratch to the execution stream so plan_many / exec_* share the same stream.
            self.scratch = Scratch::new(stream);

            let half_w = fft_w / 2 + 1;
            let plane_real = (fft_w as usize) * (fft_h as usize);
            let plane_freq = (half_w as usize) * (fft_h as usize);

            let nx = i32::try_from(fft_w).map_err(|_| "fft_w exceeds i32".to_owned())?;
            let ny = i32::try_from(fft_h).map_err(|_| "fft_h exceeds i32".to_owned())?;
            let idist_real =
                i32::try_from(plane_real).map_err(|_| "plane_real exceeds i32".to_owned())?;
            let idist_freq =
                i32::try_from(plane_freq).map_err(|_| "plane_freq exceeds i32".to_owned())?;

            let r2c_desc = ManyDesc {
                rank: 2,
                n: [ny, nx, 0],
                inembed: None,
                istride: 1,
                idist: idist_real,
                onembed: None,
                ostride: 1,
                odist: idist_freq,
                fft_type: FftType::R2C,
                batch: 3,
            };
            let c2r_desc = ManyDesc {
                rank: 2,
                n: [ny, nx, 0],
                inembed: None,
                istride: 1,
                idist: idist_freq,
                onembed: None,
                ostride: 1,
                odist: idist_real,
                fft_type: FftType::C2R,
                batch: 3,
            };

            let r2c_plan = Plan::plan_many(
                &self.cuda,
                &r2c_desc,
                FFT_SCRATCH_BUDGET_BYTES,
                &mut self.scratch,
            )
            .map_err(|e| format!("cufft R2C plan_many failed: {e}"))?;
            let c2r_plan = Plan::plan_many(
                &self.cuda,
                &c2r_desc,
                FFT_SCRATCH_BUDGET_BYTES,
                &mut self.scratch,
            )
            .map_err(|e| format!("cufft C2R plan_many failed: {e}"))?;
            let psf_plan = Plan::plan_2d(
                &self.cuda,
                ny,
                nx,
                FftType::R2C,
                FFT_SCRATCH_BUDGET_BYTES,
                &mut self.scratch,
            )
            .map_err(|e| format!("cufft PSF plan_2d failed: {e}"))?;

            // SAFETY: every element of `real_buf`, `freq_buf`, `psf_spatial`, and `psf_freq` is
            // overwritten by CUDA kernels / cuFFT before being read.
            let (real_buf, freq_buf, psf_spatial, psf_freq) = unsafe {
                (
                    DeviceBuffer::<f32>::uninitialized_async(stream, 3 * plane_real)
                        .map_err(|e| format!("alloc real_buf failed: {e}"))?,
                    DeviceBuffer::<Complex32>::uninitialized_async(stream, 3 * plane_freq)
                        .map_err(|e| format!("alloc freq_buf failed: {e}"))?,
                    DeviceBuffer::<f32>::uninitialized_async(stream, plane_real)
                        .map_err(|e| format!("alloc psf_spatial failed: {e}"))?,
                    DeviceBuffer::<Complex32>::uninitialized_async(stream, plane_freq)
                        .map_err(|e| format!("alloc psf_freq failed: {e}"))?,
                )
            };

            self.state = Some(BloomState {
                fft_w,
                fft_h,
                half_w,
                r2c_plan,
                c2r_plan,
                psf_plan,
                real_buf,
                freq_buf,
                psf_spatial,
                psf_freq,
                cached_psf_key: None,
            });
        }

        self.state
            .as_mut()
            .ok_or_else(|| "bloom state missing after ensure_size".to_owned())
    }

    /// Enqueues the half-resolution 2D FFT diffraction bloom pass in-place on `color_ptr`
    /// (`float4` RGBA32F, `w * h`) strictly asynchronously on `stream` (zero mid-frame host
    /// synchronization; hardware timing is recorded by [`crate::profiler::GpuPassProfiler`]).
    ///
    /// # Safety
    /// `color_ptr` must be a valid, 16-byte-aligned device allocation on `self`'s CUDA context
    /// spanning at least `w * h * 16` bytes (`float4`), and must remain live and free of
    /// unsynchronized concurrent access until all work enqueued on `stream` completes.
    #[expect(
        clippy::too_many_arguments,
        reason = "public API signature matches renderer pass parameters"
    )]
    pub unsafe fn apply(
        &mut self,
        stream: &Arc<Stream>,
        color_ptr: u64,
        w: u32,
        h: u32,
        threshold: f32,
        intensity: f32,
        blades: u32,
    ) -> Result<(), String> {
        self.apply_impl(stream, color_ptr, w, h, threshold, intensity, blades, false)
    }

    /// Enqueues the half-resolution 2D FFT diffraction bloom pass in-place on `rgba16f_ptr`
    /// (packed `ushort4` RGBA16F linear HDR, `w * h`), sharing the exact same `cuFFT` plans and
    /// procedural N-blade aperture PSF spectrum as [`Self::apply`].
    ///
    /// # Safety
    /// `rgba16f_ptr` must be a valid, 8-byte-aligned device allocation on `self`'s CUDA context
    /// spanning at least `w * h * 8` bytes (`ushort4`), and must remain live and free of
    /// unsynchronized concurrent access until all work enqueued on `stream` completes.
    #[expect(
        clippy::too_many_arguments,
        reason = "public API signature matches apply and renderer pass parameters"
    )]
    pub unsafe fn apply_f16(
        &mut self,
        stream: &Arc<Stream>,
        rgba16f_ptr: u64,
        w: u32,
        h: u32,
        threshold: f32,
        intensity: f32,
        blades: u32,
    ) -> Result<(), String> {
        self.apply_impl(
            stream,
            rgba16f_ptr,
            w,
            h,
            threshold,
            intensity,
            blades,
            true,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shared internal pipeline for RGBA32F and RGBA16F bloom passes"
    )]
    fn apply_impl(
        &mut self,
        stream: &Arc<Stream>,
        color_ptr: u64,
        w: u32,
        h: u32,
        threshold: f32,
        intensity: f32,
        blades: u32,
        is_f16: bool,
    ) -> Result<(), String> {
        if should_skip_bloom(w, h, color_ptr, intensity) {
            return Ok(());
        }
        if !nv_cuda_ext::same_context(stream.context(), &self.cuda) {
            return Err("FftBloomPass stream belongs to a different CUDA context".to_owned());
        }
        self.cuda
            .bind_to_thread()
            .map_err(|e| format!("FftBloomPass bind_to_thread failed: {e}"))?;
        let threshold = sanitize_threshold(threshold);
        let (bw, bh, fft_w, fft_h) = compute_bloom_dims(w, h)?;

        self.ensure_size(stream, fft_w, fft_h)?;
        let state = self
            .state
            .as_mut()
            .ok_or_else(|| "bloom state missing".to_owned())?;

        let half_w = state.half_w;
        let block = (16u32, 16u32, 1u32);

        // 1. Rebuild and pre-normalize procedural aperture PSF spectrum only when size or blades change.
        let psf_key = (bw, bh, blades);
        if state.cached_psf_key != Some(psf_key) {
            let mut psf_ptr = state.psf_spatial.cu_deviceptr();
            let mut half_img_w = bw;
            let mut half_img_h = bh;
            let mut fw = fft_w;
            let mut fh = fft_h;
            let mut b = blades;
            let mut args: [*mut c_void; 6] = [
                (&raw mut psf_ptr).cast(),
                (&raw mut half_img_w).cast(),
                (&raw mut half_img_h).cast(),
                (&raw mut fw).cast(),
                (&raw mut fh).cast(),
                (&raw mut b).cast(),
            ];
            let grid = (fft_w.div_ceil(16), fft_h.div_ceil(16), 1);
            // SAFETY: `fn_gen_psf` takes `(float*, u32, u32, u32, u32, u32)`; `psf_spatial` has
            // `fft_w * fft_h` elements and `args` remain valid for the duration of the launch call.
            unsafe {
                launch_kernel_on_stream(&self.fn_gen_psf, grid, block, 0, stream, &mut args)
                    .map_err(|e| format!("launch generate_aperture_psf failed: {e}"))?;
            }
            state
                .psf_plan
                .exec_r2c(stream, &state.psf_spatial, &mut state.psf_freq)
                .map_err(|e| format!("psf exec_r2c failed: {e}"))?;

            // Pre-compute `inv_fft_elems / psf_freq[0].x` into `psf_spatial[0]` (dead after R2C)
            // and scale `psf_freq` once using the Lean 4 verified PTX kernels so `freq_mul_psf_plane`
            // performs zero divisions per frame.
            let n_complex_usize = (half_w as usize)
                .checked_mul(fft_h as usize)
                .ok_or_else(|| "bloom complex plane count overflow".to_owned())?;
            let n_complex = u32::try_from(n_complex_usize)
                .map_err(|_| "bloom complex plane count exceeds u32::MAX".to_owned())?;
            let psf_freq_f32_len = n_complex_usize
                .checked_mul(2)
                .ok_or_else(|| "bloom psf_freq f32 length overflow".to_owned())?;
            let psf_spatial_f32_len = (fft_w as usize)
                .checked_mul(fft_h as usize)
                .ok_or_else(|| "bloom psf_spatial f32 length overflow".to_owned())?;
            {
                crate::verified_ptx::check_psf_norm_contract(
                    psf_freq_f32_len,
                    psf_spatial_f32_len,
                )?;
                let mut psf_freq_ptr = state.psf_freq.cu_deviceptr();
                let mut psf_freq_len = psf_freq_f32_len as u64;
                let mut norm_out_ptr = state.psf_spatial.cu_deviceptr();
                let mut norm_out_len = psf_spatial_f32_len as u64;
                let mut inv_n = 1.0f32 / ((fft_w as f32) * (fft_h as f32));
                let mut norm_args: [*mut c_void; 5] = [
                    (&raw mut psf_freq_ptr).cast(),
                    (&raw mut psf_freq_len).cast(),
                    (&raw mut norm_out_ptr).cast(),
                    (&raw mut norm_out_len).cast(),
                    (&raw mut inv_n).cast(),
                ];
                // SAFETY: Lean 4 `#[launch_contract]` for `compute_psf_norm` verified above;
                // `psf_freq` and `psf_spatial` stay live across the stream-ordered launch.
                unsafe {
                    launch_kernel_on_stream(
                        &self.fn_compute_psf_norm,
                        (1, 1, 1),
                        (1, 1, 1),
                        0,
                        stream,
                        &mut norm_args,
                    )
                    .map_err(|e| format!("launch verified compute_psf_norm failed: {e}"))?;
                }
            }
            {
                crate::verified_ptx::check_normalize_psf_contract(
                    psf_freq_f32_len,
                    psf_spatial_f32_len,
                    n_complex,
                )?;
                let mut psf_freq_ptr = state.psf_freq.cu_deviceptr();
                let mut psf_freq_len = psf_freq_f32_len as u64;
                let mut norm_in_ptr = state.psf_spatial.cu_deviceptr();
                let mut norm_in_len = psf_spatial_f32_len as u64;
                let mut n_c = n_complex;
                let mut scale_args: [*mut c_void; 5] = [
                    (&raw mut psf_freq_ptr).cast(),
                    (&raw mut psf_freq_len).cast(),
                    (&raw mut norm_in_ptr).cast(),
                    (&raw mut norm_in_len).cast(),
                    (&raw mut n_c).cast(),
                ];
                let norm_grid = (n_complex.div_ceil(256), 1, 1);
                // SAFETY: Lean 4 `#[launch_contract]` for `normalize_psf_spectrum` (block 256x1x1)
                // verified above; strictly ordered after `compute_psf_norm` on the same stream.
                unsafe {
                    launch_kernel_on_stream(
                        &self.fn_normalize_psf,
                        norm_grid,
                        (256, 1, 1),
                        0,
                        stream,
                        &mut scale_args,
                    )
                    .map_err(|e| format!("launch verified normalize_psf_spectrum failed: {e}"))?;
                }
            }
            state.cached_psf_key = Some(psf_key);
        }

        // 2. Extract 2x2 downsampled bright-pass RGB into padded 3-plane real buffer.
        {
            let mut c_ptr = color_ptr;
            let mut real_ptr = state.real_buf.cu_deviceptr();
            let mut img_w = w;
            let mut img_h = h;
            let mut half_img_w = bw;
            let mut half_img_h = bh;
            let mut fw = fft_w;
            let mut fh = fft_h;
            let mut thresh = threshold;
            let mut args: [*mut c_void; 9] = [
                (&raw mut c_ptr).cast(),
                (&raw mut real_ptr).cast(),
                (&raw mut img_w).cast(),
                (&raw mut img_h).cast(),
                (&raw mut half_img_w).cast(),
                (&raw mut half_img_h).cast(),
                (&raw mut fw).cast(),
                (&raw mut fh).cast(),
                (&raw mut thresh).cast(),
            ];
            let grid = (fft_w.div_ceil(16), fft_h.div_ceil(16), 1);
            let (extract_fn, extract_name) = if is_f16 {
                (&self.fn_bright_pass_f16, "bright_pass_extract_f16")
            } else {
                (&self.fn_bright_pass, "bright_pass_extract")
            };
            // SAFETY: `extract_fn` takes `(const float4*|const ushort4*, float*, u32, u32, u32,
            // u32, u32, u32, f32)`; `color_ptr` holds `w * h` pixels of the matching format and
            // `real_buf` holds `3 * fft_w * fft_h` `f32`s.
            unsafe {
                launch_kernel_on_stream(extract_fn, grid, block, 0, stream, &mut args)
                    .map_err(|e| format!("launch {extract_name} failed: {e}"))?;
            }
        }

        // 3. Forward batched 2D R2C FFT across all 3 RGB planes.
        state
            .r2c_plan
            .exec_r2c(stream, &state.real_buf, &mut state.freq_buf)
            .map_err(|e| format!("bloom exec_r2c failed: {e}"))?;

        // 4. Multiply all 3 RGB spectra by the pre-normalized PSF spectrum using the Lean 4
        // verified `freq_mul_psf_plane` kernel (zero runtime bounds checks).
        {
            let n_complex_usize = (half_w as usize)
                .checked_mul(fft_h as usize)
                .ok_or_else(|| "bloom complex plane count overflow".to_owned())?;
            let n_complex = u32::try_from(n_complex_usize)
                .map_err(|_| "bloom complex plane count exceeds u32::MAX".to_owned())?;
            let plane_f32_len = n_complex_usize
                .checked_mul(2)
                .ok_or_else(|| "bloom plane f32 length overflow".to_owned())?;
            let plane_bytes = (n_complex_usize as u64)
                .checked_mul(8)
                .ok_or_else(|| "bloom plane byte stride overflow".to_owned())?;
            crate::verified_ptx::check_freq_mul_plane_contract(
                plane_f32_len,
                plane_f32_len,
                n_complex,
            )?;
            let base_freq_ptr = state.freq_buf.cu_deviceptr();
            let mut psf_freq_ptr = state.psf_freq.cu_deviceptr();
            let mut psf_freq_len = plane_f32_len as u64;
            let mut plane_len = plane_f32_len as u64;
            let mut n_c = n_complex;
            let grid_1d = (n_complex.div_ceil(256), 1, 1);
            for plane in 0..3u64 {
                let mut plane_ptr = base_freq_ptr + plane * plane_bytes;
                let mut args: [*mut c_void; 5] = [
                    (&raw mut plane_ptr).cast(),
                    (&raw mut plane_len).cast(),
                    (&raw mut psf_freq_ptr).cast(),
                    (&raw mut psf_freq_len).cast(),
                    (&raw mut n_c).cast(),
                ];
                // SAFETY: Lean 4 `#[launch_contract]` for `freq_mul_psf_plane` (block 256x1x1)
                // verified above; `freq_buf` holds `3 * n_complex` `Complex32` (8 B each) and
                // `psf_freq` holds `n_complex` `Complex32`.
                unsafe {
                    launch_kernel_on_stream(
                        &self.fn_freq_mul_plane,
                        grid_1d,
                        (256, 1, 1),
                        0,
                        stream,
                        &mut args,
                    )
                    .map_err(|e| format!("launch verified freq_mul_psf_plane failed: {e}"))?;
                }
            }
        }

        // 5. Inverse batched 2D C2R FFT back to spatial RGB planes.
        state
            .c2r_plan
            .exec_c2r(stream, &mut state.freq_buf, &mut state.real_buf)
            .map_err(|e| format!("bloom exec_c2r failed: {e}"))?;

        // 6. Bilinearly upsample and additively composite bloom back into `color_ptr`.
        {
            let mut c_ptr = color_ptr;
            let mut real_ptr = state.real_buf.cu_deviceptr();
            let mut img_w = w;
            let mut img_h = h;
            let mut half_img_w = bw;
            let mut half_img_h = bh;
            let mut fw = fft_w;
            let mut fh = fft_h;
            let mut inten = intensity;
            let mut args: [*mut c_void; 9] = [
                (&raw mut c_ptr).cast(),
                (&raw mut real_ptr).cast(),
                (&raw mut img_w).cast(),
                (&raw mut img_h).cast(),
                (&raw mut half_img_w).cast(),
                (&raw mut half_img_h).cast(),
                (&raw mut fw).cast(),
                (&raw mut fh).cast(),
                (&raw mut inten).cast(),
            ];
            let grid = (w.div_ceil(16), h.div_ceil(16), 1);
            let (composite_fn, composite_name) = if is_f16 {
                (&self.fn_composite_f16, "composite_bloom_f16")
            } else {
                (&self.fn_composite, "composite_bloom")
            };
            // SAFETY: `composite_fn` takes `(float4*|ushort4*, const float*, u32, u32, u32, u32,
            // u32, u32, f32)` and operates strictly within `0..w` x `0..h`, clamping bilinear taps
            // to `0..bw` x `0..bh`.
            unsafe {
                launch_kernel_on_stream(composite_fn, grid, block, 0, stream, &mut args)
                    .map_err(|e| format!("launch {composite_name} failed: {e}"))?;
            }
        }

        Ok(())
    }
}

impl Drop for FftBloomPass {
    fn drop(&mut self) {
        if self.state.is_some() && nv_cuda_ext::teardown::bind(&self.cuda) {
            let s = self.scratch.stream();
            if let Err(err) = s.synchronize() {
                s.context().record_err(Err::<(), _>(err));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_7_smooth(mut v: u32) -> bool {
        if v == 0 {
            return false;
        }
        for p in [2u32, 3, 5, 7] {
            while v.is_multiple_of(p) {
                v /= p;
            }
        }
        v == 1
    }

    #[test]
    fn next_7_smooth_even_produces_valid_even_7_smooth_dimensions() {
        let samples = [
            0u32, 1, 2, 3, 5, 11, 13, 63, 64, 65, 129, 540, 675, 960, 1080, 1095, 1350, 1920, 2160,
            2190, 3840,
        ];
        for &n in &samples {
            let s = checked_next_7_smooth_even(n).expect("sample must fit in u32");
            assert!(
                s >= n.max(2),
                "checked_next_7_smooth_even({n}) = {s} < target"
            );
            assert!(
                s.is_multiple_of(2),
                "checked_next_7_smooth_even({n}) = {s} must be even"
            );
            assert!(
                is_7_smooth(s),
                "checked_next_7_smooth_even({n}) = {s} is not 7-smooth"
            );
            // Verify minimality: no even 7-smooth number exists strictly between n.max(2) and s.
            for cand in (n.max(2)..s).filter(|c| c.is_multiple_of(2)) {
                assert!(
                    !is_7_smooth(cand),
                    "checked_next_7_smooth_even({n}) = {s} skipped smaller even 7-smooth {cand}"
                );
            }
        }
        assert_eq!(checked_next_7_smooth_even(u32::MAX), None);
    }

    #[test]
    fn compute_bloom_dims_half_res_padding_and_vram_savings() {
        let (bw_1080, bh_1080, fw_1080, fh_1080) = compute_bloom_dims(1920, 1080).unwrap();
        assert_eq!((bw_1080, bh_1080), (960, 540));
        assert!(is_7_smooth(fw_1080) && is_7_smooth(fh_1080));
        assert!(fw_1080 - bw_1080 >= 135, "1080p x wrap padding too small");
        assert!(fh_1080 - bh_1080 >= 135, "1080p y wrap padding too small");
        assert!(
            (fw_1080 as usize) * (fh_1080 as usize) * 4 < 2048 * 2048,
            "1080p half-res 7-smooth must use >4x fewer FFT elements than 2048^2"
        );

        let (bw_4k, bh_4k, fw_4k, fh_4k) = compute_bloom_dims(3840, 2160).unwrap();
        assert_eq!((bw_4k, bh_4k), (1920, 1080));
        assert!(is_7_smooth(fw_4k) && is_7_smooth(fh_4k));
        assert!(fw_4k - bw_4k >= 270, "4K x wrap padding too small");
        assert!(fh_4k - bh_4k >= 270, "4K y wrap padding too small");
        assert!(
            (fw_4k as usize) * (fh_4k as usize) * 5 < 4096 * 4096,
            "4K half-res 7-smooth must use >5x fewer FFT elements than 4096^2"
        );

        // Odd dimensions round up cleanly without dropping border pixels.
        let (bw_odd, bh_odd, fw_odd, fh_odd) = compute_bloom_dims(127, 65).unwrap();
        assert_eq!((bw_odd, bh_odd), (64, 33));
        assert!(fw_odd >= bw_odd + 32 && fh_odd >= bh_odd + 32);
    }

    #[test]
    fn should_skip_bloom_guards_nan_inf_and_non_positive() {
        assert!(should_skip_bloom(1920, 1080, 0x1000, f32::NAN));
        assert!(should_skip_bloom(1920, 1080, 0x1000, f32::INFINITY));
        assert!(should_skip_bloom(1920, 1080, 0x1000, f32::NEG_INFINITY));
        assert!(should_skip_bloom(1920, 1080, 0x1000, 0.0));
        assert!(should_skip_bloom(1920, 1080, 0x1000, -0.25));
        assert!(should_skip_bloom(0, 1080, 0x1000, 0.5));
        assert!(should_skip_bloom(1920, 0, 0x1000, 0.5));
        assert!(should_skip_bloom(1920, 1080, 0, 0.5));
        assert!(!should_skip_bloom(1920, 1080, 0x1000, 0.25));
    }

    #[test]
    fn sanitize_threshold_handles_non_finite_and_negative() {
        assert_eq!(sanitize_threshold(f32::NAN), 1.0);
        assert_eq!(sanitize_threshold(f32::INFINITY), 1.0);
        assert_eq!(sanitize_threshold(f32::NEG_INFINITY), 1.0);
        assert_eq!(sanitize_threshold(-2.5), 0.0);
        assert_eq!(sanitize_threshold(1.25), 1.25);
    }

    #[test]
    fn fft_bloom_cu_is_self_contained_for_nvrtc() {
        assert!(
            !FFT_BLOOM_CU.contains("#include"),
            "FFT_BLOOM_CU compiles via NVRTC with empty include dirs and must not contain #include directives"
        );
        for entry in [
            "bright_pass_extract",
            "bright_pass_extract_f16",
            "generate_aperture_psf",
            "composite_bloom",
            "composite_bloom_f16",
        ] {
            assert!(
                FFT_BLOOM_CU.contains(entry),
                "FFT_BLOOM_CU missing kernel entry point {entry}"
            );
        }
    }

    #[test]
    #[ignore = "requires CUDA/NVRTC runtime"]
    fn fft_bloom_cu_compiles_with_nvrtc_and_exports_all_kernels() {
        let mut prog = nv_rtc::Program::new(FFT_BLOOM_CU, Some("fft_bloom.cu"), &[])
            .expect("create NVRTC program for fft_bloom.cu");
        let opts = nv_rtc::CompileOptions::new()
            .arch("compute_75")
            .std("c++17")
            .math_mode(nv_rtc::MathMode::Fast);
        prog.compile(&opts)
            .expect("FFT_BLOOM_CU must compile cleanly via NVRTC with empty include dirs");
        let ptx = prog.ptx().expect("retrieve compiled fft_bloom.cu PTX");
        let ptx_text = String::from_utf8_lossy(&ptx);
        for entry in [
            "bright_pass_extract",
            "bright_pass_extract_f16",
            "generate_aperture_psf",
            "composite_bloom",
            "composite_bloom_f16",
        ] {
            assert!(
                ptx_text.contains(entry),
                "compiled fft_bloom.cu PTX missing kernel symbol {entry}"
            );
        }
    }

    #[test]
    #[ignore = "requires CUDA/cuFFT/NVRTC GPU runtime"]
    fn fft_bloom_verified_ptx_runs_end_to_end_on_gpu() {
        let cuda = CudaContext::new(0).expect("CUDA device 0");
        let stream = cuda.default_stream();
        let mut pass = FftBloomPass::new(&cuda).expect("FftBloomPass::new with verified PTX");
        let (w, h) = (128u32, 128u32);
        let mut host = vec![0.0f32; (w * h * 4) as usize];
        // Bright impulse at center pixel (64, 64) to trigger diffraction bloom halo.
        let center = ((64 * w + 64) * 4) as usize;
        host[center] = 50.0;
        host[center + 1] = 25.0;
        host[center + 2] = 10.0;
        host[center + 3] = 1.0;

        let dev = DeviceBuffer::from_host(&stream, &host).expect("upload impulse");
        // SAFETY: `dev` holds `w * h * 4` f32s (`w * h` float4 pixels) on `cuda` and stays live
        // until `stream.synchronize()` below.
        unsafe {
            pass.apply(&stream, dev.cu_deviceptr(), w, h, 1.0, 0.5, 6)
                .expect("FftBloomPass::apply with Lean-verified spectrum kernels");
        }
        stream.synchronize().expect("sync bloom stream");
        let out = dev.to_host_vec(&stream).expect("download bloomed image");
        // Neighboring pixel (66, 64) must receive finite positive diffraction halo energy.
        let halo = ((64 * w + 66) * 4) as usize;
        assert!(
            out[halo].is_finite() && out[halo] > 0.0,
            "expected red halo, got {}",
            out[halo]
        );
        assert!(
            out[halo + 1].is_finite() && out[halo + 1] > 0.0,
            "expected green halo, got {}",
            out[halo + 1]
        );
        assert!(
            out[halo] > out[halo + 1],
            "halo should preserve R > G ratio"
        );
    }
}
