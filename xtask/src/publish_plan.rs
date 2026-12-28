//! Topological crates.io publish-order planner and metadata readiness audit (`publish-plan`).
//!
//! **What.** Reads `cargo metadata --no-deps --format-version 1`, filters all publishable
//! workspace crates (`publish != []`), validates crates.io metadata hygiene (description, license,
//! repository, homepage, documentation, readme, authors, keywords, categories, uniform `nv-*`
//! naming, zero git normal/build dependencies, explicit version requirements on path deps), and
//! groups crates into deterministic Kahn topological publish waves.
//!
//! **Why.** Publishing 48 interdependent crates to crates.io in the wrong order fails halfway
//! through and wastes manual time. Keeping this check in `xtask` and CI guarantees the workspace
//! stays publish-ready on every commit without ever invoking `cargo publish`.
//!
//! **Uses.** `serde`, `serde_json`, `cargo metadata`.
//! **Used by.** `xtask` CLI (`cargo xtask publish-plan [--check] [--json]`) and `.github/workflows/ci.yml`.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

const PUBLISH_PLAN_HELP: &str = "\
usage: cargo xtask publish-plan|pub|u [--check] [--json]
  (default)   print deterministic topological publish waves and readiness summary
  --check     fail non-zero if any publishable crate has metadata, git-dep, or cycle issues
  --json      emit machine-readable JSON wave plan
example: cargo xtask publish-plan --check";

#[derive(Debug, Deserialize)]
struct CargoMetadata {
    packages: Vec<MetaPackage>,
    workspace_members: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct MetaPackage {
    id: String,
    name: String,
    version: String,
    publish: Option<Vec<String>>,
    description: Option<String>,
    license: Option<String>,
    repository: Option<String>,
    homepage: Option<String>,
    documentation: Option<String>,
    readme: Option<String>,
    #[serde(default)]
    authors: Vec<String>,
    #[serde(default)]
    keywords: Vec<String>,
    #[serde(default)]
    categories: Vec<String>,
    #[serde(default)]
    dependencies: Vec<MetaDep>,
}

#[derive(Debug, Deserialize)]
struct MetaDep {
    name: String,
    req: String,
    kind: Option<String>,
    source: Option<String>,
    path: Option<String>,
}

/// Machine-readable publish wave report.
#[derive(Debug, Serialize)]
struct PlanReport {
    publishable_count: usize,
    wave_count: usize,
    waves: Vec<Vec<String>>,
    issues: Vec<String>,
}

/// Runs `cargo xtask publish-plan`.
pub fn run(root: &Path, args: &[&str]) -> Result<String, String> {
    let mut check_mode = false;
    let mut json_mode = false;
    for &arg in args {
        match arg {
            "help" | "--help" | "-h" => return Ok(PUBLISH_PLAN_HELP.to_string()),
            "--check" | "-c" => check_mode = true,
            "--json" => json_mode = true,
            other => {
                return Err(format!("unknown argument `{other}`\n{PUBLISH_PLAN_HELP}"));
            }
        }
    }

    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .current_dir(root)
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .output()
        .map_err(|e| format!("failed to run `cargo metadata`: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("`cargo metadata` failed:\n{stderr}"));
    }

    let meta: CargoMetadata = serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("failed to parse `cargo metadata` JSON: {e}"))?;

    let report = build_plan(&meta)?;
    if check_mode && !report.issues.is_empty() {
        let mut msg = format!(
            "publish-plan check failed ({} issue(s) across {} publishable crates):\n",
            report.issues.len(),
            report.publishable_count
        );
        for issue in &report.issues {
            msg.push_str("  - ");
            msg.push_str(issue);
            msg.push('\n');
        }
        return Err(msg);
    }

    if json_mode {
        return serde_json::to_string_pretty(&report)
            .map_err(|e| format!("failed to serialize publish plan JSON: {e}"));
    }

    Ok(format_report(&report))
}

fn is_publishable(pkg: &MetaPackage) -> bool {
    match &pkg.publish {
        None => true,
        Some(registries) => !registries.is_empty(),
    }
}

fn is_dev_dep(dep: &MetaDep) -> bool {
    dep.kind.as_deref() == Some("dev")
}

fn build_plan(meta: &CargoMetadata) -> Result<PlanReport, String> {
    let member_ids: BTreeSet<&str> = meta.workspace_members.iter().map(String::as_str).collect();
    let publishable: BTreeMap<&str, &MetaPackage> = meta
        .packages
        .iter()
        .filter(|p| member_ids.contains(p.id.as_str()) && is_publishable(p))
        .map(|p| (p.name.as_str(), p))
        .collect();

    let mut issues = Vec::new();
    let mut deps_map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for (&name, &pkg) in &publishable {
        if !name.starts_with("nv-") {
            issues.push(format!("{name}: publishable crate lacks `nv-` prefix"));
        }
        audit_metadata(pkg, &mut issues);

        let mut internal_deps = BTreeSet::new();
        for dep in &pkg.dependencies {
            if is_dev_dep(dep) {
                continue;
            }
            if let Some(src) = &dep.source
                && src.starts_with("git+")
            {
                issues.push(format!(
                    "{name}: non-dev dependency `{}` uses a git source ({src})",
                    dep.name
                ));
            }
            if dep.path.is_some() && dep.req == "*" {
                issues.push(format!(
                    "{name}: path dependency `{}` is missing an explicit version requirement",
                    dep.name
                ));
            }
            if publishable.contains_key(dep.name.as_str()) {
                internal_deps.insert(dep.name.clone());
            } else if dep.path.is_some() {
                issues.push(format!(
                    "{name}: depends on non-publishable workspace crate `{}`",
                    dep.name
                ));
            }
        }
        deps_map.insert(name.to_string(), internal_deps);
    }

    let waves = topo_waves(&deps_map)?;
    Ok(PlanReport {
        publishable_count: publishable.len(),
        wave_count: waves.len(),
        waves,
        issues,
    })
}

fn audit_metadata(pkg: &MetaPackage, issues: &mut Vec<String>) {
    let name = &pkg.name;
    let check_nonempty = |field: &str, val: Option<&str>, issues: &mut Vec<String>| {
        if val.is_none_or(|s| s.trim().is_empty()) {
            issues.push(format!(
                "{name}: missing required crates.io field `{field}`"
            ));
        }
    };
    check_nonempty("description", pkg.description.as_deref(), issues);
    check_nonempty("license", pkg.license.as_deref(), issues);
    check_nonempty("repository", pkg.repository.as_deref(), issues);
    check_nonempty("homepage", pkg.homepage.as_deref(), issues);
    check_nonempty("documentation", pkg.documentation.as_deref(), issues);
    check_nonempty("readme", pkg.readme.as_deref(), issues);

    if pkg.authors.is_empty() {
        issues.push(format!("{name}: `authors` is empty"));
    }
    if pkg.keywords.is_empty() || pkg.keywords.len() > 5 {
        issues.push(format!(
            "{name}: `keywords` must contain 1..=5 entries (found {})",
            pkg.keywords.len()
        ));
    }
    if pkg.categories.is_empty() || pkg.categories.len() > 5 {
        issues.push(format!(
            "{name}: `categories` must contain 1..=5 entries (found {})",
            pkg.categories.len()
        ));
    }
    if pkg.version.trim().is_empty() {
        issues.push(format!("{name}: `version` is empty"));
    }
}

/// Deterministic Kahn topological wave layering (alphabetical within every wave).
fn topo_waves(deps: &BTreeMap<String, BTreeSet<String>>) -> Result<Vec<Vec<String>>, String> {
    let mut remaining: BTreeMap<String, BTreeSet<String>> = deps.clone();
    let mut waves = Vec::new();

    while !remaining.is_empty() {
        let ready: Vec<String> = remaining
            .iter()
            .filter(|(_, d)| d.is_empty())
            .map(|(k, _)| k.clone())
            .collect();
        if ready.is_empty() {
            let stuck: Vec<&str> = remaining.keys().map(String::as_str).collect();
            return Err(format!(
                "dependency cycle detected among publishable crates: {}",
                stuck.join(", ")
            ));
        }
        for name in &ready {
            remaining.remove(name);
        }
        for d in remaining.values_mut() {
            for name in &ready {
                d.remove(name);
            }
        }
        waves.push(ready);
    }

    Ok(waves)
}

fn format_report(report: &PlanReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "crates.io publish plan: {} publishable crates in {} topological waves\n",
        report.publishable_count, report.wave_count
    ));
    for (idx, wave) in report.waves.iter().enumerate() {
        out.push_str(&format!(
            "  wave {idx} ({:>2}): {}\n",
            wave.len(),
            wave.join(", ")
        ));
    }
    if report.issues.is_empty() {
        out.push_str("readiness: OK (0 metadata, git-dependency, or cycle issues)\n");
    } else {
        out.push_str(&format!("readiness: {} issue(s):\n", report.issues.len()));
        for issue in &report.issues {
            out.push_str(&format!("  - {issue}\n"));
        }
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topo_waves_layers_dag_deterministically() {
        let mut deps = BTreeMap::new();
        deps.insert("nv-loader".into(), BTreeSet::new());
        deps.insert("nv-bindgen".into(), BTreeSet::new());
        deps.insert(
            "nv-ml-sys".into(),
            ["nv-loader", "nv-bindgen"]
                .into_iter()
                .map(String::from)
                .collect(),
        );
        deps.insert(
            "nv-ml".into(),
            ["nv-ml-sys"].into_iter().map(String::from).collect(),
        );
        deps.insert(
            "nv-rs".into(),
            ["nv-loader", "nv-ml"]
                .into_iter()
                .map(String::from)
                .collect(),
        );

        let waves = topo_waves(&deps).expect("acyclic DAG");
        assert_eq!(
            waves,
            vec![
                vec!["nv-bindgen".to_string(), "nv-loader".to_string()],
                vec!["nv-ml-sys".to_string()],
                vec!["nv-ml".to_string()],
                vec!["nv-rs".to_string()],
            ]
        );
    }

    #[test]
    fn topo_waves_rejects_cycles() {
        let mut deps = BTreeMap::new();
        deps.insert("nv-a".into(), ["nv-b".to_string()].into_iter().collect());
        deps.insert("nv-b".into(), ["nv-a".to_string()].into_iter().collect());
        let err = topo_waves(&deps).expect_err("cycle must fail");
        assert!(err.contains("cycle"), "{err}");
    }
}
