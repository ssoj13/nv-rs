//! Raw cublas bindings: types, constants and one panic-free `extern "C"` shim per entry point.
//!
//! **What.** Generated at build time by `nv-bindgen` from the installed CUDA Toolkit
//! (cublas_v2.h; headers are never committed). Each shim loads the toolkit's
//! library on first use through `nv-loader`. Candidates must meet the header major version
//! and provide the handle, stream, math, pointer mode, workspace and SGEMM entry points. Shims return
//! `cublasStatus_t_CUBLAS_STATUS_NOT_INITIALIZED` if no candidate qualifies or
//! `cublasStatus_t_CUBLAS_STATUS_NOT_SUPPORTED` for a missing optional symbol.
//! **Used by** the safe `cublas` crate. Call [`load`] for a diagnosable load error.

use nv_loader::Rejection;

nv_loader::exports_sys! {
    lib: "cublas",
    api: CublasApi,
    loader: cublas_api,
    dll: nv_loader::catalog::CUBLAS.spec,
    version: runtime_version,
}

// Bindgen stores a Result per symbol. Reject an incomplete candidate before the loader
// caches it, without creating a handle or requiring a current CUDA context.
macro_rules! require_exports {
    ($lib:ident, $($symbol:ident),+ $(,)?) => {
        $(
            $lib.$symbol.as_ref()
                .map_err(|e| format!("{} is unavailable: {e}", stringify!($symbol)))?;
        )+
    };
}

/// Check the header major version before requiring the core stream-based SGEMM API.
fn runtime_version(lib: &api::CublasApi) -> Result<(), Rejection> {
    let get = *lib
        .cublasGetProperty
        .as_ref()
        .map_err(|e| format!("cublasGetProperty is unavailable: {e}"))?;
    let mut major = 0;
    // SAFETY: `cublasGetProperty(libraryPropertyType, int*)` (cublas_api.h) needs no handle or initialisation and
    // writes one int through the valid, exclusive pointer.
    let status = unsafe { get(libraryPropertyType_t_MAJOR_VERSION, &mut major) };
    if status != cublasStatus_t_CUBLAS_STATUS_SUCCESS {
        return Err(format!("cublasGetProperty(MAJOR_VERSION) returned {status}").into());
    }
    let found = u32::try_from(major)
        .map_err(|_| format!("cublasGetProperty reported major version {major}"))?;
    nv_loader::check_version(CUBLAS_VER_MAJOR, found)?;
    require_exports!(
        lib,
        cublasCreate_v2,
        cublasDestroy_v2,
        cublasSetStream_v2,
        cublasSetWorkspace_v2,
        cublasSetMathMode,
        cublasSetPointerMode_v2,
        cublasSgemm_v2,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_lists_the_core_entry_points() {
        for f in [
            "cublasCreate_v2",
            "cublasDestroy_v2",
            "cublasSetStream_v2",
            "cublasSetWorkspace_v2",
            "cublasSetMathMode",
            "cublasSetPointerMode_v2",
            "cublasSgemm_v2",
        ] {
            assert!(
                INVENTORY.contains(&format!("\"{f}\"")),
                "{f} missing from the inventory"
            );
        }
    }

    #[test]
    fn missing_export_names_the_failed_symbol_and_preserves_the_cause() {
        struct Api {
            create: Result<(), &'static str>,
            multiply: Result<(), &'static str>,
        }
        fn validate(lib: &Api) -> Result<(), Rejection> {
            require_exports!(lib, create, multiply);
            Ok(())
        }

        let mut lib = Api {
            create: Ok(()),
            multiply: Err("unresolved"),
        };
        let error = validate(&lib).expect_err("incomplete candidate");
        assert_eq!(error.to_string(), "multiply is unavailable: unresolved");
        lib.multiply = Ok(());
        validate(&lib).expect("complete candidate");
    }

    #[test]
    fn streams_are_cuda_bindings_streams() {
        let _: cudaStream_t = std::ptr::null_mut::<cuda_bindings::CUstream_st>();
    }

    #[test]
    #[ignore = "GPU: needs the CUDA toolkit DLLs; run with --ignored"]
    fn library_loads() {
        load().expect("cublas loads");
    }
}
