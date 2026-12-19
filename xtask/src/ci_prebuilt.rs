//! Test binaries built on one machine and run on another: `cargo xtask ci --build-tests DIR --target
//! TRIPLE -p PKG...` builds the packages' test targets for `TRIPLE` and collects them in `DIR`, and
//! `cargo xtask ci --shard K/N --prebuilt DIR -p PKG...` runs a shard from `DIR` without building.
//!
//! The Windows gate cross-compiles once on a Linux runner and its shards only run the result on
//! Windows, so no shard spends time compiling there (`.github/workflows/windows-xwin-gate.yml`).
//!
//! `DIR/bin/` holds each test executable under cargo's own (hashed, so unique) file name, and
//! `DIR/tests.json` lists them: `{"binaries": [{"key", "package", "manifest", "exe"}, ...],
//! "bins": {"lightcraft-cli": "lightcraft-cli.exe", ...}}`, with `manifest` relative to the
//! workspace root (forward slashes) and `exe` a file name under `bin/`. `bins` maps the packages'
//! own binary targets (what their integration tests start) to their file names under `bin/`; a
//! manifest without it lists none.
//!
//! A prebuilt run gives every test process `NEXTEST_BIN_EXE_<name>` and `NEXTEST_BIN_EXE_<name with
//! `-` as `_`>` set to the absolute path of each such binary (nextest's convention), since the
//! compile-time `CARGO_BIN_EXE_<name>` points into the build machine's target directory.

use crate::test::{self, Binary};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The manifest's file name in the directory.
const MANIFEST: &str = "tests.json";
/// The sub-directory the executables are in.
const BIN: &str = "bin";

/// `--NAME VALUE` in `args`: the value, `None` when the option is absent.
fn value<'a>(args: &[&'a str], name: &str) -> Result<Option<&'a str>, String> {
    let Some(i) = args.iter().position(|a| *a == name) else { return Ok(None) };
    args.get(i + 1).copied().filter(|v| !v.starts_with('-') && !v.is_empty()).map(Some).ok_or_else(|| format!("ci: {name} needs a value"))
}

/// `ci --shard ... --prebuilt DIR`: the directory (absolute), or `None` without the option. It
/// needs `--shard` and at least one `-p` (the workspace-wide extras of shard 1 build with cargo).
pub(crate) fn option(args: &[&str], shard: bool, has_packages: bool) -> Result<Option<PathBuf>, String> {
    let Some(dir) = value(args, "--prebuilt")? else { return Ok(None) };
    if !shard {
        return Err("ci: --prebuilt only applies to --shard".into());
    }
    if !has_packages {
        return Err("ci: --prebuilt needs -p (the packages whose test binaries were built into it)".into());
    }
    std::path::absolute(dir).map(Some).map_err(|e| format!("ci: --prebuilt {dir}: {e}"))
}

/// The package selection (`-p`, `--package`) of `args`.
fn packages(args: &[&str]) -> Result<BTreeSet<String>, String> {
    let mut out = BTreeSet::new();
    for (i, a) in args.iter().enumerate().filter(|(_, a)| matches!(**a, "-p" | "--package")) {
        out.insert((*args.get(i + 1).ok_or_else(|| format!("ci: {a} needs a package name"))?).to_owned());
    }
    Ok(out)
}

/// `cargo xtask ci --build-tests DIR --target TRIPLE -p PKG...`.
pub(crate) fn cmd_build_tests(root: &Path, args: &[&str]) -> Result<(), String> {
    let (dir, target, packages) = (value(args, "--build-tests")?, value(args, "--target")?, packages(args)?);
    let (Some(dir), Some(target)) = (dir, target) else {
        return Err("ci: --build-tests DIR needs --target TRIPLE".into());
    };
    if packages.is_empty() {
        return Err("ci: --build-tests needs -p PKG...".into());
    }
    let known = ["--build-tests", "--target", "-p", "--package"];
    let skip: Vec<usize> = args.iter().enumerate().filter(|(_, a)| known.contains(a)).map(|(i, _)| i + 1).collect();
    if let Some((_, other)) = args.iter().enumerate().find(|(i, a)| !known.contains(a) && !skip.contains(i)) {
        return Err(format!("ci: --build-tests takes only --target and -p, not `{other}`"));
    }
    let dir = std::path::absolute(dir).map_err(|e| format!("ci: --build-tests {dir}: {e}"))?;
    let selected = test::packages(&crate::metadata()?, &packages)?;
    let (binaries, bins) = test::build_only_with_bins(&selected, &["--target", target])?;
    if binaries.is_empty() {
        return Err(format!("ci: no test binaries in {}", packages.iter().map(String::as_str).collect::<Vec<_>>().join(", ")));
    }
    let bin = dir.join(BIN);
    std::fs::create_dir_all(&bin).map_err(|e| format!("{}: {e}", bin.display()))?;
    for b in &binaries {
        let name = Path::new(&b.exe).file_name().ok_or_else(|| format!("{}: not a file", b.exe))?;
        std::fs::copy(&b.exe, bin.join(name)).map_err(|e| format!("copy {}: {e}", b.exe))?;
    }
    for (_, exe) in &bins {
        let name = Path::new(exe).file_name().ok_or_else(|| format!("{exe}: not a file"))?;
        std::fs::copy(exe, bin.join(name)).map_err(|e| format!("copy {exe}: {e}"))?;
    }
    let manifest = dir.join(MANIFEST);
    std::fs::write(&manifest, to_json(root, &binaries, &bins)?).map_err(|e| format!("{}: {e}", manifest.display()))?;
    println!("wrote {} test binaries to {} and their list to {}", binaries.len(), bin.display(), manifest.display());
    Ok(())
}

/// The manifest for `binaries` and the packages' `bins` (target name, executable): paths relative
/// to `root`.
fn to_json(root: &Path, binaries: &[Binary], bins: &[(String, String)]) -> Result<String, String> {
    let mut entries = Vec::new();
    for b in binaries {
        let manifest = Path::new(&b.manifest)
            .strip_prefix(root)
            .map_err(|_| format!("{} is not under the workspace root {}", b.manifest, root.display()))?
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let exe = Path::new(&b.exe).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        entries.push(serde_json::json!({"key": b.key, "package": b.package, "manifest": manifest, "exe": exe}));
    }
    let bins: BTreeMap<&str, String> = bins
        .iter()
        .map(|(name, exe)| (name.as_str(), Path::new(exe).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()))
        .collect();
    serde_json::to_string_pretty(&serde_json::json!({ "binaries": entries, "bins": bins })).map(|j| j + "\n").map_err(|e| e.to_string())
}

/// `relative` (stored with `/`) under `base`, component by component so the separators are native.
fn join_relative(base: &Path, relative: &str) -> PathBuf {
    relative.split('/').filter(|c| !c.is_empty()).fold(base.to_path_buf(), |p, c| p.join(c))
}

/// The binaries a manifest lists, with `manifest` under `root` and `exe` under `dir/bin`; only
/// those of `packages` when it isn't empty. Also the `NEXTEST_BIN_EXE_*` variables for its `bins`.
fn from_json(json: &str, root: &Path, dir: &Path, packages: &BTreeSet<String>) -> Result<(Vec<Binary>, Vec<(String, String)>), String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("bad JSON: {e}"))?;
    let entries = v["binaries"].as_array().ok_or("`binaries` must be a list")?;
    let mut out = Vec::new();
    for e in entries {
        let field = |name: &str| e[name].as_str().map(str::to_owned).ok_or_else(|| format!("an entry lacks `{name}`: {e}"));
        let package = field("package")?;
        if !packages.is_empty() && !packages.contains(&package) {
            continue;
        }
        let (manifest, exe) = (join_relative(root, &field("manifest")?), dir.join(BIN).join(field("exe")?));
        out.push(Binary { key: field("key")?, package, manifest: manifest.to_string_lossy().into_owned(), exe: exe.to_string_lossy().into_owned() });
    }
    out.sort_by(|a, b| (&a.package, &a.exe).cmp(&(&b.package, &b.exe)));
    let mut env = Vec::new();
    for (name, file) in v["bins"].as_object().into_iter().flatten() {
        let file = file.as_str().ok_or_else(|| format!("`bins` entry {name} must be a file name"))?;
        let path = dir.join(BIN).join(file).to_string_lossy().into_owned();
        env.push((format!("NEXTEST_BIN_EXE_{name}"), path.clone()));
        if name.contains('-') {
            env.push((format!("NEXTEST_BIN_EXE_{}", name.replace('-', "_")), path));
        }
    }
    Ok((out, env))
}

/// The prebuilt test binaries in `dir` ([`cmd_build_tests`]) of `packages`, and the environment
/// that points their tests at the packages' own binaries.
pub(crate) fn load(root: &Path, dir: &Path, packages: &BTreeSet<String>) -> Result<(Vec<Binary>, Vec<(String, String)>), String> {
    let path = dir.join(MANIFEST);
    let json = std::fs::read_to_string(&path).map_err(|e| format!("--prebuilt: cannot read {}: {e}", path.display()))?;
    let (binaries, env) = from_json(&json, root, dir, packages).map_err(|e| format!("--prebuilt: {}: {e}", path.display()))?;
    eprintln!("ci: {} prebuilt test binaries from {}", binaries.len(), dir.display());
    Ok((binaries, env))
}

/// The simple string entries of the `[env]` table in `.cargo/config.toml` text: `KEY = "value"`.
/// Inline tables (`{ value = ..., force = true }`) are left out.
fn parse_config_env(text: &str) -> Vec<(String, String)> {
    let mut in_env = false;
    let mut out = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_env = line == "[env]";
        } else if in_env && let Some((key, val)) = line.split_once('=') {
            let val = val.trim();
            if let Some(val) = val.strip_prefix('"').and_then(|v| v.split_once('"')).map(|(v, _)| v) {
                out.push((key.trim().to_owned(), val.to_owned()));
            }
        }
    }
    out
}

/// The `[env]` entries of the workspace's `.cargo/config.toml` that the environment doesn't set:
/// what cargo gives the processes `cargo xtask` starts, and a test binary xtask starts itself
/// (a prebuilt xtask run outside cargo) would otherwise miss, such as the larger test stack.
pub(crate) fn config_env(root: &Path) -> Vec<(String, String)> {
    let text = std::fs::read_to_string(root.join(".cargo").join("config.toml")).unwrap_or_default();
    parse_config_env(&text).into_iter().filter(|(k, _)| std::env::var_os(k).is_none()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bin(root: &Path, package: &str, exe: &str) -> Binary {
        Binary {
            key: format!("{package}/lib/{package}"),
            package: package.to_owned(),
            manifest: root.join("crates").join(package).join("Cargo.toml").to_string_lossy().into_owned(),
            exe: format!("/somewhere/else/{exe}"),
        }
    }

    #[test]
    fn the_manifest_round_trips_with_paths_made_relative_and_back() {
        let (root, dir) = (std::env::temp_dir().join("xtask-root"), std::env::temp_dir().join("xtask-prebuilt"));
        let built = [bin(&root, "a", "a-1.exe"), bin(&root, "b", "b-2.exe")];
        let bins = [("lightcraft-cli".to_owned(), "/somewhere/else/lightcraft-cli.exe".to_owned())];
        let json = to_json(&root, &built, &bins).expect("inside the root");
        assert!(json.contains("\"crates/a/Cargo.toml\""), "forward slashes, relative: {json}");
        let (all, env) = from_json(&json, &root, &dir, &BTreeSet::new()).expect("reads back");
        let exe = dir.join("bin").join("lightcraft-cli.exe").to_string_lossy().into_owned();
        assert_eq!(
            env,
            [("NEXTEST_BIN_EXE_lightcraft-cli".to_owned(), exe.clone()), ("NEXTEST_BIN_EXE_lightcraft_cli".to_owned(), exe)],
            "both spellings, absolute"
        );
        let (none, no_env) = from_json(r#"{"binaries": []}"#, &root, &dir, &BTreeSet::new()).expect("an old manifest");
        assert!(none.is_empty() && no_env.is_empty(), "a missing `bins` is none");
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].manifest, built[0].manifest, "relative becomes absolute under the new root");
        assert_eq!(Path::new(&all[0].exe), dir.join("bin").join("a-1.exe"));
        let (only_b, _) = from_json(&json, &root, &dir, &["b".to_owned()].into_iter().collect()).expect("reads back");
        assert_eq!(only_b.iter().map(|b| b.package.as_str()).collect::<Vec<_>>(), ["b"]);
    }

    #[test]
    fn a_manifest_outside_the_root_or_a_broken_list_is_an_error() {
        let root = std::env::temp_dir().join("xtask-root");
        assert!(to_json(&root, &[bin(&root.join("elsewhere"), "a", "a.exe")], &[]).is_ok(), "below the root is fine");
        assert!(to_json(&root.join("sub"), &[bin(&root, "a", "a.exe")], &[]).is_err());
        assert!(from_json("{}", &root, &root, &BTreeSet::new()).is_err());
        assert!(from_json(r#"{"binaries": [{"key": "k"}]}"#, &root, &root, &BTreeSet::new()).is_err());
    }

    #[test]
    fn the_config_env_table_gives_its_plain_string_entries() {
        let text = "[alias]\nxtask = \"run\"\n\n[env]\n# stack\nRUST_MIN_STACK = \"16777216\"\nFORCED = { value = \"1\", force = true }\n\n[build]\nA = \"no\"\n";
        assert_eq!(parse_config_env(text), [("RUST_MIN_STACK".to_owned(), "16777216".to_owned())]);
    }
}
