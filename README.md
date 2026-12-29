# nv-rs — Unified NVIDIA Stack for Rust & Python

*How trying to reach hardware RT cores from Rust turned into `nv-rs` — a 48-crate ecosystem for CUDA, OptiX, DLSS, Video Codec, Lean-verified PTX kernels, and zero-copy `wgpu` interop.*

![Full RTX Frame on One Shared GPU Spine](docs/slides/rtx-pipeline.webp)

It started as a weekend project. I wanted `render-rs` to be fast enough to be genuinely useful, so I sat down with my AI agents to figure out how to squeeze out more ray-tracing throughput. They took one look at the numbers and basically went: *"Shiver me timbers, matey, NVIDIA's hardware RT cores are the only way — anything else is a fool's voyage."* The catch? Those RT cores only speak OptiX, which lives firmly in C++/CUDA territory. From Rust, we didn't even have a boarding plank.

So I asked the obvious follow-up: *what would it actually take to bring OptiX to Rust properly?*

One wrapper wasn't going to cut it. A clean OptiX binding needs a solid CUDA foundation underneath it. Once you build that foundation, you realize that DLSS, hardware video encoding, math libraries, and graphics interop all run into the exact same problems: incompatible handles, brittle DLL discovery, and scattered FFI boilerplate.

But with AI agents in the crew, we fear no storm (or we're simply too stubborn to heed the warnings) — and so that weekend experiment grew into **`nv-rs`**: a modular Rust workspace of more than 40 crates, a `device` workspace for Rust GPU kernels, a `wgpu` interop layer, and a Python extension (`nv_rs`). With that foundation in place, I ported `render-rs` to OptiX, with `warpbro` next in line.

---

## What’s Inside the Stack

Instead of wrapping one API in isolation, `nv-rs` covers the full NVIDIA ecosystem under a single roof:

* **Ray Tracing & AI Upscaling:** OptiX 9, NGX (DLSS Super Resolution & Ray Reconstruction)
* **Math & Linear Algebra:** cuBLAS, cuFFT, cuSOLVER, cuSPARSE, cuRAND
* **AI & Compute:** cuDNN, NVRTC, NCCL
* **Imaging & Video:** NPP, nvJPEG, NVENC, NVDEC, Optical Flow (NVOFA)
* **Storage, Compression & Telemetry:** nvCOMP, cuFile, NVML, CUPTI, NVAPI
* **Graphics Interop, Shared Kit & Demo:** Zero-copy `CUDA ↔ wgpu` (Vulkan & DX12 external memory/semaphores + reusable `SharedFrameRing` via `nv-wgpu` and `nv-cuda-ext`), `nv-kit` (shared headless RTX utilities with Lean 4 formally verified `sm_75` PTX bloom spectrum and `Rgba8 -> NV12` video export kernels), umbrella facade crate `nv-rs` (opt-in features for all 23 safe wrapper crates), plus `nv-demo` — an interactive OptiX + `wgpu` + `egui` renderer where you can watch the RT cores work in real time.

```toml
# Single-crate entry point (opt in only to the SDKs you need):
nv-rs = { version = "0.1", features = ["optix", "cufft", "wgpu"] }
# Bundle shortcuts: "math", "media", "graphics", "telemetry", plus "kit"
```

---

## Why It’s Not Just Another `*-sys` Wrapper

Most Rust bindings to C/C++ GPU libraries stop at `bindgen` output. That works for a single library, but falls apart when you try to combine them in a real renderer or compute pipeline. Here is what `nv-rs` does differently:

![One Context & VRAM Spine Across 20+ NVIDIA SDKs](docs/slides/architecture-spine.svg)

### 1. One CUDA Context and Stream Across the Entire Stack
Standalone `*-sys` crates almost always define their own incompatible context and stream handles. In `nv-rs`, everything sits on top of `cuda-core` (from `NVIDIA/cuda-rust`) and `nv-cuda-ext`. Buffers and streams move between `nv-optix`, `nv-cublas`, `nv-enc`, and `nv-wgpu` without copies, unsafe handle transmutes, or type conflicts.

![Zero-Copy CUDA to wgpu Interop in VRAM](docs/slides/nv-wgpu-interop.svg)

### 2. Zero Proprietary Headers in the Repository
NVIDIA’s SDK headers stay where they belong — on your machine. At build time, `nv-bindgen` discovers your local SDKs (via `vcv-rs`), generates clean bindings, shims, and return policies into `OUT_DIR`, and falls back to prebuilt bindings if an SDK isn’t installed.

### 3. Deterministic Runtime Loading (No Panics on Missing DLLs)
On Windows especially, NVIDIA libraries are scattered across `System32`, the driver store, and the CUDA Toolkit. Instead of crashing at startup or panicking on a missing symbol, `nv-loader` searches candidate paths deterministically, caches the result, and returns typed errors when a driver or library isn’t available.

### 4. Strict `unsafe` Discipline
FFI is inherently unsafe, so the workspace enforces strict guardrails: `unsafe_op_in_unsafe_fn` and `clippy::undocumented_unsafe_blocks` are set to `deny`. Every `unsafe` block must carry a `// SAFETY:` invariant proof, and the safe wrapper crates handle validation, native status conversion, and resource lifetimes.

![Safety and C-ABI Invariants Across Rust and CUDA/OptiX](docs/slides/safety-invariants.svg)

### 5. Rust on the Device Side — Including Lean 4 Verified PTX
Writing GPU kernels shouldn’t force you back into C++ if you don’t want it to. `nv-rs` includes a dedicated `device/` workspace for compiling CUDA/OptiX device code in Rust via `cuda-oxide`, including `device/verified-kernels` — seven `nv-kit` compute kernels proven memory-safe and data-race-free in Lean 4 (`0 sorryAx`, all 37 bounds checks elided, `0 trap` instructions) whose portable `sm_75` PTX is embedded directly into `nv-kit::verified_ptx` and executed in both `FftBloomPass` and `VideoRecorder` (`Rgba8 -> NV12` with zero runtime NVRTC compilation and zero Lean build dependency for downstream users). Pushing Rust into OptiX device code also led to upstream fixes in `NVIDIA/cuda-rust` (PRs #1818–#1821).

![OptiX Kernels in Pure Rust via cuda-oxide and Python Extension nv_rs](docs/slides/device-rust-python.svg)

### 6. Built for Real Workflows
The repository ships with `xtask` tooling for coverage inventories (`cargo xtask coverage check`), prebuilt artifacts for both Windows and Linux (`x86_64-pc-windows-msvc` + `x86_64-unknown-linux-gnu`), crates.io topological publish verification (`cargo xtask publish-plan --check`, 48 crates in 5 waves), PEP 561 Python stubs, and runtime DLL deployment, alongside 8 runnable `examples/` (`nv-cublas/sgemm`, `nv-cufft/fft2d`, `nv-rtc/saxpy`, `nv-wgpu/wgpu_interop`, `nv-optix/optix_triangle`, `nv-ml/gpu_telemetry`, `nv-jpeg/roundtrip_jpeg`, `nv-enc/encode_h264`), Criterion regression benchmarking (`python bootstrap.py bm --quick --compare`), and a full Astro/Starlight documentation site. It runs on **Windows and Linux**, across both **`x86_64` and `aarch64`**.

📖 **Documentation:** [https://ssoj13.github.io/nv-rs/](https://ssoj13.github.io/nv-rs/)

---
## Provisioning SDKs (`bootstrap.py`)

`bootstrap.py` is stdlib-only Python 3; running it bare prints help and exits cleanly (`0`):

```bash
python bootstrap.py          # show all commands and examples
python bootstrap.py i deps   # Linux sys pkgs + public SDKs into .sdk/ + manual SDK setup guide
python bootstrap.py d sys -y # install Linux build/runtime packages only (apt/dnf/pacman)
python bootstrap.py d s      # inspect detected SDKs (env vars, .sdk/, NV_SDK_DIRS, system paths)
python bootstrap.py d dl     # download & unpack public SDKs into .sdk/
python bootstrap.py s        # toolchain, git HEAD, and SDK summary
```

Public SDKs (`nvcomp`, `nvapi`, `cudnn`, `ngx`, `optix` headers, Linux `vulkan`, Linux `nccl`) unpack straight into `.sdk/` (git-ignored). Portal-gated SDKs require a one-time install or download:

| SDK | `d dl` | Source | Env var or `.sdk/` layout |
|---|---|---|---|
| **CUDA Toolkit** (`13.x`) | Manual | [CUDA Downloads](https://developer.download.nvidia.com/compute/cuda/13.3.1/network_installers/cuda_13.3.1_windows_network.exe) | `CUDA_PATH` (default `/usr/local/cuda` or `%ProgramFiles%\NVIDIA GPU Computing Toolkit\CUDA\v13.x`) |
| **OptiX** (`9.x`) | Auto (`optix-dev`) / Installer | [OptiX SDK](https://developer.nvidia.com/rtx/ray-tracing/optix) | `OPTIX_ROOT` or `.sdk/optix` (`include/optix.h`) |
| **Vulkan SDK** | Auto (Linux) / Installer (Win) | [LunarG Win](https://sdk.lunarg.com/sdk/download/latest/windows/vulkan-sdk.exe) / [Linux](https://sdk.lunarg.com/sdk/download/latest/linux/vulkan-sdk.tar.xz) | `VULKAN_SDK` or `.sdk/vulkan` |
| **Video Codec SDK** (`nvenc`/`nvdec`) | Manual (login) | [Video Codec SDK](https://developer.nvidia.com/nvidia-video-codec-sdk/download) | `VIDEO_CODEC_SDK_ROOT` or `.sdk/videocodec/` (`Interface/nvEncodeAPI.h`, `Lib/`) |
| **Optical Flow SDK** (`nvofa`) | Manual (login) | [Optical Flow SDK](https://developer.nvidia.com/optical-flow-sdk) | `OPTICAL_FLOW_SDK_ROOT` or `.sdk/opticalflow/` (`NvOFInterface/nvOpticalFlowCommon.h`) |
| **nvCOMP** (`6.0+`) | Auto (`d dl`) | [nvCOMP redist](https://developer.download.nvidia.com/compute/nvcomp/redist/nvcomp/redistrib_6.0.0.json) | `NV_SDK_DIRS=.sdk` or `NVCOMP_ROOT` |
| **NVAPI** (Windows) | Auto (`d dl`) | [NVIDIA/nvapi](https://github.com/NVIDIA/nvapi) | `NV_SDK_DIRS=.sdk` or `NVAPI_ROOT` |
| **cuDNN** (`9.x`) | Auto (`d dl`) | [cuDNN redist](https://developer.download.nvidia.com/compute/cudnn/redist/cudnn/redistrib_9.28.1.json) | `NV_SDK_DIRS=.sdk` or `CUDNN_ROOT` |
| **NGX / DLSS** | Auto (`d dl`) / Streamline | [NVIDIA/DLSS](https://github.com/NVIDIA/DLSS) | `NV_SDK_DIRS=.sdk`, `NGX_SDK_ROOT`, or `C:\Program Files\NVIDIA\Streamline\external\ngx-sdk` |
| **NCCL** (Linux) | Auto / `apt` | [NVIDIA/nccl](https://github.com/NVIDIA/nccl) or `libnccl-dev` (`>= 2.31`) | `NCCL_ROOT` or `/usr/include/nccl.h` |

Point `NV_SDK_DIRS` at `.sdk` when building:

```powershell
$env:NV_SDK_DIRS = "$PWD\.sdk"
```

```bash
export NV_SDK_DIRS="$PWD/.sdk"
export LD_LIBRARY_PATH="/usr/local/cuda/lib64:/usr/lib/wsl/lib:${LD_LIBRARY_PATH:-}"
```

### Runtime DLL / SO Deployment & Prebuilt Bindings

- **Runtime discovery:** set `NV_DLL_DIRS` (`;` on Windows, `:` on Linux) or call `nv_loader::add_search_dir(...)` / `nv_rs.add_dll_directory(...)` to add custom plugin or app directories.
- **Staging redistributables:** `cargo xtask stage-dlls --out <dir>` collects detected Toolkit and SDK shared libraries into a distribution directory.
- **Prebuilt bindings fallback:** set `NV_RS_USE_PREBUILT=1` (and optionally `NV_RS_PREBUILT_DIR`) or stage artifacts via `cargo xtask prebuilt` to build without local SDK headers or `libclang`.

---

## Building & Verification

Host toolchain is pinned in `rust-toolchain.toml` (`1.99.1`), with `#![deny(clippy::all)]`, `#![deny(clippy::undocumented_unsafe_blocks)]`, and `#![deny(unsafe_op_in_unsafe_fn)]`:

```bash
python bootstrap.py c            # cargo fmt --all --check + clippy --workspace --all-targets -- -D warnings
python bootstrap.py t            # workspace tests (-d for debug, -p <crate> to scope, --gpu for #[ignore])
python bootstrap.py b            # workspace build (--release by default; -d for debug)
python bootstrap.py b -p nv-demo # build the full-stack nv-demo showcase
```

GPU integration tests are marked `#[ignore]` and run via `-- --ignored` (or `python bootstrap.py t --gpu`) on an NVIDIA GPU host.

> **Windows MSVC note (`cuda-bindings 0.5.1` on crates.io):** Every publishable `nv-*` crate declares pure crates.io `cuda-core = "0.5"` and `cuda-bindings = "0.5"`. Upstream `cuda-bindings 0.5.1` on crates.io omitted the Windows MSVC `positive_enums` fix that landed on `NVIDIA/cuda-rust` `main` (tracked in [NVIDIA/cuda-rust#2013](https://github.com/NVIDIA/cuda-rust/issues/2013)), which causes 15 `E0308` (`expected u32, found i32`) compile errors inside `cuda-core 0.5.1` on Windows (Linux builds cleanly). Until NVIDIA publishes `cuda-bindings 0.5.2+`, this workspace (and Windows downstream consumers) applies a temporary `[patch.crates-io]` pointing `cuda-core` and `cuda-bindings` to `https://github.com/NVIDIA/cuda-rust.git` (`branch = "main"`). Once `0.5.2+` ships, drop the two `[patch.crates-io]` lines with zero changes to `nv-*` crates.

---

## Interactive RTX Demo (`crates/nv-demo/`)

A self-contained, 100% open-source interactive OptiX 9 RTX showcase (`crates/nv-demo/`, binary `nv-demo`) with **zero private git dependencies** (using only `nv-rs` workspace crates, public upstream `NVIDIA/cuda-rust`, and crates.io packages):

![nv-demo Interactive OptiX 9 Showcase and Telemetry](docs/slides/nv-demo-showcase.webp)

- **Classic Procedural OptiX 9 Stage**: Hero analytical SDF fractals (**Mandelbulb**, **Mandelbox**, **KIFS Octahedron** with full TRS transform, spin, and iteration/power/scale controls), scratched metal stage floor (`TriangleMesh` with `random_vertex_access: true`), orbiting dielectric glass satellites, emissive neon accent ring, and dual-GAS **Opacity Micro-Map** (`Off | OMM | Any-Hit`) sculpted periodic bicubic **NURBS hyperboloid astral rain veil** (analytical $C^2$ normals, 32-phase live `Accel::refit_triangles`).
- **RT, Tensor & CUDA Compute Pipeline**: **Shader Execution Reordering (SER)** (`optixTraverse` / `optixReorder` / `optixInvoke`), **OptiX AI Denoiser**, **NGX DLSS Super Resolution & Ray Reconstruction (DLSS SR/RR)** (optional `ngx` feature with graceful fallback when DLSS DLLs are absent), **`nv-rtc`** live `.cu` → PTX shader hot-reload, and **`nv-cufft`** 2D optical diffraction bloom.
- **Zero-Copy Presentation, Capture & Telemetry**: zero-copy **`nv-wgpu`** CUDA ↔ Vulkan presentation (with panic-free `InteropContext::wait_submission` and `DeviceLost` tracking), **`nv-enc`** MP4 and **`nv-jpeg`/PNG** still export, compact `egui` control panel with a built-in `glam` orbit/free-fly camera, and live **`nv-ml` / `nv-cupti` / `GpuPassProfiler` / `NVTX3`** hardware telemetry.

> The full analytical pure-CSG world renderer, crowd/traffic/ocean simulator, Flight Lab/Player, 16-channel `.exv` recorder, and desktop studio live in the unified companion repository **`csg-rs`** (`csg-render-optix` headless library + `csg-studio` app + `csg-flight-nav` bridge) so `nv-rs` remains cleanly open-source with zero private git dependencies.

```powershell
$env:NV_SDK_DIRS = "$PWD\.sdk"   # or set OPTIX_ROOT / CUDA_PATH / NGX_SDK_ROOT
python bootstrap.py b -p nv-demo
cargo run -p nv-demo --release
```

---

## Conventions & Governance

- **Author**: Alex Khalyavin <joss13@gmail.com>
- **License**: Apache-2.0.
- **NGX / DLSS Notice**: `nv-ngx-sys` and `nv-ngx` only bind the SDK. Applications that redistribute NVIDIA DLSS DLLs (`nvngx_dlss*.dll`) remain responsible for NVIDIA RTX SDK licence compliance and pre-release notification.
- **Contributing**: See [CONTRIBUTING.md](CONTRIBUTING.md) for DCO sign-off (`git commit -s`), CLA requirements, and Windows/WSL2 verification gates.
- **Security**: See [SECURITY.md](SECURITY.md) for private vulnerability reporting.
