//! Generates NCCL's Linux host C API and layouts from the installed SDK.
//!
//! Explicit input headers keep coverage hashes and rebuild triggers tied to all public
//! declarations. CUDA device implementations remain in NCCL's device library.
//!
//! Policy: on Linux targets, `prebuilt/x86_64-unknown-linux-gnu/` is used when
//! `NV_RS_USE_PREBUILT=1` is set or when the local NCCL SDK is absent (`Error::SdkNotFound`), and
//! its recorded inventory decides `cfg(nccl_has_device)`. Other targets build nothing. A cross
//! build (for example a Linux target from Windows) names the SDK roots explicitly with
//! `NCCL_ROOT` and `CUDA_PATH`, and supplies its sysroot through `BINDGEN_EXTRA_CLANG_ARGS_<target>`.
use nv_bindgen::{Kind, LibSpec, ReturnPolicy, Sdk, Shape};

const SPEC: LibSpec = LibSpec {
    name: "nccl",
    headers: &[
        "nccl.h",
        "nccl_device/core.h",
        "nccl_device/coop.h",
        "nccl_device/utility.h",
        "nccl_device/comm.h",
        "nccl_device/net_device.h",
        "nccl_device/impl/core__types.h",
        "nccl_device/impl/comm__types.h",
        "nccl_device/impl/ll_a2a__types.h",
        "nccl_device/ll_a2a.h",
        "nccl_device/impl/lsa_barrier__types.h",
        "nccl_device/lsa_barrier.h",
        "nccl_device/impl/gin_barrier__types.h",
        "nccl_device/gin_barrier.h",
        "nccl_device/impl/gin__types.h",
        "nccl_device/gin.h",
        "nccl_device/gin/gin_device_common.h",
        "nccl_device/gin/gin_device_host_common.h",
        "nccl_device/impl/cft_barrier__types.h",
        "nccl_device/cft_barrier.h",
        "nccl_device/impl/cft__types.h",
        "nccl_device/cft.h",
    ],
    sdks: &[Sdk::Nv(Kind::Nccl), Sdk::CudaToolkit],
    allow_fn: &["^nccl.*", "^pnccl.*"],
    allow_type: &["^nccl.*"],
    allow_var: &["^NCCL_.*", "^nccl.*"],
    reuse_cuda_types: &["CUstream_st", "CUmemLocationType", "CUmemLocationType_enum"],
    positive_enums: &["ncclResult_t"],
    clang_args: &["-DNCCL_OS_LINUX=1"],
    opaque_types: &[],
    shape: Shape::Exports {
        api_type: "NcclApi",
        loader_fn: "nccl_api",
        returns: &[ReturnPolicy {
            types: &["ncclResult_t"],
            not_loaded: "ncclResult_t_ncclSystemError",
            missing_symbol: "ncclResult_t_ncclSystemError",
        }],
    },
};

/// The device API header NCCL >= 2.28 ships; its presence, not an error message, decides.
const DEVICE_MARKER: &str = "nccl_device/core.h";

fn main() {
    if let Err(error) = run() {
        println!("cargo::error={error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), nv_bindgen::Error> {
    if nv_bindgen::target_os(SPEC.name)? != "linux" {
        return Ok(());
    }
    println!("cargo::rustc-check-cfg=cfg(nccl_has_device)");
    println!("cargo::rerun-if-env-changed=NV_RS_USE_PREBUILT");
    println!("cargo::rerun-if-env-changed=NCCL_ROOT");
    println!("cargo::rerun-if-env-changed=NCCL_PATH");
    println!("cargo::rerun-if-env-changed=NV_SDK_DIRS");
    // When prebuilt bindings are explicitly requested or the local NCCL SDK is absent,
    // delegate straight to `nv_bindgen::generate` so committed prebuilt bindings load cleanly
    // and their recorded inventory decides `cfg(nccl_has_device)`.
    let use_prebuilt = std::env::var_os("NV_RS_USE_PREBUILT")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let has_device = if use_prebuilt {
        let inv = nv_bindgen::generate(&SPEC)?;
        inv.headers.iter().any(|h| h.name == DEVICE_MARKER)
    } else {
        match nv_bindgen::has_header(&SPEC, DEVICE_MARKER) {
            Ok(true) => {
                // Device headers present: any failure to bind them is a real error, never a downgrade.
                nv_bindgen::generate(&SPEC)?;
                true
            }
            Ok(false) => {
                // NCCL < 2.28 (e.g. distro packages) ships only `nccl.h`.
                println!(
                    "cargo::warning=NCCL without {DEVICE_MARKER} (older than 2.28): binding the host API only; the device API and its tests are compiled out"
                );
                nv_bindgen::generate(&LibSpec {
                    headers: &["nccl.h"],
                    ..SPEC
                })?;
                false
            }
            Err(nv_bindgen::Error::SdkNotFound { .. }) => {
                let inv = nv_bindgen::generate(&SPEC)?;
                inv.headers.iter().any(|h| h.name == DEVICE_MARKER)
            }
            Err(err) => return Err(err),
        }
    };
    if has_device {
        println!("cargo::rustc-cfg=nccl_has_device");
    }
    Ok(())
}
