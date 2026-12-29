#!/usr/bin/env python3
"""
bootstrap.py - Unified build/test/check/deps/xtask script for nv-rs.

Cross-platform, Python 3, standard library only.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import platform
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import time
import urllib.error
import urllib.request
import zipfile
from dataclasses import dataclass
from pathlib import Path

if hasattr(sys.stdout, "reconfigure"):
    try:
        sys.stdout.reconfigure(line_buffering=True, encoding="utf-8", errors="replace")
    except Exception:
        pass
if hasattr(sys.stderr, "reconfigure"):
    try:
        sys.stderr.reconfigure(line_buffering=True, encoding="utf-8", errors="replace")
    except Exception:
        pass

ROOT_DIR = Path(__file__).parent.resolve()
DEFAULT_SDK_DIR = ROOT_DIR / ".sdk"
DEFAULT_BENCH_BASELINE = ROOT_DIR / "benches" / "baseline.json"
BENCH_PACKAGES = ("nv-loader", "nv-cuda-ext", "nv-kit")
# Single CUDA Toolkit version used for the manual-install hint below. The CI install steps in
# `.github/actions/setup-cuda/action.yml` carry their own `CUDA_VERSION` env; keep the two in step.
CUDA_VERSION = "13.3.1"
# Written last into every SDK directory this script installs. It marks the directory as complete
# and as script-owned (`clean --sdk` removes only owned directories unless `--include-manual`).
SDK_COMPLETE_MARKER = ".nv-rs-sdk-complete"
IS_WINDOWS = platform.system() == "Windows"
IS_MACOS = platform.system() == "Darwin"
IS_LINUX = platform.system() == "Linux"

HELP_TEXT = """\
nv-rs bootstrap.py - Unified workspace build, test, check, xtask, and SDK helper

COMMANDS (short or long):
    b,  build [opts] [-- <cargo_args>]
        Build workspace (--release by default; -d/--debug for dev; -p/--package repeatable).
    t,  test  [opts] [-- <test_args>]
        Run workspace tests (--release by default; -d/--debug; -n/--nocapture;
        -p/--package repeatable; --gpu for #[ignore] GPU tests).
    c,  check [opts]
        Run `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
        and `cargo run -p xtask -- py-stubs check`.
    bm, bench [opts] [-- <criterion_args>]
        Run Criterion `hot_paths` benchmarks (`nv-loader`, `nv-cuda-ext`, `nv-kit`) with
        optional `--save-baseline [path]`, `--compare [path]`, `--threshold <pct>`, and `--quick`.
    s,  status
        Show Rust toolchain, git status, and detected NVIDIA SDK summary.
    cl, clean [opts]
        Run `cargo clean` (-p/--package optional; --sdk removes SDKs installed by `deps dl`
        plus download/staging leftovers; --sdk --include-manual also removes manual SDKs).
    x,  xtask <args...>
        Forward arguments to `cargo xtask <args...>` (e.g. `coverage check`, `coverage optix`).
    d,  deps [all|s|dl|sys] [opts]
        Manage native SDK & system dependencies:
          d,     deps [all] [opts]   Install Linux system packages, download public SDKs,
                                     and print step-by-step setup guides for manual SDKs.
          d s,   deps status         Inspect detected SDKs and NV_SDK_DIRS.
          d dl,  deps dl [opts]      Download/extract public SDKs into .sdk (or --dir).
          d sys, deps sys [opts]     Install Linux system build/runtime packages (apt/dnf/pacman).
    i,  install [-d|--debug] [--] [cargo install opts...]
        Install `nv-demo` into Cargo bin (`cargo install --path crates/nv-demo --force`).
    py  <dev|build|test|stubs> [opts]
        Build and test the Python API (`python/nv-py`) via `maturin` and `pytest`:
          py dev   [--release]       Editable install into active Python env (`maturin develop`).
          py build [--release]       Build abi3 wheel (`maturin build`).
          py test  [--release]       Run `py dev` + `pytest` on `python/nv-py/tests`.
          py stubs [--toolchain tc]  Verify Python stubs via `cargo run -p xtask -- py-stubs check`.
    h,  help
        Print this help screen and exit 0.

GLOBAL OPTIONS:
    -d, --debug              Use debug profile instead of release (for build/test/check).
    -p, --package <crate>    Scope build/test/check/clean to specific crate(s) (repeatable).
    --toolchain <tc>         Override cargo +<toolchain> (default: rust-toolchain.toml).
    -h, --help               Show this help screen.

DEPS DL OPTIONS:
    --dir <path>             Target SDK root (default: <repo>/.sdk).
    --only <sdk>             Filter to specific SDK(s), comma-separated or repeatable.
    --dry-run                Show what would be downloaded/extracted or skipped.
    --force                  Re-download/re-extract even if already present.
    --allow-manual           Skip auth-gated SDKs with notice instead of failing.
    Public SDKs are pinned (git commit or archive SHA-256); a mismatch or a missing pin fails.
    Each SDK is staged in <sdk>.partial and renamed into place only when complete.

DEPS ALL / SYS OPTIONS:
    -y, --yes                Non-interactive install (pass -y/--noconfirm to package manager).
    --nccl                   Also install system libnccl-dev (Linux apt).
    --dry-run                Preview package manager commands and SDK downloads.
    --dir <path>             Target SDK root for `deps` (default: <repo>/.sdk).
    --only <sdk>             Filter SDKs for `deps`, comma-separated or repeatable.
    --force                  Re-download/re-extract public SDKs during `deps`.

EXAMPLES:
    python bootstrap.py                          Print this help screen
    python bootstrap.py b                        Build workspace (release)
    python bootstrap.py b -d -p nv-enc -p nv-dec Build specific crates in debug mode
    python bootstrap.py t -p nv-optix -- --lib   Run nv-optix unit tests
    python bootstrap.py t --gpu -p nv-rtc        Run GPU #[ignore] tests for nv-rtc
    python bootstrap.py c                        Run fmt --check + clippy -D warnings + py-stubs check
    python bootstrap.py bm --quick --compare     Run quick hot_paths benchmarks & compare against benches/baseline.json
    python bootstrap.py bm --save-baseline       Run hot_paths benchmarks & save benches/baseline.json
    python bootstrap.py x coverage check         Run cargo xtask coverage check
    python bootstrap.py d s                      Inspect detected SDKs & NV_SDK_DIRS
    python bootstrap.py d dl --dry-run           Preview public SDK downloads
    python bootstrap.py d dl --only optix,nvcomp --allow-manual
    python bootstrap.py i                        Install `nv-demo` (`cargo install --path crates/nv-demo --force`)
    python bootstrap.py d                        Install Linux sys pkgs + public SDKs + manual guide
    python bootstrap.py d --dry-run              Preview full dependency provisioning
    python bootstrap.py d sys -y --nccl          Install Linux build/runtime deps + libnccl-dev
    python bootstrap.py py test                  Build Python bindings (`maturin`) & run pytest
    python bootstrap.py py stubs                 Verify Python stubs (`xtask py-stubs check`)
"""


class C:
    RST = "\033[0m"
    RED = "\033[91m"
    GRN = "\033[92m"
    YLW = "\033[93m"
    CYN = "\033[96m"
    WHT = "\033[97m"
    DIM = "\033[90m"

    @classmethod
    def init(cls) -> None:
        if IS_WINDOWS:
            os.system("")


def fmt_time(ms: float) -> str:
    if ms < 1000:
        return f"{ms:.0f}ms"
    if ms < 60_000:
        return f"{ms / 1000:.1f}s"
    return f"{int(ms // 60_000)}m{(ms % 60_000) / 1000:.0f}s"


def header(text: str) -> None:
    line = "=" * 64
    print(f"\n{C.CYN}{line}\n{text}\n{line}{C.RST}")


def step(text: str) -> None:
    print(f"  {C.WHT}{text}{C.RST}")


def ok(text: str) -> None:
    print(f"  {C.GRN}[OK] {text}{C.RST}")


def warn(text: str) -> None:
    print(f"  {C.YLW}[WARN] {text}{C.RST}")


def err(text: str) -> None:
    print(f"  {C.RED}[ERR] {text}{C.RST}")


def which(cmd: str) -> Path | None:
    found = shutil.which(cmd)
    if found:
        return Path(found)
    bin_name = f"{cmd}.exe" if IS_WINDOWS else cmd
    cargo_bin = Path(os.environ.get("CARGO_HOME") or (Path.home() / ".cargo")) / "bin" / bin_name
    if cargo_bin.is_file():
        os.environ["PATH"] = f"{cargo_bin.parent}{os.pathsep}{os.environ.get('PATH', '')}"
        return cargo_bin
    return None


def check_cargo() -> bool:
    if not which("cargo"):
        err("Rust/Cargo not found -- install from https://rustup.rs/")
        return False
    return True


def cargo_cmd(toolchain: str | None, *args: str) -> list[str]:
    cmd = ["cargo"]
    if toolchain:
        cmd.append(f"+{toolchain}")
    cmd.extend(args)
    return cmd


def run(
    args: list[str],
    cwd: Path | None = None,
    capture: bool = False,
    env: dict[str, str] | None = None,
) -> tuple[int, str, float]:
    t0 = time.perf_counter()
    merged = {**os.environ, **env} if env else None
    result = subprocess.run(
        args,
        cwd=cwd or ROOT_DIR,
        capture_output=capture,
        text=True,
        encoding="utf-8",
        errors="replace",
        env=merged,
    )
    elapsed_ms = (time.perf_counter() - t0) * 1000
    output = ((result.stdout or "") + (result.stderr or "")) if capture else ""
    return result.returncode, output, elapsed_ms


def split_passthrough(argv: list[str]) -> tuple[list[str], list[str]]:
    if "--" in argv:
        idx = argv.index("--")
        return argv[:idx], argv[idx + 1 :]
    return argv, []


def pkg_flags(packages: list[str]) -> list[str]:
    flags: list[str] = []
    for p in packages:
        flags.extend(["-p", p])
    return flags


# ==============================================================================
# SDK Specs & Detection (aligned with vcv-rs & @sdk-urls)
# ==============================================================================


@dataclass(frozen=True)
class SdkSpec:
    key: str
    display: str
    env_vars: tuple[str, ...]
    subdir: str
    marker_paths: tuple[str, ...]
    url: str | None
    archive_type: str  # "zip" | "tar.xz" | "tar.gz" | "git" | "manual"
    manual_url: str
    manual_note: str
    system_globs: tuple[str, ...] = ()
    platforms: tuple[str, ...] = ("Windows", "Linux")
    strip_top: bool = True
    rev: str | None = None  # full 40-hex commit; required when archive_type == "git"


def _platform_url(win: str | None, linux: str | None) -> tuple[str | None, str]:
    if IS_WINDOWS:
        return win, ("zip" if win and win.endswith(".zip") else "manual")
    if IS_LINUX:
        if linux and linux.endswith(".tar.xz"):
            return linux, "tar.xz"
        if linux and linux.endswith(".zip"):
            return linux, "zip"
        return linux, ("git" if linux and linux.endswith(".git") else "manual")
    return None, "manual"


_NVCOMP_WIN_URL = (
    "https://developer.download.nvidia.com/compute/nvcomp/redist/nvcomp/"
    "windows-x86_64/nvcomp-windows-x86_64-6.0.0.12_cuda13-archive.zip"
)
_NVCOMP_LIN_URL = (
    "https://developer.download.nvidia.com/compute/nvcomp/redist/nvcomp/"
    "linux-x86_64/nvcomp-linux-x86_64-6.0.0.12_cuda13-archive.tar.xz"
)
_CUDNN_WIN_URL = (
    "https://developer.download.nvidia.com/compute/cudnn/redist/cudnn/"
    "windows-x86_64/cudnn-windows-x86_64-9.28.1.4_cuda13-archive.zip"
)
_CUDNN_LIN_URL = (
    "https://developer.download.nvidia.com/compute/cudnn/redist/cudnn/"
    "linux-x86_64/cudnn-linux-x86_64-9.28.1.4_cuda13-archive.tar.xz"
)

_NVCOMP_URL, _NVCOMP_ARC = _platform_url(_NVCOMP_WIN_URL, _NVCOMP_LIN_URL)
_CUDNN_URL, _CUDNN_ARC = _platform_url(_CUDNN_WIN_URL, _CUDNN_LIN_URL)
_VULKAN_VERSION = "1.4.363.1"
_VULKAN_URL, _VULKAN_ARC = _platform_url(
    None,
    f"https://sdk.lunarg.com/sdk/download/{_VULKAN_VERSION}/linux/vulkan-sdk.tar.xz",
)

# Expected SHA-256 of every archive `deps dl` downloads, keyed by URL (the single pin table for
# archives; git-hosted SDKs are pinned by `SdkSpec.rev` instead). A download without an entry here
# is refused. Sources: nvCOMP `redistrib_6.0.0.json` and cuDNN `redistrib_9.28.1.json` (the
# `cuda13` entries) published next to the archives; Vulkan from LunarG's
# `https://sdk.lunarg.com/sdk/sha/<version>/linux/vulkan_sdk.tar.xz.txt`.
ARCHIVE_SHA256: dict[str, str] = {
    _NVCOMP_WIN_URL: "9887573b47667c1c3daabb4618c3428afc91cd719d8abc0c6f4e9dccd0889ed5",
    _NVCOMP_LIN_URL: "fc46eb005b1ad4d9ff6ee5b7c5b1892021adbe1b8db0ed12e9ded0df102e3611",
    _CUDNN_WIN_URL: "5963a8776803a2c3772a5b71ecbb27cba81977321612f5d794c0468af4e5e66b",
    _CUDNN_LIN_URL: "324d85cd0f3415c28cf5b193584ea5a2903feb92ac77fb8995017fd3ecbb4283",
}
if _VULKAN_URL is not None:
    ARCHIVE_SHA256[_VULKAN_URL] = "b7867d8ca658563813af666f34b93db87f1b1c7d9d69d97e924c210c7ba33eb8"

SDK_SPECS: tuple[SdkSpec, ...] = (
    SdkSpec(
        key="cuda",
        display="CUDA Toolkit",
        env_vars=("CUDA_PATH", "CUDA_HOME", "CUDA_ROOT", "CUDA_TOOLKIT_ROOT_DIR"),
        subdir="cuda",
        marker_paths=("include/cuda.h", "include/crt/host_config.h"),
        url=None,
        archive_type="manual",
        manual_url=f"https://developer.download.nvidia.com/compute/cuda/{CUDA_VERSION}/network_installers/cuda_{CUDA_VERSION}_windows_network.exe",
        manual_note=f"System installer (CUDA {CUDA_VERSION})",
        system_globs=(
            r"C:\Program Files\NVIDIA GPU Computing Toolkit\CUDA\v*",
            "/usr/local/cuda*",
        ),
    ),
    SdkSpec(
        key="optix",
        display="OptiX SDK",
        env_vars=("OPTIX_ROOT", "OptiX_INSTALL_DIR", "OPTIX_PATH"),
        subdir="optix",
        marker_paths=("include/optix.h", "include/optix_function_table.h"),
        url="https://github.com/NVIDIA/optix-dev.git",
        archive_type="git",
        rev="f1f6dd803f3159992d248178f6e09421c6eb8b6d",
        manual_url="https://developer.nvidia.com/rtx/ray-tracing/optix",
        manual_note="Public headers via NVIDIA/optix-dev",
        system_globs=(
            r"C:\ProgramData\NVIDIA Corporation\OptiX SDK *",
            "/opt/*optix*",
        ),
    ),
    SdkSpec(
        key="vulkan",
        display="Vulkan SDK",
        env_vars=("VULKAN_SDK",),
        subdir="vulkan",
        marker_paths=("Include/vulkan/vulkan.h", "include/vulkan/vulkan.h", "x86_64/include/vulkan/vulkan.h"),
        url=_VULKAN_URL,
        archive_type=_VULKAN_ARC,
        manual_url="https://sdk.lunarg.com/sdk/download/latest/windows/vulkan-sdk.exe",
        manual_note="Windows requires running LunarG vulkan-sdk.exe installer",
        system_globs=(
            r"C:\VulkanSDK\*",
            "/usr",
        ),
    ),
    SdkSpec(
        key="opticalflow",
        display="Optical Flow",
        env_vars=("OPTICAL_FLOW_SDK_ROOT",),
        subdir="opticalflow",
        marker_paths=("NvOFInterface/nvOpticalFlowCommon.h", "include/nvOpticalFlowCommon.h"),
        url=None,
        archive_type="manual",
        manual_url="https://developer.nvidia.com/optical-flow-sdk",
        manual_note="Auth-gated NVIDIA Developer portal; extract under NV_SDK_DIRS",
        system_globs=(r"C:\Program Files\NVIDIA\Optical_Flow_SDK*", r"C:\Program Files\NVIDIA\OpticalFlow*", "/opt/*optical*"),
    ),
    SdkSpec(
        key="videocodec",
        display="Video Codec",
        env_vars=("VIDEO_CODEC_SDK_ROOT", "NVIDIA_VIDEO_CODEC_SDK"),
        subdir="videocodec",
        marker_paths=("Interface/nvEncodeAPI.h", "include/nvEncodeAPI.h"),
        url=None,
        archive_type="manual",
        manual_url="https://developer.nvidia.com/nvidia-video-codec-sdk/download",
        manual_note="Auth-gated NVIDIA Developer portal; extract under NV_SDK_DIRS",
        system_globs=(r"C:\Program Files\NVIDIA\Video_Codec_SDK*", "/opt/*video*codec*"),
    ),
    SdkSpec(
        key="nvcomp",
        display="nvCOMP",
        env_vars=("NVCOMP_ROOT", "NVCOMP_PATH"),
        subdir="nvcomp",
        marker_paths=("include/nvcomp.h", "include/nvcomp/version.h"),
        url=_NVCOMP_URL,
        archive_type=_NVCOMP_ARC,
        manual_url="https://developer.download.nvidia.com/compute/nvcomp/redist/nvcomp/redistrib_6.0.0.json",
        manual_note="NVIDIA nvCOMP redist archive",
    ),
    SdkSpec(
        key="nvapi",
        display="NVAPI",
        env_vars=("NVAPI_ROOT", "NVAPI_PATH"),
        subdir="nvapi",
        marker_paths=("nvapi_interface.h", "nvapi_lite_common.h"),
        url="https://github.com/NVIDIA/nvapi.git",
        archive_type="git",
        rev="51e5aae4bc40c3ccd3fb7d4dfd94256e7bfc496e",
        manual_url="https://github.com/NVIDIA/nvapi",
        manual_note="Public NVIDIA/nvapi repository",
        platforms=("Windows",),
    ),
    SdkSpec(
        key="cudnn",
        display="cuDNN",
        env_vars=("CUDNN_ROOT", "CUDNN_PATH", "CUDNN_HOME"),
        subdir="cudnn",
        marker_paths=("include/cudnn_version.h", "include/*/cudnn_version.h"),
        url=_CUDNN_URL,
        archive_type=_CUDNN_ARC,
        manual_url="https://developer.download.nvidia.com/compute/cudnn/redist/cudnn/redistrib_9.28.1.json",
        manual_note="NVIDIA cuDNN redist archive",
        system_globs=("/usr",),
    ),
    SdkSpec(
        key="ngx",
        display="NGX / DLSS",
        env_vars=("NGX_SDK_ROOT", "DLSS_ROOT"),
        subdir="ngx",
        marker_paths=("include/nvsdk_ngx.h", "include/nvsdk_ngx_defs.h", "include/nvsdk_ngx_vk.h"),
        url="https://github.com/NVIDIA/DLSS.git",
        archive_type="git",
        rev="9981c6350dc58c0ce21f024fd65e31e851c31689",
        manual_url="https://github.com/NVIDIA/DLSS",
        manual_note="Public NVIDIA/DLSS repository",
        system_globs=(r"C:\Program Files\NVIDIA\Streamline\external\ngx-sdk",),
    ),
    SdkSpec(
        key="nccl",
        display="NCCL",
        env_vars=("NCCL_ROOT", "NCCL_PATH"),
        subdir="nccl",
        marker_paths=("include/nccl.h", "include/*/nccl.h", "src/include/nccl.h"),
        url="https://github.com/NVIDIA/nccl.git" if IS_LINUX else None,
        archive_type="git" if IS_LINUX else "manual",
        rev="ad2d192c1f279aefcaf340f67e07880b65a1116b",  # tag v2.32.6-1
        manual_url="https://github.com/NVIDIA/nccl",
        manual_note="Linux-only; source archive or libnccl-dev package",
        platforms=("Linux",),
        system_globs=("/usr",),
    ),
)


def parse_nv_sdk_dirs() -> list[Path]:
    raw = os.environ.get("NV_SDK_DIRS", "").strip()
    if not raw:
        return []
    parts = [p.strip() for p in raw.split(os.pathsep) if p.strip()]
    return [Path(p) for p in parts]


def _has_marker(base: Path, markers: tuple[str, ...]) -> bool:
    if not base.exists():
        return False
    if not markers:
        return True
    for m in markers:
        if "*" in m:
            if any(base.glob(m)):
                return True
        elif (base / m).exists():
            return True
    return False


def _glob_dirs(pattern: str) -> list[Path]:
    p = Path(pattern)
    if "*" not in pattern:
        return [p] if p.exists() else []
    parent = p.parent
    if not parent.exists():
        return []
    return sorted(parent.glob(p.name), reverse=True)


def _scan_dir_depth(base: Path, markers: tuple[str, ...], max_depth: int) -> Path | None:
    if _has_marker(base, markers):
        return base
    if max_depth <= 0 or not base.is_dir():
        return None
    try:
        children = sorted(p for p in base.iterdir() if p.is_dir())
    except OSError:
        return None
    for child in children:
        found = _scan_dir_depth(child, markers, max_depth - 1)
        if found is not None:
            return found
    return None


def detect_sdk(spec: SdkSpec, sdk_root: Path = DEFAULT_SDK_DIR) -> tuple[Path | None, str]:
    for var in spec.env_vars:
        val = os.environ.get(var, "").strip()
        if val:
            p = Path(val)
            if _has_marker(p, spec.marker_paths):
                return p, f"env:{var}"

    local_candidate = sdk_root / spec.subdir
    if _has_marker(local_candidate, spec.marker_paths):
        return local_candidate, "local:.sdk"

    for d in parse_nv_sdk_dirs():
        sub = d / spec.subdir
        if _has_marker(sub, spec.marker_paths):
            return sub, "env:NV_SDK_DIRS"
        found = _scan_dir_depth(d, spec.marker_paths, max_depth=3)
        if found is not None:
            return found, "env:NV_SDK_DIRS"

    for pat in spec.system_globs:
        for cand in _glob_dirs(pat):
            if _has_marker(cand, spec.marker_paths):
                return cand, "system"

    return None, "missing"


def cmd_deps_status(sdk_root: Path = DEFAULT_SDK_DIR) -> int:
    header("NV-RS SDK DEPENDENCIES STATUS")
    nv_dirs = parse_nv_sdk_dirs()
    step(f"Default SDK dir : {sdk_root} ({'exists' if sdk_root.exists() else 'not created'})")
    if nv_dirs:
        step(f"NV_SDK_DIRS     : {os.pathsep.join(str(p) for p in nv_dirs)}")
    else:
        step("NV_SDK_DIRS     : <unset>")

    print()
    found_count = 0
    host_os = platform.system()
    for spec in SDK_SPECS:
        path, source = detect_sdk(spec, sdk_root)
        if path is not None:
            found_count += 1
            ok(f"{spec.key:<13} ({spec.display:<14}) [{source}] -> {path}")
        elif host_os not in spec.platforms:
            step(f"{C.DIM}[N/A]  {spec.key:<13} ({spec.display:<14}) [other-OS: {'/'.join(spec.platforms)}]{C.RST}")
        else:
            kind = "manual" if spec.url is None else f"auto:{spec.archive_type}"
            warn(f"{spec.key:<13} ({spec.display:<14}) [missing, {kind}]")
    print()
    step(f"Detected {found_count}/{len(SDK_SPECS)} SDKs.")
    return 0


def _download_file(url: str, dst: Path, expected_sha256: str) -> None:
    """Download `url` to `dst` via `dst.part`; `dst` appears only after size and SHA-256 both match."""
    dst.parent.mkdir(parents=True, exist_ok=True)
    part = dst.with_name(dst.name + ".part")
    digest = hashlib.sha256()
    req = urllib.request.Request(url, headers={"User-Agent": "nv-rs-bootstrap/1.0"})
    try:
        with urllib.request.urlopen(req, timeout=60) as resp:
            total = int(resp.headers.get("Content-Length") or 0)
            downloaded = 0
            last_pct = -1
            with part.open("wb") as f:
                while True:
                    chunk = resp.read(65536)
                    if not chunk:
                        break
                    f.write(chunk)
                    digest.update(chunk)
                    downloaded += len(chunk)
                    if total > 0:
                        pct = int(downloaded * 100 / total)
                        if pct != last_pct and pct % 10 == 0:
                            last_pct = pct
                            print(f"    downloading... {pct}% ({downloaded // (1024 * 1024)} MiB)")
        if total > 0 and downloaded != total:
            raise OSError(f"truncated download of {url}: got {downloaded} of {total} bytes")
        actual = digest.hexdigest()
        if actual != expected_sha256.lower():
            raise ValueError(f"SHA-256 mismatch for {url}: expected {expected_sha256}, got {actual}")
        os.replace(part, dst)
    except BaseException:
        part.unlink(missing_ok=True)
        raise


def _rmtree(path: Path) -> None:
    """`shutil.rmtree` that also removes read-only files (git objects on Windows)."""

    def _unlock(func, p, _exc) -> None:
        os.chmod(p, stat.S_IWRITE)
        func(p)

    if sys.version_info >= (3, 12):
        shutil.rmtree(path, onexc=_unlock)
    else:
        shutil.rmtree(path, onerror=_unlock)


def _git_checkout_rev(url: str, rev: str | None, dst: Path) -> None:
    """Fetch exactly commit `rev` of `url` into `dst` (depth 1, no `.git` left behind)."""
    if not rev or not re.fullmatch(r"[0-9a-f]{40}", rev):
        raise ValueError(f"git SDK {url} needs a full 40-hex commit pin, got {rev!r}")
    dst.mkdir(parents=True, exist_ok=True)
    steps = (
        ["init", "--quiet"],
        ["remote", "add", "origin", url],
        ["fetch", "--quiet", "--depth", "1", "origin", rev],
        ["-c", "advice.detachedHead=false", "checkout", "--quiet", "FETCH_HEAD"],
    )
    for git_args in steps:
        code, out, _ = run(["git", *git_args], cwd=dst, capture=True)
        if code != 0:
            raise OSError(f"git {' '.join(git_args)} failed (exit {code}): {out.strip()}")
    code, out, _ = run(["git", "rev-parse", "HEAD"], cwd=dst, capture=True)
    if code != 0 or out.strip() != rev:
        raise ValueError(f"{url}: checked out {out.strip()!r}, expected {rev}")
    _rmtree(dst / ".git")


def _publish_sdk(staging: Path, target: Path) -> None:
    """Move a complete `staging` tree to `target`; the previous `target` is renamed away first."""
    old = target.with_name(target.name + ".old")
    if old.exists():
        _rmtree(old)
    if target.exists():
        os.replace(target, old)
    os.replace(staging, target)
    if old.exists():
        _rmtree(old)


def _safe_relpath(raw_name: str, strip_top: bool) -> Path | None:
    norm = raw_name.replace("\\", "/").lstrip("/")
    if not norm or ":" in norm.split("/", 1)[0]:
        return None
    p = Path(norm)
    if p.drive or p.is_absolute():
        return None
    parts = [part for part in p.parts if part not in ("", ".")]
    if strip_top:
        parts = parts[1:]
    if not parts or any(part == ".." for part in parts):
        return None
    return Path(*parts)


def _extract_archive(
    archive: Path,
    dst: Path,
    archive_type: str,
    strip_top: bool = True,
    use_external_tar: bool = True,
) -> None:
    dst.mkdir(parents=True, exist_ok=True)
    dst_resolved = dst.resolve()
    if archive_type == "zip":
        with zipfile.ZipFile(archive, "r") as zf:
            for info in zf.infolist():
                if info.is_dir():
                    continue
                norm_name = info.filename.replace("\\", "/")
                if norm_name.startswith("/") or ":" in norm_name.split("/", 1)[0] or any(p == ".." for p in Path(norm_name).parts):
                    raise ValueError(f"Unsafe archive entry path: {info.filename}")
                rel = _safe_relpath(info.filename, strip_top)
                if rel is None:
                    continue
                out_path = (dst_resolved / rel).resolve()
                if not out_path.is_relative_to(dst_resolved):
                    raise ValueError(f"Unsafe archive entry path: {info.filename}")
                out_path.parent.mkdir(parents=True, exist_ok=True)
                with zf.open(info, "r") as src, out_path.open("wb") as out:
                    shutil.copyfileobj(src, out)
    elif archive_type in ("tar.xz", "tar.gz"):
        if use_external_tar and not IS_WINDOWS and shutil.which("tar"):
            dst_resolved.mkdir(parents=True, exist_ok=True)
            cmd = ["tar", "--no-same-owner", "-xf", str(archive), "-C", str(dst_resolved)]
            if strip_top:
                cmd.append("--strip-components=1")
            subprocess.run(cmd, check=True)
            return
        mode = "r:xz" if archive_type == "tar.xz" else "r:gz"
        with tarfile.open(archive, mode) as tf:
            link_members: list[tarfile.TarInfo] = []
            for member in tf.getmembers():
                norm_name = member.name.replace("\\", "/")
                if norm_name.startswith("/") or ":" in norm_name.split("/", 1)[0] or any(p == ".." for p in Path(norm_name).parts):
                    raise ValueError(f"Unsafe archive entry path: {member.name}")
                if member.isdir():
                    rel = _safe_relpath(member.name, strip_top)
                    if rel is not None:
                        out_path = (dst_resolved / rel).resolve()
                        if not out_path.is_relative_to(dst_resolved):
                            raise ValueError(f"Unsafe archive entry path: {member.name}")
                        out_path.mkdir(parents=True, exist_ok=True)
                    continue
                if member.islnk() or member.issym():
                    link_members.append(member)
                    continue
                if not member.isfile():
                    continue
                rel = _safe_relpath(member.name, strip_top)
                if rel is None:
                    continue
                out_path = (dst_resolved / rel).resolve()
                if not out_path.is_relative_to(dst_resolved):
                    raise ValueError(f"Unsafe archive entry path: {member.name}")
                out_path.parent.mkdir(parents=True, exist_ok=True)
                src = tf.extractfile(member)
                if src is not None:
                    with src, out_path.open("wb") as out:
                        shutil.copyfileobj(src, out)
                if member.mode & 0o111:
                    try:
                        out_path.chmod(out_path.stat().st_mode | (member.mode & 0o777))
                    except OSError:
                        pass

            # Second pass: process hardlinks and symlinks with traversal validation
            pending_symlinks: list[tuple[tarfile.TarInfo, Path, Path]] = []
            for member in link_members:
                rel = _safe_relpath(member.name, strip_top)
                if rel is None:
                    continue
                out_path = (dst_resolved / rel).resolve()
                if not out_path.is_relative_to(dst_resolved):
                    raise ValueError(f"Unsafe archive entry path: {member.name}")
                out_path.parent.mkdir(parents=True, exist_ok=True)

                if member.islnk():
                    link_norm = member.linkname.replace("\\", "/")
                    if link_norm.startswith("/") or ":" in link_norm.split("/", 1)[0] or any(p == ".." for p in Path(link_norm).parts):
                        raise ValueError(f"Unsafe archive hardlink target: {member.linkname}")
                    link_rel = _safe_relpath(member.linkname, strip_top)
                    if link_rel is None and strip_top:
                        link_rel = _safe_relpath(member.linkname, False)
                    if link_rel is None:
                        raise ValueError(f"Unsafe archive hardlink target: {member.linkname}")
                    target_path = (dst_resolved / link_rel).resolve()
                    if not target_path.is_relative_to(dst_resolved):
                        raise ValueError(f"Unsafe archive hardlink target: {member.linkname}")
                    if not target_path.exists() and strip_top:
                        alt_rel = _safe_relpath(member.linkname, False)
                        if alt_rel:
                            alt_target = (dst_resolved / alt_rel).resolve()
                            if alt_target.is_relative_to(dst_resolved) and alt_target.exists():
                                target_path = alt_target
                    if not target_path.exists():
                        raise ValueError(f"Hardlink target does not exist: {member.linkname}")
                    if out_path.exists() or out_path.is_symlink():
                        out_path.unlink()
                    try:
                        os.link(target_path, out_path)
                    except OSError:
                        shutil.copy2(target_path, out_path)

                elif member.issym():
                    raw_link = member.linkname.replace("\\", "/")
                    if raw_link.startswith("/") or ":" in raw_link.split("/", 1)[0]:
                        raise ValueError(f"Unsafe absolute symlink target: {member.linkname}")
                    target_resolved = Path(os.path.abspath(out_path.parent / raw_link))
                    if not target_resolved.is_relative_to(dst_resolved):
                        raise ValueError(f"Unsafe escaping symlink target: {member.linkname}")
                    if out_path.exists() or out_path.is_symlink():
                        out_path.unlink()
                    created = False
                    try:
                        os.symlink(member.linkname, out_path)
                        created = True
                    except OSError:
                        pass
                    if not created:
                        if target_resolved.is_file():
                            shutil.copy2(target_resolved, out_path)
                        elif target_resolved.is_dir():
                            shutil.copytree(target_resolved, out_path)
                        else:
                            pending_symlinks.append((member, out_path, target_resolved))

            max_rounds = 10
            while pending_symlinks and max_rounds > 0:
                max_rounds -= 1
                next_pending = []
                progress = False
                for member, out_path, target_resolved in pending_symlinks:
                    if target_resolved.is_file():
                        shutil.copy2(target_resolved, out_path)
                        progress = True
                    elif target_resolved.is_dir():
                        shutil.copytree(target_resolved, out_path)
                        progress = True
                    else:
                        next_pending.append((member, out_path, target_resolved))
                if not progress:
                    break
                pending_symlinks = next_pending
    else:
        raise ValueError(f"Unsupported archive type: {archive_type}")


def cmd_deps_dl(args: argparse.Namespace) -> int:
    sdk_root = Path(args.dir).resolve()
    header(f"NV-RS SDK DOWNLOAD ({'DRY-RUN' if args.dry_run else str(sdk_root)})")

    only_set: set[str] = set()
    for item in args.only or []:
        for part in item.split(","):
            p = part.strip().lower()
            if p:
                only_set.add(p)

    selected = [s for s in SDK_SPECS if not only_set or s.key.lower() in only_set]
    if only_set and not selected:
        err(f"No matching SDKs for --only={','.join(sorted(only_set))}")
        return 1

    host_os = platform.system()
    manual_failures = 0
    for spec in selected:
        if host_os not in spec.platforms:
            step(f"[SKIP] {spec.key}: not applicable on {host_os}")
            continue

        existing, source = detect_sdk(spec, sdk_root)
        if existing is not None and not args.force:
            ok(f"{spec.key}: already present ({source} -> {existing}); skipping (use --force to override)")
            continue

        if spec.url is None:
            msg = f"{spec.key} ({spec.display}) requires manual download: {spec.manual_url}"
            if spec.manual_note:
                msg += f" ({spec.manual_note})"
            if args.allow_manual or args.dry_run:
                warn(f"[MANUAL] {msg}")
            else:
                err(msg)
                manual_failures += 1
            continue

        target_dir = sdk_root / spec.subdir
        pin = spec.rev if spec.archive_type == "git" else ARCHIVE_SHA256.get(spec.url)
        if pin is None:
            err(f"{spec.key}: no pinned SHA-256 for {spec.url} in ARCHIVE_SHA256; refusing an unverified download")
            return 1
        if args.dry_run:
            step(f"[DRY-RUN] {spec.key}: {spec.url} ({spec.archive_type}, pin {pin}) -> {target_dir}")
            continue
        if target_dir.exists() and not args.force and not (target_dir / SDK_COMPLETE_MARKER).is_file():
            err(f"{target_dir} exists but was not installed by bootstrap and has no SDK markers; remove it or pass --force")
            return 1

        step(f"Fetching {spec.key} from {spec.url} (pin {pin}) ...")
        # Everything is built beside the final directory and renamed into place only when complete,
        # so an interrupted run can never leave a half-extracted SDK at `target_dir`.
        staging = sdk_root / f"{spec.subdir}.partial"
        for stale in (staging, sdk_root / f"{spec.subdir}.old"):
            if stale.exists():
                _rmtree(stale)
        try:
            t0 = time.perf_counter()
            if spec.archive_type == "git":
                _git_checkout_rev(spec.url, spec.rev, staging)
            else:
                archive_path = sdk_root / "_downloads" / f"{spec.key}.{spec.archive_type}"
                _download_file(spec.url, archive_path, pin)
                _extract_archive(archive_path, staging, spec.archive_type, strip_top=spec.strip_top)
            if not _has_marker(staging, spec.marker_paths):
                raise ValueError(f"fetched tree lacks the expected SDK files ({', '.join(spec.marker_paths)})")
            (staging / SDK_COMPLETE_MARKER).write_text(f"{spec.url}\n{pin}\n", encoding="utf-8")
            _publish_sdk(staging, target_dir)
            ms = (time.perf_counter() - t0) * 1000
            ok(f"{spec.key} installed to {target_dir} ({fmt_time(ms)})")
        except (
            urllib.error.URLError,
            OSError,
            ValueError,
            zipfile.BadZipFile,
            tarfile.TarError,
            subprocess.CalledProcessError,
        ) as exc:
            err(f"{spec.key} download/extract failed: {exc}")
            if staging.exists():
                _rmtree(staging)
            return 1

    if manual_failures > 0:
        _print_manual_sdk_guide(sdk_root, only_set)
        err(f"{manual_failures} SDK(s) require manual download (pass --allow-manual to skip them).")
        return 1
    return 0


def _print_manual_sdk_guide(sdk_root: Path, only_set: set[str] | None = None) -> None:
    """Print step-by-step setup instructions for missing, auth-gated, or dynamic-URL SDKs."""
    host_os = platform.system()
    candidates: list[SdkSpec] = []
    for spec in SDK_SPECS:
        if host_os not in spec.platforms:
            continue
        if only_set and spec.key.lower() not in only_set:
            continue
        existing, _ = detect_sdk(spec, sdk_root)
        if existing is None:
            candidates.append(spec)

    if not candidates:
        return

    header("Manual SDK Setup Guide")
    print(f"  {C.DIM}The following SDKs require manual download, login, or an OS installer.{C.RST}")
    print(f"  {C.DIM}Or set NV_RS_USE_PREBUILT=1 if you only need prebuilt bindings without headers.{C.RST}\n")

    for spec in candidates:
        target_dir = sdk_root / spec.subdir
        reason = (
            "Requires NVIDIA Developer login / manual archive"
            if spec.url is None and "developer.nvidia.com" in (spec.manual_url or "")
            else "OS installer / system-wide package"
            if spec.url is None
            else "Dynamic/latest URL (or auto-download failed)"
        )
        print(f"  {C.YLW}* {spec.display} ({spec.key}){C.RST}")
        print(f"    Why      : {reason}")
        if spec.manual_url:
            print(f"    Download : {spec.manual_url}")
        elif spec.url:
            print(f"    Download : {spec.url}")
        print(f"    Target   : {target_dir}  (or system install / custom path)")
        print(f"    Markers  : {', '.join(spec.marker_paths)}")
        print(f"    Env vars : {', '.join(spec.env_vars)} (or NV_SDK_DIRS={sdk_root})")
        if spec.manual_note:
            print(f"    Note     : {spec.manual_note}")
        print()


def _linux_pkg_commands(with_nccl: bool, yes: bool) -> tuple[str | None, list[list[str]], list[str]]:
    """Return (package_manager, commands, package_list) for the current Linux host."""
    if shutil.which("apt-get"):
        pkgs = [
            "build-essential",
            "clang",
            "libclang-dev",
            "pkg-config",
            "libssl-dev",
            "xz-utils",
            "curl",
            "ca-certificates",
            "libvulkan1",
        ]
        if with_nccl:
            pkgs.append("libnccl-dev")
        install_cmd = ["apt-get", "install"] + (["-y"] if yes else []) + pkgs
        return "apt-get", [["apt-get", "update"], install_cmd], pkgs

    if shutil.which("dnf"):
        pkgs = [
            "gcc",
            "gcc-c++",
            "make",
            "clang",
            "clang-devel",
            "pkgconf-pkg-config",
            "openssl-devel",
            "xz",
            "curl",
            "ca-certificates",
            "vulkan-loader",
        ]
        install_cmd = ["dnf", "install"] + (["-y"] if yes else []) + pkgs
        return "dnf", [install_cmd], pkgs

    if shutil.which("pacman"):
        pkgs = [
            "base-devel",
            "clang",
            "pkgconf",
            "openssl",
            "xz",
            "curl",
            "ca-certificates",
            "vulkan-icd-loader",
        ]
        install_cmd = ["pacman", "-S", "--needed"] + (["--noconfirm"] if yes else []) + pkgs
        return "pacman", [install_cmd], pkgs

    return None, [], [
        "gcc/g++ (build-essential)",
        "clang + libclang-dev",
        "pkg-config",
        "libssl-dev (openssl-devel)",
        "xz-utils (xz)",
        "curl + ca-certificates",
        "libvulkan1 (vulkan-loader)",
        *(["libnccl-dev"] if with_nccl else []),
    ]


def cmd_deps_sys(dry_run: bool = False, yes: bool = False, with_nccl: bool = False) -> int:
    """Install or explain OS-level build/runtime system packages."""
    header("System Dependencies")
    if not IS_LINUX:
        if IS_WINDOWS:
            step("Windows detected -- no system package manager step required here.")
            print("  Manual prerequisites for Windows builds:")
            print("    - Visual Studio Build Tools 2022+ (Desktop development with C++ / MSVC)")
            print("    - LLVM / libclang (for bindgen, or set NV_RS_USE_PREBUILT=1)")
            print("    - CUDA Toolkit & Vulkan SDK installers (see manual guide below)")
        elif IS_MACOS:
            step("macOS detected -- NVIDIA CUDA host targets are not supported.")
            print("  Host prerequisites: Xcode Command Line Tools (`xcode-select --install`) and LLVM.")
        else:
            warn(f"Unsupported OS ({platform.system()}) for automatic system package install.")
        return 0

    mgr, cmds, pkgs = _linux_pkg_commands(with_nccl=with_nccl, yes=yes)
    if not mgr:
        warn("No supported Linux package manager found (apt-get, dnf, pacman).")
        print("  Install the equivalent packages manually:")
        for p in pkgs:
            print(f"    - {p}")
        return 0

    need_sudo = hasattr(os, "geteuid") and os.geteuid() != 0
    prefix: list[str] = []
    if need_sudo:
        if not shutil.which("sudo"):
            err("Not running as root and `sudo` is not installed.")
            print("  Run the following commands as root:")
            for c in cmds:
                print(f"    {' '.join(c)}")
            return 1
        prefix = ["sudo"]

    step(f"Package manager: {mgr} ({len(pkgs)} packages)")
    for raw_cmd in cmds:
        full_cmd = prefix + raw_cmd
        if dry_run:
            step(f"[DRY-RUN] {' '.join(full_cmd)}")
            continue
        step(f"Running: {' '.join(full_cmd)}")
        code, _, ms = run(full_cmd, capture=False)
        if code != 0:
            err(f"Command failed (exit {code}, {fmt_time(ms)}): {' '.join(full_cmd)}")
            return code

    if not dry_run:
        ok("System dependencies installed")
    return 0


def cmd_deps_all(args: argparse.Namespace) -> int:
    """Handle `d` / `deps [all]` end-to-end dependency provisioning."""
    rc = cmd_deps_sys(dry_run=args.dry_run, yes=args.yes, with_nccl=args.nccl)
    if rc != 0:
        return rc

    dl_ns = argparse.Namespace(
        dir=args.dir,
        only=args.only,
        dry_run=args.dry_run,
        force=args.force,
        allow_manual=True,
    )
    rc = cmd_deps_dl(dl_ns)
    if rc != 0:
        return rc

    sdk_root = Path(args.dir).resolve()
    only_set: set[str] = set()
    for item in args.only:
        for part in item.split(","):
            p = part.strip().lower()
            if p:
                only_set.add(p)

    cmd_deps_status(sdk_root)
    _print_manual_sdk_guide(sdk_root, only_set or None)
    return 0


def cmd_install(args: argparse.Namespace, passthrough: list[str]) -> int:
    """Install `nv-demo` binary into Cargo bin via `cargo install --path crates/nv-demo --force`."""
    if not check_cargo():
        return 1
    header("INSTALL (nv-demo)")
    profile = "debug" if args.debug else "release"
    step(f"Profile : {profile}")
    cmd = cargo_cmd(args.toolchain, "install")
    cmd.extend(["--path", str(ROOT_DIR / "crates" / "nv-demo"), "--force"])
    if args.debug:
        cmd.append("--debug")
    cmd.extend(passthrough)
    code, _, ms = run(cmd, env=_cargo_env())
    (ok if code == 0 else err)(f"install {'OK' if code == 0 else 'FAILED'} ({fmt_time(ms)})")
    return code


def _python_env(base_env: dict[str, str]) -> dict[str, str]:
    """Populate VIRTUAL_ENV or CONDA_PREFIX when the active interpreter belongs to one."""
    env = dict(base_env)
    has_venv = bool(env.get("VIRTUAL_ENV") or os.environ.get("VIRTUAL_ENV"))
    has_conda = bool(env.get("CONDA_PREFIX") or os.environ.get("CONDA_PREFIX"))
    if not has_venv and not has_conda:
        py_exe = Path(sys.executable)
        env_root = py_exe.parent.parent if py_exe.parent.name.lower() in ("bin", "scripts") else py_exe.parent
        if (env_root / "pyvenv.cfg").is_file():
            env["VIRTUAL_ENV"] = str(env_root)
        elif (env_root / "conda-meta").is_dir():
            env["CONDA_PREFIX"] = str(env_root)
    return env


def _find_maturin_cmd() -> list[str] | None:
    """Locate `maturin` next to the active interpreter, on PATH, or as a Python module."""
    bin_name = "maturin.exe" if IS_WINDOWS else "maturin"
    py_dir = Path(sys.executable).parent
    for candidate in (py_dir / bin_name, py_dir / "Scripts" / bin_name):
        if candidate.is_file():
            return [str(candidate)]
    found = which("maturin")
    if found:
        return [str(found)]
    if importlib.util.find_spec("maturin") is not None:
        return [sys.executable, "-m", "maturin"]
    return None


def cmd_py(sub: str, release: bool) -> int:
    """Build and test the `nv-py` Python bindings via `maturin` and `pytest`."""
    if not check_cargo():
        return 1
    py_dir = ROOT_DIR / "python" / "nv-py"
    manifest = py_dir / "Cargo.toml"
    if not manifest.is_file():
        err(f"Python crate not found: {manifest}")
        return 1
    maturin_cmd = _find_maturin_cmd()
    if maturin_cmd is None:
        err("`maturin` not found in the active Python environment or on PATH -- install with `pip install maturin`")
        return 1

    env = _python_env(_cargo_env())
    if sub in ("dev", "test"):
        header("Python API: maturin develop")
        cmd = [*maturin_cmd, "develop", "--manifest-path", str(manifest)]
        if release:
            cmd.append("--release")
        code, _, ms = run(cmd, cwd=py_dir, env=env)
        if code != 0:
            err(f"maturin develop failed ({fmt_time(ms)})")
            return code
        ok(f"maturin develop ({fmt_time(ms)})")

    if sub == "build":
        header("Python API: maturin build")
        cmd = [*maturin_cmd, "build", "--manifest-path", str(manifest)]
        if release:
            cmd.append("--release")
        code, _, ms = run(cmd, cwd=py_dir, env=env)
        if code != 0:
            err(f"maturin build failed ({fmt_time(ms)})")
            return code
        ok(f"maturin build ({fmt_time(ms)})")

    if sub == "test":
        header("Python API: pytest")
        tests_dir = py_dir / "tests"
        code, _, ms = run([sys.executable, "-m", "pytest", "-v", str(tests_dir)], cwd=py_dir, env=env)
        if code != 0:
            err(f"pytest failed ({fmt_time(ms)})")
            return code
        ok(f"pytest ({fmt_time(ms)})")

    return 0


# ==============================================================================
# Build / Test / Check / Status / Clean / Xtask
# ==============================================================================


def _cargo_env() -> dict[str, str]:
    """Populate NV_SDK_DIRS and detected SDK root variables for child Cargo invocations."""
    env: dict[str, str] = {}
    # Large generated sys crates (notably nv-npp-sys) can overflow rustc's default LLVM DWARF stack on Linux.
    if not os.environ.get("RUST_MIN_STACK"):
        env["RUST_MIN_STACK"] = "67108864"
    if DEFAULT_SDK_DIR.is_dir():
        existing = parse_nv_sdk_dirs()
        if DEFAULT_SDK_DIR not in existing:
            paths = [str(DEFAULT_SDK_DIR), *(str(p) for p in existing)]
            env["NV_SDK_DIRS"] = os.pathsep.join(paths)
    host_os = platform.system()
    for spec in SDK_SPECS:
        if host_os not in spec.platforms or not spec.env_vars:
            continue
        if any(os.environ.get(v, "").strip() for v in spec.env_vars):
            continue
        path, source = detect_sdk(spec)
        if path is not None and source in ("system", "local:.sdk"):
            if spec.key == "vulkan" and (path / "x86_64" / "include" / "vulkan" / "vulkan.h").is_file():
                path = path / "x86_64"
            env[spec.env_vars[0]] = str(path)
    return env


def cmd_build(args: argparse.Namespace, passthrough: list[str]) -> int:
    if not check_cargo():
        return 1
    header("BUILD (nv-rs)")
    profile = "debug" if args.debug else "release"
    step(f"Profile  : {profile}")
    if args.package:
        step(f"Packages : {', '.join(args.package)}")

    cmd = cargo_cmd(args.toolchain, "build")
    if not args.debug:
        cmd.append("--release")
    if args.package:
        cmd.extend(pkg_flags(args.package))
    else:
        cmd.append("--workspace")
    cmd.extend(passthrough)

    env = _cargo_env()
    code, _, ms = run(cmd, env=env)
    if code != 0:
        err(f"build FAILED ({fmt_time(ms)})")
        return code

    ok(f"build OK ({fmt_time(ms)})")
    return 0


def cmd_test(args: argparse.Namespace, passthrough: list[str]) -> int:
    if not check_cargo():
        return 1
    header("TEST (nv-rs)")
    profile = "debug" if args.debug else "release"
    step(f"Profile  : {profile}")
    if args.package:
        step(f"Packages : {', '.join(args.package)}")

    cmd = cargo_cmd(args.toolchain, "test")
    if not args.debug:
        cmd.append("--release")
    if args.package:
        cmd.extend(pkg_flags(args.package))
    else:
        cmd.append("--workspace")

    test_tail = list(passthrough)
    if args.nocapture and "--nocapture" not in test_tail:
        test_tail.append("--nocapture")
    if args.gpu:
        if "--ignored" not in test_tail:
            test_tail.append("--ignored")
        if not any(a.startswith("--test-threads") for a in test_tail):
            test_tail.append("--test-threads=1")
    if test_tail:
        cmd.append("--")
        cmd.extend(test_tail)

    code, _, ms = run(cmd, env=_cargo_env())
    (ok if code == 0 else err)(f"test {'OK' if code == 0 else 'FAILED'} ({fmt_time(ms)})")
    return code


def cmd_py_stubs(toolchain: str | None = None) -> int:
    if not check_cargo():
        return 1
    cmd = cargo_cmd(toolchain, "run", "-p", "xtask", "--", "py-stubs", "check")
    code, _, ms = run(cmd, env=_cargo_env())
    (ok if code == 0 else err)(f"xtask py-stubs check ({fmt_time(ms)})")
    return code


def cmd_check(args: argparse.Namespace) -> int:
    if not check_cargo():
        return 1
    header("CHECK (fmt + clippy -D warnings + py-stubs)")

    fmt_cmd = cargo_cmd(args.toolchain, "fmt", "--all", "--check")
    code, _, ms = run(fmt_cmd)
    (ok if code == 0 else err)(f"cargo fmt --check ({fmt_time(ms)})")
    if code != 0:
        return code

    clippy_cmd = cargo_cmd(args.toolchain, "clippy")
    if not args.debug:
        clippy_cmd.append("--release")
    if args.package:
        clippy_cmd.extend(pkg_flags(args.package))
    else:
        clippy_cmd.append("--workspace")
    clippy_cmd.extend(["--all-targets", "--", "-D", "warnings"])

    code, _, ms = run(clippy_cmd, env=_cargo_env())
    (ok if code == 0 else err)(f"cargo clippy ({fmt_time(ms)})")
    if code != 0:
        return code

    return cmd_py_stubs(args.toolchain)


def pinned_toolchain() -> str | None:
    """Channel pinned in rust-toolchain.toml, the single source of truth for the toolchain."""
    tc_file = ROOT_DIR / "rust-toolchain.toml"
    if not tc_file.is_file():
        return None
    m = re.search(r'^\s*channel\s*=\s*"([^"]+)"', tc_file.read_text(encoding="utf-8"), re.MULTILINE)
    return m.group(1) if m else None


def cmd_status(args: argparse.Namespace) -> int:
    header("NV-RS WORKSPACE STATUS")
    if check_cargo():
        tc_cmd = (
            ["rustc", "--version"]
            if not args.toolchain
            else ["rustup", "run", args.toolchain, "rustc", "--version"]
        )
        _, rustc_out, _ = run(tc_cmd, capture=True)
        step(f"Toolchain : {rustc_out.strip() or 'unknown'}")
    tc_file = ROOT_DIR / "rust-toolchain.toml"
    if tc_file.is_file():
        step(f"Pinned    : {tc_file.name} present (channel {pinned_toolchain() or 'unset'})")
    if which("git"):
        rc, rev, _ = run(["git", "rev-parse", "--short", "HEAD"], capture=True)
        rc2, st, _ = run(["git", "status", "--porcelain"], capture=True)
        dirty = len([ln for ln in st.splitlines() if ln.strip()]) if rc2 == 0 else 0
        if rc == 0:
            step(f"Git HEAD  : {rev.strip()} ({dirty} dirty path(s))")
    return cmd_deps_status(DEFAULT_SDK_DIR)


def cmd_clean(args: argparse.Namespace) -> int:
    if not check_cargo():
        return 1
    header("CLEAN (nv-rs)")
    if args.include_manual and not args.sdk:
        err("--include-manual requires --sdk")
        return 2
    cmd = cargo_cmd(args.toolchain, "clean")
    if args.package:
        cmd.extend(pkg_flags(args.package))
    code, _, ms = run(cmd)
    (ok if code == 0 else err)(f"cargo clean ({fmt_time(ms)})")
    if code != 0:
        return code
    if args.sdk and DEFAULT_SDK_DIR.exists():
        # Owned = installed by `deps dl` (carries SDK_COMPLETE_MARKER) or its download/staging
        # leftovers. Anything else under .sdk was provisioned by hand (auth-gated SDKs that cannot
        # be re-downloaded), so it is kept unless --include-manual is given.
        kept: list[Path] = []
        for child in sorted(DEFAULT_SDK_DIR.iterdir()):
            owned = child.is_dir() and (
                (child / SDK_COMPLETE_MARKER).is_file()
                or child.name == "_downloads"
                or child.suffix in (".partial", ".old")
            )
            if not (owned or args.include_manual):
                kept.append(child)
                continue
            if child.is_symlink() or child.is_file():
                child.unlink()
            else:
                _rmtree(child)
            ok(f"Removed {child}")
        for child in kept:
            warn(f"Kept {child} (not installed by `deps dl`; pass --include-manual to remove it)")
        if args.include_manual:
            DEFAULT_SDK_DIR.rmdir()
            ok(f"Removed {DEFAULT_SDK_DIR}")
    return 0


def _criterion_dir() -> Path:
    target_dir = os.environ.get("CARGO_TARGET_DIR")
    base = Path(target_dir) if target_dir else (ROOT_DIR / "target")
    return base / "criterion"


def _collect_criterion_estimates(
    criterion_dir: Path, min_mtime: float | None = None
) -> dict[str, dict[str, float]]:
    """Collects `{bench_id: {"median_ns": ..., "mean_ns": ...}}` from Criterion `new/estimates.json`."""
    results: dict[str, dict[str, float]] = {}
    if not criterion_dir.is_dir():
        return results
    for est_path in sorted(criterion_dir.rglob("new/estimates.json")):
        if min_mtime is not None:
            try:
                if est_path.stat().st_mtime < min_mtime:
                    continue
            except OSError:
                continue
        rel_dir = est_path.parent.parent.relative_to(criterion_dir)
        bench_id = "/".join(rel_dir.parts)
        try:
            data = json.loads(est_path.read_text(encoding="utf-8"))
            median_ns = float(data["median"]["point_estimate"])
            mean_ns = float(data["mean"]["point_estimate"])
        except (OSError, KeyError, TypeError, ValueError):
            continue
        results[bench_id] = {
            "median_ns": round(median_ns, 3),
            "mean_ns": round(mean_ns, 3),
        }
    return results


def _fmt_ns(ns: float) -> str:
    if ns >= 1_000_000.0:
        return f"{ns / 1_000_000.0:.2f} ms"
    if ns >= 1_000.0:
        return f"{ns / 1_000.0:.2f} us"
    return f"{ns:.2f} ns"


def cmd_bench(args: argparse.Namespace, passthrough: list[str]) -> int:
    if not check_cargo():
        return 1
    packages = args.package if args.package else list(BENCH_PACKAGES)
    header(f"BENCH ({', '.join(packages)})")
    cmd = cargo_cmd(args.toolchain, "bench")
    for pkg in packages:
        cmd += ["-p", pkg]
    cmd += ["--bench", "hot_paths"]
    extra = list(passthrough)
    if args.quick:
        extra = ["--warm-up-time", "0.5", "--measurement-time", "1.0", "--sample-size", "20", *extra]
    if extra:
        cmd += ["--", *extra]

    run_started = time.time() - 1.0
    code, _, ms = run(cmd, env=_cargo_env())
    if code != 0:
        err(f"Benchmarks failed ({fmt_time(ms)})")
        return code

    criterion_dir = _criterion_dir()
    estimates = _collect_criterion_estimates(criterion_dir, min_mtime=run_started)
    if not estimates:
        if args.compare is not None or args.save_baseline is not None:
            err(f"No Criterion estimates found under {criterion_dir} (cannot compare or save empty baseline)")
            return 1
        warn(f"No Criterion estimates found under {criterion_dir}")
        return 0
    ok(f"Benchmarks completed: {len(estimates)} cases ({fmt_time(ms)})")

    if args.compare is not None:
        base_path = Path(args.compare)
        if not base_path.is_absolute():
            base_path = ROOT_DIR / base_path
        if not base_path.is_file():
            err(f"Baseline file not found: {base_path} (run with --save-baseline first)")
            return 1
        try:
            baseline_doc = json.loads(base_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            err(f"Failed to read benchmark baseline {base_path}: {exc}")
            return 1
        if not isinstance(baseline_doc, dict) or not isinstance(baseline_doc.get("benchmarks"), dict):
            err(f"Malformed benchmark baseline {base_path}: expected object with 'benchmarks' mapping")
            return 1
        baseline_map: dict[str, dict[str, float]] = baseline_doc["benchmarks"]
        threshold = float(args.threshold)
        min_delta_ns = 5.0
        regressions: list[str] = []

        step(f"Comparing against {base_path} (max slowdown +{threshold:.1f}%, floor {min_delta_ns:.1f} ns):")
        print(f"  {'Benchmark':<44} {'Baseline':>12} {'Current':>12} {'Delta':>10}  Status")
        print(f"  {'-' * 44} {'-' * 12} {'-' * 12} {'-' * 10}  {'-' * 10}")
        for bench_id, cur in sorted(estimates.items()):
            cur_ns = cur["median_ns"]
            base_entry = baseline_map.get(bench_id)
            if base_entry is None:
                print(f"  {bench_id:<44} {'(new)':>12} {_fmt_ns(cur_ns):>12} {'n/a':>10}  NEW")
                continue
            try:
                base_ns = float(base_entry["median_ns"])
            except (KeyError, TypeError, ValueError) as exc:
                err(f"Malformed baseline entry '{bench_id}' in {base_path}: {exc}")
                return 1
            delta_ns = cur_ns - base_ns
            pct = (delta_ns / base_ns * 100.0) if base_ns > 0.0 else 0.0
            regressed = pct > threshold and delta_ns > min_delta_ns
            status = "REGRESSION" if regressed else ("FASTER" if pct < -threshold and -delta_ns > min_delta_ns else "OK")
            print(f"  {bench_id:<44} {_fmt_ns(base_ns):>12} {_fmt_ns(cur_ns):>12} {pct:+9.1f}%  {status}")
            if regressed:
                regressions.append(f"{bench_id} ({pct:+.1f}%, {_fmt_ns(base_ns)} -> {_fmt_ns(cur_ns)})")

        if regressions:
            err(f"Benchmark regression gate failed ({len(regressions)} regression(s)):")
            for r in regressions:
                err(f"  - {r}")
            return 1
        ok("Benchmark regression gate passed (0 regressions)")

    if args.save_baseline is not None:
        out_path = Path(args.save_baseline)
        if not out_path.is_absolute():
            out_path = ROOT_DIR / out_path
        out_path.parent.mkdir(parents=True, exist_ok=True)
        payload = {
            "schema_version": 1,
            "platform": f"{platform.system()}-{platform.machine()}",
            "packages": packages,
            "benchmarks": estimates,
        }
        tmp_path = out_path.with_suffix(out_path.suffix + ".tmp")
        tmp_path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        tmp_path.replace(out_path)
        ok(f"Saved benchmark baseline ({len(estimates)} cases) -> {out_path}")

    return 0


def cmd_xtask(rest: list[str], toolchain: str | None) -> int:
    if not check_cargo():
        return 1
    header(f"XTASK ({' '.join(rest) if rest else 'help'})")
    cmd = cargo_cmd(toolchain, "xtask", *rest)
    code, _, ms = run(cmd, env=_cargo_env())
    (ok if code == 0 else err)(f"xtask ({fmt_time(ms)})")
    return code


# ==============================================================================
# CLI Dispatch
# ==============================================================================


def _add_common_flags(p: argparse.ArgumentParser) -> None:
    p.add_argument("-d", "--debug", action="store_true", help="Use debug profile")
    p.add_argument("-p", "--package", action="append", default=[], help="Target crate (repeatable)")
    p.add_argument("--toolchain", default=None, help="Cargo toolchain override (e.g. 1.99.1)")


def main() -> int:
    C.init()
    raw_argv = sys.argv[1:]
    if not raw_argv or raw_argv[0] in ("h", "help", "-h", "--help"):
        print(HELP_TEXT)
        return 0

    argv, passthrough = split_passthrough(raw_argv)
    if not argv:
        print(HELP_TEXT)
        return 0

    cmd = argv[0]
    rest = argv[1:]

    if cmd in ("x", "xtask"):
        return cmd_xtask(rest + (["--", *passthrough] if passthrough else []), None)

    if cmd in ("b", "build"):
        p = argparse.ArgumentParser(prog="bootstrap.py build")
        _add_common_flags(p)
        return cmd_build(p.parse_args(rest), passthrough)

    if cmd in ("t", "test"):
        p = argparse.ArgumentParser(prog="bootstrap.py test")
        _add_common_flags(p)
        p.add_argument("-n", "--nocapture", action="store_true", help="Pass --nocapture")
        p.add_argument("--gpu", action="store_true", help="Run #[ignore] GPU tests")
        return cmd_test(p.parse_args(rest), passthrough)

    if cmd in ("c", "check"):
        p = argparse.ArgumentParser(prog="bootstrap.py check")
        _add_common_flags(p)
        return cmd_check(p.parse_args(rest))

    if cmd in ("bm", "bench"):
        p = argparse.ArgumentParser(prog="bootstrap.py bench")
        p.add_argument("-p", "--package", action="append", default=[], help="Target crate (repeatable)")
        p.add_argument("--toolchain", default=None, help="Cargo toolchain override (e.g. 1.99.1)")
        p.add_argument(
            "--save-baseline",
            nargs="?",
            const=str(DEFAULT_BENCH_BASELINE),
            default=None,
            help=f"Save JSON median baseline (default: {DEFAULT_BENCH_BASELINE.relative_to(ROOT_DIR)})",
        )
        p.add_argument(
            "--compare",
            nargs="?",
            const=str(DEFAULT_BENCH_BASELINE),
            default=None,
            help=f"Compare medians against JSON baseline (default: {DEFAULT_BENCH_BASELINE.relative_to(ROOT_DIR)})",
        )
        p.add_argument(
            "--threshold",
            type=float,
            default=25.0,
            help="Max allowed slowdown percentage for --compare (default: 25.0)",
        )
        p.add_argument(
            "--quick",
            action="store_true",
            help="Use fast Criterion settings (0.5s warmup, 1.0s measurement, 20 samples)",
        )
        return cmd_bench(p.parse_args(rest), passthrough)

    if cmd in ("s", "status"):
        p = argparse.ArgumentParser(prog="bootstrap.py status")
        p.add_argument("--toolchain", default=None, help="Cargo toolchain override")
        return cmd_status(p.parse_args(rest))

    if cmd in ("cl", "clean"):
        p = argparse.ArgumentParser(prog="bootstrap.py clean")
        p.add_argument("-p", "--package", action="append", default=[], help="Target crate (repeatable)")
        p.add_argument("--toolchain", default=None, help="Cargo toolchain override")
        p.add_argument("--sdk", action="store_true", help="Also remove SDKs installed by `deps dl` from .sdk")
        p.add_argument("--include-manual", action="store_true", help="With --sdk: also remove manually provisioned SDKs")
        return cmd_clean(p.parse_args(rest))

    if cmd in ("d", "deps"):
        if rest and rest[0] in ("h", "help", "-h", "--help"):
            print(HELP_TEXT)
            return 0
        if not rest or rest[0].startswith("-") or rest[0] == "all":
            sub_rest = rest[1:] if (rest and rest[0] == "all") else rest
            p = argparse.ArgumentParser(prog="bootstrap.py deps")
            p.add_argument("--dir", default=str(DEFAULT_SDK_DIR), help="Target SDK directory")
            p.add_argument("--only", action="append", default=[], help="Filter SDK(s)")
            p.add_argument("--dry-run", action="store_true", help="Preview without modifying system")
            p.add_argument("--force", action="store_true", help="Re-download existing public SDKs")
            p.add_argument("-y", "--yes", action="store_true", help="Non-interactive package install")
            p.add_argument("--nccl", action="store_true", help="Also install libnccl-dev (Linux apt)")
            return cmd_deps_all(p.parse_args(sub_rest))
        sub = rest[0]
        sub_rest = rest[1:]
        if sub in ("s", "status"):
            p = argparse.ArgumentParser(prog="bootstrap.py deps status")
            p.add_argument("--dir", default=str(DEFAULT_SDK_DIR), help="SDK root directory")
            ns = p.parse_args(sub_rest)
            return cmd_deps_status(Path(ns.dir).resolve())
        if sub in ("dl", "l", "download"):
            p = argparse.ArgumentParser(prog="bootstrap.py deps dl")
            p.add_argument("--dir", default=str(DEFAULT_SDK_DIR), help="Target SDK directory")
            p.add_argument("--only", action="append", default=[], help="Filter SDK(s)")
            p.add_argument("--dry-run", action="store_true", help="Preview without downloading")
            p.add_argument("--force", action="store_true", help="Re-download existing SDKs")
            p.add_argument("--allow-manual", action="store_true", help="Skip auth-gated SDKs")
            return cmd_deps_dl(p.parse_args(sub_rest))
        if sub == "sys":
            p = argparse.ArgumentParser(prog="bootstrap.py deps sys")
            p.add_argument("--dry-run", action="store_true", help="Preview package manager commands")
            p.add_argument("-y", "--yes", action="store_true", help="Non-interactive install")
            p.add_argument("--nccl", action="store_true", help="Also install libnccl-dev (Linux apt)")
            ns = p.parse_args(sub_rest)
            return cmd_deps_sys(dry_run=ns.dry_run, yes=ns.yes, with_nccl=ns.nccl)
        err(f"Unknown deps subcommand: {sub}")
        return 2

    if cmd in ("i", "install"):
        if rest and rest[0] in ("h", "help", "-h", "--help"):
            print(HELP_TEXT)
            return 0
        p = argparse.ArgumentParser(prog="bootstrap.py install")
        p.add_argument("-d", "--debug", action="store_true", help="Install debug profile")
        p.add_argument("--toolchain", default=None, help="Cargo toolchain override")
        return cmd_install(p.parse_args(rest), passthrough)

    if cmd == "py":
        if not rest or rest[0] in ("h", "help", "-h", "--help"):
            print(HELP_TEXT)
            return 0
        sub = rest[0]
        if sub not in ("dev", "build", "test", "stubs"):
            err(f"Unknown py subcommand: {sub} (expected `dev`, `build`, `test`, or `stubs`)")
            return 2
        if sub == "stubs":
            p = argparse.ArgumentParser(prog="bootstrap.py py stubs")
            p.add_argument("--toolchain", default=None, help="Cargo toolchain override")
            ns = p.parse_args(rest[1:])
            header("Python API: xtask py-stubs check")
            return cmd_py_stubs(toolchain=ns.toolchain)
        p = argparse.ArgumentParser(prog=f"bootstrap.py py {sub}")
        p.add_argument("--release", action="store_true", help="Build Python extension in release mode")
        ns = p.parse_args(rest[1:])
        return cmd_py(sub, release=ns.release)

    err(f"Unknown command: {cmd}")
    print(HELP_TEXT)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
