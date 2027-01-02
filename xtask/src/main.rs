//! Workspace tooling: `cargo xtask <command>`.
//!
//! Pure Rust (std + serde_json; flate2/brotli for the web bundle; rustix on Linux to end a timed-out test run). External tools (`cargo`, `curl`, `tar`) are
//! invoked through `std::process::Command`.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod assets;
mod bench;
mod ci_affected;
mod ci_lock;
mod ci_prebuilt;
mod ci_quick;
mod ci_report;
mod deadline;
mod ico;
mod layers;
mod parity;
mod roots;
mod shard;
mod stats;
mod test;
mod version;
mod web;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

mod ci;
mod corpus;
mod raw_samples;
mod wasm;

use ci::{available_ram_mb, ci_jobs, cmd_ci, total_ram_gb};
use corpus::cmd_corpus;
use layers::cmd_layers;
use wasm::cmd_wasm;

const USAGE: &str = "\
usage: cargo xtask <command>

commands:
  assets          every image/icon/font/media file is attributed in assets/ATTRIBUTION.md; no Adobe assets
  bench [FILE] [--strict] [--threshold PCT]
                  run the render benchmark, append to target/bench/history.jsonl, compare CPU time with
                  the previous run (default input: corpus/raw/arw-sony-a7m3-compressed.arw)
  ico <out.ico> <in.png>...
                  pack square PNGs (<= 256 px) into a Windows .ico (see packaging/icons.sh)
  layers          enforce the crate dependency layering (plan/architecture.md §3)
  roots           every production crate root carries #![forbid(unsafe_code)] and the six-lint
                  deny list (AGENTS.md; crates/sysmem, wincolor, cameras and recycle are exempt
                  from the forbid only)
  parity [--write]
                  check docs/parity-checklist.md (every cmd:/ctl: id and path it cites exists) and print the
                  Lightroom parity summary; --write refreshes the summary table in the document
  wasm            cargo check --target wasm32-unknown-unknown for the wasm-safe crates (+ the web app), in one call
  web [--serve [port]] [--dev]
                  build the browser app (apps/lightcraft-web) into <target>/web-site/;
                  --serve serves it on http://127.0.0.1:<port> (default 8080)
  ci [--hardware] [--summary-md] [--quick [--base REF]]
                  fmt --check, clippy -D warnings, heif, test, GPU probe, gpu-software, parity refs, layers, assets, roots, wasm
                  (stops at first failure). Tests run under cargo test (cargo nextest with
                  LIGHTCRAFT_NEXTEST=1), without examples, then doctests with cargo test --doc; after
                  them it prints the translation gaps report (never a failure). Writes
                  target/ci/report.json (machine, GPU adapters, data,
                  steps, skipped tests) and target/ci/summary.md. gpu-software: when the only adapter
                  is a software one (lavapipe, WARP), reruns lightcraft-gpu's test binaries from the
                  workspace build on it with LIGHTCRAFT_GPU_ALLOW_SOFTWARE=1 and fails if a GPU test
                  still skips (but those that can't run there: ci_report::SOFTWARE_ADAPTER_SKIPS and,
                  for the model runners, SOFTWARE_ADAPTER_SKIP_MODULES). --hardware also runs the GPU
                  tests on every backend with a hardware adapter; --summary-md prints the Markdown summary.
                  --quick: only what the changes since the merge base with origin/main (or REF) can
                  break: clippy, the changed packages' tests, and heif / parity / wasm / gpu-software
                  when they apply.
                  One ci runs at a time per machine; others wait (LIGHTCRAFT_CI_SLOTS=N for N at once,
                  LIGHTCRAFT_CI_LOCK=off to skip the lock) for up to LIGHTCRAFT_CI_LOCK_WAIT minutes
                  (default 240; 0: no limit). Each test binary (a --shard's too) may run
                  LIGHTCRAFT_TEST_BINARY_TIMEOUT minutes (default 90, or 30 under --shard K/N with N over 1;
                  0: no limit); one that runs longer is killed with the processes it started (macOS and
                  the BSDs: its process group, or where that fails only the process xtask
                  started, cargo in a full ci) and reported with the tests still running
  ci --lint       the gate's lint leg: skips the workspace tests, doctests and gpu-software but keeps the
                  feature-enabled HEIF tests (fmt, clippy, heif, parity, layers, assets, roots, wasm)
  ci --shard K/N [-p PKG]...
                  the gate's test shard K of N: the test modules xtask/shard-map.json gives shard K (shard N
                  runs every module it doesn't list); shard 1 also runs the doctests, the GPU probe and the
                  translation gaps report, and gpu-software (with --affected, when lightcraft-gpu is
                  affected). Prints how many tests each binary lists (includes ignored tests).
                  -p limits the shard to the named packages (shard 1's workspace-wide extras are then skipped)
  ci --build-tests DIR --target TRIPLE -p PKG...
                  build test targets for TRIPLE in a CI slot. Collects test and package executables in
                  DIR/bin/ and their list in DIR/tests.json for `ci --shard --prebuilt`.
                  DIR must have neither bin/ nor tests.json
  ci --shard K/N --prebuilt DIR -p PKG... [--affected [--base REF]]
                  the same shard, run from the test binaries in DIR (made by --build-tests) instead of building:
                  no cargo build; the tests get NEXTEST_BIN_EXE_<name> for the binaries in DIR; -p is required and limits the shard to those packages of DIR. Outside
                  cargo, set CARGO_MANIFEST_DIR to the xtask directory (xtask finds the workspace from it);
                  .cargo/config.toml's [env] entries are given to the tests unless already set
  ci --shard K/N --affected [--base REF] [-p PKG]...
                  the same shard for a pull request: builds as above but runs only the tests of the packages
                  the changes since the merge base with REF (default origin/main) can affect (the changed
                  packages and everything that depends on them; with -p, only those of them in -p).
                  A change to xtask/, a Cargo.toml, .github/workflows/, .cargo/ or the toolchain keeps the
                  full shard; no affected package prints that nothing ran and succeeds
  shard-map [--shards N] [--fresh] | --check
                  time test module paths (RUST_TEST_THREADS=2; target/shard-times.json caches unchanged binaries;
                  --fresh retimes everything), split oversized modules, and write xtask/shard-map.json,
                  balanced over N shards (default: the map's count); --check: every test runs in some shard
  test [-p PKG]... [--keep-going] [--doc] [-- ARGS]
                  the workspace's tests (or PKG's) with ci's caps (build jobs by free RAM, at most 4 test
                  threads, line-table debuginfo; a CARGO_BUILD_JOBS or RUST_TEST_THREADS you set wins)
                  in ci's machine-wide slot, instead of `cargo test`:
                  builds every test target once, then runs each test binary with ARGS (a filter,
                  --exact, --skip, --nocapture); stops at the first failing binary unless --keep-going
                  (alias --no-fail-fast), which runs them all and names each that failed; --doc runs the
                  doctests after them. LIGHTCRAFT_NEXTEST=1 runs the tests under cargo nextest
                  (--test-threads N and --nocapture become its options; ARGS are its filters).
                  Same slot wait and per-binary time limit as ci
  corpus [--download]
                  show where test corpora live; --download fetches PngSuite and CC0 raw samples (raw.pixls.us) into corpus/ and checks their sha256
  stats [--exact] count tests and lines per crate (--exact: ask the test harness via `-- --list`)
  raw-frame [--json] FILE…
                  measure where each raw's embedded camera JPEG sits in its sensor data, which edge bands hold no
                  picture and what the decoder's crop keeps beyond the camera frame (any make with a full-size
                  embedded JPEG); print image-area entries for Nikon bodies that record no crop (MEASURED_BODIES in
                  crates/raw/src/vendor/nef.rs)
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    let result = match args.first().map(String::as_str) {
        Some("ico") => ico::run(&rest),
        Some("version") => version::run(&root(), &rest),
        Some("layers") => cmd_layers(),
        Some("roots") => roots::run(),
        Some("assets") => assets::run(&root()),
        Some("bench") => bench::run(&root(), &rest),
        Some("parity") => parity::run(&root(), rest.contains(&"--write")),
        Some("wasm") => cmd_wasm(),
        Some("web") => web::run(&rest),
        Some("ci") if rest.contains(&"--build-tests") => ci_prebuilt::cmd_build_tests(&root(), &rest),
        Some("ci") => cmd_ci(&rest),
        Some("shard-map") => shard::cmd_shard_map(&rest),
        Some("test") => test::run(&rest),
        Some("corpus") => cmd_corpus(rest.contains(&"--download")),
        Some("stats") => stats::run(&root(), rest.contains(&"--exact")),
        Some("raw-frame") => cmd_raw_frame(&rest),
        Some("-h" | "--help" | "help") | None => {
            print!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("unknown command `{other}`\n\n{USAGE}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `cargo xtask raw-frame FILE…`: runs the `raw_frame` example of `lightcraft-engine` on the files.
fn cmd_raw_frame(files: &[&str]) -> Result<(), String> {
    if files.is_empty() {
        return Err("raw-frame needs one or more raw files (several per camera, with detail across the frame)".into());
    }
    eprintln!("$ cargo run --release -p lightcraft-engine --example raw_frame -- {}", files.join(" "));
    let status = cargo()
        .args(["run", "--release", "-q", "-p", "lightcraft-engine", "--example", "raw_frame", "--"])
        .args(files)
        .status()
        .map_err(|e| format!("raw_frame: {e}"))?;
    if status.success() { Ok(()) } else { Err("raw_frame failed".into()) }
}

/// Workspace root (parent of the xtask crate).
pub fn root() -> PathBuf {
    // `cargo run` sets it at run time; prefer that over the compile-time value, which goes stale
    // when the checkout moves and the cached xtask binary isn't rebuilt
    workspace_root(std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from).filter(|d| d.join("Cargo.toml").is_file()), env!("CARGO_MANIFEST_DIR"))
}

/// The workspace root for an xtask-crate directory. A runtime manifest dir (already checked to
/// carry Cargo.toml) wins only when it has a parent: a filesystem root or an empty path names no
/// crate below a workspace, and there is no directory above it. The compile-time fallback
/// (`<workspace>/xtask`) always has a parent; without one the crate dir itself is the best
/// remaining answer.
fn workspace_root(runtime_manifest_dir: Option<PathBuf>, compile_time_manifest_dir: &str) -> PathBuf {
    let dir = runtime_manifest_dir.filter(|d| d.parent().is_some()).unwrap_or_else(|| PathBuf::from(compile_time_manifest_dir));
    dir.parent().map_or_else(|| dir.clone(), Path::to_path_buf)
}

pub fn cargo() -> Command {
    let mut c = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    c.current_dir(root());
    apply_ci_caps(&mut c);
    c
}

/// Whether this run gives the cargo and test processes it starts CI's resource caps
/// ([`apply_ci_caps`]). Off until a subcommand opts in with [`use_ci_caps`].
static CI_CAPS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Opt this run into CI's resource caps: the subcommands that build and run the test suite (`ci`,
/// `test`) call it once they hold the CI slot, so every cargo and test binary they start, including
/// parity and WASM subprocesses, gets them. Ordinary developer builds keep their own settings.
///
/// It takes the slot so it can't run before the slot is held: the first capped command takes the
/// RAM snapshot behind [`ci_caps`], and a snapshot taken while another run still holds the slot
/// counts that run's memory as used, shrinking this run's jobs and threads for its whole length.
fn use_ci_caps(_slot: &Option<ci_lock::Held>) {
    CI_CAPS.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The environment defaults of a capped run, worked out once: line-table debuginfo, build jobs by
/// available RAM ([`ci_jobs`]) and test threads at most 4.
fn ci_caps() -> &'static [(&'static str, String); 4] {
    static CAPS: std::sync::OnceLock<[(&'static str, String); 4]> = std::sync::OnceLock::new();
    CAPS.get_or_init(|| {
        let ram_mb = available_ram_mb().or_else(|| total_ram_gb().map(|gb| gb.saturating_mul(1024) / 2));
        let jobs = ci_jobs(ram_mb, std::thread::available_parallelism().map_or(4, |n| n.get()));
        // More test threads barely shorten CI (a few heavy tests dominate) but make the
        // wall-clock frame-budget tests flaky on a loaded machine.
        let threads = jobs.min(4).to_string();
        [
            ("CARGO_PROFILE_DEV_DEBUG", "line-tables-only".to_owned()),
            ("CARGO_BUILD_JOBS", jobs.to_string()),
            ("RUST_TEST_THREADS", threads.clone()),
            ("NEXTEST_TEST_THREADS", threads),
        ]
    })
}

/// The caps `c` gets: each of `caps` the environment doesn't set itself (`is_set`), so an explicit
/// setting always wins.
fn caps_to_set<'a>(caps: &'a [(&'static str, String)], is_set: impl Fn(&str) -> bool) -> Vec<(&'static str, &'a str)> {
    caps.iter().filter(|(key, _)| !is_set(key)).map(|(key, value)| (*key, value.as_str())).collect()
}

/// Give `c` CI's resource caps when this run opted in ([`use_ci_caps`]). Full Windows debuginfo
/// plus one linker per CPU can exhaust RAM before any tests run, and one test thread per CPU
/// can exhaust it while they run (#3057).
fn apply_ci_caps(c: &mut Command) {
    if CI_CAPS.load(std::sync::atomic::Ordering::Relaxed) {
        c.envs(caps_to_set(ci_caps(), |key| std::env::var_os(key).is_some()));
    }
}

/// [`run`] for a command that runs test binaries (`cargo test`, `cargo nextest run`): each test
/// binary it starts may run for `limit` ([`deadline::run_cargo_tests`]; `None`: no limit).
pub fn run_tests(cmd: Command, what: &str, limit: Option<std::time::Duration>) -> Result<(), String> {
    eprintln!("$ {what}");
    deadline::run_cargo_tests(cmd, limit).map_err(|e| format!("{what}: {e}"))
}

pub fn run(mut cmd: Command, what: &str) -> Result<(), String> {
    eprintln!("$ {what}");
    let status = cmd.status().map_err(|e| format!("{what}: failed to spawn: {e}"))?;
    if status.success() { Ok(()) } else { Err(format!("{what}: exited with {status}")) }
}

fn file_sha256(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf).map_err(|e| format!("read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hash.update(buf.get(..n).unwrap_or(&[]));
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

pub fn metadata() -> Result<serde_json::Value, String> {
    let out = cargo().args(["metadata", "--format-version", "1", "--no-deps"]).output().map_err(|e| format!("cargo metadata: {e}"))?;
    if !out.status.success() {
        return Err(format!("cargo metadata failed:\n{}", String::from_utf8_lossy(&out.stderr)));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("cargo metadata: bad JSON: {e}"))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    /// A runtime `CARGO_MANIFEST_DIR` without a parent (`/`, or an empty path) cannot name the
    /// xtask crate: the parent lookup used to crash on it, and the workspace root falls back to
    /// the compile-time value instead.
    #[test]
    fn a_runtime_manifest_dir_without_a_parent_is_not_the_workspace_root() {
        let root = super::workspace_root(Some(PathBuf::from("/")), "/checkout/xtask");
        assert_eq!(root, Path::new("/checkout"));
        let root = super::workspace_root(Some(PathBuf::from("")), "/checkout/xtask");
        assert_eq!(root, Path::new("/checkout"));
    }

    #[test]
    fn a_runtime_manifest_dir_names_its_own_workspace() {
        let root = super::workspace_root(Some(PathBuf::from("/checkout/xtask")), "/elsewhere/xtask");
        assert_eq!(root, Path::new("/checkout"));
    }

    #[test]
    fn without_a_runtime_value_the_compile_time_manifest_dir_decides() {
        let root = super::workspace_root(None, "/checkout/xtask");
        assert_eq!(root, Path::new("/checkout"));
    }
}
