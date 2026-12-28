//! Raw cublaslt bindings: types, constants and one panic-free `extern "C"` shim per entry point.
//!
//! **What.** Generated at build time by `nv-bindgen` from the installed CUDA Toolkit
//! (`cublasLt.h`; headers are never committed). Each shim loads the toolkit's
//! library on first use through `nv-loader`. Candidates must meet the header major version
//! (`CUBLAS_VER_MAJOR`) and provide the core handle, matmul, descriptor, layout, preference, and
//! heuristic entry points. Shims return `cublasStatus_t_CUBLAS_STATUS_NOT_INITIALIZED` if no
//! candidate qualifies or `cublasStatus_t_CUBLAS_STATUS_NOT_SUPPORTED` for a missing optional
//! symbol — never a panic.
//! **Used by** the safe `nv-cublas` crate; call [`load`] for a diagnosable load error.

use nv_loader::Rejection;

nv_loader::exports_sys! {
    lib: "cublaslt",
    api: CublasLtApi,
    loader: cublaslt_api,
    dll: nv_loader::catalog::CUBLASLT.spec,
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

/// Check the header major version before requiring the core cuBLASLt matmul entry points.
fn runtime_version(lib: &api::CublasLtApi) -> Result<(), Rejection> {
    let get = *lib
        .cublasLtGetProperty
        .as_ref()
        .map_err(|e| format!("cublasLtGetProperty is unavailable: {e}"))?;
    let mut major = 0;
    // SAFETY: `cublasLtGetProperty(libraryPropertyType, int*)` (`cublasLt.h`) needs no handle or
    // initialisation and writes one int through the valid, exclusive pointer.
    let status = unsafe { get(libraryPropertyType_t_MAJOR_VERSION, &mut major) };
    if status != cublasStatus_t_CUBLAS_STATUS_SUCCESS {
        return Err(format!("cublasLtGetProperty(MAJOR_VERSION) returned {status}").into());
    }
    let found = u32::try_from(major)
        .map_err(|_| format!("cublasLtGetProperty reported major version {major}"))?;
    nv_loader::check_version(CUBLAS_VER_MAJOR, found)?;
    require_exports!(
        lib,
        cublasLtCreate,
        cublasLtDestroy,
        cublasLtMatmul,
        cublasLtMatmulDescCreate,
        cublasLtMatrixLayoutCreate,
        cublasLtMatmulPreferenceCreate,
        cublasLtMatmulAlgoGetHeuristic,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_lists_the_core_entry_points() {
        for f in [
            "cublasLtGetProperty",
            "cublasLtCreate",
            "cublasLtDestroy",
            "cublasLtMatmul",
            "cublasLtMatmulDescCreate",
            "cublasLtMatrixLayoutCreate",
            "cublasLtMatmulPreferenceCreate",
            "cublasLtMatmulAlgoGetHeuristic",
        ] {
            assert!(
                INVENTORY.contains(&format!("\"{f}\"")),
                "{f} missing from the inventory"
            );
        }
        const {
            assert!(CUBLAS_VER_MAJOR >= 11, "unexpected CUBLAS_VER_MAJOR");
        }
    }

    #[test]
    fn missing_export_names_the_failed_symbol_and_preserves_the_cause() {
        struct Api {
            create: Result<(), &'static str>,
            matmul: Result<(), &'static str>,
        }
        fn validate(lib: &Api) -> Result<(), Rejection> {
            require_exports!(lib, create, matmul);
            Ok(())
        }

        let mut lib = Api {
            create: Ok(()),
            matmul: Err("unresolved"),
        };
        let error = validate(&lib).expect_err("incomplete candidate");
        assert_eq!(error.to_string(), "matmul is unavailable: unresolved");
        lib.matmul = Ok(());
        validate(&lib).expect("complete candidate");
    }

    #[test]
    fn streams_are_cuda_bindings_streams() {
        let _: cudaStream_t = std::ptr::null_mut::<cuda_bindings::CUstream_st>();
    }

    #[test]
    #[ignore = "GPU: needs the CUDA toolkit DLLs; run with --ignored"]
    fn library_loads() {
        load().expect("cublaslt loads");
    }
}
