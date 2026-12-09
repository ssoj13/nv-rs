//! Build script for `nv-kit`: optionally compiles the header-only NVTX v3 shim (`nvtx_shim.c`)
//! when `<nvtx3/nvToolsExt.h>` is present under the installed CUDA Toolkit.

use std::env;
use std::path::PathBuf;

fn find_cuda_nvtx_include(target_os: &str) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    for var in ["CUDA_PATH", "CUDA_HOME", "CUDA_ROOT"] {
        if let Ok(root) = env::var(var)
            && !root.is_empty()
        {
            candidates.push(PathBuf::from(root).join("include"));
        }
    }
    if target_os != "windows" {
        candidates.push(PathBuf::from("/usr/local/cuda/include"));
    }
    candidates
        .into_iter()
        .find(|p| p.join("nvtx3").join("nvToolsExt.h").is_file())
}

fn main() {
    println!("cargo::rustc-check-cfg=cfg(has_nvtx3)");
    println!("cargo::rerun-if-changed=nvtx_shim.c");
    println!("cargo::rerun-if-env-changed=CUDA_PATH");
    println!("cargo::rerun-if-env-changed=CUDA_HOME");
    println!("cargo::rerun-if-env-changed=CUDA_ROOT");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let Some(inc) = find_cuda_nvtx_include(&target_os) else {
        return;
    };
    println!(
        "cargo::rerun-if-changed={}",
        inc.join("nvtx3").join("nvToolsExt.h").display()
    );
    let mut build = cc::Build::new();
    build.file("nvtx_shim.c").include(&inc).warnings(false);
    match build.try_compile("nv_kit_nvtx") {
        Ok(()) => {
            if target_os == "linux" {
                println!("cargo::rustc-link-lib=dl");
            }
            println!("cargo::rustc-cfg=has_nvtx3");
        }
        Err(err) => {
            println!("cargo::warning=NVTX3 shim compile failed ({err}); using no-op markers");
        }
    }
}
