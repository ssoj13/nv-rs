//! OptiX SDK include-directory discovery shared by `build.rs` and runtime NVRTC compilation.
//!
//! **What.** [`include_dir`] returns the directory that holds `optix.h`: `OPTIX_ROOT/include` when
//! `OPTIX_ROOT` is set, otherwise the installed `OptiX SDK*` directory (under
//! `%ProgramData%\NVIDIA Corporation` on Windows, or `/opt/nvidia` / `$HOME` on Unix) with the
//! highest `OPTIX_VERSION`.
//! **Why.** OptiX 8+/9 shaders need modern device APIs (`optixTraverse`, `optixReorder`), and
//! directory order (oldest SDK first on NTFS) must not decide which SDK compiles them. One shared
//! implementation guarantees `build.rs` (`nvcc`) and runtime NVRTC always target the same headers.
//! **How.** Self-contained (`std` only) inside `nv-loader` and re-exported by `nv-kit::optix_sdk`.
//! An explicit `OPTIX_ROOT` that is empty or has no `optix.h` is an error and never falls back to
//! an installed SDK: the operator asked for that SDK.
//! **Used by** `nv-demo/build.rs`, `csg-render-optix/build.rs`, `nv-kit::optix_sdk`, and runtime
//! NVRTC shader compilation in `nv-demo` and `csg-render-optix`.

use std::path::{Path, PathBuf};

/// `OPTIX_VERSION` (e.g. `90000`) declared by `<include>/optix.h`, if readable.
fn header_version(include: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(include.join("optix.h")).ok()?;
    text.lines().find_map(|line| {
        let trimmed = line.trim();
        let after_hash = trimmed.strip_prefix('#')?.trim_start();
        let rest = after_hash.strip_prefix("define")?.trim_start();
        let value = rest.strip_prefix("OPTIX_VERSION")?;
        // Reject longer macro names that merely start with `OPTIX_VERSION`.
        if !value.starts_with(char::is_whitespace) {
            return None;
        }
        value.split_whitespace().next()?.parse().ok()
    })
}

/// Returns the OptiX include directory (the one containing `optix.h`).
///
/// # Errors
/// `OPTIX_ROOT` is set (including empty) without a valid `include/optix.h`, or no installed SDK
/// was found in standard platform locations.
pub fn include_dir() -> Result<PathBuf, String> {
    if let Some(root) = std::env::var_os("OPTIX_ROOT") {
        if root.is_empty() {
            return Err("OPTIX_ROOT is set but empty".to_string());
        }
        let inc = PathBuf::from(root).join("include");
        if inc.join("optix.h").is_file() {
            return Ok(inc);
        }
        return Err(format!(
            "OPTIX_ROOT is set but {} has no optix.h",
            inc.display()
        ));
    }

    let mut candidates = Vec::new();
    let mut searched = Vec::new();
    if let Some(program_data) = std::env::var_os("ProgramData")
        && !program_data.is_empty()
    {
        let base = PathBuf::from(program_data).join("NVIDIA Corporation");
        searched.push(base.clone());
        if let Ok(entries) = std::fs::read_dir(&base) {
            candidates.extend(
                entries
                    .flatten()
                    .filter(|entry| entry.file_name().to_string_lossy().starts_with("OptiX SDK"))
                    .map(|entry| entry.path().join("include")),
            );
        }
    }
    #[cfg(not(windows))]
    {
        for base in [
            Some(PathBuf::from("/opt/nvidia")),
            std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(PathBuf::from),
        ]
        .into_iter()
        .flatten()
        {
            searched.push(base.clone());
            if let Ok(entries) = std::fs::read_dir(&base) {
                candidates.extend(
                    entries
                        .flatten()
                        .filter(|entry| {
                            let name = entry.file_name();
                            let s = name.to_string_lossy();
                            s.starts_with("NVIDIA-OptiX-SDK")
                                || s.starts_with("OptiX SDK")
                                || s.starts_with("optix")
                        })
                        .map(|entry| entry.path().join("include")),
                );
            }
        }
    }

    highest_version(candidates.into_iter()).ok_or_else(|| {
        if searched.is_empty() {
            "OPTIX_ROOT is not set and no standard OptiX SDK directory is configured".to_string()
        } else {
            let locs = searched
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            format!("OPTIX_ROOT is not set and no OptiX SDK with optix.h found under {locs}")
        }
    })
}

/// The include directory whose `optix.h` declares the highest `OPTIX_VERSION`; directories
/// without a readable version are skipped. Ties break deterministically by path.
fn highest_version(includes: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    includes
        .filter_map(|inc| header_version(&inc).map(|ver| (ver, inc)))
        .max_by(|(va, pa), (vb, pb)| va.cmp(vb).then_with(|| pa.cmp(pb)))
        .map(|(_, inc)| inc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempSdkDir {
        root: PathBuf,
        include: PathBuf,
    }

    impl Drop for TempSdkDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// Creates `<tmp>/nv_loader_optix_sdk_<tag>_<pid>_<seq>/include/optix.h` with `body` and
    /// cleans up the temp tree automatically on drop.
    fn fake_sdk(tag: &str, body: &str) -> TempSdkDir {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "nv_loader_optix_sdk_{tag}_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let include = root.join("include");
        std::fs::create_dir_all(&include).expect("create fake SDK include dir");
        std::fs::write(include.join("optix.h"), body).expect("write fake optix.h");
        TempSdkDir { root, include }
    }

    #[test]
    fn header_version_reads_the_exact_macro_only() {
        let sdk = fake_sdk(
            "ver",
            "#define OPTIX_VERSION_MAJOR 9\n# define OPTIX_VERSION 90100 // trailing comment\n",
        );
        assert_eq!(header_version(&sdk.include), Some(90100));
        let none = fake_sdk("nover", "#define OPTIX_VERSION_MAJOR 9\n");
        assert_eq!(header_version(&none.include), None);
    }

    #[test]
    fn highest_version_wins_regardless_of_order() {
        let old = fake_sdk("old", "#define OPTIX_VERSION 70700\n");
        let new = fake_sdk("new", "#define OPTIX_VERSION 90000\n");
        let missing = old.include.with_file_name("no_such_include");
        for order in [
            vec![old.include.clone(), new.include.clone(), missing.clone()],
            vec![missing, new.include.clone(), old.include.clone()],
        ] {
            assert_eq!(
                highest_version(order.into_iter()),
                Some(new.include.clone())
            );
        }
        assert_eq!(highest_version(std::iter::empty()), None);
    }

    #[test]
    fn highest_version_breaks_ties_deterministically() {
        let a = fake_sdk("tie_a", "#define OPTIX_VERSION 90100\n");
        let b = fake_sdk("tie_b", "#define OPTIX_VERSION 90100\n");
        let expected = std::cmp::max(a.include.clone(), b.include.clone());
        assert_eq!(
            highest_version([a.include.clone(), b.include.clone()].into_iter()),
            Some(expected.clone())
        );
        assert_eq!(
            highest_version([b.include.clone(), a.include.clone()].into_iter()),
            Some(expected)
        );
    }
}
