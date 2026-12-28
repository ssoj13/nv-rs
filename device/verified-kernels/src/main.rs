//! Lean 4 formally verified GPU kernels mirroring `nv-kit` (`fft_bloom` & `gpu_export`).
//!
//! **What.** Compiles seven production-equivalent `nv-kit` kernels (`compute_psf_norm`,
//! `normalize_psf_spectrum`, `freq_mul_psf_plane`, `bright_pass_extract_1d`,
//! `composite_bloom_plane`, `rgba8_to_luma_bt709`, and `rgba8_to_nv12_uv_row`) through
//! `cuda-oxide` with `#[launch_contract]` + `#[verify(no_oob_idx(...), disjoint_writes(...))]`,
//! discharging every Verification Condition in Lean 4 (`0 sorryAx`), eliding all slice bounds
//! checks before PTX lowering, and validating numerical accuracy + contract rejection on RTX GPUs.
//!
//! **Why.** Demonstrates end-to-end compile-time memory-safety and race-freedom proofs for real
//! `nv-rs` compute kernels while keeping `crates.io` packages completely free of any Lean 4 build
//! dependency (`publish = false` inside the excluded `device/` workspace).
//!
//! Build portable `sm_75` PTX or run on an RTX GPU:
//! ```text
//! cd device/verified-kernels
//! cargo oxide build --arch sm_75
//! cargo oxide run --arch sm_86
//! ```

use cuda_core::{CudaContext, DeviceBuffer, LaunchConfig1D, LaunchContractError};
use cuda_device::{cuda_module, kernel, launch_contract, thread, verify};

/// Formally verified `nv-kit` compute kernels checked by Lean 4 at `PostMem2Reg`.
#[cuda_module]
mod nv_kit_verified {
    use super::*;

    /// Computes `out_norm[0] = inv_fft_elems / max(psf_freq[0], 1e-12)` (`nv-kit::fft_bloom`).
    #[launch_contract(
        domain = 1,
        block = (1, 1, 1),
        requires = (psf_freq.len() >= 1, out_norm.len() >= 1),
    )]
    #[verify(no_oob_idx(psf_freq, out_norm), disjoint_writes(out_norm))]
    #[kernel]
    pub fn compute_psf_norm(psf_freq: &[f32], out_norm: &mut [f32], inv_fft_elems: f32) {
        let idx = thread::index_1d().get();
        if idx == 0 {
            let dc_raw = psf_freq[0];
            let dc = if dc_raw > 1e-12_f32 {
                dc_raw
            } else {
                1e-12_f32
            };
            out_norm[0] = inv_fft_elems / dc;
        }
    }

    /// Scales each complex bin `(re, im)` of `psf_freq` by `norm[0]` (`nv-kit::fft_bloom`).
    #[launch_contract(
        domain = 1,
        block = (256, 1, 1),
        requires = (norm.len() >= 1, psf_freq.len() >= 2 * n_complex),
    )]
    #[verify(no_oob_idx(psf_freq, norm), disjoint_writes(psf_freq))]
    #[kernel]
    pub fn normalize_psf_spectrum(psf_freq: &mut [f32], norm: &[f32], n_complex: u32) {
        let idx = thread::index_1d().get();
        let n = n_complex as usize;
        if idx < n {
            let scale = norm[0];
            let base = 2 * idx;
            psf_freq[base] *= scale;
            psf_freq[base + 1] *= scale;
        }
    }

    /// Multiplies one planar complex spectrum in `freq_plane` by `psf_freq` (`nv-kit::fft_bloom`).
    ///
    /// Keeping each channel as a single complex plane keeps `disjoint_writes` quadratic pair
    /// checking minimal (`2 x 2` stores per thread instead of `6 x 6`), so Lean 4 discharges all
    /// VCs in seconds with `0 sorryAx` and elides every bounds check.
    #[launch_contract(
        domain = 1,
        block = (256, 1, 1),
        requires = (psf_freq.len() >= 2 * n_complex, freq_plane.len() >= 2 * n_complex),
    )]
    #[verify(no_oob_idx(freq_plane, psf_freq), disjoint_writes(freq_plane))]
    #[kernel]
    pub fn freq_mul_psf_plane(freq_plane: &mut [f32], psf_freq: &[f32], n_complex: u32) {
        let idx = thread::index_1d().get();
        let n = n_complex as usize;
        if idx < n {
            let p = 2 * idx;
            let hx = psf_freq[p];
            let hy = psf_freq[p + 1];
            let re = freq_plane[p];
            let im = freq_plane[p + 1];
            freq_plane[p] = re * hx - im * hy;
            freq_plane[p + 1] = re * hy + im * hx;
        }
    }

    /// Computes BT.709 limited-range NV12 luma (`Y in [16, 235]`) from packed RGBA8 pixels
    /// (`nv-kit::gpu_export::rgba8_to_nv12` Y-plane).
    #[launch_contract(
        domain = 1,
        block = (256, 1, 1),
        requires = (rgba.len() >= 4 * n_pixels, luma.len() >= n_pixels),
    )]
    #[verify(no_oob_idx(rgba, luma), disjoint_writes(luma))]
    #[kernel]
    pub fn rgba8_to_luma_bt709(rgba: &[u8], luma: &mut [u8], n_pixels: u32) {
        let idx = thread::index_1d().get();
        let n = n_pixels as usize;
        if idx < n {
            let s = 4 * idx;
            let r = rgba[s] as f32;
            let g = rgba[s + 1] as f32;
            let b = rgba[s + 2] as f32;
            let y_raw = 16.0_f32 + (0.182_586_f32 * r + 0.614_231_f32 * g + 0.062_007_f32 * b);
            let y_clamped = if y_raw >= 0.0_f32 {
                if y_raw > 255.0_f32 {
                    255.0_f32
                } else {
                    y_raw + 0.5_f32
                }
            } else {
                0.0_f32
            };
            luma[idx] = y_clamped as u8;
        }
    }

    /// Computes subsampled 4:2:0 BT.709 NV12 chroma (`U, V` pairs in `[16, 240]`) from two
    /// adjacent RGBA8 pixel rows (`nv-kit::gpu_export::rgba8_to_nv12` UV-plane).
    #[launch_contract(
        domain = 1,
        block = (256, 1, 1),
        requires = (
            row0.len() >= 8 * n_pairs,
            row1.len() >= 8 * n_pairs,
            uv_out.len() >= 2 * n_pairs,
        ),
    )]
    #[verify(no_oob_idx(row0, row1, uv_out), disjoint_writes(uv_out))]
    #[kernel]
    pub fn rgba8_to_nv12_uv_row(row0: &[u8], row1: &[u8], uv_out: &mut [u8], n_pairs: u32) {
        let idx = thread::index_1d().get();
        let n = n_pairs as usize;
        if idx < n {
            let s = 8 * idx;
            let r_avg = 0.25_f32
                * (row0[s] as f32 + row0[s + 4] as f32 + row1[s] as f32 + row1[s + 4] as f32);
            let g_avg = 0.25_f32
                * (row0[s + 1] as f32
                    + row0[s + 5] as f32
                    + row1[s + 1] as f32
                    + row1[s + 5] as f32);
            let b_avg = 0.25_f32
                * (row0[s + 2] as f32
                    + row0[s + 6] as f32
                    + row1[s + 2] as f32
                    + row1[s + 6] as f32);

            let u_raw = 128.0_f32
                + (-0.100_644_f32 * r_avg - 0.338_572_f32 * g_avg + 0.439_216_f32 * b_avg);
            let v_raw =
                128.0_f32 + (0.439_216_f32 * r_avg - 0.398_942_f32 * g_avg - 0.040_274_f32 * b_avg);

            let u_clamped = if u_raw >= 0.0_f32 {
                if u_raw > 255.0_f32 {
                    255.0_f32
                } else {
                    u_raw + 0.5_f32
                }
            } else {
                0.0_f32
            };
            let v_clamped = if v_raw >= 0.0_f32 {
                if v_raw > 255.0_f32 {
                    255.0_f32
                } else {
                    v_raw + 0.5_f32
                }
            } else {
                0.0_f32
            };

            let d = 2 * idx;
            uv_out[d] = u_clamped as u8;
            uv_out[d + 1] = v_clamped as u8;
        }
    }

    /// Soft-knee luminance bright-pass extraction from RGBA32F into three planar RGB channels
    /// (`nv-kit::fft_bloom::bright_pass_extract` per-pixel tap).
    #[launch_contract(
        domain = 1,
        block = (256, 1, 1),
        requires = (
            rgba.len() >= 4 * n_pixels,
            out_r.len() >= n_pixels,
            out_g.len() >= n_pixels,
            out_b.len() >= n_pixels,
        ),
    )]
    #[verify(
        no_oob_idx(rgba, out_r, out_g, out_b),
        disjoint_writes(out_r, out_g, out_b)
    )]
    #[kernel]
    pub fn bright_pass_extract_1d(
        rgba: &[f32],
        out_r: &mut [f32],
        out_g: &mut [f32],
        out_b: &mut [f32],
        n_pixels: u32,
        threshold: f32,
    ) {
        let idx = thread::index_1d().get();
        let n = n_pixels as usize;
        if idx < n {
            let s = 4 * idx;
            let r0 = rgba[s];
            let g0 = rgba[s + 1];
            let b0 = rgba[s + 2];
            let r = if r0 > 0.0_f32 {
                if r0 < 65504.0_f32 { r0 } else { 65504.0_f32 }
            } else {
                0.0_f32
            };
            let g = if g0 > 0.0_f32 {
                if g0 < 65504.0_f32 { g0 } else { 65504.0_f32 }
            } else {
                0.0_f32
            };
            let b = if b0 > 0.0_f32 {
                if b0 < 65504.0_f32 { b0 } else { 65504.0_f32 }
            } else {
                0.0_f32
            };

            let safe_thresh = if threshold > 0.0_f32 {
                threshold
            } else {
                0.0_f32
            };
            let knee = if safe_thresh > 0.0_f32 {
                let k = safe_thresh * 0.25_f32;
                if k > 1e-4_f32 { k } else { 1e-4_f32 }
            } else {
                0.0_f32
            };
            let lum = 0.2126_f32 * r + 0.7152_f32 * g + 0.0722_f32 * b;
            let hard = if lum - safe_thresh > 0.0_f32 {
                lum - safe_thresh
            } else {
                0.0_f32
            };
            let contrib = if knee > 0.0_f32 {
                let mut soft = lum - safe_thresh + knee;
                if soft < 0.0_f32 {
                    soft = 0.0_f32;
                }
                let two_knee = 2.0_f32 * knee;
                if soft > two_knee {
                    soft = two_knee;
                }
                let soft_q = (soft * soft) * (0.25_f32 / knee);
                if soft_q > hard { soft_q } else { hard }
            } else {
                hard
            };

            let scale = if contrib > 0.0_f32 && lum > 1e-6_f32 {
                contrib / lum
            } else {
                0.0_f32
            };
            out_r[idx] = r * scale;
            out_g[idx] = g * scale;
            out_b[idx] = b * scale;
        }
    }

    /// Additive HDR bloom composite onto one planar channel (`nv-kit::fft_bloom::composite_bloom`).
    #[launch_contract(
        domain = 1,
        block = (256, 1, 1),
        requires = (dst.len() >= n_pixels, bloom.len() >= n_pixels),
    )]
    #[verify(no_oob_idx(dst, bloom), disjoint_writes(dst))]
    #[kernel]
    pub fn composite_bloom_plane(dst: &mut [f32], bloom: &[f32], n_pixels: u32, intensity: f32) {
        let idx = thread::index_1d().get();
        let n = n_pixels as usize;
        if idx < n {
            dst[idx] += bloom[idx] * intensity;
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let ctx = CudaContext::new(0)?;
    let stream = ctx.default_stream();
    // SAFETY: embeds the single `verified-kernels` PTX module compiled for this binary.
    let module = unsafe { nv_kit_verified::load(&ctx)? };

    // 1. Verify `compute_psf_norm` + `normalize_psf_spectrum` + `freq_mul_psf`.
    const N_COMPLEX: usize = 517;
    const INV_FFT_ELEMS: f32 = 1.0 / 1024.0;
    let psf_host: Vec<f32> = (0..(2 * N_COMPLEX))
        .map(|i| {
            if i == 0 {
                4.0
            } else {
                ((i % 19) as f32 - 9.0) * 0.25
            }
        })
        .collect();
    let freq_init: Vec<f32> = (0..(2 * N_COMPLEX))
        .map(|i| ((i % 23) as f32 - 11.0) * 0.125)
        .collect();

    let mut psf_dev = DeviceBuffer::from_host(&stream, &psf_host)?;
    let mut norm_dev = DeviceBuffer::<f32>::zeroed(&stream, 1)?;
    let mut freq_dev = DeviceBuffer::from_host(&stream, &freq_init)?;

    let cfg_1 = LaunchConfig1D::new(1, 1, 0);
    let cfg_c = LaunchConfig1D::new((N_COMPLEX as u32).div_ceil(256), 256, 0);

    let launch_norm = module.prepare_compute_psf_norm(cfg_1)?;
    let launch_scale = module.prepare_normalize_psf_spectrum(cfg_c)?;
    let launch_mul = module.prepare_freq_mul_psf_plane(cfg_c)?;

    module.compute_psf_norm(
        &stream,
        &launch_norm,
        &psf_dev,
        &mut norm_dev,
        INV_FFT_ELEMS,
    )?;
    module.normalize_psf_spectrum(
        &stream,
        &launch_scale,
        &mut psf_dev,
        &norm_dev,
        N_COMPLEX as u32,
    )?;
    module.freq_mul_psf_plane(
        &stream,
        &launch_mul,
        &mut freq_dev,
        &psf_dev,
        N_COMPLEX as u32,
    )?;

    // Host contract guard must reject an undersized buffer before launch.
    let bad = module.freq_mul_psf_plane(
        &stream,
        &launch_mul,
        &mut freq_dev,
        &psf_dev,
        (N_COMPLEX + 1) as u32,
    );
    assert!(
        matches!(
            bad,
            Err(LaunchContractError::SizeRequirementViolated { .. })
        ),
        "expected SizeRequirementViolated for undersized psf_freq, got {bad:?}"
    );

    let norm_out = norm_dev.to_host_vec(&stream)?;
    let psf_out = psf_dev.to_host_vec(&stream)?;
    let freq_out = freq_dev.to_host_vec(&stream)?;

    let expected_norm = INV_FFT_ELEMS / psf_host[0].max(1e-12);
    assert!((norm_out[0] - expected_norm).abs() <= 1e-8);
    let expected_psf: Vec<f32> = psf_host.iter().map(|&v| v * expected_norm).collect();
    for (i, (&got, &exp)) in psf_out.iter().zip(&expected_psf).enumerate() {
        assert!(
            (got - exp).abs() <= 1e-7,
            "psf[{i}] mismatch: {got} vs {exp}"
        );
    }
    for idx in 0..N_COMPLEX {
        let p = 2 * idx;
        let hx = expected_psf[p];
        let hy = expected_psf[p + 1];
        let re = freq_init[p];
        let im = freq_init[p + 1];
        let exp_re = re * hx - im * hy;
        let exp_im = re * hy + im * hx;
        assert!(
            (freq_out[p] - exp_re).abs() <= 1e-6 && (freq_out[p + 1] - exp_im).abs() <= 1e-6,
            "freq[{idx}] mismatch: ({}, {}) vs ({exp_re}, {exp_im})",
            freq_out[p],
            freq_out[p + 1]
        );
    }

    // 2. Verify `rgba8_to_luma_bt709` (exact BT.709 Y-plane from `nv-kit::gpu_export`).
    const N_PIXELS: usize = 1029;
    let rgba_host: Vec<u8> = (0..(4 * N_PIXELS))
        .map(|i| ((i * 37 + 13) & 0xff) as u8)
        .collect();
    let rgba_dev = DeviceBuffer::from_host(&stream, &rgba_host)?;
    let mut luma_dev = DeviceBuffer::<u8>::zeroed(&stream, N_PIXELS)?;
    let cfg_px = LaunchConfig1D::new((N_PIXELS as u32).div_ceil(256), 256, 0);
    let launch_y = module.prepare_rgba8_to_luma_bt709(cfg_px)?;

    module.rgba8_to_luma_bt709(
        &stream,
        &launch_y,
        &rgba_dev,
        &mut luma_dev,
        N_PIXELS as u32,
    )?;
    let luma_out = luma_dev.to_host_vec(&stream)?;
    for (px, &got) in luma_out.iter().enumerate() {
        let s = 4 * px;
        let r = f32::from(rgba_host[s]);
        let g = f32::from(rgba_host[s + 1]);
        let b = f32::from(rgba_host[s + 2]);
        let y_raw = 16.0_f32 + (0.182_586_f32 * r + 0.614_231_f32 * g + 0.062_007_f32 * b);
        let expected = (y_raw.clamp(0.0, 255.0) + 0.5).min(255.0) as u8;
        assert!(
            got.abs_diff(expected) <= 1,
            "rgba8_to_luma_bt709 mismatch at px {px}: got {got}, expected {expected}",
        );
    }

    // 3. Verify `rgba8_to_nv12_uv_row` (exact 2x2 box-filtered BT.709 chroma).
    const N_PAIRS: usize = 311;
    let row0_host: Vec<u8> = (0..(8 * N_PAIRS))
        .map(|i| ((i * 29 + 11) & 0xff) as u8)
        .collect();
    let row1_host: Vec<u8> = (0..(8 * N_PAIRS))
        .map(|i| ((i * 43 + 7) & 0xff) as u8)
        .collect();
    let row0_dev = DeviceBuffer::from_host(&stream, &row0_host)?;
    let row1_dev = DeviceBuffer::from_host(&stream, &row1_host)?;
    let mut uv_dev = DeviceBuffer::<u8>::zeroed(&stream, 2 * N_PAIRS)?;
    let cfg_uv = LaunchConfig1D::new((N_PAIRS as u32).div_ceil(256), 256, 0);
    let launch_uv = module.prepare_rgba8_to_nv12_uv_row(cfg_uv)?;
    module.rgba8_to_nv12_uv_row(
        &stream,
        &launch_uv,
        &row0_dev,
        &row1_dev,
        &mut uv_dev,
        N_PAIRS as u32,
    )?;
    let uv_out = uv_dev.to_host_vec(&stream)?;
    for pair in 0..N_PAIRS {
        let s = 8 * pair;
        let r_avg = 0.25_f32
            * (f32::from(row0_host[s])
                + f32::from(row0_host[s + 4])
                + f32::from(row1_host[s])
                + f32::from(row1_host[s + 4]));
        let g_avg = 0.25_f32
            * (f32::from(row0_host[s + 1])
                + f32::from(row0_host[s + 5])
                + f32::from(row1_host[s + 1])
                + f32::from(row1_host[s + 5]));
        let b_avg = 0.25_f32
            * (f32::from(row0_host[s + 2])
                + f32::from(row0_host[s + 6])
                + f32::from(row1_host[s + 2])
                + f32::from(row1_host[s + 6]));
        let eu = ((128.0_f32
            + (-0.100_644_f32 * r_avg - 0.338_572_f32 * g_avg + 0.439_216_f32 * b_avg))
            .clamp(0.0, 255.0)
            + 0.5)
            .min(255.0) as u8;
        let ev = ((128.0_f32
            + (0.439_216_f32 * r_avg - 0.398_942_f32 * g_avg - 0.040_274_f32 * b_avg))
            .clamp(0.0, 255.0)
            + 0.5)
            .min(255.0) as u8;
        assert!(
            uv_out[2 * pair].abs_diff(eu) <= 1 && uv_out[2 * pair + 1].abs_diff(ev) <= 1,
            "uv[{pair}] mismatch: ({}, {}) vs ({eu}, {ev})",
            uv_out[2 * pair],
            uv_out[2 * pair + 1]
        );
    }

    // 4. Verify `bright_pass_extract_1d` + `composite_bloom_plane`.
    const N_HDR: usize = 409;
    let hdr_rgba: Vec<f32> = (0..(4 * N_HDR))
        .map(|i| match i % 4 {
            3 => 1.0,
            _ => ((i % 17) as f32) * 0.25,
        })
        .collect();
    let hdr_dev = DeviceBuffer::from_host(&stream, &hdr_rgba)?;
    let mut br_dev = DeviceBuffer::<f32>::zeroed(&stream, N_HDR)?;
    let mut bg_dev = DeviceBuffer::<f32>::zeroed(&stream, N_HDR)?;
    let mut bb_dev = DeviceBuffer::<f32>::zeroed(&stream, N_HDR)?;
    let mut dr_dev = DeviceBuffer::from_host(&stream, &vec![0.5f32; N_HDR])?;
    let cfg_hdr = LaunchConfig1D::new((N_HDR as u32).div_ceil(256), 256, 0);
    let launch_bp = module.prepare_bright_pass_extract_1d(cfg_hdr)?;
    let launch_comp = module.prepare_composite_bloom_plane(cfg_hdr)?;

    let thresh = 1.0_f32;
    let intensity = 0.35_f32;
    module.bright_pass_extract_1d(
        &stream,
        &launch_bp,
        &hdr_dev,
        &mut br_dev,
        &mut bg_dev,
        &mut bb_dev,
        N_HDR as u32,
        thresh,
    )?;
    module.composite_bloom_plane(
        &stream,
        &launch_comp,
        &mut dr_dev,
        &br_dev,
        N_HDR as u32,
        intensity,
    )?;

    let br_out = br_dev.to_host_vec(&stream)?;
    let dr_out = dr_dev.to_host_vec(&stream)?;
    for px in 0..N_HDR {
        let r = hdr_rgba[4 * px];
        let g = hdr_rgba[4 * px + 1];
        let b = hdr_rgba[4 * px + 2];
        let lum = 0.2126_f32 * r + 0.7152_f32 * g + 0.0722_f32 * b;
        let knee = (thresh * 0.25_f32).max(1e-4_f32);
        let soft = (lum - thresh + knee).clamp(0.0, 2.0 * knee);
        let contrib = ((soft * soft) * (0.25_f32 / knee)).max((lum - thresh).max(0.0));
        let scale = if contrib > 0.0 && lum > 1e-6 {
            contrib / lum
        } else {
            0.0
        };
        let exp_br = r * scale;
        let exp_dr = 0.5_f32 + exp_br * intensity;
        assert!(
            (br_out[px] - exp_br).abs() <= 1e-5 && (dr_out[px] - exp_dr).abs() <= 1e-5,
            "bloom[{px}] mismatch: br={} vs {exp_br}, dr={} vs {exp_dr}",
            br_out[px],
            dr_out[px]
        );
    }

    println!(
        "PASS: all 7 Lean 4 #[verify] nv-kit kernels verified (0 sorryAx) and matched CPU reference on RTX GPU!"
    );
    Ok(())
}
