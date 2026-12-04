//! LightCraft's libtest archive contract. The gate transports this directory; this module owns
//! which executables, tests, and runtime inputs make an equivalent LightCraft test shard.

use super::shard::{self, Map, Shard, TestBinary};
use super::{Command, Path, PathBuf, cargo, ci_lock, ci_report, run};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::Component;

const VERSION: u32 = 1;
const MANIFEST: &str = "manifest.json";
const DOCTEST_ARGS: &[&str] = &["test", "--locked", "--no-fail-fast", "--workspace", "--doc"];
const CLI_HARNESS: &str = "lightcraft-cli/test/it";
const XTASK_HARNESS: &str = "xtask/test/it";
// Binary target, integration harness using it, and relocation environment variable.
const HELPERS: [(&str, &str, &str); 2] =
    [("lightcraft-cli", CLI_HARNESS, "NEXTEST_BIN_EXE_lightcraft_cli"), ("xtask", XTASK_HARNESS, "LIGHTCRAFT_XTASK_BIN")];

pub(crate) fn is_helper(target: &str) -> bool {
    HELPERS.iter().any(|&(name, _, _)| target == name)
}

#[derive(Debug, Eq, PartialEq)]
struct Inputs {
    checkout: PathBuf,
    commit: String,
    lock_sha256: String,
    map_sha256: String,
    rustc: String,
    fonts: Option<String>,
    i18n: Option<String>,
    repository: Option<String>,
    run: Option<String>,
}

#[derive(Debug, Eq, PartialEq)]
struct Executable {
    file: PathBuf,
    sha256: String,
}

#[derive(Debug, Eq, PartialEq)]
struct Case {
    name: String,
    ignored: bool,
    shard: usize,
}

#[derive(Debug, Eq, PartialEq)]
struct Harness {
    key: String,
    manifest: PathBuf,
    exe: Executable,
    cases: Vec<Case>,
}

#[derive(Debug, Eq, PartialEq)]
struct Manifest {
    version: u32,
    inputs: Inputs,
    shards: usize,
    // The producer writes this manifest only after this blocking command passed on the build runner.
    doctests_on_build: Vec<String>,
    helpers: BTreeMap<String, Executable>,
    harnesses: Vec<Harness>,
}

// Use xtask's existing serde_json dependency. The producer's versioned format is canonical: after
// reading, require the exact encoding we would write. This catches extraneous, missing or duplicate
// fields, including otherwise ambiguous duplicate JSON object keys.
fn string(v: &Value, key: &str) -> Result<String, String> {
    v[key].as_str().map(str::to_owned).ok_or_else(|| format!("prebuilt manifest: {key} must be a string"))
}

fn integer(v: &Value, key: &str) -> Result<usize, String> {
    v[key].as_u64().and_then(|n| usize::try_from(n).ok()).ok_or_else(|| format!("prebuilt manifest: {key} must be a whole number"))
}

fn array<'a>(v: &'a Value, key: &str) -> Result<&'a [Value], String> {
    v[key].as_array().map(Vec::as_slice).ok_or_else(|| format!("prebuilt manifest: {key} must be an array"))
}

impl Inputs {
    fn to_json(&self) -> Result<Value, String> {
        let checkout = self.checkout.to_str().ok_or("prebuilt manifest needs a UTF-8 checkout path")?;
        Ok(json!({
            "checkout": checkout, "commit": self.commit, "lock_sha256": self.lock_sha256, "map_sha256": self.map_sha256,
            "rustc": self.rustc, "fonts": self.fonts, "i18n": self.i18n, "repository": self.repository, "run": self.run,
        }))
    }

    fn from_json(v: &Value) -> Result<Self, String> {
        let optional = |key| if v[key].is_null() { Ok(None) } else { string(v, key).map(Some) };
        Ok(Self {
            checkout: string(v, "checkout")?.into(),
            commit: string(v, "commit")?,
            lock_sha256: string(v, "lock_sha256")?,
            map_sha256: string(v, "map_sha256")?,
            rustc: string(v, "rustc")?,
            fonts: optional("fonts")?,
            i18n: optional("i18n")?,
            repository: optional("repository")?,
            run: optional("run")?,
        })
    }
}

impl Executable {
    fn to_json(&self) -> Result<Value, String> {
        let file = self.file.to_str().ok_or("prebuilt manifest needs UTF-8 executable paths")?;
        Ok(json!({"file": file, "sha256": self.sha256}))
    }

    fn from_json(v: &Value) -> Result<Self, String> {
        Ok(Self { file: string(v, "file")?.into(), sha256: string(v, "sha256")? })
    }
}

impl Harness {
    fn to_json(&self) -> Result<Value, String> {
        let manifest = self.manifest.to_str().ok_or("prebuilt manifest needs UTF-8 Cargo.toml paths")?;
        let cases: Vec<_> = self.cases.iter().map(|c| json!({"name": c.name, "ignored": c.ignored, "shard": c.shard})).collect();
        Ok(json!({"key": self.key, "manifest": manifest, "exe": self.exe.to_json()?, "cases": cases}))
    }

    fn from_json(v: &Value) -> Result<Self, String> {
        let cases = array(v, "cases")?
            .iter()
            .map(|c| {
                let ignored = c["ignored"].as_bool().ok_or("prebuilt case needs a boolean ignored disposition")?;
                Ok(Case { name: string(c, "name")?, ignored, shard: integer(c, "shard")? })
            })
            .collect::<Result<_, String>>()?;
        Ok(Self { key: string(v, "key")?, manifest: string(v, "manifest")?.into(), exe: Executable::from_json(&v["exe"])?, cases })
    }
}

impl Manifest {
    fn encode(&self) -> Result<String, String> {
        let helpers =
            self.helpers.iter().map(|(key, exe)| Ok((key.clone(), exe.to_json()?))).collect::<Result<serde_json::Map<String, Value>, String>>()?;
        let harnesses = self.harnesses.iter().map(Harness::to_json).collect::<Result<Vec<_>, _>>()?;
        let v = json!({
            "version": self.version, "inputs": self.inputs.to_json()?, "shards": self.shards,
            "doctests_on_build": self.doctests_on_build, "helpers": helpers, "harnesses": harnesses,
        });
        serde_json::to_string_pretty(&v).map(|s| s + "\n").map_err(|e| format!("encode {MANIFEST}: {e}"))
    }

    fn decode(bytes: &[u8]) -> Result<Self, String> {
        let v: Value = serde_json::from_slice(bytes).map_err(|e| format!("invalid {MANIFEST}: {e}"))?;
        let version = u32::try_from(integer(&v, "version")?).map_err(|_| "prebuilt manifest version out of range")?;
        let helpers = v["helpers"]
            .as_object()
            .ok_or("prebuilt manifest needs a helper object")?
            .iter()
            .map(|(key, exe)| Ok((key.clone(), Executable::from_json(exe)?)))
            .collect::<Result<_, String>>()?;
        let harnesses = array(&v, "harnesses")?.iter().map(Harness::from_json).collect::<Result<_, _>>()?;
        let doctests_on_build = array(&v, "doctests_on_build")?
            .iter()
            .map(|s| s.as_str().map(str::to_owned).ok_or("prebuilt doctest arguments must be strings"))
            .collect::<Result<_, _>>()?;
        let manifest =
            Self { version, inputs: Inputs::from_json(&v["inputs"])?, shards: integer(&v, "shards")?, doctests_on_build, helpers, harnesses };
        if manifest.encode()?.as_bytes() != bytes {
            return Err(format!("non-canonical {MANIFEST}: unexpected, missing or duplicate fields, or changed formatting"));
        }
        Ok(manifest)
    }
}

fn text(mut c: Command, purpose: &str) -> Result<String, String> {
    let out = c.output().map_err(|e| format!("{purpose}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{purpose}: exited with {}: {}", out.status, String::from_utf8_lossy(&out.stderr)));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("{purpose}: {e}"))
}

fn digest(path: &Path) -> Result<String, String> {
    let err = |e| format!("{}: {e}", path.display());
    let mut sha = Sha256::new();
    std::io::copy(&mut File::open(path).map_err(err)?, &mut sha).map_err(err)?;
    Ok(format!("{:x}", sha.finalize()))
}

fn canonical(path: &Path) -> Result<PathBuf, String> {
    path.canonicalize().map_err(|e| format!("{}: {e}", path.display()))
}

fn clean_commit(path: &Path) -> Result<String, String> {
    let mut git = Command::new("git");
    git.current_dir(path).args(["diff", "--quiet", "HEAD", "--"]);
    text(git, &format!("check for tracked changes in {}", path.display()))?;
    let mut git = Command::new("git");
    git.current_dir(path).args(["rev-parse", "HEAD"]);
    Ok(text(git, "git rev-parse HEAD")?.trim().to_owned())
}

fn inputs(root: &Path) -> Result<Inputs, String> {
    let mut rustc = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
    rustc.current_dir(root).arg("-vV");
    let pin = |name| std::env::var_os(name).filter(|p| !p.is_empty()).map(|p| clean_commit(&root.join(p))).transpose();
    Ok(Inputs {
        checkout: canonical(root)?,
        commit: clean_commit(root)?,
        lock_sha256: digest(&root.join("Cargo.lock"))?,
        map_sha256: digest(&root.join(shard::MAP_FILE))?,
        rustc: text(rustc, "rustc -vV")?,
        fonts: pin("CRAFT_FONTS_DIR")?,
        i18n: pin("CRAFT_I18N_DIR")?,
        repository: std::env::var("GITHUB_REPOSITORY").ok(),
        run: std::env::var("GITHUB_RUN_ID").ok(),
    })
}

/// The archive can move, but some tests read `env!("CARGO_MANIFEST_DIR")`, so the checked-out
/// source must be at the same absolute path. Cargo's CLI helper path is independently relocatable.
fn local_file(root: &Path, relative: &Path) -> Result<PathBuf, String> {
    if relative.as_os_str().is_empty() || relative.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(format!("not a relative archive/checkout file: {}", relative.display()));
    }
    let file = root.join(relative);
    if canonical(&file)? != file || !file.is_file() {
        return Err(format!("not a regular file beneath {}: {}", root.display(), relative.display()));
    }
    Ok(file)
}

impl Executable {
    fn stage(source: &Path, archive: &Path, file: PathBuf) -> Result<Self, String> {
        let staged = archive.join(&file);
        // Sibling runner directories normally share a filesystem. Avoid a second copy of every ELF.
        if fs::hard_link(source, &staged).is_err() {
            let copy = || -> std::io::Result<()> {
                let mut from = File::open(source)?;
                let mut to = File::options().write(true).create_new(true).open(&staged)?;
                std::io::copy(&mut from, &mut to)?;
                to.set_permissions(from.metadata()?.permissions())
            };
            copy().map_err(|e| format!("stage {}: {e}", staged.display()))?;
        }
        Ok(Self { file, sha256: digest(&staged)? })
    }

    fn checked(&self, archive: &Path) -> Result<PathBuf, String> {
        let file = local_file(archive, &self.file)?;
        if digest(&file)? != self.sha256 {
            return Err(format!("SHA-256 mismatch for {}", self.file.display()));
        }
        Ok(file)
    }
}

// A real libtest `--list --format pretty` ends in a test and benchmark count. Require it rather
// than mistaking a custom test harness that ignores `--list` and exits 0 for an empty binary.
fn parse_list(output: &str) -> Result<BTreeSet<String>, String> {
    let mut tests = BTreeSet::new();
    let mut benches = BTreeSet::new();
    let mut lines = output.trim_end().lines();
    let footer = lines.next_back();
    for line in lines.filter(|line| !line.is_empty()) {
        let (names, name) = if let Some(name) = line.strip_suffix(": test") {
            (&mut tests, name)
        } else if let Some(name) = line.strip_suffix(": benchmark") {
            (&mut benches, name)
        } else {
            return Err(format!("unexpected libtest --list line: {line}"));
        };
        if name.is_empty() || !names.insert(name.to_owned()) {
            return Err(format!("empty or duplicate libtest identity: {line}"));
        }
    }
    let count = |n, noun| format!("{n} {noun}{}", if n == 1 { "" } else { "s" });
    let expected = format!("{}, {}", count(tests.len(), "test"), count(benches.len(), "benchmark"));
    if footer != Some(expected.as_str()) {
        return Err(format!("missing or wrong libtest --list footer: {footer:?}, expected {expected}"));
    }
    if !benches.is_empty() {
        // libtest runs benchmarks once in test mode; don't silently drop them from the inventory.
        return Err("a libtest benchmark needs explicit archive handling".into());
    }
    Ok(tests)
}

fn list_cases(command: impl Fn() -> Command, args: &[String], key: &str) -> Result<BTreeMap<String, bool>, String> {
    let list = |ignored| {
        let mut c = command();
        c.args(["--list", "--format", "pretty"]).args(args);
        if ignored {
            c.arg("--ignored");
        }
        let label = format!("{key} --list{}", if ignored { " --ignored" } else { "" });
        parse_list(&text(c, &label)?).map_err(|e| format!("{label}: {e}"))
    };
    let all = list(false)?;
    let ignored = list(true)?;
    if !ignored.is_subset(&all) {
        return Err(format!("{key}: --ignored lists names missing from the full list"));
    }
    Ok(all
        .into_iter()
        .map(|name| {
            let is_ignored = ignored.contains(&name);
            (name, is_ignored)
        })
        .collect())
}

fn assign(map: &Map, key: &str, cases: BTreeMap<String, bool>) -> Result<Vec<Case>, String> {
    let modules = map.binaries.get(key);
    let filters: Vec<_> = (1..=map.shards).map(|k| shard::select(modules, Shard { k, n: map.shards })).collect();
    cases
        .into_iter()
        .map(|(name, ignored)| {
            let actual: Vec<_> =
                filters.iter().enumerate().filter(|(_, s)| s.as_ref().is_some_and(|s| s.selects(&name))).map(|(i, _)| i + 1).collect();
            let intended: BTreeSet<_> =
                modules.into_iter().flatten().filter(|(module, _)| shard::within(&name, module)).map(|(_, owner)| *owner).collect();
            let owner = intended.first().copied().unwrap_or(map.shards);
            if intended.len() > 1 || actual != [owner] {
                return Err(format!("{key}: {name} has libtest shard(s) {actual:?}, expected only {owner}; regenerate the shard map"));
            }
            Ok(Case { name, ignored, shard: owner })
        })
        .collect()
}

impl Manifest {
    fn validate(&self, current: &Inputs, map: &Map) -> Result<(), String> {
        if self.version != VERSION || self.doctests_on_build != DOCTEST_ARGS || self.shards != map.shards {
            return Err("unsupported prebuilt manifest, doctest plan or shard count".into());
        }
        if self.inputs != *current {
            return Err("prebuilt inputs differ from this checkout, toolchain, font/i18n pin, lockfile, map or run".into());
        }
        let mut paths = BTreeSet::new();
        for (name, harness, _) in HELPERS {
            let helper = self.helpers.get(name).ok_or_else(|| format!("prebuilt manifest omits helper {name}"))?;
            if helper.file != Path::new("bin").join(name) || !self.harnesses.iter().any(|h| h.key == harness) {
                return Err(format!("prebuilt manifest has an invalid path for {name} or omits its harness"));
            }
            paths.insert(&helper.file);
        }
        if self.helpers.len() != HELPERS.len() {
            return Err("prebuilt manifest has unexpected helper executables".into());
        }
        let mut keys = BTreeSet::new();
        let mut counts = vec![0; self.shards];
        for h in &self.harnesses {
            if !keys.insert(&h.key) || !paths.insert(&h.exe.file) {
                return Err(format!("duplicate harness key or executable: {}", h.key));
            }
            let known: BTreeMap<_, _> = h.cases.iter().map(|c| (c.name.clone(), c.ignored)).collect();
            if known.len() != h.cases.len() || assign(map, &h.key, known)? != h.cases {
                return Err(format!("duplicate case or invalid shard assignment: {}", h.key));
            }
            for case in &h.cases {
                counts[case.shard - 1] += 1;
            }
        }
        if let Some(i) = counts.iter().position(|&n| n == 0) {
            return Err(format!("prebuilt shard {}/{} has no tests; regenerate the shard map", i + 1, self.shards));
        }
        for key in map.binaries.keys().filter(|k| !keys.contains(k)) {
            eprintln!("note: {} still lists absent test binary {key}", shard::MAP_FILE);
        }
        Ok(())
    }
}

pub(crate) fn build(root: &Path, archive: &Path) -> Result<(), String> {
    let _slot = ci_lock::acquire(root, "cargo xtask ci --archive-tests")?;
    let expected_inputs = inputs(root)?;
    let root = expected_inputs.checkout.as_path();
    let archive = canonical(archive)?;
    if archive.starts_with(root) || fs::read_dir(&archive).map_err(|e| format!("{}: {e}", archive.display()))?.next().is_some() {
        return Err("--archive-tests needs an empty directory outside the checkout".into());
    }
    let map = shard::load_map(root)?;
    if let Ok(n) = std::env::var("GATE_SHARDS")
        && n.parse() != Ok(map.shards)
    {
        return Err(format!("GATE_SHARDS={n} does not match {} ({} shards)", shard::MAP_FILE, map.shards));
    }

    let (binaries, built_helpers) = shard::test_artifacts(true)?;
    // Rustdoc compiles snippets at run time. Keep that blocking work by the reusable rlibs.
    let report_dir = ci_report::prepare(root)?;
    let mut doctests = cargo();
    doctests.args(DOCTEST_ARGS).env(ci_report::SKIP_LOG_ENV, ci_report::skip_log(root, "test"));
    run(doctests, &format!("cargo {}", DOCTEST_ARGS.join(" ")))?;
    let skips = ci_report::read_skips(&report_dir, root);
    if !skips.is_empty() {
        println!("Doctest runtime skips: {}", ci_report::skips_json(&skips));
    }

    for dir in ["bin", "tests"] {
        fs::create_dir(archive.join(dir)).map_err(|e| format!("create archive {dir}: {e}"))?;
    }
    let mut helpers = BTreeMap::new();
    for (name, _, _) in HELPERS {
        let path = built_helpers.get(name).ok_or_else(|| format!("no {name} helper executable in workspace test build"))?;
        let file = Executable::stage(Path::new(path), &archive, Path::new("bin").join(name))?;
        helpers.insert(name.into(), file);
    }
    let mut harnesses = Vec::new();
    for b in binaries {
        let manifest = Path::new(&b.manifest).strip_prefix(root).map_err(|_| format!("{} is outside the checkout", b.manifest))?.to_owned();
        let executable = Path::new(&b.exe);
        let name = executable.file_name().ok_or_else(|| format!("{} has no file name", b.exe))?;
        let skip_log = ci_report::skip_log(root, "test");
        let cases = assign(&map, &b.key, list_cases(|| shard::test_command(root, &b, &skip_log), &[], &b.key)?)?;
        let exe = Executable::stage(executable, &archive, Path::new("tests").join(name))?;
        harnesses.push(Harness { key: b.key, manifest, exe, cases });
    }
    harnesses.sort_by(|a, b| a.key.cmp(&b.key));
    let current_inputs = inputs(root)?;
    let manifest = Manifest {
        version: VERSION,
        inputs: expected_inputs,
        shards: map.shards,
        doctests_on_build: DOCTEST_ARGS.iter().map(|s| (*s).into()).collect(),
        helpers,
        harnesses,
    };
    manifest.validate(&current_inputs, &map)?;
    fs::write(archive.join(MANIFEST), manifest.encode()?).map_err(|e| format!("write {MANIFEST}: {e}"))?;
    println!("Prebuilt manifest: {}", digest(&archive.join(MANIFEST))?);
    Ok(())
}

pub(crate) struct Prebuilt {
    archive: PathBuf,
    manifest: Manifest,
    map: Map,
    helpers: BTreeMap<String, PathBuf>,
}

impl Prebuilt {
    pub(crate) fn open(root: &Path, archive: &Path) -> Result<Self, String> {
        let archive = canonical(archive)?;
        let file = local_file(&archive, Path::new(MANIFEST))?;
        let json = fs::read(&file).map_err(|e| format!("read {MANIFEST}: {e}"))?;
        let manifest = Manifest::decode(&json)?;
        let map = shard::load_map(root)?;
        manifest.validate(&inputs(root)?, &map)?;
        let helpers = manifest.helpers.iter().map(|(name, exe)| Ok((name.clone(), exe.checked(&archive)?))).collect::<Result<_, String>>()?;
        println!("Prebuilt manifest: {:x}", Sha256::digest(&json));
        Ok(Self { archive, manifest, map, helpers })
    }

    fn binary(&self, h: &Harness) -> Result<TestBinary, String> {
        let root = &self.manifest.inputs.checkout;
        let manifest = local_file(root, &h.manifest)?;
        let exe = h.exe.checked(&self.archive)?;
        let (package, _) = h.key.split_once('/').ok_or_else(|| format!("invalid binary key: {}", h.key))?;
        let utf8 = |p: PathBuf| p.into_os_string().into_string().map_err(|p| format!("non-UTF-8 binary or manifest path: {p:?}"));
        Ok(TestBinary { key: h.key.clone(), package: package.into(), manifest: utf8(manifest)?, exe: utf8(exe)? })
    }

    fn command(&self, binary: &TestBinary, skip_log: &Path) -> Command {
        let mut command = shard::test_command(&self.manifest.inputs.checkout, binary, skip_log);
        for (name, harness, env) in HELPERS {
            if binary.key == harness
                && let Some(path) = self.helpers.get(name)
            {
                command.env(env, path);
            }
        }
        command
    }

    /// Check exact filtered names and dispositions using the arguments we will actually execute.
    /// Complete the checks for every selected binary before running any test assertions.
    pub(crate) fn run_shard(&self, shard: Shard, skip_log: &Path) -> Result<(), String> {
        if shard.n != self.map.shards {
            return Err(format!("prebuilt archive is for {} shards, not {}", self.map.shards, shard.n));
        }
        let mut plan = Vec::new();
        let mut total = 0;
        for h in &self.manifest.harnesses {
            let Some(selection) = shard::select(self.map.binaries.get(&h.key), shard) else { continue };
            let args = selection.args();
            let binary = self.binary(h)?;
            let actual = list_cases(|| self.command(&binary, skip_log), &args, &h.key)?;
            let expected = h.cases.iter().filter(|c| c.shard == shard.k).map(|c| (c.name.clone(), c.ignored)).collect();
            verify_list(&h.key, &expected, &actual)?;
            if !actual.is_empty() {
                total += actual.len();
                let ignored = actual.values().filter(|&&b| b).count();
                println!("  {} parity: {} listed, {ignored} ignored", h.key, actual.len());
                plan.push((binary, args));
            }
        }
        if plan.is_empty() {
            return Err(format!("prebuilt shard {}/{} selected no tests", shard.k, shard.n));
        }
        let mut failed = Vec::new();
        for (binary, args) in plan {
            let mut command = self.command(&binary, skip_log);
            command.args(&args);
            if run(command, &format!("{} {}", binary.key, args.join(" "))).is_err() {
                failed.push(binary.key);
            }
        }
        println!("  {total:>6}  total listed");
        if failed.is_empty() { Ok(()) } else { Err(format!("tests failed in {}", failed.join(", "))) }
    }

    // Both existing shard-1 diagnostics use the corresponding archived harness, never Cargo.
    pub(crate) fn diagnostic(&self, key: &str, test: &str, ignored: bool, skip_log: &Path) -> Result<Command, String> {
        let h = self.manifest.harnesses.iter().find(|h| h.key == key).ok_or_else(|| format!("no archive harness {key}"))?;
        if !h.cases.iter().any(|c| c.name == test && c.ignored == ignored) {
            return Err(format!("no diagnostic {test} in archive harness {key}"));
        }
        let mut c = self.command(&self.binary(h)?, skip_log);
        c.args(["--exact", test, "--nocapture"]);
        if ignored {
            c.arg("--ignored");
        }
        Ok(c)
    }
}

fn verify_list(key: &str, expected: &BTreeMap<String, bool>, actual: &BTreeMap<String, bool>) -> Result<(), String> {
    if expected == actual {
        return Ok(());
    }
    let missing = expected.keys().find(|name| !actual.contains_key(*name));
    let unexpected = actual.keys().find(|name| !expected.contains_key(*name));
    let changed = expected.iter().find(|(name, ignored)| actual.get(*name).is_some_and(|got| &got != ignored)).map(|(name, _)| name);
    Err(format!("{key}: filtered libtest parity mismatch; first missing {missing:?}, unexpected {unexpected:?}, changed #[ignore] {changed:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(modules: &[(&str, usize)]) -> Map {
        Map { shards: 2, binaries: BTreeMap::from([(CLI_HARNESS.to_owned(), modules.iter().map(|(name, k)| ((*name).into(), *k)).collect())]) }
    }

    fn cases(names: &[(&str, bool)]) -> BTreeMap<String, bool> {
        names.iter().map(|(name, ignored)| ((*name).into(), *ignored)).collect()
    }

    #[test]
    fn libtest_listing_cannot_silently_hide_duplicates_or_an_unsupported_harness() {
        let output = "a: test\nm::b: test\n\n2 tests, 0 benchmarks\n";
        assert_eq!(parse_list(output).expect("libtest roster"), BTreeSet::from(["a".into(), "m::b".into()]));
        assert!(parse_list("0 tests, 0 benchmarks\n").expect("valid empty harness").is_empty());
        assert!(parse_list("").is_err());
        assert!(parse_list("a: test\na: test\n\n2 tests, 0 benchmarks\n").is_err());
        assert!(parse_list("a: benchmark\n\n0 tests, 1 benchmark\n").is_err());
    }

    #[test]
    fn catch_all_owns_new_tests_but_a_substring_cannot_steal_them() {
        let map = map(&[("paint", 1)]);
        let roster = assign(&map, CLI_HARNESS, cases(&[("paint::known", true), ("other::new", false)])).expect("disjoint partition");
        assert_eq!(roster.iter().find(|c| c.name == "other::new").expect("new test").shard, 2);
        assert_eq!(roster.iter().find(|c| c.name == "paint::known").expect("mapped test").shard, 1);
        assert!(assign(&map, CLI_HARNESS, cases(&[("other::paint::new", false)])).is_err());
    }

    #[test]
    fn filtered_parity_compares_names_and_ignored_disposition_not_totals() {
        let expected = cases(&[("found", false), ("ignored", true)]);
        assert!(verify_list("harness", &expected, &expected).is_ok());
        let replaced = cases(&[("replacement", false), ("ignored", true)]);
        assert!(verify_list("harness", &expected, &replaced).expect_err("replaced name").contains("replacement"));
        let swapped = cases(&[("found", true), ("ignored", false)]);
        assert!(verify_list("harness", &expected, &swapped).expect_err("changed disposition").contains("changed #[ignore] Some"));
    }

    fn fixture_manifest(map: &Map) -> Manifest {
        let tests = cases(&[("one::selected", false), ("two::catch_all", true)]);
        Manifest {
            version: VERSION,
            inputs: Inputs {
                checkout: "/workspace".into(),
                commit: "commit".into(),
                lock_sha256: "lock".into(),
                map_sha256: "map".into(),
                rustc: "rustc".into(),
                fonts: Some("font".into()),
                i18n: None,
                repository: Some("app".into()),
                run: Some("run".into()),
            },
            shards: map.shards,
            doctests_on_build: DOCTEST_ARGS.iter().map(|s| (*s).into()).collect(),
            helpers: HELPERS
                .into_iter()
                .map(|(name, _, _)| (name.into(), Executable { file: Path::new("bin").join(name), sha256: name.into() }))
                .collect(),
            harnesses: vec![
                Harness {
                    key: CLI_HARNESS.into(),
                    manifest: "apps/lightcraft-cli/Cargo.toml".into(),
                    exe: Executable { file: "tests/it-123".into(), sha256: "harness".into() },
                    cases: assign(map, CLI_HARNESS, tests).expect("fixture shard plan"),
                },
                Harness {
                    key: XTASK_HARNESS.into(),
                    manifest: "xtask/Cargo.toml".into(),
                    exe: Executable { file: "tests/it-789".into(), sha256: "xtask-harness".into() },
                    cases: Vec::new(),
                },
            ],
        }
    }

    #[test]
    fn manifest_rejects_input_drift_wrong_doctest_plan_duplicate_case_and_empty_shard() {
        let map = map(&[("one", 1)]);
        let manifest = fixture_manifest(&map);
        let raw = manifest.encode().expect("serialize manifest");
        let mut read = Manifest::decode(raw.as_bytes()).expect("deserialize manifest");
        assert_eq!(manifest, read);
        read.inputs.run = Some("other-run".into());
        assert!(read.validate(&manifest.inputs, &map).expect_err("same-run requirement").contains("inputs differ"));
        read.inputs.run = manifest.inputs.run.clone();
        read.doctests_on_build.clear();
        assert!(read.validate(&manifest.inputs, &map).expect_err("require doctests").contains("doctest plan"));
        read.doctests_on_build = manifest.doctests_on_build.clone();
        read.harnesses[0].cases.pop();
        assert!(read.validate(&manifest.inputs, &map).expect_err("empty shard").contains("no tests"));
        read.harnesses[0].cases.push(Case { name: "one::selected".into(), ignored: false, shard: 1 });
        assert!(read.validate(&manifest.inputs, &map).expect_err("duplicate case").contains("duplicate case"));
    }

    #[test]
    fn manifest_decoding_rejects_missing_nullable_fields_and_duplicate_keys() {
        let manifest = fixture_manifest(&map(&[("one", 1)]));
        let raw = manifest.encode().expect("serialize manifest");
        let missing = raw.replace("    \"i18n\": null,\n", "");
        let duplicate = raw.replacen("  \"version\": 1", "  \"version\": 2,\n  \"version\": 1", 1);
        assert_ne!(missing, raw);
        assert_ne!(duplicate, raw);
        assert!(Manifest::decode(missing.as_bytes()).is_err());
        assert!(Manifest::decode(duplicate.as_bytes()).is_err());
    }

    #[test]
    fn hashed_executable_rejects_path_escape_or_changed_bytes() {
        let root = std::env::temp_dir().join(format!("lightcraft-prebuilt-test-{}", std::process::id()));
        fs::create_dir(&root).expect("create fixture directory");
        let root = canonical(&root).expect("absolute fixture path");
        let file = root.join("exe");
        fs::write(&file, b"tool bytes").expect("write fixture");
        let mut exe = Executable { file: "exe".into(), sha256: digest(&file).expect("digest fixture") };
        assert_eq!(exe.checked(&root).expect("same bytes"), file);
        fs::write(&file, b"different bytes").expect("mutate fixture");
        assert!(exe.checked(&root).expect_err("changed bytes").contains("SHA-256 mismatch"));
        exe.file = "../exe".into();
        assert!(exe.checked(&root).expect_err("escaped path").contains("not a relative"));
        fs::remove_dir_all(&root).expect("remove fixture directory");
    }
}
