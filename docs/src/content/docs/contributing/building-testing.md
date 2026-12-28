---
title: Building & Testing
description: Toolchain pin, build and test commands, xtask coverage, workspace lints, cargo-deny policy, and security reporting for nv-rs.
sidebar:
  order: 1
---

`nv-rs` pins its host toolchain, treats compiler and Clippy warnings as errors, and enforces strict `unsafe` hygiene and dependency licensing across the workspace.

## Pinned Rust Toolchain

The host workspace toolchain is pinned in `rust-toolchain.toml`:

- **Channel**: `1.99.1`
- **Components**: `rustfmt`, `clippy`
- **Profile**: `minimal`
- **Edition & Resolver** (`Cargo.toml`): Rust `2024`, resolver `"3"`, `Apache-2.0` license

Device crates under `device/` (`exclude = ["spikes", "device", "python"]` in `Cargo.toml`) form a separate workspace pinned in `device/rust-toolchain.toml` (`1.99.1` with `rust-src`, `rustc-dev`, and `llvm-tools` for `cuda-oxide`), and `python/nv-py` is built via `maturin`.

## Building & Verification Commands

You can run checks through `bootstrap.py` (stdlib-only Python 3) or invoke Cargo directly with `+1.99.1`.

### Via `bootstrap.py`

```bash
python bootstrap.py c                    # cargo fmt --all --check + clippy --workspace --all-targets -- -D warnings
python bootstrap.py t                    # workspace tests (-d for debug, -p <crate> to scope, --gpu for #[ignore])
python bootstrap.py b                    # workspace build (--release by default; -d for debug)
python bootstrap.py bm --quick --compare # Criterion hot_paths benchmarks vs benches/baseline.json
```

### Direct Cargo Commands

```bash
cargo +1.99.1 fmt --all --check
cargo +1.99.1 clippy --workspace --all-targets -- -D warnings
cargo +1.99.1 test --workspace --lib
```

### GPU & Cross-Platform Verification

- **CI workflow** (`.github/workflows/ci.yml`): Runs on every push to `main` and pull request — `check (ubuntu-latest / windows-latest)` (`cargo fmt --all -- --check`, `clippy`, `test` on SDK-free core crates, `cargo run -p xtask -- publish-plan --check`, `cargo run -p xtask -- coverage check`, and Python stub sync via `test_stub_sync.py`), `workspace (windows-latest / ubuntu-26.04)` (full workspace `clippy`, `nv-rs --all-features` `clippy`, `python/nv-py` `clippy`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`, and `test` with `NV_RS_USE_PREBUILT=1` + pinned Vulkan/CUDA/OptiX/DLSS headers), `device build (cargo oxide)` on `ubuntu-26.04` (PTX build + `device/` workspace `clippy` against public `NVIDIA/cuda-rust`), and `cargo deny` (`advisories`, `bans`, `licenses`, `sources`). `.github/workflows/release.yml` builds portable `nv-demo` bundles and `abi3-py311` Python wheels (`maturin`) for Windows and Linux; documentation deploys automatically via `.github/workflows/pages.yml`.
- **GPU integration tests & examples**: Tests requiring a physical NVIDIA GPU or runtime driver are marked `#[ignore]`. Run them serialized on a GPU-equipped host via `python bootstrap.py t --gpu` or `cargo +1.99.1 test -- --ignored --test-threads=1`. Key wrappers include 8 runnable examples (`nv-cublas/sgemm`, `nv-cufft/fft2d`, `nv-rtc/saxpy`, `nv-wgpu/wgpu_interop`, `nv-optix/optix_triangle`, `nv-ml/gpu_telemetry`, `nv-jpeg/roundtrip_jpeg`, `nv-enc/encode_h264`).
- **WSL2 / Linux verification**: When modifying Linux-targeted crates (`nv-nccl`, `nv-cufile`, `nv-loader`, `nv-bindgen`, `nv-wgpu`, `nv-ngx`), run `fmt`, `clippy --workspace --all-targets -- -D warnings`, and `test --workspace --lib` inside WSL2 or native Linux in addition to Windows.

:::note[Windows MSVC & `cuda-bindings 0.5.1` on crates.io]
All 48 publishable `nv-*` crates (including the `nv-rs` umbrella crate) declare pure crates.io `cuda-core = "0.5"`, `cuda-bindings = "0.5"`, and `gpu-info-rs = "0.1.6"`. On **Linux**, `cuda-bindings 0.5.1` builds cleanly directly from crates.io. On **Windows MSVC**, `cuda-bindings 0.5.1` omitted the `positive_enums` fix that landed on `NVIDIA/cuda-rust` `main` ([NVIDIA/cuda-rust#2013](https://github.com/NVIDIA/cuda-rust/issues/2013)), causing 15 `E0308` (`expected u32, found i32`) compile errors inside `cuda-core 0.5.1`. Until NVIDIA publishes `cuda-bindings 0.5.2+`, root `Cargo.toml`, `python/nv-py/Cargo.toml`, and `device/Cargo.toml` (and any Windows downstream workspace consuming `nv-*` from crates.io) carry this temporary patch:

```toml
[patch.crates-io]
cuda-core = { git = "https://github.com/NVIDIA/cuda-rust.git", branch = "main" }
cuda-bindings = { git = "https://github.com/NVIDIA/cuda-rust.git", branch = "main" }
```

Once `cuda-bindings 0.5.2+` is published with the MSVC fix, remove those two lines — no changes are needed in any `nv-*` crate.
:::

## Crates.io Publish Readiness (`cargo xtask publish-plan`)

`xtask` validates crates.io metadata, absence of git dependencies, and deterministic topological publish waves across all 48 publishable `nv-*` crates (without calling `cargo publish`):

```bash
cargo xtask publish-plan          # print 5 topological waves and readiness summary
cargo xtask publish-plan --check  # fail non-zero on any metadata, git-dep, or cycle violation
cargo xtask publish-plan --json   # machine-readable wave plan
```

## Coverage Tracking (`cargo xtask coverage`)

`xtask` manages symbol coverage tracking across all wrapped NVIDIA libraries:

```bash
cargo xtask coverage collect
cargo xtask coverage generate
cargo xtask coverage check
```

`COVERAGE.md` is generated by `cargo xtask coverage generate` from `coverage/` and must not be edited by hand. It reports per-library counts for **bound** (present in the generated inventory), **wrapped** (referenced by a safe wrapper), and **tested-on-gpu** (backed by a passing GPU test record).

## Staging Runtime DLLs (`cargo xtask stage-dlls`)

`xtask` collects the NVIDIA runtime libraries of `nv_loader::catalog::ALL` (the single DLL list shared with the sys crates and `nv-loader::diag`), found via `nv_loader::candidates`, into a staging directory for application bundles or wheels. Each catalog entry also ships its companion files (cuDNN sub-libraries, NVRTC builtins, `nvJitLink` for cuSOLVER / cuSPARSE, `nvngx_dlssd` is its own entry `dlssd`):

```bash
cargo xtask stage-dlls --out <dir> [--libs <csv>] [--include-driver] [--dry-run]
```

- `--out <dir>`: Target directory to copy discovered libraries into.
- `--libs <csv>`: Comma-separated subset of library names to stage (defaults to all redistributable `Group::Toolkit` and `Group::Sdk` libraries).
- `--include-driver`: Also include `Group::Driver` and `Group::DriverStore` libraries.
- `--dry-run`: Print planned copies without writing files. Existing destination files with matching size and modification time are skipped.
- A library named in `--libs` that is not found, or a missing required companion, fails the command with a non-zero exit naming the library.

## Workspace Lints

`Cargo.toml` configures strict workspace-wide lints:

```toml
[workspace.lints.rust]
unsafe_op_in_unsafe_fn = "deny"
missing_docs = "warn"

[workspace.lints.clippy]
all = { level = "deny", priority = -1 }
undocumented_unsafe_blocks = "deny"
```

Per `CONTRIBUTING.md`:

- Every `unsafe` block requires a `// SAFETY:` comment explaining the upheld invariants.
- Avoid `#[allow(...)]` suppressions; prefer safe wrappers.
- Explicit backend or feature requests must return typed errors rather than silently downgrading.

## Dependency & License Policy (`deny.toml`)

Run `cargo deny check` before opening a pull request. `deny.toml` enforces:

- **Advisories** (`version = 2`): `ignore = []` (no ignored advisories).
- **Licenses** (`version = 2`, `confidence-threshold = 0.8`): allows `Apache-2.0`, `MIT`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Zlib`, and `Unicode-3.0`.
- **Bans**: `multiple-versions = "warn"`, `wildcards = "allow"`, `highlight = "all"`.
- **Sources**: `unknown-registry = "warn"`, `unknown-git = "deny"`, allowing ONLY `https://github.com/rust-lang/crates.io-index` and public `https://github.com/NVIDIA/cuda-rust.git` (zero private git dependencies).

## Contributing & Security

- **DCO & CLA** (`CONTRIBUTING.md`): Every commit must include a Developer Certificate of Origin sign-off (`git commit -s -m "..."`), appending `Signed-off-by: Name <email>`. External contributors may also be asked to complete the NVIDIA CLA during PR review. Never commit proprietary NVIDIA headers, redistributable binaries, or generated files outside the permitted build/prebuilt workflow.
- **Security Policy** (`SECURITY.md`): Do **not** report security vulnerabilities through public GitHub issues, discussions, or pull requests. Report privately to the NVIDIA Product Security Incident Response Team (PSIRT) at [psirt@nvidia.com](mailto:psirt@nvidia.com) or via [NVIDIA Product Security](https://www.nvidia.com/en-us/security/) (or GitHub Private Vulnerability Reporting if enabled). Unsoundness in safe Rust APIs is treated as a security bug.
