//! What a `cargo xtask ci` run covered on this machine: the capability probe (OS, CPUs, RAM, GPU
//! adapters per backend, corpus, craft-fonts), each step's result and time, and the tests that
//! skipped for want of hardware or data. Written to `target/ci/report.json` and
//! `target/ci/summary.md` (a block to paste into a PR) and printed after the CI summary.
//!
//! Tests record skips with `lightcraft_testkit::skip!`; each test step points
//! `LIGHTCRAFT_SKIP_LOG` at `target/ci/skips-<step>.jsonl`. The GPU adapters come from the ignored
//! `gpu_probe` test of `lightcraft-gpu` (xtask has no wgpu). Nothing here is sent anywhere.
//!
//! The report holds no host name, user name or absolute path: the workspace root and the home
//! directory are cut from skip reasons.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

/// Bumped when a field changes meaning. 2: a `hardware` entry is `ok` only when its run recorded
/// no GPU skip outside [`HARDWARE_SKIPS`]; in schema 1, `ok` meant that the tests passed.
pub const SCHEMA: u64 = 2;

/// The environment variable `lightcraft-testkit` appends skips to.
pub const SKIP_LOG_ENV: &str = "LIGHTCRAFT_SKIP_LOG";

/// `1`: a skip that can't reach the log fails its test (`lightcraft-testkit`), for the
/// `gpu-software` step, whose check needs every GPU skip; the other steps only warn.
pub const SKIP_LOG_REQUIRED_ENV: &str = "LIGHTCRAFT_SKIP_LOG_REQUIRED";

/// `target/ci` under the workspace root (not `CARGO_TARGET_DIR`: one place to look, like
/// `target/bench`).
pub fn dir(root: &Path) -> PathBuf {
    root.join("target").join("ci")
}

/// Create `target/ci` and remove the previous run's skip logs, report and summary.
pub fn prepare(root: &Path) -> Result<PathBuf, String> {
    let dir = dir(root);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if (name.starts_with("skips-") && name.ends_with(".jsonl")) || name == "report.json" || name == "summary.md" {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(dir)
}

/// The skip log of one step.
pub fn skip_log(root: &Path, step: &str) -> PathBuf {
    let safe: String = step.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect();
    dir(root).join(format!("skips-{safe}.jsonl"))
}

fn output(program: &str, args: &[&str], cwd: Option<&Path>) -> Option<String> {
    let mut c = Command::new(program);
    c.args(args);
    if let Some(cwd) = cwd {
        c.current_dir(cwd);
    }
    let out = c.output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Commit, branch and whether the work tree has uncommitted changes.
pub fn git(root: &Path) -> Value {
    let commit = output("git", &["rev-parse", "HEAD"], Some(root));
    let branch = output("git", &["rev-parse", "--abbrev-ref", "HEAD"], Some(root));
    let dirty = output("git", &["status", "--porcelain"], Some(root)).map(|s| !s.is_empty());
    json!({"commit": commit, "branch": branch, "dirty": dirty})
}

/// OS, version, architecture, CPUs and RAM.
pub fn machine(ram_total_gb: Option<u64>, ram_available_mb: Option<u64>) -> Value {
    json!({
        "os": std::env::consts::OS,
        "os_version": os_version(),
        "arch": std::env::consts::ARCH,
        "cpus": std::thread::available_parallelism().map(|n| n.get()).ok(),
        "ram_total_gb": ram_total_gb,
        "ram_available_mb": ram_available_mb,
    })
}

fn os_version() -> Option<String> {
    if cfg!(target_os = "linux") {
        let release = std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|s| s.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")).map(|v| v.trim_matches('"').to_owned()));
        let kernel = output("uname", &["-r"], None);
        match (release, kernel) {
            (Some(r), Some(k)) => Some(format!("{r}, kernel {k}")),
            (r, k) => r.or(k),
        }
    } else if cfg!(target_os = "macos") {
        output("sw_vers", &["-productVersion"], None).map(|v| format!("macOS {v}"))
    } else if cfg!(windows) {
        output("cmd", &["/C", "ver"], None)
    } else {
        output("uname", &["-sr"], None)
    }
}

/// `rustc -V` of the toolchain cargo uses.
pub fn toolchain() -> Option<String> {
    output(&std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into()), &["-V"], None)
}

/// Test data present: how many of the pinned raw samples, other corpus files, craft-fonts.
pub fn data(root: &Path, pinned_raw: &[&str]) -> Value {
    let corpus = std::env::var_os("LIGHTCRAFT_CORPUS").map(PathBuf::from).unwrap_or_else(|| root.join("corpus"));
    let count = |sub: &str| -> usize { std::fs::read_dir(corpus.join(sub)).map(|d| d.flatten().filter(|e| e.path().is_file()).count()).unwrap_or(0) };
    let pinned = pinned_raw.iter().filter(|name| corpus.join("raw").join(name).is_file()).count();
    let fonts = std::env::var_os("CRAFT_FONTS_DIR").filter(|d| !d.is_empty()).map(PathBuf::from);
    json!({
        "corpus": {
            "custom_dir": std::env::var_os("LIGHTCRAFT_CORPUS").is_some(),
            "raw_pinned": pinned,
            "raw_pinned_total": pinned_raw.len(),
            "raw_files": count("raw"),
            "images": count("images"),
            "pngsuite": count("pngsuite"),
        },
        "craft_fonts": {
            "set": fonts.is_some(),
            // crates/engine/build.rs embeds the fonts of `fonts/manifest.txt` (a relative dir may mean the root)
            "found": fonts.as_deref().is_some_and(|d| [d.to_path_buf(), root.join(d)].iter().any(|d| d.join("fonts/manifest.txt").is_file())),
        },
    })
}

/// Backends wgpu can probe, in the order reports list them.
const BACKENDS: [&str; 4] = ["vulkan", "metal", "dx12", "gl"];

/// Run `gpu_probe` (the pipeline's device), then once per backend: the backends the pipeline may
/// use, or with `all` every backend in the build (`--hardware`; on Windows that loads the Vulkan
/// driver, which the app avoids by default, issue #136).
pub fn gpu(mut probe: impl FnMut(Option<&str>) -> Result<String, String>, all: bool) -> Value {
    let pipeline = match probe(None).and_then(|s| first_json(&s)) {
        Ok(v) => v.get("pipeline").cloned().unwrap_or(Value::Null),
        Err(e) => return json!({"error": e}),
    };
    let names = |key: &str| -> Vec<String> {
        pipeline[key].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default()
    };
    let (compiled, used) = (names("compiled"), names("backends"));
    let mut backends = Vec::new();
    for b in BACKENDS.iter().filter(|b| compiled.iter().any(|c| c == *b) && (all || used.iter().any(|u| u == *b))) {
        backends.push(match probe(Some(b)).and_then(|s| first_json(&s)) {
            Ok(v) => v,
            Err(e) => json!({"backend": b, "adapters": [], "error": e}),
        });
    }
    json!({"pipeline": pipeline, "backends": backends})
}

/// The JSON of the `gpu_probe: {…}` line in the probe's output (libtest prints around it).
fn first_json(s: &str) -> Result<Value, String> {
    let line = s.lines().find_map(|l| l.trim().strip_prefix("gpu_probe: ")).ok_or_else(|| format!("gpu_probe printed no result: {s:?}"))?;
    serde_json::from_str(line).map_err(|e| format!("gpu_probe: bad JSON ({e}): {line}"))
}

/// Backends with at least one hardware (not software) adapter: `--hardware` runs the GPU tests
/// on each.
pub fn hardware_backends(gpu: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for b in gpu["backends"].as_array().into_iter().flatten() {
        let Some(name) = b["backend"].as_str() else { continue };
        let hw = b["adapters"].as_array().into_iter().flatten().find(|a| a["type"].as_str().is_some_and(|t| t != "Cpu"));
        if let Some(a) = hw {
            out.push((name.to_owned(), a["name"].as_str().unwrap_or("?").to_owned()));
        }
    }
    out
}

/// The variable that lets `lightcraft-gpu` accept a software adapter (tests only, `crates/gpu/src/ctx.rs`).
pub const ALLOW_SOFTWARE_ENV: &str = "LIGHTCRAFT_GPU_ALLOW_SOFTWARE";

/// The software adapter the `gpu-software` step runs the GPU tests on: the first `Cpu` adapter
/// (backend, name) when no backend lists a hardware one. `None` when there is a hardware adapter
/// (its GPU tests already run), no adapter at all, or the probe failed (the report says why),
/// for the whole machine or for one backend: a backend whose probe failed may have the hardware
/// adapter (a driver that crashes while it is enumerated, issue #136), so "only a software
/// adapter" is unknown there and a machine with a GPU must not get the step.
pub fn software_only(gpu: &Value) -> Option<(String, String)> {
    let backends = gpu["backends"].as_array().map(Vec::as_slice).unwrap_or_default();
    if gpu.get("error").is_some() || backends.iter().any(|b| b.get("error").is_some()) || !hardware_backends(gpu).is_empty() {
        return None;
    }
    gpu["backends"].as_array().into_iter().flatten().find_map(|b| {
        let backend = b["backend"].as_str()?;
        let a = b["adapters"].as_array()?.iter().find(|a| a["type"] == "Cpu")?;
        Some((backend.to_owned(), a["name"].as_str().unwrap_or("?").to_owned()))
    })
}

/// Why the `gpu-software` step has nothing to run when [`software_only`] finds no adapter, and
/// whether that leaves the GPU tests unchecked: true unless the pipeline had a GPU, on which the
/// test step ran them.
pub fn software_not_run(gpu: &Value) -> (&'static str, bool) {
    let backends = gpu["backends"].as_array().map(Vec::as_slice).unwrap_or_default();
    if gpu["pipeline"]["available"].as_bool() == Some(true) {
        ("the pipeline has a GPU, on which the test step ran the GPU tests", false)
    } else if gpu.get("error").is_some() || backends.iter().any(|b| b.get("error").is_some()) {
        ("a GPU probe failed", true)
    } else if !hardware_backends(gpu).is_empty() {
        ("a hardware adapter that the pipeline did not take", true)
    } else {
        ("no GPU adapter, not even a software one", true)
    }
}

/// The GPU tests that skip on a software adapter even with the opt-in: their skip-log `test` name
/// (`lightcraft_testkit::skip!` records the test's thread name) and the reasons they give there.
/// Every other GPU skip fails the `gpu-software` step, one of these tests skipping for another
/// reason ("no GPU device") among them: a test that can't run on lavapipe or WARP goes here, with
/// a comment on why, rather than turning the check off.
pub const SOFTWARE_ADAPTER_SKIPS: &[(&str, &[&str])] = &[
    // crates/gpu/src/ctx.rs: only a Metal device can be lost on purpose
    ("ctx::tests::a_really_lost_device_is_not_polled_again", &["not a Metal device"]),
    // lavapipe's allocations never run out
    ("ctx::tests::running_out_of_device_memory_falls_back_without_stopping_the_gpu", &["its memory never ran out", "the renders found room anyway"]),
    // the window's device is never a software one: `adopt_window_device` declines it (the CPU
    // pipeline is faster), with or without the opt-in, and the test's `test_device` does the same
    ("ctx::tests::the_limits_override_caps_an_adopted_device", &["software adapter"]),
    // crates/gpu/tests/display.rs: the window's device again
    ("display_renders_match_readback_renders", &["software adapter"]),
];

/// The end of the reason a model runner's device gives for refusing a software adapter
/// (`make_device` in `crates/gpu/src/{nn,faces,sam3}.rs`): "software adapter (llvmpipe …) skipped:
/// the CPU is faster". Not the pipeline's refusal ("… the CPU pipeline is faster"), which the opt-in lifts.
pub const RUNNER_REFUSES_SOFTWARE: &str = "skipped: the CPU is faster)";

/// The modules (skip-log `test` name prefixes) whose GPU tests use a model runner's own device,
/// which refuses a software adapter whatever the opt-in (the CPU runs them faster there). A GPU
/// skip in one of them is expected only when its reason ends in [`RUNNER_REFUSES_SOFTWARE`]: any
/// other (no adapter, a device that failed) still fails the step, and a runner that took the
/// software adapter would run its tests, not skip them. They are in the workspace build through the
/// `denoise` and `sam` features.
pub const SOFTWARE_ADAPTER_SKIP_MODULES: &[&str] = &[
    // the denoise network (`nn::make_device`) and BM3D, which runs on its device
    "nn::",
    "bm3d::",
    // the face kernels (`faces::make_device`)
    "faces::",
    // the SAM 3 kernels (`sam3::make_device`), in sam3/ and its submodules (detr, neck, pixel, …);
    // the integration tests skip for want of the model first, unless LIGHTCRAFT_SAM3_DIR names it
    "sam3::",
    "sam3_backbone::",
    "sam3_detr::",
    "sam3_mask_decoder::",
    "sam3_necks::",
];

/// Whether a GPU skip of `test` for `reason` is one the `gpu-software` step expects: a listed test
/// ([`SOFTWARE_ADAPTER_SKIPS`], by name and reason), or a model runner's test refusing the software
/// adapter ([`SOFTWARE_ADAPTER_SKIP_MODULES`], by module and reason).
fn expected_software_skip(test: &str, reason: &str) -> bool {
    SOFTWARE_ADAPTER_SKIPS.iter().any(|(t, reasons)| *t == test && reasons.contains(&reason))
        || (reason.ends_with(RUNNER_REFUSES_SOFTWARE) && SOFTWARE_ADAPTER_SKIP_MODULES.iter().any(|m| test.starts_with(m)))
}

/// The GPU skips in the `gpu-software` step's skip log (`text`, one JSON object per line) other
/// than those it expects ([`expected_software_skip`]), as `test: reason`. Any is a failure: the test did not get the
/// adapter, so it checked nothing. So is a line that isn't a JSON object with string `need` and
/// `test` fields (a torn or foreign write could hide a GPU skip), shown as its first characters.
/// Skips of other needs (corpus, fonts, …) are left to the report. Paths under `root` and the home
/// directory are cut ([`sanitize`]): the report prints these.
pub fn unexpected_gpu_skips(text: &str, root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let record = serde_json::from_str::<Value>(line).ok().filter(Value::is_object);
        let fields = record.as_ref().and_then(|v| Some((v["need"].as_str()?, v["test"].as_str()?, v["reason"].as_str().unwrap_or(""))));
        match fields {
            Some(("gpu", test, reason)) if !expected_software_skip(test, reason) => out.push(format!("{test}: {}", note_text(reason, root))),
            Some(_) => {}
            // still JSON text, so a Windows path's separators are doubled: undone for `sanitize` to find it
            None => out.push(format!("not a skip record: {}", shorten(&sanitize(&line.replace(r"\\", r"\"), root), 200))),
        }
    }
    out
}

/// The tests in the skip log `text`, as `[binary, test]`: what the report's `software` entry holds as
/// `skipped`, so that [`ran_on_software`] doesn't depend on the step's shared skip log, which the
/// run's skips may not have reached ([`finish_run_skip_log`]).
pub fn skipped_tests(text: &str) -> BTreeSet<[String; 2]> {
    let field = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_owned();
    text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).map(|v| [field(&v, "binary"), field(&v, "test")]).collect()
}

/// GPU skips that a `--hardware` run may record on a device the tests did get, by reason: what
/// these tests need is not there on every adapter (all in `crates/gpu/src/ctx.rs`, which points
/// back here). Any other GPU skip, "no GPU device" among them, means a test ran without the
/// device, so the run is no coverage of that backend (issue #4451).
pub const HARDWARE_SKIPS: &[&str] =
    &["the adapter's buffers are already ≤ 12 MiB", "not a Metal device", "its memory never ran out", "the renders found room anyway"];

/// A new skip log for this invocation's run of `step` alone, created empty: under
/// `target/ci/runs`, which [`prepare`] leaves alone, with a name no other run holds, so another
/// CI run (a second slot, or the lock off) can neither truncate nor remove it while this run's
/// tests write to it. [`finish_run_skip_log`] reads and removes it.
pub fn run_skip_log(root: &Path, step: &str) -> Result<PathBuf, String> {
    let dir = dir(root).join("runs");
    std::fs::create_dir_all(&dir).map_err(|e| format!("the skip log can't be created: {e}"))?;
    let name = skip_log(root, step).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    let mut last = String::new();
    for n in 0..64u32 {
        let log = dir.join(format!("{name}-{}-{nanos}-{n}.jsonl", std::process::id()));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&log) {
            Ok(_) => return Ok(log),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = e.to_string(),
            Err(e) => return Err(format!("the skip log can't be created: {e}")),
        }
    }
    Err(format!("the skip log can't be created: {last}"))
}

/// The skips `log` (from [`run_skip_log`]) recorded, as [`read_skip_log`] gives them. What it
/// held is appended to `step`'s own skip log for the report's skip list, and only then is the log
/// removed: when that fails, the failure is printed and the log is kept, so its records are not
/// lost.
pub fn finish_run_skip_log(root: &Path, step: &str, log: &Path) -> Result<String, String> {
    let skips = read_skip_log(log);
    if let Ok(text) = &skips {
        let shared = skip_log(root, step);
        match append(&shared, text) {
            Ok(()) => {
                let _ = std::fs::remove_file(log);
            }
            Err(e) => eprintln!(
                "ci: the skips of {step} couldn't be added to {} for the report ({e}); they are kept in {}",
                shared.display(),
                log.display()
            ),
        }
    }
    skips
}

/// Appends `text` to the file at `path`, creating it.
fn append(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    std::fs::OpenOptions::new().create(true).append(true).open(path)?.write_all(text.as_bytes())
}

/// The lines of a backend run's skip log, which was created just before the run: a line cut inside
/// a character stays a line that isn't a skip record. `Err` when it can't be read, a log that is gone
/// among them: its skips are unknown, not none.
pub fn read_skip_log(log: &Path) -> Result<String, String> {
    match std::fs::read(log) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err("the skip log was gone after the run".to_owned()),
        Err(e) => Err(format!("the skip log can't be read: {e}")),
    }
}

/// The report entry of one backend's `--hardware` run, from whether it passed and its own skip
/// log (`skips`, one JSON object per line, or why it couldn't be had). A run that passed is `ok`
/// only when its log was read and recorded no GPU skip outside [`HARDWARE_SKIPS`]; otherwise it is
/// `skipped`, and `note` gives the count and up to three reasons. A line that isn't a skip record
/// counts as a GPU skip: it may be a torn one.
pub fn hardware_entry(backend: &str, adapter: &str, passed: bool, skips: Result<&str, &str>, root: &Path, seconds: f64) -> Value {
    let mut reasons: BTreeMap<String, usize> = BTreeMap::new();
    for line in skips.unwrap_or_default().lines().filter(|l| !l.trim().is_empty()) {
        let record = serde_json::from_str::<Value>(line).ok();
        let reason = match record.as_ref().map(|v| (v["need"].as_str(), v["reason"].as_str().unwrap_or(""))) {
            Some((Some("gpu"), r)) if HARDWARE_SKIPS.contains(&r) => continue,
            Some((Some("gpu"), r)) => note_text(r, root),
            Some((Some(_), _)) => continue,
            _ => "a skip-log line that isn't a skip record".to_owned(),
        };
        *reasons.entry(reason).or_default() += 1;
    }
    let count: usize = reasons.values().sum();
    let mut by_count: Vec<(String, usize)> = reasons.into_iter().collect();
    by_count.sort_by_key(|a| std::cmp::Reverse(a.1));
    let shown: Vec<String> = by_count.iter().take(3).map(|(r, n)| format!("{r} ({n})")).collect();
    let more = if by_count.len() > 3 { format!("; {} more reasons", by_count.len() - 3) } else { String::new() };
    let note = match skips {
        Err(e) => Some(note_text(e, root)),
        Ok(_) => (count > 0).then(|| format!("{count} GPU skip{}: {}{more}", if count == 1 { "" } else { "s" }, shown.join("; "))),
    };
    let status = match () {
        _ if !passed => "fail",
        _ if note.is_some() => "skipped",
        _ => "ok",
    };
    json!({"backend": backend, "adapter": adapter, "status": status, "note": note, "seconds": seconds})
}

/// `s` as a part of a one-line note: paths made relative, each line break folded into a space (a
/// reason may be a multi-line error string), and cut to 120 characters.
fn note_text(s: &str, root: &Path) -> String {
    let folded = sanitize(s, root).split(['\r', '\n']).map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
    shorten(&folded, 120)
}

/// `s` cut to `max` characters (at a char boundary), with `…` when cut.
fn shorten(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", s.get(..at).unwrap_or(s)),
        None => s.to_owned(),
    }
}

/// `GPU tests on <backend> (<adapter>)` and its result, with the entry's note when it has one.
fn hardware_line(h: &Value) -> (String, String) {
    let name = format!("GPU tests on {} ({})", h["backend"].as_str().unwrap_or("?"), h["adapter"].as_str().unwrap_or("?"));
    let status = h["status"].as_str().unwrap_or("?");
    let result = match h["note"].as_str() {
        Some(note) => format!("{status} ({note})"),
        None => status.to_owned(),
    };
    (name, result)
}

/// One test that skipped, possibly in several steps.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Skip {
    pub need: String,
    pub reason: String,
    pub test: String,
    pub binary: String,
    pub location: String,
    pub steps: Vec<String>,
}

/// The skips of every `skips-<step>.jsonl` in `dir`, deduplicated (the HEIF step reruns some test
/// binaries), sorted by need, then reason. Unreadable lines are dropped.
pub fn read_skips(dir: &Path, root: &Path) -> Vec<Skip> {
    let mut by_key: BTreeMap<(String, String, String, String, String), Vec<String>> = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    files.sort();
    for path in files {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let Some(step) = name.strip_prefix("skips-").and_then(|n| n.strip_suffix(".jsonl")) else { continue };
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        for line in text.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
            let field = |k: &str| v[k].as_str().unwrap_or("").to_owned();
            let key = (field("need"), sanitize(&field("reason"), root), field("test"), field("binary"), field("location"));
            let steps = by_key.entry(key).or_default();
            if !steps.iter().any(|s| s == step) {
                steps.push(step.to_owned());
            }
        }
    }
    by_key.into_iter().map(|((need, reason, test, binary, location), steps)| Skip { need, reason, test, binary, location, steps }).collect()
}

/// Cut the workspace root and the home directory from `s`, and fold `dir/../` in paths.
pub fn sanitize(s: &str, root: &Path) -> String {
    let mut out = s.to_owned();
    let root = root.display().to_string();
    if !root.is_empty() {
        for sep in ['/', '\\'] {
            out = out.replace(&format!("{root}{sep}"), "");
        }
        out = out.replace(&root, ".");
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(|h| h.to_string_lossy().into_owned());
    if let Some(home) = home.filter(|h| h.len() > 1) {
        out = out.replace(&home, "~");
    }
    out.split(' ').map(fold_parent_dirs).collect::<Vec<_>>().join(" ")
}

/// `crates/raw/../../corpus/raw` → `corpus/raw` (lexically; leading `..` stay).
fn fold_parent_dirs(token: &str) -> String {
    if !token.contains("/../") && !token.contains("\\..\\") {
        return token.to_owned();
    }
    let sep = if token.contains("/../") { '/' } else { '\\' };
    let mut parts: Vec<&str> = Vec::new();
    for part in token.split(sep) {
        if part == ".." && parts.last().is_some_and(|p| *p != ".." && !p.is_empty()) {
            parts.pop();
        } else {
            parts.push(part);
        }
    }
    parts.join(&sep.to_string())
}

pub fn skips_json(skips: &[Skip]) -> Value {
    Value::Array(
        skips
            .iter()
            .map(|s| json!({"need": s.need, "reason": s.reason, "test": s.test, "binary": s.binary, "location": s.location, "steps": s.steps}))
            .collect(),
    )
}

/// What an empty skip list means: no test skipped, the tests never ran, or an `--affected` shard
/// had nothing to test.
fn no_skips(report: &Value) -> &'static str {
    let status = report["steps"].as_array().into_iter().flatten().find(|s| s["name"] == "test").and_then(|s| s["status"].as_str());
    match status {
        Some("nothing to run") => "none, nothing this change affects was tested",
        Some("not run") | None => "unknown, the test step did not run",
        Some(_) => "none recorded",
    }
}

fn skips_from(report: &Value) -> Vec<Skip> {
    report["skips"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| {
            let f = |k: &str| v[k].as_str().unwrap_or("").to_owned();
            let steps = v["steps"].as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect()).unwrap_or_default();
            Skip { need: f("need"), reason: f("reason"), test: f("test"), binary: f("binary"), location: f("location"), steps }
        })
        .collect()
}

/// Skip counts per need, most first: `[("corpus", 40), ("gpu", 5)]`.
pub fn counts_by_need(skips: &[Skip]) -> Vec<(String, usize)> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for s in skips {
        *counts.entry(&s.need).or_default() += 1;
    }
    let mut v: Vec<(String, usize)> = counts.into_iter().map(|(k, n)| (k.to_owned(), n)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v
}

/// The `lightcraft-gpu` tests that skipped for a GPU in the test step, as `[binary, test]`, from the
/// text of the step's own skip log ([`run_skip_log`]): what the report's `software` entry holds as
/// `first_pass`. The shared `target/ci/skips-test.jsonl` won't do, as another invocation in the same
/// checkout may replace it or add to it at any time.
pub fn first_pass_gpu_skips(text: &str) -> BTreeSet<[String; 2]> {
    let ours = |v: &Value| v["need"] == "gpu" && v["location"].as_str().is_some_and(|l| l.replace('\\', "/").starts_with("crates/gpu/"));
    let lines = text.lines().filter(|l| serde_json::from_str::<Value>(l).is_ok_and(|v| ours(&v)));
    skipped_tests(&lines.collect::<Vec<_>>().join("\n"))
}

/// When the `gpu-software` step passed: how many `lightcraft-gpu` tests that skipped for a GPU in the
/// test step it then ran, so the skip list doesn't read as if nothing had checked them. Both sets
/// are the run's own, kept in the `software` entry: the test step's skips (`first_pass`, from
/// [`first_pass_gpu_skips`]) less those that skipped there too (`skipped`, from [`skipped_tests`]).
/// Without either, which tests ran is unknown and none is said to have.
fn ran_on_software(report: &Value) -> Option<String> {
    if report["software"]["status"].as_str() != Some("ok") {
        return None;
    }
    let still: BTreeSet<[String; 2]> = serde_json::from_value(report["software"]["skipped"].clone()).ok()?;
    let first: BTreeSet<[String; 2]> = serde_json::from_value(report["software"]["first_pass"].clone()).ok()?;
    let ran = first.difference(&still).count();
    (ran > 0).then(|| format!("{ran} lightcraft-gpu tests that skipped for a GPU in the test step then ran in gpu-software, on the software adapter"))
}

/// What gets the skipped tests of `need` running.
fn hint(need: &str) -> &'static str {
    match need {
        "gpu" => "a hardware GPU adapter the pipeline accepts",
        "corpus" => "the corpus (`cargo xtask corpus --download`; some files are private)",
        "fonts" => "craft-fonts (`CRAFT_FONTS_DIR`, see the README)",
        "model" => "the model files the reasons name",
        "input" => "the input files the reasons name",
        "system" => "what the operating system provides",
        "feature" => "support this build doesn't have yet",
        _ => "what the reasons name",
    }
}

/// The skips of `need`, grouped by reason, largest group first.
fn by_reason<'a>(skips: &'a [Skip], need: &str) -> Vec<(&'a str, Vec<&'a Skip>)> {
    let mut groups: BTreeMap<&str, Vec<&Skip>> = BTreeMap::new();
    for k in skips.iter().filter(|k| k.need == need) {
        groups.entry(&k.reason).or_default().push(k);
    }
    let mut groups: Vec<(&str, Vec<&Skip>)> = groups.into_iter().collect();
    groups.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(b.0)));
    groups
}

pub fn seconds(s: f64) -> String {
    if s < 60.0 { format!("{s:.1} s") } else { format!("{}m {:02}s", (s / 60.0).floor() as u64, (s % 60.0).floor() as u64) }
}

/// `binary::test`, or the binary and the location when the test's name is unknown (thread
/// `main`). A crate's integration tests share one binary, `it`, named here after the crate's
/// directory: `gpu/it::equivalence::camera_tone`.
fn test_name(s: &Skip) -> String {
    let mut dirs = s.location.split('/');
    let binary = match (s.binary.as_str(), dirs.next(), dirs.next()) {
        ("it", Some("crates" | "apps"), Some(dir)) => format!("{dir}/it"),
        _ => s.binary.clone(),
    };
    if s.test.is_empty() || s.test == "main" { format!("{binary} ({})", s.location) } else { format!("{binary}::{}", s.test) }
}

fn adapter_line(a: &Value) -> String {
    let name = a["name"].as_str().unwrap_or("?");
    let kind = a["type"].as_str().unwrap_or("?");
    let driver = [a["driver"].as_str().unwrap_or(""), a["driver_info"].as_str().unwrap_or("")]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if driver.is_empty() { format!("{name} ({kind})") } else { format!("{name} ({kind}; {driver})") }
}

/// "the pipeline's device" line.
fn gpu_line(report: &Value) -> String {
    let gpu = &report["capabilities"]["gpu"];
    if let Some(e) = gpu["error"].as_str() {
        return format!("probe failed: {e}");
    }
    let p = &gpu["pipeline"];
    match (p["available"].as_bool(), p["adapter"].as_str(), p["reason"].as_str()) {
        (Some(true), Some(a), _) => a.to_owned(),
        (_, _, Some(r)) => format!("none ({r})"),
        _ => "not probed".to_owned(),
    }
}

fn adapters_lines(report: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for b in report["capabilities"]["gpu"]["backends"].as_array().into_iter().flatten() {
        let name = b["backend"].as_str().unwrap_or("?");
        let list: Vec<String> = b["adapters"].as_array().into_iter().flatten().map(adapter_line).collect();
        let text = match (b["error"].as_str(), list.is_empty()) {
            (Some(e), _) => format!("probe failed: {e}"),
            (None, true) => "no adapter".to_owned(),
            (None, false) => list.join(", "),
        };
        out.push(format!("{name}: {text}"));
    }
    out
}

/// "GPU tests on the software adapter …", when the `gpu-software` step ran them, or "GPU tests on a
/// software adapter" when it had nothing to run.
fn software_name(report: &Value) -> Option<String> {
    let sw = report.get("software").filter(|v| v.is_object())?;
    match sw["adapter"].as_str() {
        Some(adapter) => Some(format!("GPU tests on the software adapter {adapter} ({})", sw["backend"].as_str().unwrap_or("?"))),
        None => Some("GPU tests on a software adapter".to_owned()),
    }
}

/// The status of the `gpu-software` step's run: "ok", "fail" (with why when the tests or
/// their skip log are unknown), or "not run (why)".
fn software_status(sw: &Value) -> String {
    let status = sw["status"].as_str().unwrap_or("?");
    match sw["reason"].as_str() {
        Some(why) => format!("{status} ({why})"),
        None => status.to_owned(),
    }
}

fn machine_line(report: &Value) -> String {
    let m = &report["machine"];
    let mut s = format!("{} {}", m["os"].as_str().unwrap_or("?"), m["arch"].as_str().unwrap_or("?"));
    if let Some(v) = m["os_version"].as_str() {
        let _ = write!(s, " ({v})");
    }
    if let Some(n) = m["cpus"].as_u64() {
        let _ = write!(s, ", {n} CPUs");
    }
    if let Some(gb) = m["ram_total_gb"].as_u64() {
        let _ = write!(s, ", {gb} GB RAM");
    }
    if let Some(mb) = m["ram_available_mb"].as_u64() {
        let _ = write!(s, " ({:.1} GB available)", mb as f64 / 1024.0);
    }
    s
}

fn data_line(report: &Value) -> String {
    let d = &report["capabilities"]["data"];
    let c = &d["corpus"];
    let n = |k: &str| c[k].as_u64().unwrap_or(0);
    let fonts = match (d["craft_fonts"]["set"].as_bool(), d["craft_fonts"]["found"].as_bool()) {
        (Some(true), Some(true)) => "CRAFT_FONTS_DIR set",
        (Some(true), _) => "CRAFT_FONTS_DIR set but not found",
        _ => "no CRAFT_FONTS_DIR",
    };
    format!("corpus: {} of {} pinned raws, {} images, {} PngSuite files; {fonts}", n("raw_pinned"), n("raw_pinned_total"), n("images"), n("pngsuite"))
}

fn commit_line(report: &Value) -> String {
    let g = &report["git"];
    let commit = g["commit"].as_str().map_or("unknown commit".to_owned(), |c| c.chars().take(10).collect());
    let state = match g["dirty"].as_bool() {
        Some(true) => "with uncommitted changes",
        Some(false) => "clean",
        None => "state unknown",
    };
    format!("{commit} ({state})")
}

/// The lines printed after the CI summary.
pub fn summary_text(report: &Value) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "\nMachine: {}", machine_line(report));
    let _ = writeln!(s, "GPU for the pipeline: {}", gpu_line(report));
    for line in adapters_lines(report) {
        let _ = writeln!(s, "  adapters on {line}");
    }
    let _ = writeln!(s, "Data: {}", data_line(report));
    for h in report["hardware"].as_array().into_iter().flatten() {
        let (name, result) = hardware_line(h);
        let _ = writeln!(s, "{name}: {result}");
    }
    if let Some(name) = software_name(report) {
        let sw = &report["software"];
        let time = sw["seconds"].as_f64().map(|t| format!(" ({})", seconds(t))).unwrap_or_default();
        let _ = writeln!(s, "{name}: {}{time}", software_status(sw));
        for skip in sw["unexpected_skips"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let _ = writeln!(s, "  still skipped: {skip}");
        }
    }
    let skips = skips_from(report);
    if skips.is_empty() {
        let _ = writeln!(s, "Skipped tests: {}", no_skips(report));
    } else {
        let counts: Vec<String> = counts_by_need(&skips).iter().map(|(k, n)| format!("{k} {n}")).collect();
        let _ = writeln!(s, "Skipped tests: {} passed without running their checks ({}):", skips.len(), counts.join(", "));
        if let Some(ran) = ran_on_software(report) {
            let _ = writeln!(s, "  {ran}");
        }
        for (need, n) in counts_by_need(&skips) {
            let _ = writeln!(s, "  {need} ({n}): needs {}", hint(&need));
            let groups = by_reason(&skips, &need);
            const SHOWN: usize = 4;
            for (reason, tests) in groups.iter().take(SHOWN) {
                let first = tests.first().map(|t| test_name(t)).unwrap_or_default();
                let more = if tests.len() > 1 { ", …" } else { "" };
                let _ = writeln!(s, "    {:>3}× {reason} ({first}{more})", tests.len());
            }
            if groups.len() > SHOWN {
                let rest: usize = groups.iter().skip(SHOWN).map(|(_, t)| t.len()).sum();
                let _ = writeln!(s, "    {rest:>3}× {} other reasons (target/ci/report.json)", groups.len() - SHOWN);
            }
        }
    }
    s
}

fn cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

/// A Markdown block for a PR description or comment.
pub fn summary_md(report: &Value) -> String {
    let mut s = String::new();
    let result = report["result"].as_str().unwrap_or("?");
    let command = report["command"].as_str().unwrap_or("cargo xtask ci");
    let _ = writeln!(s, "<!-- lightcraft ci report, schema {SCHEMA} -->");
    let _ = writeln!(s, "**`{command}`: {result}** at {}\n", commit_line(report));
    let _ = writeln!(s, "| | |\n|---|---|");
    let _ = writeln!(s, "| Machine | {} |", cell(&machine_line(report)));
    if let Some(t) = report["toolchain"].as_str() {
        let _ = writeln!(s, "| Rust | {} |", cell(t));
    }
    let _ = writeln!(s, "| GPU for the pipeline | {} |", cell(&gpu_line(report)));
    let adapters = adapters_lines(report);
    if !adapters.is_empty() {
        let _ = writeln!(s, "| Adapters | {} |", cell(&adapters.join("; ")));
    }
    let _ = writeln!(s, "| Data | {} |", cell(&data_line(report)));
    let _ = writeln!(s, "\n| Step | Result | Time |\n|---|---|---|");
    for step in report["steps"].as_array().into_iter().flatten() {
        let time = step["seconds"].as_f64().map(seconds).unwrap_or_default();
        let _ = writeln!(s, "| {} | {} | {time} |", cell(step["name"].as_str().unwrap_or("?")), step["status"].as_str().unwrap_or("?"));
    }
    for h in report["hardware"].as_array().into_iter().flatten() {
        let time = h["seconds"].as_f64().map(seconds).unwrap_or_default();
        let (name, result) = hardware_line(h);
        let _ = writeln!(s, "| {} | {} | {time} |", cell(&name), cell(&result));
    }
    if let Some(name) = software_name(report) {
        let sw = &report["software"];
        let time = sw["seconds"].as_f64().map(seconds).unwrap_or_default();
        let _ = writeln!(s, "| {} | {} | {time} |", cell(&name), cell(&software_status(sw)));
        for skip in sw["unexpected_skips"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let _ = writeln!(s, "| still skipped: {} | | |", cell(skip));
        }
    }
    let skips = skips_from(report);
    if skips.is_empty() {
        let _ = writeln!(s, "\nSkipped tests: {}.", no_skips(report));
    } else {
        let counts: Vec<String> = counts_by_need(&skips).iter().map(|(k, n)| format!("{k} {n}")).collect();
        if let Some(ran) = ran_on_software(report) {
            let _ = writeln!(s, "\n{ran}.");
        }
        let _ = writeln!(s, "\n<details><summary>{} tests skipped ({})</summary>\n", skips.len(), counts.join(", "));
        let _ = writeln!(s, "| Need | Tests | Reason | For example |\n|---|---|---|---|");
        for (need, _) in counts_by_need(&skips) {
            let groups = by_reason(&skips, &need);
            const SHOWN: usize = 12;
            for (reason, tests) in groups.iter().take(SHOWN) {
                let first = tests.first().map(|t| test_name(t)).unwrap_or_default();
                let _ = writeln!(s, "| {} | {} | {} | `{}` |", cell(&need), tests.len(), cell(reason), cell(&first));
            }
            if groups.len() > SHOWN {
                let rest: usize = groups.iter().skip(SHOWN).map(|(_, t)| t.len()).sum();
                let _ = writeln!(s, "| {} | {rest} | {} other reasons | |", cell(&need), groups.len() - SHOWN);
            }
        }
        let _ = writeln!(s, "\n</details>");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("xtask-ci-report-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        // exclusive: a directory planted at this predictable name fails the test instead of receiving its files
        std::fs::create_dir(&d).unwrap();
        d
    }

    #[test]
    fn skips_are_read_per_step_deduplicated_and_cut_free_of_the_root() {
        let root = Path::new("/work/lightcraft");
        let dir = tmp("skips");
        let gpu = r#"{"need":"gpu","reason":"no GPU adapter","test":"equivalence::camera_tone","binary":"it","location":"crates/gpu/tests/it/equivalence.rs:22"}"#;
        let corpus = r#"{"need":"corpus","reason":"skip /work/lightcraft/crates/raw/../../corpus/raw absent","test":"corpus::decodes","binary":"it","location":"crates/raw/tests/it/corpus.rs:28"}"#;
        std::fs::write(dir.join("skips-heif.jsonl"), format!("{corpus}\n")).unwrap();
        std::fs::write(dir.join("skips-test.jsonl"), format!("{gpu}\n{corpus}\nnot json\n")).unwrap();
        std::fs::write(dir.join("other.jsonl"), format!("{gpu}\n")).unwrap();
        let skips = read_skips(&dir, root);
        assert_eq!(skips.len(), 2, "{skips:?}");
        assert_eq!(skips[0].need, "corpus");
        assert_eq!(skips[0].reason, "skip corpus/raw absent");
        assert_eq!(skips[0].steps, ["heif", "test"]);
        assert_eq!(skips[1].steps, ["test"]);
        assert_eq!(counts_by_need(&skips), [("corpus".to_owned(), 1), ("gpu".to_owned(), 1)]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn integration_test_skips_are_named_after_their_crate() {
        let skip = |test: &str, binary: &str, location: &str| Skip {
            need: "gpu".into(),
            reason: String::new(),
            test: test.into(),
            binary: binary.into(),
            location: location.into(),
            steps: Vec::new(),
        };
        assert_eq!(test_name(&skip("equivalence::camera_tone", "it", "crates/gpu/tests/it/equivalence.rs:22")), "gpu/it::equivalence::camera_tone");
        assert_eq!(
            test_name(&skip("main", "it", "apps/lightcraft-cli/tests/it/cli.rs:9")),
            "lightcraft-cli/it (apps/lightcraft-cli/tests/it/cli.rs:9)"
        );
        assert_eq!(test_name(&skip("memory", "memory", "crates/gpu/tests/memory.rs:12")), "memory::memory");
        assert_eq!(test_name(&skip("tests::a", "lightcraft_engine", "crates/engine/src/tests.rs:3")), "lightcraft_engine::tests::a");
    }

    #[test]
    fn prepare_clears_the_last_runs_files_only() {
        let root = tmp("prepare");
        let dir = dir(&root);
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["skips-test.jsonl", "report.json", "summary.md", "keep.txt"] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        prepare(&root).unwrap();
        let left: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(left, ["keep.txt"]);
        assert_eq!(skip_log(&root, "gpu:dx12").file_name().unwrap(), "skips-gpu-dx12.jsonl");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn parent_dirs_fold_in_path_tokens_only() {
        assert_eq!(fold_parent_dirs("crates/raw/../../corpus/raw"), "corpus/raw");
        assert_eq!(fold_parent_dirs("../corpus/raw"), "../corpus/raw");
        assert_eq!(fold_parent_dirs("C:\\w\\crates\\raw\\..\\..\\corpus"), "C:\\w\\corpus");
        assert_eq!(fold_parent_dirs("absent"), "absent");
    }

    #[test]
    fn the_probe_asks_the_pipelines_backends_or_all_with_hardware() {
        let pipeline = r#"{"pipeline":{"available":false,"adapter":null,"reason":"software adapter (llvmpipe) skipped","backends":["vulkan","dx12"],"compiled":["vulkan","dx12","gl"]}}"#;
        let asked = std::cell::RefCell::new(Vec::new());
        let probe = |b: Option<&str>| -> Result<String, String> {
            asked.borrow_mut().push(b.map(str::to_owned));
            Ok(match b {
                None => format!("running 1 test\ntest gpu_probe ... \ngpu_probe: {pipeline}\nok\n"),
                Some("vulkan") => r#"gpu_probe: {"backend":"vulkan","adapters":[{"name":"llvmpipe","type":"Cpu","driver":"llvmpipe","driver_info":"Mesa"}]}"#.to_owned(),
                Some("dx12") => r#"gpu_probe: {"backend":"dx12","adapters":[{"name":"Intel(R) UHD Graphics 620","type":"IntegratedGpu","driver":"","driver_info":"31.0.101"}]}"#.to_owned(),
                Some(_) => return Err("crashed".into()),
            })
        };
        let gpu_default = gpu(probe, false);
        assert_eq!(*asked.borrow(), [None, Some("vulkan".to_owned()), Some("dx12".to_owned())]);
        assert_eq!(hardware_backends(&gpu_default), [("dx12".to_owned(), "Intel(R) UHD Graphics 620".to_owned())]);
        asked.borrow_mut().clear();
        let gpu_all = gpu(probe, true);
        assert_eq!(asked.borrow().len(), 4, "gl too");
        assert_eq!(gpu_all["backends"][2]["error"], "crashed");

        let report = json!({
            "command": "cargo xtask ci",
            "result": "pass",
            "git": {"commit": "0123456789abcdef", "dirty": false},
            "machine": {"os": "windows", "arch": "x86_64", "cpus": 8, "ram_total_gb": 16},
            "capabilities": {"gpu": gpu_all, "data": {"corpus": {"raw_pinned": 3, "raw_pinned_total": 30}, "craft_fonts": {"set": false}}},
            "steps": [{"name": "fmt", "status": "ok", "seconds": 1.25}, {"name": "test", "status": "ok", "seconds": 125.0}],
            "skips": [{"need": "gpu", "reason": "no GPU | adapter", "test": "memory", "binary": "memory", "location": "x.rs:1", "steps": ["test"]}],
        });
        let text = summary_text(&report);
        assert!(text.contains("GPU for the pipeline: none (software adapter (llvmpipe) skipped)"), "{text}");
        assert!(text.contains("adapters on dx12: Intel(R) UHD Graphics 620 (IntegratedGpu; 31.0.101)"), "{text}");
        assert!(text.contains("adapters on gl: probe failed: crashed"), "{text}");
        assert!(text.contains("Skipped tests: 1 passed without running their checks (gpu 1)"), "{text}");
        assert!(text.contains("  gpu (1): needs a hardware GPU adapter"), "{text}");
        assert!(text.contains("      1× no GPU | adapter (memory::memory)"), "{text}");
        assert!(text.contains("corpus: 3 of 30 pinned raws"), "{text}");
        let md = summary_md(&report);
        assert!(md.contains("**`cargo xtask ci`: pass** at 0123456789 (clean)"), "{md}");
        assert!(md.contains("| test | ok | 2m 05s |"), "{md}");
        assert!(md.contains("| gpu | 1 | no GPU \\| adapter | `memory::memory` |"), "{md}");
        assert!(md.contains("1 tests skipped (gpu 1)"), "{md}");
    }

    #[test]
    fn the_software_run_needs_a_software_adapter_and_no_hardware_one() {
        let llvmpipe = json!({"name": "llvmpipe (LLVM 20.1.2, 256 bits)", "type": "Cpu"});
        let warp = json!({"name": "Microsoft Basic Render Driver", "type": "Cpu"});
        let intel = json!({"name": "Intel(R) UHD Graphics 620", "type": "IntegratedGpu"});
        let gpu = |backends: Value| json!({"pipeline": {"available": false}, "backends": backends});

        let only_cpu = gpu(json!([{"backend": "vulkan", "adapters": [llvmpipe]}]));
        assert_eq!(software_only(&only_cpu), Some(("vulkan".to_owned(), "llvmpipe (LLVM 20.1.2, 256 bits)".to_owned())));
        let failed_then_cpu = gpu(json!([{"backend": "vulkan", "adapters": [], "error": "crashed"}, {"backend": "dx12", "adapters": [warp]}]));
        assert_eq!(software_only(&failed_then_cpu), None, "the backend that failed may have the hardware adapter");
        let cpu_then_failed = gpu(json!([{"backend": "vulkan", "adapters": [llvmpipe]}, {"backend": "gl", "adapters": [], "error": "crashed"}]));
        assert_eq!(software_only(&cpu_then_failed), None, "whichever backend failed");

        let hardware_too = gpu(json!([{"backend": "vulkan", "adapters": [llvmpipe]}, {"backend": "dx12", "adapters": [warp, intel]}]));
        assert_eq!(software_only(&hardware_too), None, "a hardware adapter's GPU tests already run");
        assert_eq!(software_only(&gpu(json!([{"backend": "vulkan", "adapters": []}]))), None, "no adapter");
        assert_eq!(software_only(&gpu(json!([]))), None);
        assert_eq!(software_only(&json!({"error": "gpu_probe exited with 101"})), None, "a failed probe never fails the run");
        assert_eq!(software_only(&Value::Null), None, "not probed");

        // when nothing runs, only the pipeline's GPU leaves the GPU tests checked
        let mut with_pipeline = hardware_too.clone();
        with_pipeline["pipeline"]["available"] = json!(true);
        assert!(!software_not_run(&with_pipeline).1);
        for unchecked in
            [hardware_too, gpu(json!([{"backend": "vulkan", "adapters": []}])), failed_then_cpu, json!({"error": "gpu_probe exited with 101"})]
        {
            assert!(software_not_run(&unchecked).1, "{unchecked}");
        }
    }

    #[test]
    fn only_the_listed_tests_may_skip_on_the_software_adapter() {
        let unexpected_gpu_skips = |text: &str| super::unexpected_gpu_skips(text, Path::new("/ws"));
        let line =
            |need: &str, test: &str, reason: &str| json!({"need": need, "reason": reason, "test": test, "binary": "lightcraft_gpu"}).to_string();
        let lost = line("gpu", "ctx::tests::a_really_lost_device_is_not_polled_again", "not a Metal device");
        let memory = line("gpu", "ctx::tests::running_out_of_device_memory_falls_back_without_stopping_the_gpu", "its memory never ran out");
        let corpus = line("corpus", "corpus::decodes", "no corpus");
        assert!(unexpected_gpu_skips("").is_empty(), "no log: nothing skipped");
        assert!(unexpected_gpu_skips(&format!("{lost}\n{memory}\n{corpus}\n\n")).is_empty());

        // a model runner's test may skip when its device refuses the adapter, and only then
        let refused = "no GPU runner here (software adapter (llvmpipe (LLVM 20.1.2, 256 bits)) skipped: the CPU is faster)";
        assert!(unexpected_gpu_skips(&line("gpu", "bm3d::tests::a_runner_is_reusable_and_shared_between_threads", refused)).is_empty());
        assert!(unexpected_gpu_skips(&line("gpu", "sam3::detr::tests::attention_matches", refused)).is_empty());
        assert!(unexpected_gpu_skips(&line("gpu", "faces::tests::an_upload_fails", refused)).is_empty());
        assert!(unexpected_gpu_skips(&line("gpu", "sam3::neck::tests::a_fused_neck_matches", refused)).is_empty(), "a submodule of a listed one");
        for (test, reason) in [
            ("nn::tests::a_net_runs", "no GPU runner here (no GPU adapter)"),
            ("nn::tests::a_net_runs", "no GPU runner here (software adapter (llvmpipe) skipped: the CPU pipeline is faster)"),
            ("equivalence::camera_tone", refused),
            ("nnx::tests::a_net_runs", refused),
        ] {
            assert_eq!(unexpected_gpu_skips(&line("gpu", test, reason)).len(), 1, "{test}: {reason}");
        }

        let missed = line("gpu", "equivalence::camera_tone", "no GPU adapter");
        assert_eq!(unexpected_gpu_skips(&format!("{lost}\n{missed}\n")), ["equivalence::camera_tone: no GPU adapter"]);
        // name and reason decide: a new test can't slip through with a familiar reason, nor a
        // listed one that didn't get the device at all
        for (test, reason) in
            [("ctx::tests::a_new_test", "not a Metal device"), ("ctx::tests::a_really_lost_device_is_not_polled_again", "no GPU device")]
        {
            assert_eq!(unexpected_gpu_skips(&line("gpu", test, reason)).len(), 1, "{test}: {reason}");
        }
        // anything that isn't a skip record is reported: it could be a GPU skip torn apart
        for bad in [
            r#"{"need":"gp"#,
            "{\"need\":\t\"gpu\", \"reason\": \"no GPU dev",
            r#"{"test":"equivalence::camera_tone"}"#,
            "null",
            "not json",
            r#"{"need":"gpu","test":7}"#,
            "[]",
        ] {
            assert_eq!(unexpected_gpu_skips(bad), [format!("not a skip record: {bad}")], "{bad:?}");
        }
        // valid JSON with a tab after the colon is a record like any other
        assert_eq!(unexpected_gpu_skips("{\"need\":\t\"gpu\",\"test\":\"memory\",\"reason\":\"no GPU adapter\"}"), ["memory: no GPU adapter"]);
        // a driver's error may name the workspace, and span lines
        let error = r#"{"need":"gpu","test":"memory","reason":"no GPU device (/ws/target/icd.json:\nnot found)"}"#;
        assert_eq!(unexpected_gpu_skips(error), ["memory: no GPU device (target/icd.json: not found)"]);
        let listed = "{\"need\":\t\"gpu\",\"test\":\"ctx::tests::a_really_lost_device_is_not_polled_again\",\"reason\":\"not a Metal device\"}";
        assert!(unexpected_gpu_skips(listed).is_empty());
        assert!(unexpected_gpu_skips(&corpus).is_empty(), "other needs are the report's business");
        // a torn record is JSON text still, with a Windows path's separators doubled
        let torn = r#"{"need":"gpu","reason":"no GPU device (C:\\ws\\target\\icd.json"#;
        assert_eq!(
            super::unexpected_gpu_skips(torn, Path::new(r"C:\ws")),
            [r#"not a skip record: {"need":"gpu","reason":"no GPU device (target\icd.json"#]
        );
        // a long line is cut at a char boundary
        let long = format!("{{\"need\":\"{}", "é".repeat(300));
        let shown = &unexpected_gpu_skips(&long)[0];
        assert!(shown.ends_with('…') && shown.chars().count() == "not a skip record: ".len() + 201, "{shown}");
    }

    /// Each listed test still exists and skips for want of a GPU, its reasons are still given (by the
    /// test, by the helper whose error it skips with, or printed by the child process it runs), and
    /// each listed module still has GPU skips, so a renamed or removed test, reason or module
    /// doesn't leave a stale entry behind.
    #[test]
    fn the_software_adapter_skips_name_real_gpu_tests() {
        // the runtime root: a test binary cross-built for Windows runs in another checkout
        let gpu = crate::root().join("crates/gpu");
        let read = |rel: &str| std::fs::read_to_string(gpu.join(rel)).unwrap_or_else(|e| panic!("crates/gpu/{rel}: {e}"));
        // `ctx::tests::name`: a unit test in src/ctx.rs; `module::name`: one in tests/it/module.rs
        // (the `it` binary); a bare name: a test file of its own, tests/name-of-file.rs
        let top_level: Vec<String> = std::fs::read_dir(gpu.join("tests"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "rs"))
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect();
        for (test, reasons) in SOFTWARE_ADAPTER_SKIPS {
            // (where the test's body ends: a method of `mod tests` is indented, a test file's fn isn't)
            let (name, sources, end) = match test.rsplit_once("::") {
                Some((module, name)) => match module.strip_suffix("::tests") {
                    Some(module) => (name, vec![read(&format!("src/{}.rs", module.replace("::", "/")))], "\n    }\n"),
                    None => (name, vec![read(&format!("tests/it/{module}.rs"))], "\n}\n"),
                },
                None => (*test, top_level.clone(), "\n}\n"),
            };
            let body_of = |src: &str, name: &str| Some(src.split(&format!("fn {name}()")).nth(1)?.split(end).next()?.to_owned());
            let mut found = sources.iter().filter_map(|src| Some((src, body_of(src, name)?)));
            let (src, body) = found.next().unwrap_or_else(|| panic!("{test} is gone from lightcraft-gpu's tests"));
            assert!(body.contains("skip!(Gpu"), "{test} no longer skips for a GPU");
            // a test that runs in a process of its own gives the reason that child printed
            let child = body.split("run_child(\"").nth(1).and_then(|c| body_of(src, c.split('"').next()?)).unwrap_or_default();
            // a test that skips with its helper's error (`match helper() { … Err(why) => skip!(Gpu, "{why}")`)
            // gives a reason that helper returns
            let helper = body.split("match ").nth(1).filter(|_| body.contains("skip!(Gpu, \"{why}\")"));
            let helper = helper.and_then(|m| body_of(src, m.split_once("() {")?.0)).unwrap_or_default();
            let given = |r: &&str| {
                body.contains(&format!("\"{r}\""))
                    || helper.contains(&format!("return Err(\"{r}\""))
                    || child.contains(&format!("println!(\"CHILD: skip: {r}\")"))
            };
            assert!(!reasons.is_empty() && reasons.iter().all(given), "{test} no longer gives {reasons:?}");
        }
        for module in SOFTWARE_ADAPTER_SKIP_MODULES {
            // `module::`: src/module.rs and src/module/**, or tests/it/module.rs
            let name = module.strip_suffix("::").unwrap_or_else(|| panic!("{module}: a module prefix ends in ::"));
            assert!(!name.contains("::"), "{module}: a top-level module of lightcraft-gpu or of its `it` tests");
            let mut sources: Vec<std::path::PathBuf> =
                [format!("src/{name}.rs"), format!("tests/it/{name}.rs")].iter().map(|rel| gpu.join(rel)).filter(|p| p.is_file()).collect();
            let mut dirs = vec![gpu.join("src").join(name)];
            while let Some(dir) = dirs.pop() {
                for path in std::fs::read_dir(&dir).into_iter().flatten().map(|e| e.unwrap().path()) {
                    if path.is_dir() {
                        dirs.push(path);
                    } else if path.extension().is_some_and(|x| x == "rs") {
                        sources.push(path);
                    }
                }
            }
            assert!(!sources.is_empty(), "{module} is gone from lightcraft-gpu");
            assert!(sources.iter().any(|p| std::fs::read_to_string(p).unwrap().contains("skip!(Gpu")), "{module}: no GPU skip left there");
        }
    }

    /// The skip list says which of its tests `gpu-software` then ran: `lightcraft-gpu`'s that skipped
    /// in the test step only, and none when that step failed.
    #[test]
    fn the_skips_that_ran_on_the_software_adapter_are_said() {
        let skip = |test: &str, need: &str, location: &str, step: &str| json!({"need": need, "reason": step, "test": test, "binary": "it", "location": location, "steps": [step]});
        let mut report = json!({
            "software": {"backend": "vulkan", "adapter": "llvmpipe", "status": "ok", "skipped": [["it", "lost"], ["it", "sam"]]},
            "skips": [
                skip("equivalence::a", "gpu", "crates/gpu/tests/it/equivalence.rs:1", "test"),
                skip("equivalence::b", "gpu", "crates\\gpu\\tests\\it\\equivalence.rs:2", "test"),
                skip("lost", "gpu", "crates/gpu/src/ctx.rs:1", "test"),
                skip("lost", "gpu", "crates/gpu/src/ctx.rs:1", "gpu-software"),
                skip("sam", "gpu", "crates/gpu/tests/it/sam3_necks.rs:1", "test"),
                skip("sam", "model", "crates/gpu/tests/it/sam3_necks.rs:2", "gpu-software"),
                skip("export", "gpu", "crates/engine/src/export.rs:1", "test"),
                skip("raws", "corpus", "crates/gpu/src/render.rs:1", "test"),
            ],
        });
        let first_pass = report["skips"].as_array().unwrap().iter().filter(|s| s["steps"][0] == "test").map(|s| format!("{s}\n")).collect::<String>();
        report["software"]["first_pass"] = json!(first_pass_gpu_skips(&first_pass));
        let said = "2 lightcraft-gpu tests that skipped for a GPU in the test step then ran in gpu-software";
        assert!(summary_text(&report).contains(said), "{}", summary_text(&report));
        assert!(summary_md(&report).contains(said), "{}", summary_md(&report));
        report["software"]["status"] = json!("fail");
        assert!(!summary_text(&report).contains("then ran in gpu-software") && !summary_md(&report).contains("then ran in gpu-software"));
    }

    /// A test that skipped in the test step and again in `gpu-software` isn't said to have run there,
    /// also when that step's skips couldn't be added to the shared log the skip list is read from.
    #[test]
    fn a_test_skipped_twice_is_not_said_to_have_run_when_its_second_skip_cant_be_archived() {
        let root = tmp("software-skips-not-archived");
        let skip =
            |test: &str| json!({"need": "gpu", "reason": "software adapter", "test": test, "binary": "it", "location": "crates/gpu/src/ctx.rs:1"});
        prepare(&root).unwrap();
        let test_step = format!("{}\n{}\n", skip("twice"), skip("once"));
        std::fs::write(skip_log(&root, "test"), &test_step).unwrap();
        let first_pass = first_pass_gpu_skips(&test_step);
        let log = run_skip_log(&root, "gpu-software").unwrap();
        std::fs::write(&log, format!("{}\n", skip("twice"))).unwrap();
        // the shared log can't be opened for appending: a folder stands in its place
        std::fs::create_dir_all(skip_log(&root, "gpu-software")).unwrap();
        let text = finish_run_skip_log(&root, "gpu-software", &log).unwrap();
        let skips = read_skips(&dir(&root), &root);
        let report = json!({
            "software": {"status": "ok", "skipped": skipped_tests(&text), "first_pass": first_pass},
            "skips": skips_json(&skips),
        });
        for out in [summary_text(&report), summary_md(&report)] {
            assert!(out.contains("1 lightcraft-gpu tests that skipped for a GPU in the test step then ran"), "{out}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The count comes from the test step's own skip log: another invocation in the same checkout that
    /// replaces the shared `skips-test.jsonl` while the tests write, or adds to it, changes nothing, and
    /// without those skips no count is said.
    #[test]
    fn the_count_of_tests_that_ran_does_not_follow_a_replaced_shared_skip_log() {
        let root = tmp("software-skips-replaced");
        let skip =
            |test: &str| json!({"need": "gpu", "reason": "no GPU adapter", "test": test, "binary": "it", "location": "crates/gpu/src/ctx.rs:1"});
        prepare(&root).unwrap();
        let log = run_skip_log(&root, "test").unwrap();
        append(&log, &format!("{}\n", skip("a"))).unwrap();
        // in the middle of the step, another run's `prepare` and test step: its skips are not this run's
        prepare(&root).unwrap();
        std::fs::write(skip_log(&root, "test"), format!("{}\n{}\n{}\n{}\n", skip("x"), skip("y"), skip("z"), skip("w"))).unwrap();
        append(&log, &format!("{}\n", skip("b"))).unwrap();
        let first_pass = first_pass_gpu_skips(&finish_run_skip_log(&root, "test", &log).unwrap());
        let skips = skips_json(&read_skips(&dir(&root), &root));
        assert!(skips.to_string().contains("\"a\"") && skips.to_string().contains("\"b\""), "this run's skips are in the report: {skips}");
        let said = "2 lightcraft-gpu tests that skipped for a GPU in the test step then ran";
        let report = json!({"software": {"status": "ok", "skipped": [], "first_pass": first_pass}, "skips": skips});
        for out in [summary_text(&report), summary_md(&report)] {
            assert!(out.contains(said), "{out}");
        }
        let unknown = json!({"software": {"status": "ok", "skipped": []}, "skips": skips});
        for out in [summary_text(&unknown), summary_md(&unknown)] {
            assert!(!out.contains("then ran in gpu-software"), "{out}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_software_run_is_reported() {
        let mut report = json!({
            "command": "cargo xtask ci",
            "result": "fail",
            "steps": [{"name": "gpu-software", "status": "fail", "seconds": 52.5}],
            "software": {"backend": "vulkan", "adapter": "llvmpipe", "status": "fail", "seconds": 51.0, "unexpected_skips": ["memory: no GPU adapter"]},
            "skips": [],
        });
        let text = summary_text(&report);
        assert!(text.contains("GPU tests on the software adapter llvmpipe (vulkan): fail (51.0 s)"), "{text}");
        assert!(text.contains("  still skipped: memory: no GPU adapter"), "{text}");
        let md = summary_md(&report);
        assert!(md.contains("| GPU tests on the software adapter llvmpipe (vulkan) | fail | 51.0 s |"), "{md}");
        assert!(md.contains("| still skipped: memory: no GPU adapter | | |"), "{md}");
        // a skip log that couldn't be read is not "no unexpected skip"
        report["software"]["reason"] = json!("the skip log was gone after the run");
        report["software"]["unexpected_skips"] = json!([]);
        assert!(summary_md(&report).contains("| fail (the skip log was gone after the run) |"), "{}", summary_md(&report));
        // nothing to run is said, with why, not shown as a pass (rule 15)
        report["software"] = json!({"status": "not run", "reason": "no GPU adapter, not even a software one"});
        assert!(summary_text(&report).contains("not run (no GPU adapter, not even a software one)"), "{}", summary_text(&report));
        assert!(summary_md(&report).contains("not run (no GPU adapter, not even a software one)"));
        report["software"] = Value::Null;
        assert!(!summary_text(&report).contains("software adapter"), "nothing when the step wasn't scheduled");
        assert!(!summary_md(&report).contains("software adapter"));
    }

    #[test]
    fn a_hardware_run_whose_tests_skipped_on_the_gpu_is_not_ok() {
        let root = Path::new("/w");
        let skip = |need: &str, reason: &str| json!({"need": need, "reason": reason, "test": "t", "binary": "it", "location": "f.rs:1"}).to_string();
        let expected = HARDWARE_SKIPS.iter().map(|r| skip("gpu", r)).collect::<Vec<_>>().join("\n");
        let other_need = skip("corpus", "no raw samples");
        // each is a reason the GPU tests give, and none is one for a missing device
        let ctx = std::fs::read_to_string(crate::root().join("crates/gpu/src/ctx.rs")).unwrap();
        assert!(HARDWARE_SKIPS.iter().all(|r| ctx.contains(&format!("{r}\"")) && !r.contains("no GPU")), "{HARDWARE_SKIPS:?}");
        let entry = |passed: bool, log: &str| hardware_entry("vulkan", "GPU A", passed, Ok(log), root, 1.0);

        let covered = entry(true, &format!("{expected}\n{other_need}\n"));
        assert_eq!(covered["status"], "ok", "{covered}");
        assert!(covered["note"].is_null(), "{covered}");
        assert_eq!(entry(true, "")["status"], covered["status"]);

        // the renderer's device was never made, so its tests skipped and passed
        let no_device = format!("{expected}\n{}\n{}\n", skip("gpu", "no GPU adapter"), skip("gpu", "no GPU adapter"));
        let skipped = entry(true, &no_device);
        assert_ne!(skipped["status"], covered["status"], "{skipped}");
        assert!(skipped["note"].as_str().is_some_and(|n| n.contains("no GPU adapter") && n.contains('2')), "{skipped}");
        // a torn line may hide a GPU skip
        assert_ne!(entry(true, &format!("{expected}\n{{\"need\":\"gp"))["status"], covered["status"]);
        // so may one cut inside a character, and a log that can't be read hides them all
        let dir = tmp("torn-skip-log");
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("skips.jsonl");
        std::fs::write(&log, [format!("{expected}\n{{\"need\":\"gpu\",\"reason\":\"").as_bytes(), &"≤".as_bytes()[..1]].concat()).unwrap();
        assert_ne!(entry(true, &read_skip_log(&log).unwrap())["status"], covered["status"]);
        // the run's log was created before it: one that is gone has unknown skips, not none
        let gone = read_skip_log(&dir.join("none.jsonl"));
        let gone = hardware_entry("vulkan", "GPU A", true, gone.as_deref().map_err(String::as_str), root, 1.0);
        assert_ne!(gone["status"], covered["status"], "{gone}");
        assert!(gone["note"].as_str().is_some_and(|n| n.contains("gone")), "{gone}");
        std::fs::remove_dir_all(&dir).unwrap();
        let unread = hardware_entry("vulkan", "GPU A", true, Err("the skip log can't be read: denied"), root, 1.0);
        assert_ne!(unread["status"], covered["status"]);
        assert!(unread["note"].as_str().is_some_and(|n| n.contains("can't be read")), "{unread}");
        // a failing run stays a failure, skips or not
        let failed = entry(false, &no_device);
        assert_ne!(failed["status"], skipped["status"]);
        assert_eq!(failed["status"], entry(false, "")["status"]);

        // the note stays short however many and however long the reasons
        let many: Vec<String> = (0..50).map(|i| skip("gpu", &format!("reason {i} {}", "x".repeat(10_000)))).collect();
        let long = entry(true, &many.join("\n"));
        let note = long["note"].as_str().unwrap_or_default();
        assert!(note.contains("50") && note.len() < 1_000, "{note}");

        // a reason with line breaks (an adapter's error string) stays on one line in the note and the text summary
        let multi = hardware_entry("dx12", "GPU C", true, Ok(&skip("gpu", "no adapter:\r\nfirst cause\n\nsecond cause\n")), root, 1.0);
        let multi_note = multi["note"].as_str().unwrap_or_default();
        assert!(multi_note.contains("no adapter: first cause second cause") && !multi_note.contains(['\n', '\r']), "{multi}");
        let multi_err = hardware_entry("dx12", "GPU C", true, Err("can't be read:\ndenied"), root, 1.0);
        assert_eq!(multi_err["note"], "can't be read: denied", "{multi_err}");
        assert_eq!(summary_text(&json!({"steps": [], "skips": [], "hardware": [multi.clone()]})).matches("GPU tests on dx12").count(), 1);
        assert!(
            summary_text(&json!({"steps": [], "skips": [], "hardware": [multi]}))
                .lines()
                .any(|l| l.contains("GPU tests on dx12") && l.contains("second cause"))
        );

        let elsewhere = hardware_entry("gl", "GPU B", true, Ok(&no_device), root, 1.0);
        let report = json!({"steps": [], "skips": [], "hardware": [covered, elsewhere]});
        for out in [summary_text(&report), summary_md(&report)] {
            let line = |backend: &str| out.lines().find(|l| l.contains(&format!("GPU tests on {backend} "))).unwrap_or_default().to_owned();
            // the summaries say why next to a result that isn't `ok`
            assert!(line("gl").contains("no GPU adapter") && !line("gl").contains(" ok"), "{out}");
            assert!(line("vulkan").contains(" ok") && !line("vulkan").contains("skipped"), "{out}");
        }
    }

    #[test]
    fn another_runs_start_neither_truncates_nor_removes_a_backend_runs_skip_log() {
        let root = tmp("run-skip-logs");
        let skip = json!({"need": "gpu", "reason": "no GPU adapter", "test": "t", "binary": "it", "location": "f.rs:1"}).to_string();
        prepare(&root).unwrap();
        // run A's tests recorded a skip that means they never had the device
        let a = run_skip_log(&root, "gpu-vulkan").unwrap();
        std::fs::write(&a, format!("{skip}\n")).unwrap();
        // run B starts meanwhile: its cleanup, and its own log for the same backend
        prepare(&root).unwrap();
        let b = run_skip_log(&root, "gpu-vulkan").unwrap();
        assert_ne!(a, b);
        let a_skips = finish_run_skip_log(&root, "gpu-vulkan", &a);
        let a_entry = hardware_entry("vulkan", "GPU A", true, a_skips.as_deref().map_err(String::as_str), &root, 1.0);
        let b_skips = finish_run_skip_log(&root, "gpu-vulkan", &b);
        let b_entry = hardware_entry("vulkan", "GPU A", true, b_skips.as_deref().map_err(String::as_str), &root, 1.0);
        assert_ne!(a_entry["status"], b_entry["status"], "{a_entry} {b_entry}");
        assert!(a_entry["note"].as_str().is_some_and(|n| n.contains("no GPU adapter")), "{a_entry}");
        // A's skips still reach the report's skip list, and its own log is gone
        assert!(read_skips(&dir(&root), &root).iter().any(|s| s.reason.contains("no GPU adapter")));
        assert!(!a.exists() && !b.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A run log whose records can't be added to the step's shared skip log is kept, not removed
    /// with them, and its skips still decide the run's entry.
    #[test]
    fn a_run_skip_log_is_kept_when_its_skips_cant_be_archived() {
        let root = tmp("run-skip-log-kept");
        let skip = json!({"need": "gpu", "reason": "no GPU adapter", "test": "t", "binary": "it", "location": "f.rs:1"}).to_string();
        prepare(&root).unwrap();
        let log = run_skip_log(&root, "gpu-vulkan").unwrap();
        std::fs::write(&log, format!("{skip}\n")).unwrap();
        // the shared log can't be opened for appending: a folder stands in its place
        std::fs::create_dir_all(skip_log(&root, "gpu-vulkan")).unwrap();
        let skips = finish_run_skip_log(&root, "gpu-vulkan", &log);
        assert!(skips.as_deref().is_ok_and(|s| s.contains("no GPU adapter")), "{skips:?}");
        assert_eq!(std::fs::read_to_string(&log).unwrap(), format!("{skip}\n"), "the records are kept for recovery");
        // once the shared log can be written, the next finish archives the records and removes the log
        std::fs::remove_dir(skip_log(&root, "gpu-vulkan")).unwrap();
        assert!(finish_run_skip_log(&root, "gpu-vulkan", &log).is_ok());
        assert!(!log.exists());
        assert!(read_skips(&dir(&root), &root).iter().any(|s| s.reason.contains("no GPU adapter")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn no_skips_is_not_claimed_when_the_tests_never_ran() {
        let stopped = json!({"steps": [{"name": "clippy", "status": "fail"}, {"name": "test", "status": "not run"}], "skips": []});
        assert!(summary_text(&stopped).contains("Skipped tests: unknown, the test step did not run"));
        let ran = json!({"steps": [{"name": "test", "status": "ok"}], "skips": []});
        assert!(summary_md(&ran).contains("Skipped tests: none recorded."));
        let idle = json!({"steps": [{"name": "test", "status": "nothing to run"}], "skips": []});
        assert!(summary_text(&idle).contains("Skipped tests: none, nothing this change affects was tested"));
    }
}
