//! Build-time PTX precompilation and NGX DLL staging for `nv-demo`.
//!
//! **What.** Compiles `shaders/raytracer.cu` and `shaders/tonemap.cu` to `$OUT_DIR/*.ptx` via
//! `nvcc` when CUDA + OptiX headers are available, and stages `nvngx_dlss.dll` / `nvngx_dlssd.dll`
//! alongside the binary when present in `NGX_SDK_ROOT` or `../../.sdk/ngx`.
//! **Why.** Allows `nv-demo` binaries to start cleanly without runtime `<optix.h>` or NVRTC while
//! still supporting live NVRTC shader hot-reload (`F5`) when headers are available.
//! **How.** Calls `nv_loader::optix_sdk::include_dir()` so build-time `nvcc` and runtime NVRTC
//! always target the same SDK version. NVTX3 shim compilation lives in `nv-kit/build.rs`.
//! **Used by** Cargo build script for `nv-demo`.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

/// `nvcc` from `CUDA_PATH` / `CUDA_HOME` / `CUDA_ROOT`, else from `PATH`; `None` when absent.
fn find_nvcc() -> Option<PathBuf> {
    let exe = if cfg!(windows) { "nvcc.exe" } else { "nvcc" };
    for var in ["CUDA_PATH", "CUDA_HOME", "CUDA_ROOT"] {
        if let Ok(root) = env::var(var)
            && !root.is_empty()
        {
            let p = PathBuf::from(root).join("bin").join(exe);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|dir| dir.join(exe))
        .find(|p| p.is_file())
}

fn compile_ptx(
    nvcc: &Path,
    src: &Path,
    out: &Path,
    extra_incs: &[&Path],
    strict_f32: bool,
) -> Result<(), String> {
    let mut cmd = Command::new(nvcc);
    cmd.arg("--ptx").arg("-arch=compute_75").arg("-std=c++17");
    if strict_f32 {
        cmd.arg("--ftz=false")
            .arg("--prec-div=true")
            .arg("--prec-sqrt=true")
            .arg("--fmad=false");
    } else {
        cmd.arg("--use_fast_math");
    }
    for inc in extra_incs {
        cmd.arg("-I").arg(inc);
    }
    if cfg!(windows)
        && let Ok(compiler) = cc::Build::new().try_get_compiler()
    {
        cmd.arg("-allow-unsupported-compiler")
            .arg("-Xcompiler")
            .arg("/D_ALLOW_COMPILER_AND_STL_VERSION_MISMATCH");
        if let Some(dir) = compiler.path().parent() {
            cmd.arg("-ccbin").arg(dir);
        }
        for (k, v) in compiler.get_envs() {
            cmd.env(k, v);
        }
    }
    cmd.arg("-o").arg(out).arg(src);

    let output = cmd
        .output()
        .map_err(|e| format!("failed to run {}: {e}", nvcc.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).replace(['\r', '\n'], " ");
        let stdout = String::from_utf8_lossy(&output.stdout).replace(['\r', '\n'], " ");
        return Err(format!(
            "nvcc failed for {} ({}): {stdout} {stderr}",
            src.display(),
            output.status
        ));
    }
    Ok(())
}

fn stage_dlss_runtime(out_dir: &Path) {
    println!("cargo:rerun-if-env-changed=NGX_SDK_ROOT");
    let local_sdk = Path::new("../../.sdk/ngx");
    if local_sdk.is_dir() {
        println!("cargo:rerun-if-changed={}", local_sdk.display());
    }
    let ngx_root = env::var_os("NGX_SDK_ROOT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| local_sdk.is_dir().then(|| local_sdk.to_path_buf()));
    let Some(ngx_root) = ngx_root else {
        return;
    };
    let Some(target_dir) = out_dir.ancestors().nth(3) else {
        return;
    };
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "windows" {
        let rel_dir = ngx_root.join("lib/Windows_x86_64/rel");
        for dll in ["nvngx_dlss.dll", "nvngx_dlssd.dll"] {
            let src = rel_dir.join(dll);
            if src.is_file() {
                println!("cargo:rerun-if-changed={}", src.display());
                stage_if_changed(&src, &target_dir.join(dll));
            }
        }
    } else if target_os == "linux" {
        let rel_dir = ngx_root.join("lib/Linux_x86_64/rel");
        if let Ok(entries) = std::fs::read_dir(&rel_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if name_str.starts_with("libnvidia-ngx-dlss.so")
                    || name_str.starts_with("libnvidia-ngx-dlssd.so")
                {
                    let src = entry.path();
                    println!("cargo:rerun-if-changed={}", src.display());
                    stage_if_changed(&src, &target_dir.join(&name));
                }
            }
        }
    }
}

/// Copies `src` over `dst` when `dst` is missing, differs in size, or is older.
fn stage_if_changed(src: &Path, dst: &Path) {
    let up_to_date = match (std::fs::metadata(src), std::fs::metadata(dst)) {
        (Ok(s), Ok(d)) => {
            s.len() == d.len()
                && matches!((s.modified(), d.modified()), (Ok(sm), Ok(dm)) if dm >= sm)
        }
        _ => false,
    };
    if up_to_date {
        return;
    }
    if let Err(err) = std::fs::copy(src, dst) {
        println!(
            "cargo:warning=failed to stage {} -> {}: {err}",
            src.display(),
            dst.display()
        );
    }
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(has_embedded_ptx)");
    println!("cargo:rerun-if-changed=shaders/raytracer.cu");
    println!("cargo:rerun-if-changed=shaders/tonemap.cu");
    println!("cargo:rerun-if-env-changed=OPTIX_ROOT");
    println!("cargo:rerun-if-env-changed=ProgramData");
    println!("cargo:rerun-if-env-changed=CUDA_PATH");
    println!("cargo:rerun-if-env-changed=CUDA_HOME");
    println!("cargo:rerun-if-env-changed=CUDA_ROOT");
    println!("cargo:rerun-if-env-changed=NV_DEMO_STRICT_F32");
    let strict_f32 = env::var("NV_DEMO_STRICT_F32").is_ok_and(|v| v == "1");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    stage_dlss_runtime(&out_dir);
    let Some(nvcc) = find_nvcc() else {
        println!("cargo:warning=nvcc not found; nv-demo shaders will be compiled at runtime by NVRTC");
        return;
    };
    let optix_inc = match nv_loader::optix_sdk::include_dir() {
        Ok(inc) => inc,
        Err(err) => {
            println!(
                "cargo:warning={err}; nv-demo shaders will be compiled at runtime by NVRTC"
            );
            return;
        }
    };

    println!(
        "cargo:rerun-if-changed={}",
        optix_inc.join("optix.h").display()
    );

    let rt_out = out_dir.join("raytracer.ptx");
    let tm_out = out_dir.join("tonemap.ptx");
    if let Err(err) = compile_ptx(
        &nvcc,
        Path::new("shaders/raytracer.cu"),
        &rt_out,
        &[optix_inc.as_path()],
        strict_f32,
    ) {
        println!("cargo:warning={err}");
        return;
    }
    if let Err(err) = compile_ptx(
        &nvcc,
        Path::new("shaders/tonemap.cu"),
        &tm_out,
        &[],
        false,
    ) {
        println!("cargo:warning={err}");
        return;
    }

    println!("cargo:rustc-cfg=has_embedded_ptx");
}
