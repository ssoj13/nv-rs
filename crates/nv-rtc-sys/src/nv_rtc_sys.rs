//! Raw nvrtc bindings: types, constants and one panic-free `extern "C"` shim per entry point.
//!
//! **What.** Generated at build time by `nv-bindgen` from the installed CUDA Toolkit
//! (nvrtc.h; headers are never committed). Each shim loads the toolkit's
//! library on first use through `nv-loader` and returns `nvrtcResult_NVRTC_ERROR_INTERNAL_ERROR` when it is absent or
//! `nvrtcResult_NVRTC_ERROR_INTERNAL_ERROR` when a symbol is missing — never a panic. NVRTC has no dedicated not-loaded or missing-symbol codes, so both report INTERNAL_ERROR; use load() to tell them apart.
//! **Used by** a future safe `nvrtc` crate; call [`load`] for a diagnosable load error.

use nv_loader::Rejection;

nv_loader::exports_sys! {
    lib: "nvrtc",
    api: NvrtcApi,
    loader: nvrtc_api,
    dll: nv_loader::catalog::NVRTC.spec,
    version: runtime_version,
}

/// Minimum NVRTC major version accepted (`nvrtc.h` exports no compile-time version constant).
const MIN_NVRTC_MAJOR: u32 = 11;

/// Verifies `nvrtcVersion` resolves, succeeds, and reports at least [`MIN_NVRTC_MAJOR`].
fn runtime_version(lib: &api::NvrtcApi) -> Result<(), Rejection> {
    let get = *lib
        .nvrtcVersion
        .as_ref()
        .map_err(|e| format!("nvrtcVersion is unavailable: {e}"))?;
    let (mut major, mut minor) = (0, 0);
    // SAFETY: `nvrtcVersion(int*, int*)` (`nvrtc.h`) needs no program handle or initialisation
    // and writes two `int`s through the valid, exclusive pointers.
    let status = unsafe { get(&mut major, &mut minor) };
    nv_loader::check_major_version_query(
        "nvrtcVersion",
        MIN_NVRTC_MAJOR,
        status,
        nvrtcResult_NVRTC_SUCCESS,
        major,
    )?;
    if minor < 0 {
        return Err(format!("nvrtcVersion reported invalid minor version {minor}").into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_lists_the_core_entry_points() {
        for f in [
            "nvrtcCreateProgram",
            "nvrtcCompileProgram",
            "nvrtcGetPTX",
            "nvrtcVersion",
        ] {
            assert!(
                INVENTORY.contains(&format!("\"{f}\"")),
                "{f} missing from the inventory"
            );
        }
    }

    #[test]
    #[ignore = "GPU: needs the CUDA toolkit DLLs; run with --ignored"]
    fn library_loads() {
        load().expect("nvrtc loads");
    }
}
