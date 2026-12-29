//! Raw Linux cuFile C API, generated from the installed CUDA Toolkit by `nv-bindgen`.
//!
//! Structured `CUfileError_t` failures preserve cuFile's C contract. `cuFileRead`, `cuFileWrite`
//! and `cuFileUseCount` have no failure value the generator can invent for a missing library
//! (bindgen maps `ssize_t` to `isize`), so their generated Rust functions return
//! `Result<_, nv_loader::CallError>`; a negative `Ok` byte count is cuFile's own I/O error. The shared loader owns the library for every call.
//! CUDA result and stream types are reused from `cuda-bindings`.
//! Used by nv-rs storage consumers; loading or querying a version does not establish GDS support.
#![cfg(target_os = "linux")]

use nv_loader::Rejection;

nv_loader::exports_sys! {
    lib: "cufile",
    api: CufileApi,
    loader: cufile_api,
    dll: nv_loader::catalog::CUFILE.spec,
    version: runtime_version,
}

/// Minimum cuFile major version accepted (`cufile.h` exports no compile-time version constant).
const MIN_CUFILE_MAJOR: u32 = 1;

/// Verifies `cuFileGetVersion` resolves, succeeds, and reports at least [`MIN_CUFILE_MAJOR`]
/// (`major * 1000 + minor * 10 + patch`).
fn runtime_version(lib: &api::CufileApi) -> Result<(), Rejection> {
    let get = *lib
        .cuFileGetVersion
        .as_ref()
        .map_err(|e| format!("cuFileGetVersion is unavailable: {e}"))?;
    let mut version = 0;
    // SAFETY: `cuFileGetVersion(int*)` (`cufile.h`) needs no open cuFile driver or handle and
    // writes one `int` through the valid, exclusive pointer.
    let status = unsafe { get(&mut version) };
    let major = if version < 0 {
        version
    } else {
        version / 1_000
    };
    nv_loader::check_major_version_query(
        "cuFileGetVersion",
        MIN_CUFILE_MAJOR,
        status.err,
        CUfileOpError_CU_FILE_SUCCESS,
        major,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn inventory_covers_public_api() {
        let inventory: Value = serde_json::from_str(INVENTORY).expect("valid generated inventory");
        let symbols = inventory
            .get("symbols")
            .and_then(Value::as_array)
            .expect("symbols array");
        for name in [
            "cuFileHandleRegister",
            "cuFileHandleDeregister",
            "cuFileBufRegister",
            "cuFileBufDeregister",
            "cuFileRead",
            "cuFileWrite",
            "cuFileDriverOpen",
            "cuFileDriverClose",
            "cuFileDriverClose_v2",
            "cuFileUseCount",
            "cuFileDriverGetProperties",
            "cuFileBatchIOSetUp",
            "cuFileBatchIOSubmit",
            "cuFileBatchIOGetStatus",
            "cuFileBatchIOCancel",
            "cuFileBatchIODestroy",
            "cuFileReadAsync",
            "cuFileWriteAsync",
            "cuFileStreamRegister",
            "cuFileStreamDeregister",
            "cuFileGetVersion",
        ] {
            assert!(
                symbols.iter().any(|symbol| symbol.as_str() == Some(name)),
                "{name} missing"
            );
        }
        let unshimmed = inventory
            .get("unshimmed")
            .and_then(Value::as_array)
            .expect("unshimmed array");
        let names: Vec<&str> = unshimmed
            .iter()
            .map(|value| value.as_str().expect("entry point name"))
            .collect();
        assert_eq!(
            names,
            [
                "cuFileBatchIODestroy",
                "cuFileHandleDeregister",
                "cuFileRead",
                "cuFileUseCount",
                "cuFileWrite"
            ]
        );
    }

    #[test]
    fn cuda_types_are_shared() {
        let _: CUstream = std::ptr::null_mut::<cuda_bindings::CUstream_st>();
        let cuda_status: cuda_bindings::CUresult = cuda_bindings::cudaError_enum_CUDA_SUCCESS;
        let status = CUfileError_t {
            err: CUfileOpError_CU_FILE_SUCCESS,
            cu_err: cuda_status,
        };
        assert_eq!(status.cu_err, cuda_bindings::cudaError_enum_CUDA_SUCCESS);
    }

    #[test]
    fn use_count_is_checked() {
        let _: unsafe fn() -> Result<std::os::raw::c_long, nv_loader::CallError> = cuFileUseCount;
    }

    #[test]
    fn void_functions_are_checked() {
        let _: unsafe fn(CUfileHandle_t) -> Result<(), nv_loader::CallError> =
            cuFileHandleDeregister;
        let _: unsafe fn(CUfileBatchHandle_t) -> Result<(), nv_loader::CallError> =
            cuFileBatchIODestroy;
    }

    #[test]
    fn return_policies_preserve_native_abi() {
        let _: unsafe extern "C" fn() -> CUfileError_t = cuFileDriverOpen;
    }

    #[test]
    #[ignore = "runtime: needs the Linux cuFile library; run with --ignored"]
    fn version_is_reported() {
        load().expect("cufile loads");
        let mut version = 0;
        // SAFETY: version is a valid, aligned output integer for the duration of the call.
        let status = unsafe { cuFileGetVersion(&mut version) };
        assert_eq!(status.err, CUfileOpError_CU_FILE_SUCCESS);
        assert!(version > 0, "library version was not reported");
    }
}
