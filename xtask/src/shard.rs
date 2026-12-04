//! Gate shards: `cargo xtask ci --shard k/N` runs one shard's share of the workspace tests, and
//! `cargo xtask shard-map` writes or checks the map that says which share that is.
//!
//! The unit a shard owns is a module path within one test binary (`panels`, or `tests::masking`
//! when `tests` is too big for one shard). The tests stay under libtest, one process per test
//! binary, so the demo scenes are generated once per binary and shard (nextest's process per test
//! regenerates them: about 30 min against under 5 for ui-egui). Shards 1..N-1 run the paths the map
//! gives them, as libtest filters (`path::`); shard N runs everything else, with a `--skip` for
//! every listed path. libtest matches filters as substrings, so `shard-map` lists only paths whose
//! filter matches no test outside them (`tests::` also matches every `x::tests::y`, so `tests` is
//! split instead). A test the substring match does pull into two shards runs twice, never in
//! none: any test a `--skip` keeps out of shard N matches that filter in the shard that owns it.
//!
//! lean: copied in texturecraft's xtask; move both to craft-libs if a third app shards its gate.

use super::{Command, Path, cargo, ci_report, root, run};
use std::collections::BTreeMap;

/// The shard map, from the workspace root.
pub(crate) const MAP_FILE: &str = "xtask/shard-map.json";

/// Shard `k` of `n` (both from 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Shard {
    pub k: usize,
    pub n: usize,
}

impl Shard {
    /// The shard that runs every test no other shard owns.
    fn is_rest(self) -> bool {
        self.k == self.n
    }
}

/// `k/N`, 1 <= k <= N.
pub(crate) fn parse_shard(s: &str) -> Result<Shard, String> {
    let bad = || format!("--shard wants k/N with 1 <= k <= N, got `{s}`");
    let (k, n) = s.split_once('/').ok_or_else(bad)?;
    let (k, n): (usize, usize) = (k.trim().parse().map_err(|_| bad())?, n.trim().parse().map_err(|_| bad())?);
    if k == 0 || k > n {
        return Err(bad());
    }
    Ok(Shard { k, n })
}

/// Which module paths of which test binary shards 1..N-1 run; the rest run in shard N.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Map {
    pub shards: usize,
    /// test binary key ([`TestBinary::key`]) -> module path -> shard
    pub binaries: BTreeMap<String, BTreeMap<String, usize>>,
}

/// Parse and check a map: every shard is in 1..N-1 (shard N owns what is not listed), and every
/// path is a module path (`a` or `a::b`, no empty segment).
pub(crate) fn parse_map(json: &str) -> Result<Map, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("{MAP_FILE}: bad JSON: {e}"))?;
    let shards = v["shards"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n >= 1)
        .ok_or_else(|| format!("{MAP_FILE}: `shards` must be a whole number >= 1"))?;
    let mut binaries = BTreeMap::new();
    // a missing or misspelt key would otherwise leave shards 1..N-1 empty and shard N running everything
    let listed = v["binaries"].as_object().ok_or_else(|| format!("{MAP_FILE}: `binaries` must map test binaries to their module paths"))?;
    for (key, modules) in listed {
        let mut owned = BTreeMap::new();
        for (module, shard) in modules.as_object().ok_or_else(|| format!("{MAP_FILE}: `{key}` must map modules to shards"))? {
            if module.split("::").any(str::is_empty) {
                return Err(format!("{MAP_FILE}: `{key}`: `{module}` is not a module path"));
            }
            let shard = shard.as_u64().and_then(|s| usize::try_from(s).ok()).filter(|s| (1..shards).contains(s));
            let shard = shard.ok_or_else(|| {
                format!("{MAP_FILE}: `{key}`: `{module}` must name a shard from 1 to {} (shard {shards} runs every module not listed)", shards - 1)
            })?;
            owned.insert(module.clone(), shard);
        }
        binaries.insert(key.clone(), owned);
    }
    Ok(Map { shards, binaries })
}

pub(crate) fn load_map(root: &Path) -> Result<Map, String> {
    let path = root.join(MAP_FILE);
    let json = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse_map(&json)
}

/// What one shard runs of one test binary: libtest filters (any of them) and skips.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Selection {
    filters: Vec<String>,
    skips: Vec<String>,
}

impl Selection {
    pub(crate) fn args(&self) -> Vec<String> {
        let skips = self.skips.iter().flat_map(|s| ["--skip".to_owned(), s.clone()]);
        self.filters.iter().cloned().chain(skips).collect()
    }

    /// Whether libtest runs `test` under these arguments: a filter (if any) is a substring of its
    /// name and no skip is.
    pub(crate) fn selects(&self, test: &str) -> bool {
        (self.filters.is_empty() || self.filters.iter().any(|f| test.contains(f.as_str()))) && !self.skips.iter().any(|s| test.contains(s.as_str()))
    }
}

/// A module path's filter: the trailing `::` keeps `paint` from also matching `paint_cache`.
fn filter(module: &str) -> String {
    format!("{module}::")
}

/// What `shard` runs of a test binary whose map entry is `modules`; `None` when it runs none of it.
pub(crate) fn select(modules: Option<&BTreeMap<String, usize>>, shard: Shard) -> Option<Selection> {
    let modules = modules.into_iter().flatten();
    if shard.is_rest() {
        return Some(Selection { filters: Vec::new(), skips: modules.map(|(m, _)| filter(m)).collect() });
    }
    let filters: Vec<String> = modules.filter(|(_, s)| **s == shard.k).map(|(m, _)| filter(m)).collect();
    (!filters.is_empty()).then_some(Selection { filters, skips: Vec::new() })
}

/// One libtest executable the workspace test build produced.
#[derive(Debug)]
pub(crate) struct TestBinary {
    /// `<package>/<kind>/<target>`, e.g. `lightcraft-ui-egui/lib/lightcraft_ui_egui`: the map's key
    pub key: String,
    pub package: String,
    pub manifest: String,
    pub exe: String,
}

/// Build every workspace test target as `ci` does (`--workspace --lib --bins --tests`, so the
/// artifacts are the full run's) and list the test binaries.
pub(crate) fn test_binaries() -> Result<Vec<TestBinary>, String> {
    test_artifacts(false).map(|(tests, _)| tests)
}

/// Cargo also builds the normal CLI and xtask for integration tests (`CARGO_BIN_EXE_*`).
/// Archive those exact executables rather than substituting a different build or a unit harness.
pub(crate) fn test_artifacts(locked: bool) -> Result<(Vec<TestBinary>, BTreeMap<String, String>), String> {
    let what =
        if locked { "cargo test --locked --workspace --no-run --lib --bins --tests" } else { "cargo test --workspace --no-run --lib --bins --tests" };
    eprintln!("$ {what}");
    let mut command = cargo();
    command.args(["test", "--workspace", "--no-run", "--message-format=json-render-diagnostics"]).args(super::ci::TEST_TARGETS);
    if locked {
        command.arg("--locked");
    }
    let out = command.stderr(std::process::Stdio::inherit()).output().map_err(|e| format!("{what}: failed to spawn: {e}"))?;
    if !out.status.success() {
        return Err(format!("{what}: exited with {}", out.status));
    }
    let names: BTreeMap<String, String> = super::metadata()?["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some((p["manifest_path"].as_str()?.to_owned(), p["name"].as_str()?.to_owned())))
        .collect();
    let mut binaries = Vec::new();
    let mut helpers = BTreeMap::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let Ok(msg) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        if msg["reason"] != "compiler-artifact" {
            continue;
        }
        let (Some(exe), Some(manifest)) = (msg["executable"].as_str(), msg["manifest_path"].as_str()) else { continue };
        let Some(package) = names.get(manifest) else { continue };
        let kind = msg["target"]["kind"][0].as_str().unwrap_or("?");
        let target = msg["target"]["name"].as_str().unwrap_or("?");
        if msg["profile"]["test"] != true {
            if locked
                && kind == "bin"
                && target == package
                && super::prebuilt::is_helper(target)
                && helpers.insert(target.to_owned(), exe.to_owned()).is_some()
            {
                return Err(format!("more than one {target} helper executable in test build"));
            }
            continue;
        }
        binaries.push(TestBinary {
            key: format!("{package}/{kind}/{target}"),
            package: package.clone(),
            manifest: manifest.to_owned(),
            exe: exe.to_owned(),
        });
    }
    Ok((binaries, helpers))
}

/// The command that runs a test binary as `cargo test` would: from its package directory, with
/// the package variables the tests read, and the skip log.
pub(crate) fn test_command(root: &Path, binary: &TestBinary, skip_log: &Path) -> Command {
    let dir = Path::new(&binary.manifest).parent().unwrap_or(root);
    let mut c = Command::new(&binary.exe);
    c.current_dir(dir).env("CARGO_MANIFEST_DIR", dir).env("CARGO_PKG_NAME", &binary.package).env(ci_report::SKIP_LOG_ENV, skip_log);
    if std::env::var_os("RUST_TEST_THREADS").is_none() {
        // as the cargo runs of ci (`cargo()`): more threads make the frame-budget tests flaky
        c.env("RUST_TEST_THREADS", std::thread::available_parallelism().map_or(4, |n| n.get()).min(4).to_string());
    }
    c
}

/// The tests (not benchmarks) a test binary would run with `args`.
fn list(root: &Path, binary: &TestBinary, args: &[String], skip_log: &Path) -> Result<Vec<String>, String> {
    let mut c = test_command(root, binary, skip_log);
    c.args(["--list", "--format", "terse"]).args(args);
    let out = c.output().map_err(|e| format!("{}: --list: {e}", binary.key))?;
    if !out.status.success() {
        return Err(format!("{}: --list exited with {}", binary.key, out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.strip_suffix(": test")).map(str::to_owned).collect())
}

/// Run shard `shard`'s tests, checking first that the map was made for this many shards. Prints how
/// many tests it listed in each test binary (`#[ignore]` ones included), so the shards of one commit
/// can be added up.
pub(crate) fn run_shard(root: &Path, shard: Shard, skip_log: &Path) -> Result<(), String> {
    let map = load_map(root)?;
    if map.shards != shard.n {
        return Err(format!("{MAP_FILE} is for {} shards, not {}: run `cargo xtask shard-map --shards {}`", map.shards, shard.n, shard.n));
    }
    let binaries = test_binaries()?;
    let mut counts = Vec::new();
    let mut failed = Vec::new();
    for binary in &binaries {
        let Some(selection) = select(map.binaries.get(&binary.key), shard) else { continue };
        let args = selection.args();
        // a binary that can't list its tests fails the shard, after the others have run
        let count = match list(root, binary, &args, skip_log) {
            Ok(tests) => tests.len(),
            Err(e) => {
                eprintln!("{e}");
                failed.push(binary.key.as_str());
                continue;
            }
        };
        counts.push((binary.key.as_str(), count));
        if count == 0 {
            continue;
        }
        let mut c = test_command(root, binary, skip_log);
        c.args(&args);
        if run(c, &format!("{} {}", binary.key, args.join(" "))).is_err() {
            failed.push(binary.key.as_str());
        }
    }
    println!("\nshard {}/{}: tests listed per test binary (#[ignore] ones included)", shard.k, shard.n);
    for (key, count) in &counts {
        println!("  {count:>6}  {key}");
    }
    println!("  {:>6}  total listed", counts.iter().map(|(_, c)| c).sum::<usize>());
    if failed.is_empty() { Ok(()) } else { Err(format!("tests failed in {}", failed.join(", "))) }
}

/// Whether `test` is in module path `path`.
pub(crate) fn within(test: &str, path: &str) -> bool {
    test.strip_prefix(path).is_some_and(|rest| rest.starts_with("::"))
}

/// The module paths one level below `path` (or the top-level modules, for `None`) that hold tests.
fn children<'a>(tests: &'a [String], path: Option<&str>) -> std::collections::BTreeSet<&'a str> {
    let depth = path.map_or(0, |p| p.split("::").count());
    tests
        .iter()
        .filter(|t| path.is_none_or(|p| within(t, p)))
        .filter_map(|t| {
            let ends: Vec<usize> = t.match_indices("::").map(|(i, _)| i).collect();
            ends.get(depth).map(|end| &t[..*end])
        })
        .collect()
}

/// Whether `path`'s filter matches only tests within it, so listing it runs nothing twice.
fn exclusive(tests: &[String], path: &str) -> bool {
    let f = filter(path);
    tests.iter().all(|t| !t.contains(f.as_str()) || within(t, path))
}

/// The deepest module path `shard-map` splits to.
const MAX_DEPTH: usize = 4;

/// The units of one test binary: module paths whose filter is exclusive and whose tests take at
/// most `budget` seconds (or that can't be split further). `time` measures a path's tests. What no
/// unit holds (tests at the root, or directly in a split module) is left to shard N.
fn units(tests: &[String], budget: f64, time: &mut dyn FnMut(&str) -> Result<f64, String>) -> Result<Vec<(String, f64)>, String> {
    let mut out = Vec::new();
    let mut todo: Vec<String> = children(tests, None).into_iter().map(str::to_owned).collect();
    while let Some(path) = todo.pop() {
        let below: Vec<String> = children(tests, Some(&path)).into_iter().map(str::to_owned).collect();
        let deepest = path.split("::").count() >= MAX_DEPTH || below.is_empty();
        if !exclusive(tests, &path) {
            // listing it would run other modules' tests too: its submodules may be listable
            if !deepest {
                todo.extend(below);
            }
            continue;
        }
        let seconds = time(&path)?;
        if seconds > budget && !deepest {
            todo.extend(below);
        } else {
            out.push((path, seconds));
        }
    }
    Ok(out)
}

/// Cached test times, so a rebalance times only what changed (`--fresh` drops it).
fn times_file(root: &Path) -> std::path::PathBuf {
    root.join("target").join("shard-times.json")
}

/// `cargo xtask shard-map [--shards N] [--fresh] | --check`.
pub(crate) fn cmd_shard_map(args: &[&str]) -> Result<(), String> {
    let root = root();
    let skip_log = std::env::temp_dir().join("lightcraft-shard-map-skips.jsonl");
    enum Mode {
        Check,
        Write { shards: Option<usize>, fresh: bool },
    }
    let fresh = args.contains(&"--fresh");
    let rest: Vec<&str> = args.iter().copied().filter(|a| *a != "--fresh").collect();
    let mode = match rest.as_slice() {
        ["--check"] if !fresh => Mode::Check,
        [] => Mode::Write { shards: None, fresh },
        ["--shards", n] => {
            let shards = n.parse().ok().filter(|n| *n >= 1).ok_or_else(|| format!("--shards wants a whole number >= 1, got `{n}`"))?;
            Mode::Write { shards: Some(shards), fresh }
        }
        _ => return Err(format!("shard-map: unknown arguments `{}`\n\n{}", args.join(" "), super::USAGE)),
    };
    // Both modes can compile the workspace. Hold the same slot as `ci` through the build and,
    // when writing, the timed runs and map update.
    let command = std::iter::once("cargo xtask shard-map").chain(args.iter().copied()).collect::<Vec<_>>().join(" ");
    let _slot = super::ci_lock::acquire(&root, &command)?;
    match mode {
        Mode::Check => check(&root, &skip_log),
        Mode::Write { shards, fresh } => {
            let shards = match shards {
                Some(n) => n,
                // A map that exists but doesn't parse is an error, not a reason to start over with 4 shards.
                None if !root.join(MAP_FILE).exists() => 4,
                None => load_map(&root)?.shards,
            };
            write(&root, shards, fresh, &skip_log)
        }
    }
}

/// Time every module path on its own (`RUST_TEST_THREADS=2` unless set, as CI runs), split the
/// ones too big for one shard, assign them, and write the map.
fn write(root: &Path, shards: usize, fresh: bool, skip_log: &Path) -> Result<(), String> {
    let binaries = test_binaries()?;
    let cache_path = times_file(root);
    // Fingerprint each executable once, not once per filter. Keeping the samples under that
    // fingerprint also lets us discard the superseded binary's timings as a group.
    let listed: Vec<_> = binaries
        .iter()
        .map(|binary| {
            let tests = list(root, binary, &[], skip_log)?;
            let fingerprint = super::file_sha256(Path::new(&binary.exe))?;
            Ok((binary, tests, format!("{}|{fingerprint}", binary.key)))
        })
        .collect::<Result<_, String>>()?;
    let current: std::collections::BTreeSet<&str> = listed.iter().map(|(_, _, key)| key.as_str()).collect();
    let mut cache: BTreeMap<String, BTreeMap<String, f64>> = if fresh {
        BTreeMap::new()
    } else {
        std::fs::read_to_string(&cache_path).ok().and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default()
    };
    cache.retain(|key, _| current.contains(key.as_str()));
    let mut timed = |binary: &TestBinary, key: &str, args: Vec<String>, what: &str| -> Result<f64, String> {
        let filters = args.join(" ");
        if let Some(seconds) = cache.get(key).and_then(|samples| samples.get(&filters)) {
            return Ok(*seconds);
        }
        let mut c = test_command(root, binary, skip_log);
        if std::env::var_os("RUST_TEST_THREADS").is_none() {
            c.env("RUST_TEST_THREADS", "2");
        }
        c.args(&args).arg("--quiet").stdout(std::process::Stdio::null());
        let t = std::time::Instant::now();
        let status = c.status().map_err(|e| format!("{} {what}: failed to spawn: {e}", binary.key))?;
        if !status.success() {
            eprintln!("note: {} {what} did not pass; its time still counts", binary.key);
        }
        let seconds = t.elapsed().as_secs_f64();
        eprintln!("{seconds:>8.1}s  {} {what}", binary.key);
        cache.entry(key.to_owned()).or_default().insert(filters, seconds);
        if let Ok(json) = serde_json::to_string(&cache) {
            // a cache: a failed write only costs the next run time
            let _ = std::fs::write(&cache_path, json);
        }
        Ok(seconds)
    };
    // first every top-level module whose filter matches only its own tests, for the total that sets
    // the split budget (`tests::` also matches every `x::tests::y`: counting it would count most
    // tests twice). Leaving such modules out makes the budget smaller, so paths split a little more,
    // never less.
    let mut total = 0.0;
    for (binary, tests, key) in &listed {
        for m in children(tests, None).into_iter().filter(|m| exclusive(tests, m)) {
            total += timed(binary, key, vec![filter(m)], m)?;
        }
        if tests.iter().any(|t| !t.contains("::")) {
            total += timed(binary, key, vec!["--skip".into(), "::".into()], "(tests at the root)")?;
        }
    }
    let budget = total / shards as f64 / 2.0;
    let (mut all, mut rest_seconds) = (Vec::new(), 0.0);
    for (binary, tests, key) in &listed {
        let found = units(tests, budget, &mut |path| timed(binary, key, vec![filter(path)], path))?;
        let skips: Vec<String> = found.iter().flat_map(|(p, _)| ["--skip".to_owned(), filter(p)]).collect();
        if tests.iter().any(|t| !found.iter().any(|(p, _)| within(t, p))) {
            rest_seconds += timed(binary, key, skips, "(the rest)")?;
        }
        all.extend(found.into_iter().map(|(p, s)| ((binary.key.clone(), p), s)));
    }
    let (assigned, loads) = assign(&all, rest_seconds, shards);
    let mut map: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    for ((key, path), shard) in assigned.into_iter().filter(|(_, s)| *s < shards) {
        map.entry(key).or_default().insert(path, shard);
    }
    let rounded: Vec<f64> = loads.iter().map(|s| s.round()).collect();
    let json = serde_json::json!({
        "about": "cargo xtask shard-map writes this: which module paths gate shards 1..N-1 run (xtask/src/shard.rs); shard N runs the rest",
        "shards": shards,
        "expected_seconds": rounded,
        "binaries": map,
    });
    let text = serde_json::to_string_pretty(&json).map_err(|e| e.to_string())? + "\n";
    std::fs::write(root.join(MAP_FILE), text).map_err(|e| format!("{MAP_FILE}: {e}"))?;
    println!("wrote {MAP_FILE}: {shards} shards, expected seconds {rounded:?} (split budget {budget:.0} s)");
    Ok(())
}

/// Spread `units` (key, seconds) over `n` shards, largest first, each onto the least-loaded shard;
/// shard N starts with `rest_seconds` (what only it can run). Returns each unit's shard (1..=N)
/// and every shard's expected seconds.
pub(crate) fn assign<K: Clone + Ord>(units: &[(K, f64)], rest_seconds: f64, n: usize) -> (BTreeMap<K, usize>, Vec<f64>) {
    let mut loads = vec![0.0; n];
    if let Some(last) = loads.last_mut() {
        *last = rest_seconds;
    }
    let mut sorted: Vec<&(K, f64)> = units.iter().collect();
    sorted.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut out = BTreeMap::new();
    for (key, seconds) in sorted {
        // the last of equally loaded shards, so a tie leaves a unit to shard N and out of the map
        let i = loads.iter().enumerate().rev().min_by(|a, b| a.1.total_cmp(b.1)).map_or(n - 1, |(i, _)| i);
        loads[i] += seconds;
        out.insert(key.clone(), i + 1);
    }
    (out, loads)
}

/// Check the map against the built tests: every test runs in at least one shard (an error
/// otherwise), and which run in more than one or are listed but gone (notes).
fn check(root: &Path, skip_log: &Path) -> Result<(), String> {
    let map = load_map(root)?;
    let binaries = test_binaries()?;
    let mut per_shard = vec![0usize; map.shards];
    let (mut uncovered, mut distinct, mut twice) = (Vec::new(), 0usize, 0usize);
    for binary in &binaries {
        let tests = list(root, binary, &[], skip_log)?;
        let entry = map.binaries.get(&binary.key);
        let selections: Vec<Option<Selection>> = (1..=map.shards).map(|k| select(entry, Shard { k, n: map.shards })).collect();
        distinct += tests.len();
        for test in &tests {
            let shards: Vec<usize> =
                selections.iter().enumerate().filter(|(_, s)| s.as_ref().is_some_and(|s| s.selects(test))).map(|(i, _)| i).collect();
            for i in &shards {
                per_shard[*i] += 1;
            }
            match shards.len() {
                0 => uncovered.push(format!("{} {test}", binary.key)),
                1 => {}
                _ => twice += 1,
            }
        }
        for m in entry.into_iter().flatten().map(|(m, _)| m) {
            if !tests.iter().any(|t| within(t, m)) {
                eprintln!("note: {MAP_FILE} lists `{m}` in {}, which has no tests there", binary.key);
            } else if !exclusive(&tests, m) {
                eprintln!("note: `{m}::` in {} also matches tests outside its module", binary.key);
            }
        }
    }
    for key in map.binaries.keys().filter(|k| !binaries.iter().any(|b| &b.key == *k)) {
        eprintln!("note: {MAP_FILE} lists {key}, which the build has no test binary for");
    }
    println!("tests per shard: {per_shard:?}; {distinct} distinct tests, {twice} in more than one shard");
    if uncovered.is_empty() { Ok(()) } else { Err(format!("{} tests run in no shard:\n  {}", uncovered.len(), uncovered.join("\n  "))) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(entries: &[(&str, usize)]) -> BTreeMap<String, usize> {
        entries.iter().map(|(m, s)| ((*m).to_owned(), *s)).collect()
    }

    #[test]
    fn a_shard_is_k_of_n_from_one() {
        assert_eq!(parse_shard("2/4"), Ok(Shard { k: 2, n: 4 }));
        for bad in ["0/4", "5/4", "a/b", "4", "/4", "1/0"] {
            assert!(parse_shard(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_map_rejects_what_would_lose_or_misplace_tests() {
        let ok = r#"{"shards": 3, "binaries": {"p/lib/p": {"a": 1, "b": 2}}}"#;
        assert_eq!(parse_map(ok).map(|m| m.binaries["p/lib/p"].len()), Ok(2));
        // shard 3 of 3 is the rest: naming it, or one past it, is a mistake
        assert!(parse_map(r#"{"shards": 3, "binaries": {"p/lib/p": {"a": 3}}}"#).is_err());
        assert!(parse_map(r#"{"shards": 3, "binaries": {"p/lib/p": {"a": 0}}}"#).is_err());
        assert!(parse_map(r#"{"shards": 3, "binaries": {"p/lib/p": {"a::b": 1}}}"#).is_ok(), "a module path");
        assert!(parse_map(r#"{"shards": 3, "binaries": {"p/lib/p": {"a::": 1}}}"#).is_err());
        assert!(parse_map(r#"{"shards": 0, "binaries": {}}"#).is_err());
        // a misspelt key would leave shards 1..N-1 with nothing to run
        assert!(parse_map(r#"{"shards": 3, "binaires": {"p/lib/p": {"a": 1}}}"#).is_err());
    }

    /// Every test runs in some shard, including one in a module the map has never seen and one at
    /// the binary's root; a module name that is a prefix of another doesn't pull the other in.
    #[test]
    fn every_test_runs_in_at_least_one_shard() {
        let modules = map(&[("paint", 1), ("panels", 2)]);
        let tests = ["paint::a", "paint_cache::b", "panels::compare::c", "brand_new::d", "root_level", "x::paint::e"];
        let n = 3;
        let selections: Vec<Option<Selection>> = (1..=n).map(|k| select(Some(&modules), Shard { k, n })).collect();
        for test in tests {
            let runs: Vec<usize> = (1..=n).filter(|k| selections[k - 1].as_ref().is_some_and(|s| s.selects(test))).collect();
            assert!(!runs.is_empty(), "{test} runs nowhere");
        }
        let shard1 = selections[0].as_ref().map(|s| tests.iter().filter(|t| s.selects(t)).count());
        assert_eq!(shard1, Some(2), "paint::a and x::paint::e, not paint_cache::b");
        assert!(selections[2].as_ref().is_some_and(|s| s.selects("brand_new::d") && s.selects("paint_cache::b")));
    }

    #[test]
    fn a_shard_with_nothing_mapped_skips_the_binary_and_the_rest_runs_it_whole() {
        assert_eq!(select(None, Shard { k: 1, n: 3 }), None);
        assert_eq!(select(None, Shard { k: 3, n: 3 }), Some(Selection::default()));
        assert_eq!(select(Some(&map(&[("a", 1)])), Shard { k: 1, n: 1 }), Some(Selection { filters: vec![], skips: vec!["a::".into()] }));
    }

    fn names(tests: &[&str]) -> Vec<String> {
        tests.iter().map(|t| (*t).to_owned()).collect()
    }

    /// `tests::` also matches every `x::tests::y`, so `tests` is split into its submodules, and
    /// the tests directly in it (and at the root) are left to shard N.
    #[test]
    fn a_path_whose_filter_reaches_outside_it_is_split_not_listed() {
        let tests = names(&["tests::masking::a", "tests::panels::b", "tests::direct", "i18n::tests::c", "paint::d", "root"]);
        assert!(!exclusive(&tests, "tests") && exclusive(&tests, "tests::masking") && exclusive(&tests, "paint"));
        let found = units(&tests, 100.0, &mut |_| Ok(1.0)).unwrap();
        let paths: std::collections::BTreeSet<&str> = found.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(paths, ["i18n", "paint", "tests::masking", "tests::panels"].into_iter().collect());
    }

    #[test]
    fn a_path_over_budget_is_split_until_it_fits_or_has_no_submodules() {
        let tests = names(&["big::a::x", "big::b::y", "big::z", "small::w"]);
        let found = units(&tests, 5.0, &mut |p| Ok(if p == "big" { 10.0 } else { 1.0 })).unwrap();
        let paths: std::collections::BTreeSet<&str> = found.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(paths, ["big::a", "big::b", "small"].into_iter().collect(), "big::z is left to shard N");
    }

    #[test]
    fn assignment_balances_the_largest_units_first() {
        let units = [("a", 10.0), ("b", 9.0), ("c", 2.0), ("d", 1.0)];
        let (out, loads) = assign(&units, 0.0, 2);
        assert_ne!(out["a"], out["b"], "the two largest go to different shards");
        assert!(loads.iter().all(|l| *l <= 12.0), "{loads:?}");
        // what only shard N can run counts against it
        let (out, _) = assign(&[("a", 5.0)], 100.0, 2);
        assert_eq!(out["a"], 1);
    }
}
