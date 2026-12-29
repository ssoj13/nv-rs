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

/// Rejects a runtime whose CUPTI API version is older than the `CUPTI_API_VERSION` of the
/// headers these bindings were generated from.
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
    nv_loader::check_version(CUPTI_API_VERSION, version)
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
    #[ignore = "GPU: needs the CUDA toolkit DLLs; run with --ignored"]
    fn library_loads() {
        load().expect("cupti loads");
    }
}
