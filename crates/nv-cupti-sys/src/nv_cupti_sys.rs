//! Raw cupti bindings: types, constants and one panic-free `extern "C"` shim per entry point.
//!
//! **What.** Generated at build time by `nv-bindgen` from the installed CUDA Toolkit
//! (cupti.h; headers are never committed). Each shim loads the toolkit's
//! library on first use through `nv-loader` and returns `CUptiResult_CUPTI_ERROR_NOT_INITIALIZED` when it is absent or
//! `CUptiResult_CUPTI_ERROR_NOT_SUPPORTED` when a symbol is missing — never a panic. CUPTI lives in extras/CUPTI: headers from extras/CUPTI/include, DLL from extras/CUPTI/lib64.
//! **Used by** a future safe `cupti` crate; call [`load`] for a diagnosable load error.

use nv_loader::Rejection;

nv_loader::exports_sys! {
    lib: "cupti",
    api: CuptiApi,
    loader: cupti_api,
    dll: nv_loader::catalog::CUPTI.spec,
    version: runtime_version,
}

/// Maps a `CUPTI_API_VERSION` value to its CUDA Toolkit major version.
///
/// Starting in CUDA 13.0, CUPTI switched from sequential integers (`13..=18` for CUDA 11.x,
/// `19..=28` for CUDA 12.x) to `xxyyzz` (`130000` for CUDA 13.0, `130301` for CUDA 13.3.1).
const fn cupti_cuda_major(api_version: u32) -> u32 {
    if api_version >= 100_000 {
        api_version / 10_000
    } else if api_version >= 19 {
        12
    } else if api_version >= 13 {
        11
    } else {
        0
    }
}

/// Rejects a runtime whose CUDA Toolkit major version (mapped from `CUPTI_API_VERSION`) is older
/// than the CUDA major version of the headers these bindings were generated from.
///
/// CUPTI preserves ABI compatibility within a CUDA Toolkit major release, so a binary bound
/// against CUDA 13.3.1 (`130301`) accepts CUDA 13.0–13.3+ runtimes (`130000..`) while still
/// rejecting CUDA 12.x runtimes (`19..=28`).
fn runtime_version(lib: &api::CuptiApi) -> Result<(), Rejection> {
    let get = *lib
        .cuptiGetVersion
        .as_ref()
        .map_err(|e| format!("cuptiGetVersion is unavailable: {e}"))?;
    let mut version = 0u32;
    // SAFETY: `cuptiGetVersion(uint32_t*)` (`cupti_version.h`) needs no handle or initialisation
    // and writes one `u32` through the valid, exclusive pointer.
    let status = unsafe { get(&mut version) };
    if status != CUptiResult_CUPTI_SUCCESS {
        return Err(format!("cuptiGetVersion returned {status}").into());
    }
    nv_loader::check_version(
        cupti_cuda_major(CUPTI_API_VERSION),
        cupti_cuda_major(version),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_lists_the_core_entry_points() {
        for f in ["cuptiGetVersion", "cuptiSubscribe", "cuptiActivityEnable"] {
            assert!(
                INVENTORY.contains(&format!("\"{f}\"")),
                "{f} missing from the inventory"
            );
        }
    }

    #[test]
    fn contexts_are_cuda_bindings_contexts() {
        let _: CUcontext = std::ptr::null_mut::<cuda_bindings::CUctx_st>();
    }

    #[test]
    fn cupti_major_version_gate_allows_same_cuda_major() {
        assert_eq!(
            nv_loader::check_version(cupti_cuda_major(130301), cupti_cuda_major(130000)),
            Ok(())
        );
        assert_eq!(
            nv_loader::check_version(cupti_cuda_major(130301), cupti_cuda_major(130301)),
            Ok(())
        );
        assert_eq!(
            nv_loader::check_version(cupti_cuda_major(130301), cupti_cuda_major(28)),
            Err(Rejection::TooOld {
                required: 13,
                found: 12,
            })
        );
        assert_eq!(
            nv_loader::check_version(cupti_cuda_major(26), cupti_cuda_major(19)),
            Ok(())
        );
        assert_eq!(
            nv_loader::check_version(cupti_cuda_major(26), cupti_cuda_major(18)),
            Err(Rejection::TooOld {
                required: 12,
                found: 11,
            })
        );
        assert_eq!(
            nv_loader::check_version(cupti_cuda_major(26), cupti_cuda_major(130000)),
            Ok(())
        );
    }

    #[test]
    #[ignore = "GPU: needs the CUDA toolkit DLLs; run with --ignored"]
    fn library_loads() {
        load().expect("cupti loads");
    }
}
