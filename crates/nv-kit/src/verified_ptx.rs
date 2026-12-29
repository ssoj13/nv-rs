//! Pre-compiled, Lean 4 formally verified `sm_75` PTX compute kernels for `nv-kit`.
//!
//! **What.** Embeds portable Turing+ (`sm_75`) PTX generated from `device/verified-kernels`
//! via `cuda-oxide` with Lean 4 `#[launch_contract]` + `#[verify(no_oob_idx(...),
//! disjoint_writes(...))]` proofs (`0 sorryAx`, all 37 `mir.assert` slice bounds checks elided
//! before PTX lowering), together with host-side contract validators and a safe module loader.
//!
//! **Why.** Gives `nv-kit` (`FftBloomPass` spectrum kernels) and downstream crates zero-NVRTC
//! startup and formally verified memory-safe PTX with zero Lean 4 or `cuda-oxide` build
//! dependency for `crates.io` consumers.
//!
//! **Uses.** `cuda-core` (`Context`, `Module`).
//! **Used by.** [`crate::fft_bloom::FftBloomPass`] and downstream RTX / video pipelines.

use std::sync::Arc;

use cuda_core::{Context as CudaContext, Module};

/// Portable `sm_75` PTX compiled from `device/verified-kernels` after Lean 4 verification.
pub const VERIFIED_KERNELS_SM75_PTX: &str = include_str!("verified_kernels_sm75.ptx");

/// All seven Lean 4 verified kernel entry points exported by [`VERIFIED_KERNELS_SM75_PTX`].
pub const VERIFIED_KERNELS_SM75_ENTRIES: [&str; 7] = [
    "compute_psf_norm",
    "normalize_psf_spectrum",
    "freq_mul_psf_plane",
    "bright_pass_extract_1d",
    "composite_bloom_plane",
    "rgba8_to_luma_bt709",
    "rgba8_to_nv12_uv_row",
];

/// Loads [`VERIFIED_KERNELS_SM75_PTX`] into `cuda` as a NUL-terminated CUDA driver [`Module`].
pub fn load_verified_module(cuda: &Arc<CudaContext>) -> Result<Arc<Module>, String> {
    let mut image = Vec::with_capacity(VERIFIED_KERNELS_SM75_PTX.len() + 1);
    image.extend_from_slice(VERIFIED_KERNELS_SM75_PTX.as_bytes());
    image.push(0);
    cuda.load_module_from_image(&image)
        .map_err(|e| format!("cuModuleLoadData(verified_kernels_sm75) failed: {e}"))
}

/// Validates the Lean 4 `#[launch_contract]` preconditions for `compute_psf_norm`:
/// `psf_freq_f32_len >= 1` and `out_norm_f32_len >= 1`.
#[inline]
pub fn check_psf_norm_contract(
    psf_freq_f32_len: usize,
    out_norm_f32_len: usize,
) -> Result<(), String> {
    if psf_freq_f32_len < 1 {
        return Err(format!(
            "compute_psf_norm contract violated: psf_freq.len() ({psf_freq_f32_len}) < 1"
        ));
    }
    if out_norm_f32_len < 1 {
        return Err(format!(
            "compute_psf_norm contract violated: out_norm.len() ({out_norm_f32_len}) < 1"
        ));
    }
    Ok(())
}

/// Validates the Lean 4 `#[launch_contract]` preconditions for `normalize_psf_spectrum`:
/// `norm_f32_len >= 1` and `psf_freq_f32_len >= 2 * n_complex`.
#[inline]
pub fn check_normalize_psf_contract(
    psf_freq_f32_len: usize,
    norm_f32_len: usize,
    n_complex: u32,
) -> Result<(), String> {
    let needed = (n_complex as usize)
        .checked_mul(2)
        .ok_or_else(|| format!("normalize_psf_spectrum length overflow for n={n_complex}"))?;
    if norm_f32_len < 1 {
        return Err(format!(
            "normalize_psf_spectrum contract violated: norm.len() ({norm_f32_len}) < 1"
        ));
    }
    if psf_freq_f32_len < needed {
        return Err(format!(
            "normalize_psf_spectrum contract violated: psf_freq.len() ({psf_freq_f32_len}) < 2 * {n_complex}"
        ));
    }
    Ok(())
}

/// Validates the Lean 4 `#[launch_contract]` preconditions for `freq_mul_psf_plane`:
/// `freq_plane_f32_len >= 2 * n_complex` and `psf_freq_f32_len >= 2 * n_complex`.
#[inline]
pub fn check_freq_mul_plane_contract(
    freq_plane_f32_len: usize,
    psf_freq_f32_len: usize,
    n_complex: u32,
) -> Result<(), String> {
    let needed = (n_complex as usize)
        .checked_mul(2)
        .ok_or_else(|| format!("freq_mul_psf_plane length overflow for n={n_complex}"))?;
    if freq_plane_f32_len < needed {
        return Err(format!(
            "freq_mul_psf_plane contract violated: freq_plane.len() ({freq_plane_f32_len}) < 2 * {n_complex}"
        ));
    }
    if psf_freq_f32_len < needed {
        return Err(format!(
            "freq_mul_psf_plane contract violated: psf_freq.len() ({psf_freq_f32_len}) < 2 * {n_complex}"
        ));
    }
    Ok(())
}

/// Validates the Lean 4 `#[launch_contract]` preconditions for `bright_pass_extract_1d`:
/// `rgba_f32_len >= 4 * n_pixels` and `out_{r,g,b}_f32_len >= n_pixels`.
#[inline]
pub fn check_bright_pass_extract_1d_contract(
    rgba_f32_len: usize,
    out_r_f32_len: usize,
    out_g_f32_len: usize,
    out_b_f32_len: usize,
    n_pixels: u32,
) -> Result<(), String> {
    let needed_rgba = (n_pixels as usize)
        .checked_mul(4)
        .ok_or_else(|| format!("bright_pass_extract_1d length overflow for n={n_pixels}"))?;
    let n = n_pixels as usize;
    if rgba_f32_len < needed_rgba {
        return Err(format!(
            "bright_pass_extract_1d contract violated: rgba.len() ({rgba_f32_len}) < 4 * {n_pixels}"
        ));
    }
    for (label, len) in [
        ("out_r", out_r_f32_len),
        ("out_g", out_g_f32_len),
        ("out_b", out_b_f32_len),
    ] {
        if len < n {
            return Err(format!(
                "bright_pass_extract_1d contract violated: {label}.len() ({len}) < {n_pixels}"
            ));
        }
    }
    Ok(())
}

/// Validates the Lean 4 `#[launch_contract]` preconditions for `composite_bloom_plane`:
/// `dst_f32_len >= n_pixels` and `bloom_f32_len >= n_pixels`.
#[inline]
pub fn check_composite_bloom_plane_contract(
    dst_f32_len: usize,
    bloom_f32_len: usize,
    n_pixels: u32,
) -> Result<(), String> {
    let n = n_pixels as usize;
    if dst_f32_len < n {
        return Err(format!(
            "composite_bloom_plane contract violated: dst.len() ({dst_f32_len}) < {n_pixels}"
        ));
    }
    if bloom_f32_len < n {
        return Err(format!(
            "composite_bloom_plane contract violated: bloom.len() ({bloom_f32_len}) < {n_pixels}"
        ));
    }
    Ok(())
}

/// Validates the Lean 4 `#[launch_contract]` preconditions for `rgba8_to_luma_bt709`:
/// `rgba_u8_len >= 4 * n_pixels` and `luma_u8_len >= n_pixels`.
#[inline]
pub fn check_rgba8_to_luma_contract(
    rgba_u8_len: usize,
    luma_u8_len: usize,
    n_pixels: u32,
) -> Result<(), String> {
    let needed_rgba = (n_pixels as usize)
        .checked_mul(4)
        .ok_or_else(|| format!("rgba8_to_luma_bt709 length overflow for n={n_pixels}"))?;
    if rgba_u8_len < needed_rgba {
        return Err(format!(
            "rgba8_to_luma_bt709 contract violated: rgba.len() ({rgba_u8_len}) < 4 * {n_pixels}"
        ));
    }
    if luma_u8_len < n_pixels as usize {
        return Err(format!(
            "rgba8_to_luma_bt709 contract violated: luma.len() ({luma_u8_len}) < {n_pixels}"
        ));
    }
    Ok(())
}

/// Validates the Lean 4 `#[launch_contract]` preconditions for `rgba8_to_nv12_uv_row`:
/// `row0_u8_len >= 8 * n_pairs`, `row1_u8_len >= 8 * n_pairs`, and `uv_out_u8_len >= 2 * n_pairs`.
#[inline]
pub fn check_rgba8_to_nv12_uv_row_contract(
    row0_u8_len: usize,
    row1_u8_len: usize,
    uv_out_u8_len: usize,
    n_pairs: u32,
) -> Result<(), String> {
    let needed_row = (n_pairs as usize)
        .checked_mul(8)
        .ok_or_else(|| format!("rgba8_to_nv12_uv_row row overflow for n={n_pairs}"))?;
    let needed_uv = (n_pairs as usize)
        .checked_mul(2)
        .ok_or_else(|| format!("rgba8_to_nv12_uv_row uv overflow for n={n_pairs}"))?;
    if row0_u8_len < needed_row {
        return Err(format!(
            "rgba8_to_nv12_uv_row contract violated: row0.len() ({row0_u8_len}) < 8 * {n_pairs}"
        ));
    }
    if row1_u8_len < needed_row {
        return Err(format!(
            "rgba8_to_nv12_uv_row contract violated: row1.len() ({row1_u8_len}) < 8 * {n_pairs}"
        ));
    }
    if uv_out_u8_len < needed_uv {
        return Err(format!(
            "rgba8_to_nv12_uv_row contract violated: uv_out.len() ({uv_out_u8_len}) < 2 * {n_pairs}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_verified_ptx_exports_all_seven_entries_with_zero_traps() {
        assert!(VERIFIED_KERNELS_SM75_PTX.contains(".target sm_75"));
        assert!(VERIFIED_KERNELS_SM75_PTX.contains(".address_size 64"));
        for entry in VERIFIED_KERNELS_SM75_ENTRIES {
            let needle = format!(".visible .entry {entry}(");
            assert!(
                VERIFIED_KERNELS_SM75_PTX.contains(&needle),
                "verified_kernels_sm75.ptx missing entry `{entry}`"
            );
        }
        // Lean 4 elided all 37 bounds checks, so no trap instructions may remain.
        for line in VERIFIED_KERNELS_SM75_PTX.lines() {
            let trimmed = line.trim();
            assert!(
                trimmed != "trap;" && !trimmed.starts_with("trap "),
                "unexpected trap instruction in verified PTX: {trimmed}"
            );
        }
    }

    #[test]
    fn contract_validators_accept_valid_and_reject_undersized_buffers() {
        assert!(check_psf_norm_contract(2, 1).is_ok());
        assert!(check_psf_norm_contract(0, 1).is_err());
        assert!(check_psf_norm_contract(1, 0).is_err());

        assert!(check_normalize_psf_contract(64, 1, 32).is_ok());
        assert!(check_normalize_psf_contract(63, 1, 32).is_err());
        assert!(check_normalize_psf_contract(64, 0, 32).is_err());

        assert!(check_freq_mul_plane_contract(64, 64, 32).is_ok());
        assert!(check_freq_mul_plane_contract(62, 64, 32).is_err());
        assert!(check_freq_mul_plane_contract(64, 62, 32).is_err());

        assert!(check_bright_pass_extract_1d_contract(128, 32, 32, 32, 32).is_ok());
        assert!(check_bright_pass_extract_1d_contract(127, 32, 32, 32, 32).is_err());
        assert!(check_bright_pass_extract_1d_contract(128, 31, 32, 32, 32).is_err());
        assert!(check_bright_pass_extract_1d_contract(128, 32, 31, 32, 32).is_err());
        assert!(check_bright_pass_extract_1d_contract(128, 32, 32, 31, 32).is_err());

        assert!(check_composite_bloom_plane_contract(32, 32, 32).is_ok());
        assert!(check_composite_bloom_plane_contract(31, 32, 32).is_err());
        assert!(check_composite_bloom_plane_contract(32, 31, 32).is_err());

        assert!(check_rgba8_to_luma_contract(128, 32, 32).is_ok());
        assert!(check_rgba8_to_luma_contract(127, 32, 32).is_err());
        assert!(check_rgba8_to_luma_contract(128, 31, 32).is_err());

        assert!(check_rgba8_to_nv12_uv_row_contract(128, 128, 32, 16).is_ok());
        assert!(check_rgba8_to_nv12_uv_row_contract(127, 128, 32, 16).is_err());
        assert!(check_rgba8_to_nv12_uv_row_contract(128, 127, 32, 16).is_err());
        assert!(check_rgba8_to_nv12_uv_row_contract(128, 128, 31, 16).is_err());
    }
}
