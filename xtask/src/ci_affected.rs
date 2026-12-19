//! `cargo xtask ci --shard K/N --affected [--base REF]`: a pull request's shard runs only the tests
//! the change can affect. The changed packages ([`ci_quick::plan`], embedded files included) plus
//! every workspace package that depends on them, transitively. A change to anything that can alter
//! how every package builds (the toolchain, a manifest, CI itself, xtask) keeps the full shard.

use super::{ci_quick, metadata};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Whether a change to `path` (relative to the root) keeps the full gate: stricter than
/// `--quick`'s workspace-wide list, because features unify across the workspace, so any manifest
/// can change how other packages build, and xtask and the workflows decide what runs at all.
pub(crate) fn full_gate_path(path: &str) -> bool {
    let file = path.rsplit('/').next().unwrap_or(path);
    path.starts_with("xtask/")
        || path.starts_with(".github/workflows/")
        || path.starts_with(".cargo/")
        || file == "Cargo.toml"
        || file.starts_with("rust-toolchain")
}

/// `seed` and every package that depends on one of them, directly or not. `deps` maps a package to
/// the workspace packages it depends on (normal, dev and build).
pub(crate) fn with_dependents(seed: &BTreeSet<String>, deps: &BTreeMap<String, BTreeSet<String>>) -> BTreeSet<String> {
    let mut out = seed.clone();
    loop {
        let more: Vec<&String> = deps.iter().filter(|(p, ds)| !out.contains(*p) && ds.iter().any(|d| out.contains(d))).map(|(p, _)| p).collect();
        if more.is_empty() {
            return out;
        }
        out.extend(more.into_iter().cloned());
    }
}

/// Each workspace package's path dependencies, from `cargo metadata --no-deps`.
fn workspace_deps(metadata: &serde_json::Value) -> BTreeMap<String, BTreeSet<String>> {
    let packages = metadata["packages"].as_array().into_iter().flatten();
    packages
        .filter_map(|p| {
            let deps = p["dependencies"].as_array().into_iter().flatten();
            let local = deps.filter(|d| d.get("path").is_some_and(|v| !v.is_null())).filter_map(|d| d["name"].as_str()).map(str::to_owned);
            Some((p["name"].as_str()?.to_owned(), local.collect()))
        })
        .collect()
}

/// The packages this shard tests: `None` for the full shard (a change that keeps the full gate),
/// else the affected packages, limited to `only` (`-p`) when it isn't empty. The set can be
/// empty: nothing this change affects has tests here. Prints the base and what was chosen.
pub(crate) fn scope(root: &Path, base: Option<&str>, only: &BTreeSet<String>) -> Result<Option<BTreeSet<String>>, String> {
    let (base, files) = ci_quick::tracked_changes(root, base)?;
    let metadata = metadata()?;
    let plan = ci_quick::plan(&files, &ci_quick::packages(root, &metadata), base);
    let wide = files.iter().find(|f| full_gate_path(&f.path)).map(|f| f.path.as_str());
    eprintln!("ci --affected: {} changed file(s) since {}", plan.files, plan.base);
    if wide.is_some() || plan.workspace_wide {
        eprintln!("  full gate: {} changed", wide.unwrap_or("a workspace-wide file"));
        return Ok(None);
    }
    let mut affected = with_dependents(&plan.packages, &workspace_deps(&metadata));
    if !only.is_empty() {
        affected.retain(|p| only.contains(p));
    }
    let names: Vec<&str> = affected.iter().map(String::as_str).collect();
    eprintln!(
        "  affected packages{}: {}",
        if only.is_empty() { "" } else { " (within -p)" },
        if names.is_empty() { "none".to_owned() } else { names.join(", ") }
    );
    Ok(Some(affected))
}

/// The line that says an affected shard ran nothing, so it never looks like a full pass.
pub(crate) fn nothing_to_run(k: usize, n: usize) -> String {
    format!("ci --shard {k}/{n} --affected: no package this change affects has tests here; nothing to run")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    #[test]
    fn dependents_follow_the_chain_and_leave_unrelated_packages_out() {
        let deps: BTreeMap<String, BTreeSet<String>> =
            [("a", &["b"][..]), ("b", &["c"]), ("c", &[]), ("d", &[])].into_iter().map(|(p, ds)| (p.to_owned(), set(ds))).collect();
        assert_eq!(with_dependents(&set(&["c"]), &deps), set(&["a", "b", "c"]));
        assert_eq!(with_dependents(&set(&["a"]), &deps), set(&["a"]), "nothing depends on a");
        assert!(with_dependents(&set(&[]), &deps).is_empty());
    }

    #[test]
    fn dependencies_come_from_path_entries_only() {
        let metadata = serde_json::json!({"packages": [
            {"name": "a", "dependencies": [{"name": "b", "path": "/w/b"}, {"name": "serde", "path": null}]},
            {"name": "b", "dependencies": []},
        ]});
        assert_eq!(workspace_deps(&metadata)["a"], set(&["b"]));
    }

    #[test]
    fn manifests_ci_and_xtask_keep_the_full_gate_but_sources_do_not() {
        for path in
            ["Cargo.toml", "crates/raw/Cargo.toml", ".github/workflows/ci.yml", "xtask/shard-map.json", "rust-toolchain.toml", ".cargo/config.toml"]
        {
            assert!(full_gate_path(path), "{path}");
        }
        for path in ["crates/raw/src/lib.rs", "docs/gaps.md", ".github/CODEOWNERS", "crates/raw/tests/it/main.rs"] {
            assert!(!full_gate_path(path), "{path}");
        }
    }
}
