use super::layers::cmd_layers;
use super::raw_samples::RAW_SAMPLES;
use super::wasm::{cmd_wasm, cmd_wasm_for};
use super::{
    Command, USAGE, assets, cargo, ci_affected, ci_lock, ci_prebuilt, ci_quick, ci_report, deadline, metadata, parity, root, roots, run, run_tests,
    shard, test, use_ci_caps,
};

/// CI build jobs: one per 1.5 GB of RAM available when CI starts, at most one per CPU, 4 when it
/// is unknown. With line-table debuginfo, 4 jobs measured about 3 GB of RAM in use and 2 jobs
/// about 1.5 GB, so this leaves about half the available RAM to spare. Counting available rather
/// than installed RAM keeps a busy machine (browsers, VMs, editors) from being overcommitted.
/// Test threads are this, capped at 4.
pub(crate) fn ci_jobs(available_mb: Option<u64>, cpus: usize) -> usize {
    available_mb.map_or(4, |mb| usize::try_from(mb / 1536).unwrap_or(usize::MAX)).clamp(1, cpus.max(1))
}

/// RAM the OS could hand out now (free plus reclaimable cache) in MB, if it reports it. On Linux,
/// held to the room left under the process's cgroup memory limit (a container, a CI runner, a
/// systemd scope with `MemoryMax`): `lightcraft_sysmem::available`.
pub(crate) fn available_ram_mb() -> Option<u64> {
    let output = |program: &str, args: &[&str]| {
        let out = Command::new(program).args(args).output().ok()?;
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    };
    if cfg!(target_os = "linux") {
        Some(lightcraft_sysmem::available()? >> 20)
    } else if cfg!(windows) {
        let cmd = "(Get-CimInstance Win32_PerfFormattedData_PerfOS_Memory).AvailableMBytes";
        output("powershell", &["-NoProfile", "-Command", cmd])?.trim().parse().ok()
    } else {
        // macOS: free + inactive + speculative pages
        let stat = output("vm_stat", &[])?;
        let page: u64 = stat.split("page size of ").nth(1)?.split_whitespace().next()?.parse().ok()?;
        let pages = |name: &str| -> Option<u64> {
            let line = stat.lines().find(|l| l.starts_with(name))?;
            line.rsplit(':').next()?.trim().trim_end_matches('.').parse().ok()
        };
        let free = pages("Pages free")?.saturating_add(pages("Pages inactive")?).saturating_add(pages("Pages speculative").unwrap_or(0));
        Some(free.saturating_mul(page) >> 20)
    }
}

/// Installed physical memory in whole GB, if the OS reports it (the fallback when available RAM
/// can't be read: half of it is assumed available). On Linux, the process's cgroup memory limit
/// when smaller: `lightcraft_sysmem::effective_total`.
pub(crate) fn total_ram_gb() -> Option<u64> {
    let bytes: u64 = if cfg!(target_os = "linux") {
        lightcraft_sysmem::effective_total()?
    } else {
        let (program, args): (&str, &[&str]) = if cfg!(windows) {
            ("powershell", &["-NoProfile", "-Command", "(Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory"])
        } else {
            ("sysctl", &["-n", "hw.memsize"])
        };
        let out = Command::new(program).args(args).output().ok()?;
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()?
    };
    // round to the nearest GB: "8 GB" machines report slightly less
    Some(bytes.saturating_add(1 << 29) >> 30)
}

/// The targets the test runs build: no examples (clippy `--all-targets` still checks them).
/// Doctests run on their own, [`doctests`]: nextest can't run them.
pub(crate) const TEST_TARGETS: [&str; 3] = ["--lib", "--bins", "--tests"];

/// `args` followed by [`TEST_TARGETS`].
pub(crate) fn with_test_targets<'a>(args: &[&'a str]) -> Vec<&'a str> {
    args.iter().copied().chain(TEST_TARGETS).collect()
}

fn nextest_requested() -> bool {
    std::env::var_os("LIGHTCRAFT_NEXTEST").is_some_and(|v| v == "1")
}

/// Whether the tests run under `cargo nextest`: only when `LIGHTCRAFT_NEXTEST=1` asks for it and
/// nextest is installed. `cargo test` is the default because the demo library's generated scenes
/// are cached per process: libtest runs a binary's tests in one process and generates each scene
/// once, while nextest's process per test regenerates them (measured: the ui-egui tests take about
/// 30 min under nextest, under 5 min under cargo test).
pub(crate) fn nextest() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| {
        if !nextest_requested() {
            return false;
        }
        let found = cargo()
            .args(["nextest", "--version"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !found {
            eprintln!("note: LIGHTCRAFT_NEXTEST=1 but cargo-nextest is not installed, so the tests run under cargo test (cargo install cargo-nextest --locked)");
        } else if let Some(note) = deadline::nextest_note(std::env::var_os(deadline::TEST_BINARY_TIMEOUT_ENV).as_deref()) {
            eprintln!("{note}");
        }
        found
    })
}

/// The nextest profile xtask's nextest runs use: `.config/nextest.toml`'s `[profile.xtask]` holds
/// the per-test time limit, so a plain `cargo nextest run` (the default profile) keeps nextest's own
/// defaults (#3058, #3060).
pub(crate) const NEXTEST_PROFILE: &str = "xtask";

/// The `NEXTEST_PROFILE` a nextest run of xtask sets, given the caller's (`caller`): xtask's profile,
/// unless the caller chose one.
fn nextest_profile_to_set(caller: Option<&std::ffi::OsStr>) -> Option<&'static str> {
    if caller.is_some_and(|v| !v.is_empty()) { None } else { Some(NEXTEST_PROFILE) }
}

/// Run `c`, a `cargo nextest run`, with xtask's nextest profile unless the caller chose one.
pub(crate) fn use_nextest_profile(c: &mut Command) {
    if let Some(profile) = nextest_profile_to_set(std::env::var_os("NEXTEST_PROFILE").as_deref()) {
        c.env("NEXTEST_PROFILE", profile);
    }
}

/// A test run of `args` (packages, features, targets, filters): `cargo nextest run`, or `cargo
/// test`. The command and how to print it. `--no-fail-fast`: a failing test binary doesn't stop
/// the others, so one CI run shows every failure, not just the first crate's.
fn tests(args: &[&str]) -> (Command, String) {
    let mut c = cargo();
    let nextest = nextest();
    let tool = if nextest { "nextest run" } else { "test" };
    if nextest {
        use_nextest_profile(&mut c);
    }
    c.args(tool.split(' ')).arg("--no-fail-fast").args(args);
    (c, format!("cargo {tool} --no-fail-fast {}", args.join(" ")))
}

/// The workspace's doctests.
fn doctests() -> (Command, String) {
    let mut c = cargo();
    c.args(["test", "--no-fail-fast", "--workspace", "--doc"]);
    (c, "cargo test --no-fail-fast --workspace --doc".to_owned())
}

/// The test that prints the messages each language lacks (shown in English); it always passes.
const TRANSLATION_GAPS_TEST: &str = "i18n::tests::translation_gaps_report";

/// Print the translation gaps report into the log: [`TRANSLATION_GAPS_TEST`] of lightcraft-ui-egui,
/// run from the test binary the test step built (found with `--no-run` and the step's own
/// arguments, so nothing rebuilds). A report that can't run is a note, never a failed step.
fn translation_gaps(root: &std::path::Path, limit: Option<std::time::Duration>) {
    if deadline::any_timed_out() {
        eprintln!("\nnote: the translation gaps report is skipped: a test binary timed out in this run");
        return;
    }
    eprintln!("\n=== ci: translation gaps ===");
    let mut c = cargo();
    c.args(["test", "--no-run", "--message-format=json"]).args(with_test_targets(&["--workspace"]));
    let binary = c.output().map_err(|e| format!("cargo test --no-run: {e}")).and_then(|out| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|m| {
                m["reason"] == "compiler-artifact"
                    && m["target"]["name"] == "lightcraft_ui_egui"
                    && m["profile"]["test"] == true
                    && m["target"]["kind"].as_array().is_some_and(|kinds| kinds.iter().any(|kind| kind == "lib"))
            })
            .and_then(|m| {
                Some(test::Binary {
                    key: "lightcraft-ui-egui/lib/lightcraft_ui_egui".to_owned(),
                    package: "lightcraft-ui-egui".to_owned(),
                    manifest: m["manifest_path"].as_str()?.to_owned(),
                    exe: m["executable"].as_str()?.to_owned(),
                })
            })
            .ok_or_else(|| format!("no lightcraft-ui-egui test binary in the build (cargo exited with {})", out.status))
    });
    let ran = binary.and_then(|binary| test::run_binary(root, &binary, &["--exact", TRANSLATION_GAPS_TEST, "--nocapture", "--quiet"], None, limit));
    if let Err(e) = ran {
        eprintln!("note: the translation gaps report did not run: {e}");
    }
}

/// `ci --shard`'s `-p PKG` / `--package PKG` options: the package names and the indexes of their
/// values in `args`, so the unknown-option check skips them.
fn package_args(args: &[&str]) -> Result<(std::collections::BTreeSet<String>, Vec<usize>), String> {
    let mut packages = std::collections::BTreeSet::new();
    let mut values = Vec::new();
    for (i, a) in args.iter().enumerate().filter(|(_, a)| matches!(**a, "-p" | "--package")) {
        let name = args.get(i + 1).ok_or_else(|| format!("ci: {a} needs a package name"))?;
        packages.insert((*name).to_owned());
        values.push(i + 1);
    }
    Ok((packages, values))
}

fn step_status(result: &Result<(), String>, listed_tests: Option<usize>, runs_doctests: bool) -> &'static str {
    match (result, listed_tests) {
        (Err(_), _) => "fail",
        (Ok(()), Some(0)) if !runs_doctests => "nothing to run",
        (Ok(()), _) => "ok",
    }
}

/// Whether this `ci` runs the `gpu-software` step. Never on the gate's lint leg (`--lint`: no test
/// build to reuse, and it is not a lint). Of the test shards, only shard 1 of the whole workspace
/// (`workspace_extras`: it already runs the GPU probe the step needs), and with `--affected` only
/// when `lightcraft-gpu` is affected (it or a crate it depends on changed). Otherwise `wanted`: every
/// full `ci`, and `--quick` when [`ci_quick::Plan::gpu`] says so.
fn runs_gpu_software(lint: bool, sharded: bool, workspace_extras: bool, affected: Option<&std::collections::BTreeSet<String>>, wanted: bool) -> bool {
    if lint {
        false
    } else if sharded {
        workspace_extras && affected.is_none_or(|a| a.contains(ci_quick::GPU_PACKAGE))
    } else {
        wanted
    }
}

type Step<'a> = (&'static str, Box<dyn Fn() -> Result<(), String> + 'a>);

fn print_summary(steps: &[Step<'_>], completed: usize, failure: Option<&(&str, String)>, nothing_to_run: bool) {
    let (done, remaining) = steps.split_at(completed);
    match failure {
        Some((name, e)) => {
            println!("\nCI summary:");
            for (n, _) in done.iter().filter(|(n, _)| n != name) {
                println!("  ok    {n}");
            }
            println!("  FAIL  {name}: {e}");
            for (n, _) in remaining {
                println!("  skip  {n}");
            }
        }
        None if nothing_to_run => println!("\nCI summary: nothing to run"),
        None => {
            let names: Vec<_> = done.iter().map(|(n, _)| *n).collect();
            println!("\nCI summary: all {} steps passed ({})", names.len(), names.join(", "));
        }
    }
}

/// Take the machine-wide CI slot and enable resource caps for the commands it guards.
pub(crate) fn acquire_ci_slot(root: &std::path::Path, args: &[&str]) -> Result<(Option<ci_lock::Held>, String), String> {
    let command = std::iter::once("cargo xtask ci").chain(args.iter().copied()).collect::<Vec<_>>().join(" ");
    let slot = ci_lock::acquire(root, &command)?;
    use_ci_caps(&slot);
    Ok((slot, command))
}

pub(crate) fn cmd_ci(args: &[&str]) -> Result<(), String> {
    let hardware = args.contains(&"--hardware");
    let print_md = args.contains(&"--summary-md");
    let quick = args.contains(&"--quick");
    let lint = args.contains(&"--lint");
    let base_at = args.iter().position(|a| *a == "--base");
    let base = base_at.map(|i| args.get(i + 1).copied().ok_or("ci: --base needs a ref")).transpose()?;
    let shard_at = args.iter().position(|a| *a == "--shard");
    let shard =
        shard_at.map(|i| args.get(i + 1).copied().ok_or_else(|| "ci: --shard needs k/N".to_owned()).and_then(shard::parse_shard)).transpose()?;
    let affected = args.contains(&"--affected");
    let (packages, mut option_values) = package_args(args)?;
    // the values of --base, --shard and --prebuilt follow them
    option_values.extend(args.iter().enumerate().filter(|(_, a)| matches!(**a, "--base" | "--shard" | "--prebuilt")).map(|(i, _)| i + 1));
    let unknown = args.iter().enumerate().find(|(i, a)| {
        !matches!(**a, "--hardware" | "--summary-md" | "--quick" | "--base" | "--lint" | "--shard" | "--affected" | "-p" | "--package" | "--prebuilt")
            && !option_values.contains(i)
    });
    let prebuilt = ci_prebuilt::option(args, shard.is_some(), !packages.is_empty())?;
    if let Some((_, other)) = unknown {
        return Err(format!("ci: unknown option `{other}`\n\n{USAGE}"));
    }
    if base.is_some() && !quick && !affected {
        return Err("ci: --base only applies to --quick and --affected".into());
    }
    if affected && shard.is_none() {
        return Err("ci: --affected only applies to --shard".into());
    }
    if !packages.is_empty() && shard.is_none() {
        return Err("ci: -p only applies to --shard".into());
    }
    // the gate's lint leg and its test shards each run part of a full ci, never with the other or
    // with --quick's or --hardware's own choice of steps
    let parts = [lint, shard.is_some(), quick, hardware].iter().filter(|p| **p).count();
    if (lint || shard.is_some()) && parts > 1 {
        return Err("ci: --lint and --shard go alone (not with each other, --quick or --hardware)".into());
    }
    if !packages.is_empty() && shard.is_some_and(|s| s.k == 1) {
        eprintln!(
            "note: -p limits the shard to the named packages, so shard 1's doctests, GPU probe, gpu-software and translation gaps report are skipped"
        );
    }
    if shard.is_some() && nextest_requested() {
        eprintln!(
            "note: --shard runs the tests under cargo test (a shard owns module paths, not nextest partitions): LIGHTCRAFT_NEXTEST=1 is ignored"
        );
    }
    // each test binary's time limit (deadline.rs); a bad value fails before the run waits for its slot
    let limit = deadline::test_binary_timeout(shard.is_some_and(|s| s.n > 1))?;
    let root = root();
    let (_slot, command) = acquire_ci_slot(&root, args)?;
    // `--affected`: the packages to test (`None`: the full shard); empty: nothing to run
    let scope = if affected { ci_affected::scope(&root, base, &packages)? } else { None };
    let none_affected = scope.as_ref().is_some_and(std::collections::BTreeSet::is_empty);
    let listed_tests = std::cell::Cell::new(None);
    let plan = if quick {
        let (base, files) = ci_quick::changed_files(&root, base)?;
        let plan = ci_quick::plan(&files, &ci_quick::packages(&root, &metadata()?), base);
        let packages: Vec<&str> = plan.packages.iter().map(String::as_str).collect();
        eprintln!("=== ci --quick: {} changed file(s) since {} ===", plan.files, plan.base);
        eprintln!("  packages: {}", if packages.is_empty() { "none".to_owned() } else { packages.join(", ") });
        if plan.workspace_wide {
            eprintln!("  a workspace-wide file changed: testing every package");
        }
        Some(plan)
    } else {
        None
    };
    let workspace_extras = plan.is_none() && packages.is_empty() && !none_affected && shard.is_none_or(|s| s.k == 1);
    let report_dir = ci_report::prepare(&root)?;
    let started = std::time::Instant::now();
    let started_unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    // test runs append the skips their tests record (`lightcraft_testkit::skip!`) to
    // target/ci/skips-<step>.jsonl: a file, so it works the same under nextest and cargo test
    let test = |(mut c, what): (Command, String), log: &std::path::Path| {
        c.env(ci_report::SKIP_LOG_ENV, log);
        run_tests(c, &what, limit)
    };
    let gpu = std::cell::RefCell::new(serde_json::Value::Null);
    let hardware_runs = std::cell::RefCell::new(Vec::new());
    let software_run = std::cell::RefCell::new(serde_json::Value::Null);
    let first_pass_gpu_skips = std::cell::RefCell::new(None);
    // What this machine offers the GPU tests, once, after the workspace tests (whose build the
    // probe reuses). Never fails the run: the report says what went wrong.
    let probe = || {
        if gpu.borrow().is_null() && deadline::any_timed_out() {
            eprintln!("\nnote: the GPU probe is skipped: a test binary timed out, and what hung it would hang the probe too");
            *gpu.borrow_mut() = serde_json::json!({"error": "not probed: a test binary timed out in this run"});
        }
        if gpu.borrow().is_null() {
            eprintln!("\n=== ci: GPU probe ===");
            let t = std::time::Instant::now();
            let mut found = ci_report::gpu(|backend| probe_gpu(backend, limit), hardware);
            found["seconds"] = serde_json::json!(t.elapsed().as_secs_f64());
            *gpu.borrow_mut() = found;
        }
    };

    // `--quick`: which steps apply (all of them in a full run) and the packages to test
    let wants = |step: &str| match &plan {
        None => true,
        Some(p) => match step {
            "clippy" | "test" | "wasm" => p.rust(),
            "heif" => p.heif,
            "parity" => p.parity,
            "gpu-software" => p.gpu(),
            _ => true,
        },
    };
    let mut steps: Vec<Step> = vec![
        (
            "fmt",
            Box::new(|| {
                let mut c = cargo();
                c.args(["fmt", "--all", "--", "--check"]);
                run(c, "cargo fmt --all -- --check")
            }),
        ),
        (
            "clippy",
            Box::new(|| {
                let mut c = cargo();
                c.args(["clippy", "--workspace", "--all-targets", "--keep-going", "--", "-D", "warnings"]);
                run(c, "cargo clippy --workspace --all-targets --keep-going -- -D warnings")?;
                // the GPU crate's optional parts (the SAM 3 kernels may be off in the workspace build)
                let mut c = cargo();
                c.args(["clippy", "-p", "lightcraft-gpu", "--features", "denoise,sam", "--all-targets", "--keep-going", "--", "-D", "warnings"]);
                run(c, "cargo clippy -p lightcraft-gpu --features denoise,sam --all-targets --keep-going -- -D warnings")
            }),
        ),
        (
            "heif",
            Box::new(|| {
                // the optional HEIC/HEIF decoder is off in the workspace build above
                let mut c = cargo();
                c.args(["clippy", "-p", "lightcraft-codecs", "--features", "heif", "--all-targets", "--", "-D", "warnings"]);
                run(c, "cargo clippy -p lightcraft-codecs --features heif --all-targets -- -D warnings")?;
                test(
                    tests(&with_test_targets(&["-p", "lightcraft-codecs", "--features", "lightcraft-codecs/heif"])),
                    &ci_report::skip_log(&root, "heif"),
                )?;
                // the engine's HEIC import test, with the decoder (the workspace run checks the error);
                // the filter after `--`, so a timeout's `--list` keeps to the tests it selects
                test(
                    tests(&["-p", "lightcraft-engine", "--lib", "--features", "lightcraft-codecs/heif", "--", "heic"]),
                    &ci_report::skip_log(&root, "heif"),
                )
            }),
        ),
        (
            "test",
            Box::new(|| {
                // a log of this invocation's own, added to the step's shared one afterwards: the count of
                // what `gpu-software` then ran must not take in another run's skips. Without one the
                // tests use the shared log and there is no count
                let own = ci_report::run_skip_log(&root, "test").inspect_err(|e| eprintln!("ci: {e}"));
                let log = own.clone().unwrap_or_else(|_| ci_report::skip_log(&root, "test"));
                let run_step = || match &plan {
                    Some(p) if !p.workspace_wide => test::selected(&root, &p.packages, &log, limit),
                    // shard 1 also runs the doctests, as the probe and the translation gaps below; -p
                    // limits the shard to the named packages, so the workspace-wide extras don't run
                    _ => match shard {
                        Some(_) if none_affected => {
                            listed_tests.set(Some(0));
                            Ok(())
                        }
                        Some(s) => {
                            let count = shard::run_shard(&root, s, &packages, scope.as_ref(), prebuilt.as_deref(), &log, limit)?;
                            listed_tests.set(Some(count));
                            if workspace_extras { test(doctests(), &log) } else { Ok(()) }
                        }
                        None => test(tests(&with_test_targets(&["--workspace"])), &log).and_then(|()| test(doctests(), &log)),
                    },
                };
                let result = run_step();
                if let Ok(own) = own {
                    match ci_report::finish_run_skip_log(&root, "test", &own) {
                        Ok(text) => *first_pass_gpu_skips.borrow_mut() = Some(ci_report::first_pass_gpu_skips(&text)),
                        Err(e) => eprintln!("ci: {e}"),
                    }
                }
                result
            }),
        ),
    ];
    steps.retain(|(name, _)| wants(name));
    if runs_gpu_software(lint, shard.is_some(), workspace_extras, scope.as_ref(), wants("gpu-software")) {
        steps.push(("gpu-software", Box::new(|| gpu_software(&root, &probe, &gpu, &software_run, limit))));
    }
    if hardware {
        steps.push((
            "gpu-backends",
            Box::new(|| {
                // the GPU tests once per backend with a hardware adapter (`LIGHTCRAFT_GPU_BACKEND`)
                probe();
                let backends = ci_report::hardware_backends(&gpu.borrow());
                if backends.is_empty() {
                    eprintln!("no hardware GPU adapter on any backend: nothing to run");
                }
                let mut failed = Vec::new();
                for (backend, adapter) in backends {
                    let step = format!("gpu-{backend}");
                    let (mut c, what) = tests(&with_test_targets(&["-p", "lightcraft-gpu", "--features", "denoise,sam"]));
                    // a new log of this invocation's own: no earlier or concurrent run's skips decide this one
                    let log = ci_report::run_skip_log(&root, &step);
                    c.env("LIGHTCRAFT_GPU_BACKEND", &backend);
                    match &log {
                        Ok(log) => c.env(ci_report::SKIP_LOG_ENV, log),
                        Err(_) => c.env_remove(ci_report::SKIP_LOG_ENV),
                    };
                    let t = std::time::Instant::now();
                    let ok = run_tests(c, &format!("LIGHTCRAFT_GPU_BACKEND={backend} {what}"), limit).is_ok();
                    // tests that didn't get the device skip and pass: the run's own skips decide `ok` (#4451)
                    let skips = log.and_then(|log| ci_report::finish_run_skip_log(&root, &step, &log));
                    let entry =
                        ci_report::hardware_entry(&backend, &adapter, ok, skips.as_deref().map_err(String::as_str), &root, t.elapsed().as_secs_f64());
                    hardware_runs.borrow_mut().push(entry);
                    if !ok {
                        failed.push(backend);
                    }
                }
                if failed.is_empty() { Ok(()) } else { Err(format!("the GPU tests failed on {}", failed.join(", "))) }
            }),
        ));
    }
    if wants("parity") {
        steps.push(("parity", Box::new(|| parity::run(&root, false))));
    }
    steps.push(("layers", Box::new(cmd_layers)));
    steps.push(("assets", Box::new(|| assets::run(&root))));
    steps.push(("roots", Box::new(roots::run)));
    if wants("wasm") {
        match plan.as_ref().filter(|p| !p.workspace_wide) {
            Some(p) => steps.push(("wasm", Box::new(|| cmd_wasm_for(Some(&p.packages))))),
            None => steps.push(("wasm", Box::new(cmd_wasm))),
        }
    }
    // The lint leg keeps feature-enabled HEIF tests; shards only split the workspace test step.
    if lint {
        steps.retain(|(name, _)| *name != "test");
    } else if shard.is_some() {
        steps.retain(|(name, _)| matches!(*name, "test" | "gpu-software"));
    }

    let mut results = Vec::new();
    let mut failure = None;
    let mut nothing_to_run = false;
    for (name, f) in &steps {
        eprintln!("\n=== ci: {name} ===");
        let t = std::time::Instant::now();
        let r = f();
        let status = step_status(&r, listed_tests.get(), workspace_extras);
        nothing_to_run = status == "nothing to run";
        if let Some(s) = shard.filter(|_| affected && nothing_to_run) {
            eprintln!("{}", ci_affected::nothing_to_run(s.k, s.n));
        }
        results.push(serde_json::json!({"name": name, "status": status, "seconds": t.elapsed().as_secs_f64()}));
        if *name == "test" && workspace_extras {
            // right after the workspace tests, before parity and wasm build other feature sets
            probe();
            translation_gaps(&root, limit);
        }
        if let Err(e) = r {
            failure = Some((*name, e));
            break;
        }
    }
    if gpu.borrow().is_null() {
        let why = match shard {
            _ if plan.is_some() => "not probed: --quick",
            Some(_) if none_affected => "not probed: --affected, nothing to test",
            Some(_) if !packages.is_empty() => "not probed: ci --shard -p",
            Some(_) => "not probed: shard 1 probes",
            None => "not probed: the test step did not run",
        };
        *gpu.borrow_mut() = serde_json::json!({"error": why});
    }
    print_summary(&steps, results.len(), failure.as_ref(), nothing_to_run);
    for (n, _) in steps.iter().skip(results.len()) {
        results.push(serde_json::json!({"name": n, "status": "not run"}));
    }

    let skips = ci_report::read_skips(&report_dir, &root);
    let mut software = software_run.take();
    // without the test step's own skips (it didn't run) the report can't say which tests gpu-software ran
    if let (Some(entry), Some(first_pass)) = (software.as_object_mut(), first_pass_gpu_skips.take()) {
        entry.insert("first_pass".to_owned(), serde_json::json!(first_pass));
    }
    let ram_mb = available_ram_mb();
    let report = serde_json::json!({
        "schema": ci_report::SCHEMA,
        "command": command,
        "quick": plan.as_ref().map(|p| serde_json::json!({"base": p.base, "files": p.files, "packages": p.packages, "workspace_wide": p.workspace_wide})),
        "result": if failure.is_some() { "fail" } else { "pass" },
        "failed_step": failure.as_ref().map(|(n, _)| *n),
        "started_unix": started_unix,
        "seconds": started.elapsed().as_secs_f64(),
        "git": ci_report::git(&root),
        "machine": ci_report::machine(total_ram_gb(), ram_mb),
        "toolchain": ci_report::toolchain(),
        "capabilities": {"gpu": gpu.take(), "data": ci_report::data(&root, &RAW_SAMPLES.iter().map(|s| s.0).collect::<Vec<_>>())},
        "steps": results,
        "hardware": hardware_runs.take(),
        "software": software,
        "skips": ci_report::skips_json(&skips),
    });
    print!("{}", ci_report::summary_text(&report));
    let md = ci_report::summary_md(&report);
    let written = serde_json::to_string_pretty(&report)
        .map_err(|e| e.to_string())
        .and_then(|json| std::fs::write(report_dir.join("report.json"), json + "\n").map_err(|e| e.to_string()))
        .and_then(|()| std::fs::write(report_dir.join("summary.md"), &md).map_err(|e| e.to_string()));
    match written {
        Ok(()) => println!("Report: target/ci/report.json; to paste into a PR: target/ci/summary.md (or run with --summary-md)"),
        Err(e) => eprintln!("ci: could not write the report to {}: {e}", report_dir.display()),
    }
    if print_md {
        println!("\n{md}");
    }
    match failure {
        Some((name, _)) => Err(format!("ci failed at `{name}`")),
        None => Ok(()),
    }
}

/// The `gpu-software` step: when the probe finds only a software adapter (lavapipe, WARP), run
/// `lightcraft-gpu`'s tests on it with [`ci_report::ALLOW_SOFTWARE_ENV`], so the CPU ↔ GPU
/// equivalence tests run on a machine without a GPU (the CI gate) instead of skipping. The opt-in
/// is set on these processes only: the other steps' tests check the CPU fallback without it. The
/// test binaries are the workspace build's ([`test::build`], which the test step and the probe
/// already made, so nothing recompiles), so `lightcraft-gpu` has the features the workspace turns
/// on (`denoise`, `sam`): the model runners' tests are there and skip, as their devices refuse a
/// software adapter whatever the opt-in ([`ci_report::SOFTWARE_ADAPTER_SKIP_MODULES`]). Fails if
/// any other GPU test records a skip (but [`ci_report::SOFTWARE_ADAPTER_SKIPS`]), so a test that
/// stops getting the adapter can't pass silently (one that returns early without `skip!` is not
/// seen). The skip log is this run's own ([`ci_report::run_skip_log`]), so another CI run can't
/// empty it, and must still be there afterwards. The tests run with
/// [`ci_report::SKIP_LOG_REQUIRED_ENV`], so a skip that can't be logged fails its test, and a line
/// of the log that isn't a skip record fails the step. Each test binary may run for `limit`
/// ([`deadline::run_test_binary`]): a hung driver would otherwise hold the run. Nothing to run (a
/// hardware adapter, none, a failed probe, even of one backend) is not a failure, but the report and
/// summary say why, and on GitHub Actions it is a warning unless the pipeline had a GPU, on which the
/// test step ran the GPU tests: otherwise they may have run nowhere (a failed probe leaves that
/// unknown).
fn gpu_software(
    root: &std::path::Path,
    probe: &dyn Fn(),
    gpu: &std::cell::RefCell<serde_json::Value>,
    run_record: &std::cell::RefCell<serde_json::Value>,
    limit: Option<std::time::Duration>,
) -> Result<(), String> {
    if gpu_switched_off() {
        let why = "the GPU is switched off (LIGHTCRAFT_GPU=0 or LIGHTCRAFT_GPU_BACKEND=off)";
        eprintln!("nothing to run: {why}");
        *run_record.borrow_mut() = serde_json::json!({"status": "not run", "reason": why});
        return Ok(());
    }
    probe();
    let found = ci_report::software_only(&gpu.borrow());
    let Some((backend, adapter)) = found else {
        let (why, unchecked) = ci_report::software_not_run(&gpu.borrow());
        eprintln!("nothing to run: {why}");
        if unchecked && std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true") {
            // a runner image without its software adapter would otherwise pass with no GPU test run
            eprintln!(
                "::warning::gpu-software did not run: {why}, and the pipeline did not report a GPU, so the CPU ↔ GPU equivalence tests may not have run anywhere"
            );
        }
        *run_record.borrow_mut() = serde_json::json!({"status": "not run", "reason": why});
        return Ok(());
    };
    eprintln!("only a software adapter: {adapter} ({backend})");
    // what the report says when a `?` below ends the step early
    *run_record.borrow_mut() =
        serde_json::json!({"backend": backend, "adapter": adapter, "status": "fail", "reason": "stopped before the tests ran"});
    let opt_in = ci_report::ALLOW_SOFTWARE_ENV;
    let packages = test::packages(&metadata()?, &std::collections::BTreeSet::from([ci_quick::GPU_PACKAGE.to_owned()]))?;
    let binaries =
        test::build(&packages, Some(&format!("{opt_in}=1 LIGHTCRAFT_GPU_BACKEND={backend}: the test binaries of {}", ci_quick::GPU_PACKAGE)))?;
    if binaries.is_empty() {
        return Err(format!("no test binaries of {} in the workspace build", ci_quick::GPU_PACKAGE));
    }
    let log = ci_report::run_skip_log(root, "gpu-software")?;
    let t = std::time::Instant::now();
    let outcome = test::run_all(&binaries, true, |binary| {
        let mut c = test::binary_command(root, binary, Some(&log));
        c.env(opt_in, "1").env("LIGHTCRAFT_GPU_BACKEND", &backend);
        // with a card named, the SAM 3 runner says no such card is there, not that it refuses this one
        c.env_remove("LIGHTCRAFT_GPU_ADAPTER");
        // a skip that can't be logged fails its test: the check below needs all of them
        c.env(ci_report::SKIP_LOG_REQUIRED_ENV, "1");
        eprintln!("$ {}", binary.label());
        deadline::run_test_binary(c, &binary.label(), limit)
    });
    let seconds = t.elapsed().as_secs_f64();
    let ran = if outcome.failed.is_empty() {
        Ok(())
    } else {
        Err(format!("tests failed in {}", outcome.failed.iter().map(|(label, how)| format!("{label} ({how})")).collect::<Vec<_>>().join(", ")))
    };
    let log = ci_report::finish_run_skip_log(root, "gpu-software", &log);
    let skipped = log.as_deref().ok().map(ci_report::skipped_tests);
    let skips = log.map(|text| ci_report::unexpected_gpu_skips(&text, root));
    let result = match (ran, &skips) {
        (Err(e), _) => Err(e),
        (Ok(()), Err(e)) => Err(e.clone()),
        (Ok(()), Ok(left)) if !left.is_empty() => Err(format!("{} unexpected GPU skip(s) on {adapter}: {}", left.len(), left.join("; "))),
        (Ok(()), Ok(_)) => Ok(()),
    };
    match &skips {
        Ok(left) if left.is_empty() => {
            eprintln!("skip log: no unexpected GPU skip (only tests that can't run on a software adapter skipped)")
        }
        Ok(left) => eprintln!("skip log: {} unexpected GPU skip(s):\n  {}", left.len(), left.join("\n  ")),
        Err(e) => eprintln!("{e}"),
    }
    *run_record.borrow_mut() = serde_json::json!({
        "backend": backend,
        "adapter": adapter,
        "status": if result.is_ok() { "ok" } else { "fail" },
        "seconds": seconds,
        // why the skips are unknown, when the log couldn't be read
        "reason": skips.as_ref().err().map(|e| ci_report::sanitize(e, root)),
        "unexpected_skips": skips.unwrap_or_default(),
        // from this run's own log: the skip list may lack them
        "skipped": skipped,
    });
    result
}

/// Whether the environment switches `lightcraft-gpu` off (`LIGHTCRAFT_GPU=0`,
/// `LIGHTCRAFT_GPU_BACKEND=off`, with the values it reads as off): then every GPU test skips on
/// purpose, and `gpu-software` must not report those skips as failures nor turn the GPU back on.
fn gpu_switched_off() -> bool {
    let gpu = std::env::var("LIGHTCRAFT_GPU").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"));
    let backend = std::env::var("LIGHTCRAFT_GPU_BACKEND")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "none" | "cpu" | "0" | "false" | "no"));
    gpu || backend
}

/// Run the ignored `gpu_probe` test of lightcraft-gpu: the pipeline's device (`None`) or one
/// backend's adapters. `--workspace`, like the test step, so its build is reused (every crate's `it`
/// binary starts; only lightcraft-gpu's has the test). Its stdout, or why
/// it failed (a driver that crashes while it is enumerated, issue #136, ends up here, not in xtask).
/// Each test binary it starts may run for [`deadline::probe_limit`] of the test binaries' `limit`:
/// the probe initialises the GPU, which is what hangs when a display server stops answering. Not
/// run once a test binary has timed out in this xtask run.
fn probe_gpu(backend: Option<&str>, limit: Option<std::time::Duration>) -> Result<String, String> {
    let name = format!("gpu_probe {}", backend.map(|b| format!("{b} ")).unwrap_or_default());
    if deadline::any_timed_out() {
        return Err(format!("{name}not run: a test binary timed out earlier in this run"));
    }
    let mut c = cargo();
    c.args(["test", "-q", "--workspace", "--test", "it", "--", "--ignored", "--exact", "gpu_probe::gpu_probe", "--nocapture"]);
    c.env("LIGHTCRAFT_GPU_PROBE", backend.unwrap_or(""));
    let out = deadline::capture_cargo(&c, deadline::probe_limit(limit)).map_err(|e| format!("gpu_probe: {e}"))?;
    match out.status {
        Ok(status) if status.success() => Ok(out.stdout),
        Ok(status) => {
            let tail: Vec<&str> = out.stderr_tail.iter().map(String::as_str).filter(|l| !l.trim().is_empty()).rev().take(3).collect();
            Err(format!("{name}exited with {status}: {}", tail.into_iter().rev().collect::<Vec<_>>().join(" / ")))
        }
        Err(timed_out) => Err(format!("{name}{timed_out}")),
    }
}

#[cfg(test)]
mod nextest_profile_tests {
    use super::{NEXTEST_PROFILE, nextest_profile_to_set};

    #[test]
    fn xtask_picks_its_nextest_profile_unless_the_caller_chose_one() {
        assert_eq!(nextest_profile_to_set(None), Some(NEXTEST_PROFILE));
        assert_eq!(nextest_profile_to_set(Some(std::ffi::OsStr::new(""))), Some(NEXTEST_PROFILE), "empty is unset");
        assert_eq!(nextest_profile_to_set(Some(std::ffi::OsStr::new("default"))), None, "the caller's profile wins");
    }

    /// The per-test time limit lives in xtask's profile, not the default one, so a plain
    /// `cargo nextest run` keeps nextest's defaults (FredApps on #3058).
    #[test]
    fn only_xtasks_nextest_profile_has_the_time_limit() {
        let config = std::fs::read_to_string(super::root().join(".config/nextest.toml")).unwrap();
        let mut table = "";
        let mut limits = Vec::new();
        for line in config.lines().map(|l| l.split('#').next().unwrap_or(l).trim()) {
            if line.starts_with('[') {
                table = line;
            } else if line.starts_with("slow-timeout") || line.starts_with("test-threads") {
                limits.push((table, line));
            }
        }
        let xtask = format!("[profile.{NEXTEST_PROFILE}]");
        assert!(!limits.is_empty(), "the time limit is in .config/nextest.toml");
        for (table, line) in &limits {
            assert_eq!(*table, xtask, "only xtask's profile sets `{line}`");
        }
        assert!(limits.iter().any(|(_, l)| l.contains("terminate-after = 30")), "{limits:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::{ci_jobs, runs_gpu_software, step_status};

    #[test]
    fn the_gpu_software_step_runs_on_one_test_leg_only() {
        let gpu = std::collections::BTreeSet::from(["lightcraft-gpu".to_owned(), "lightcraft-engine".to_owned()]);
        let other = std::collections::BTreeSet::from(["lightcraft-catalog".to_owned()]);
        // (lint, sharded, workspace_extras, affected, wanted)
        assert!(!runs_gpu_software(true, false, false, None, true), "not on the lint leg");
        assert!(runs_gpu_software(false, true, true, None, false), "shard 1 of a full gate");
        assert!(runs_gpu_software(false, true, true, Some(&gpu), false), "shard 1, lightcraft-gpu affected");
        assert!(!runs_gpu_software(false, true, true, Some(&other), true), "shard 1, lightcraft-gpu not affected");
        assert!(!runs_gpu_software(false, true, false, None, true), "the other shards, and shards limited by -p");
        assert!(runs_gpu_software(false, false, true, None, true), "a full ci");
        assert!(!runs_gpu_software(false, false, false, None, false), "--quick without a lightcraft-gpu change");
    }

    #[test]
    fn affected_packages_can_list_no_tests_for_this_shard() {
        use crate::shard::{Shard, select};

        // One affected package with a single test binary, all its tests assigned to shard 2.
        let modules = std::collections::BTreeMap::from([("paint".to_owned(), 2)]);
        let listed = |k| {
            let selection = select(Some(&modules), Shard { k, n: 3 });
            ["paint::fill", "paint::stroke"].iter().filter(|t| selection.as_ref().is_some_and(|s| s.selects(t))).count()
        };
        assert_eq!(step_status(&Ok(()), Some(listed(1)), false), "nothing to run");
        assert_eq!(step_status(&Ok(()), Some(listed(1)), true), "ok");
        assert_eq!(step_status(&Ok(()), Some(listed(2)), false), "ok");
        assert_eq!(step_status(&Err("doctests failed".into()), Some(0), true), "fail");
        assert_eq!(step_status(&Ok(()), None, false), "ok");
    }

    #[test]
    fn jobs_follow_available_ram_and_never_exceed_the_cpus() {
        assert_eq!(ci_jobs(Some(3 * 1024), 8), 2, "a 4 GB machine with 3 GB free");
        assert_eq!(ci_jobs(Some(6 * 1024), 8), 4, "an 8 GB machine with 6 GB free");
        assert_eq!(ci_jobs(Some(7 * 1024), 32), 4, "a busy 32 GB machine: what is free counts");
        assert_eq!(ci_jobs(Some(24 * 1024), 32), 16);
        assert_eq!(ci_jobs(Some(64 * 1024), 8), 8, "capped at the CPU count");
        assert_eq!(ci_jobs(Some(500), 8), 1, "at least one");
        assert_eq!(ci_jobs(None, 32), 4, "unknown RAM keeps the old default");
        assert_eq!(ci_jobs(None, 2), 2);
    }

    #[test]
    fn caps_cover_build_and_test_threads_and_yield_to_explicit_settings() {
        let caps = crate::ci_caps();
        let value = |key: &str| caps.iter().find(|(k, _)| *k == key).map(|(_, v)| v.as_str());
        // the variables cargo, libtest and nextest read (their names, not ours) are each capped
        assert!(value("CARGO_BUILD_JOBS").is_some(), "build jobs not capped");
        for key in ["RUST_TEST_THREADS", "NEXTEST_TEST_THREADS"] {
            let n: usize = value(key).unwrap_or_else(|| panic!("{key} not capped")).parse().unwrap();
            assert!((1..=4).contains(&n), "{key}={n}");
        }
        // a setting the caller made wins over its cap, and only that cap is left out
        let all = crate::caps_to_set(caps, |_| false);
        assert!(caps.iter().all(|(k, v)| all.contains(&(*k, v.as_str()))), "with nothing set, a cap is left out");
        for (key, _) in caps {
            let set = crate::caps_to_set(caps, |k| k == *key);
            assert!(set.iter().all(|(k, _)| k != key), "{key} set by the caller is still capped");
            assert!(all.iter().filter(|(k, _)| k != key).all(|cap| set.contains(cap)), "setting {key} dropped another cap");
        }
        assert!(crate::caps_to_set(caps, |_| true).is_empty());
    }

    /// Inside a container or a scope with `MemoryMax`, CI sizes itself from the limit (#3072).
    #[test]
    #[cfg(target_os = "linux")]
    fn ram_honours_the_cgroup_limit() {
        let info = std::fs::read_to_string("/proc/meminfo").unwrap();
        let physical = lightcraft_sysmem::limits::meminfo_bytes(&info, "MemTotal").unwrap();
        // the bound total_ram_gb's rounding can't exceed: the cgroup limit when there is one
        let bound = lightcraft_sysmem::limits::cgroup_memory().limit.map_or(physical, |limit| limit.min(physical));
        let gb = super::total_ram_gb().unwrap();
        assert!(gb <= (bound + (1 << 29)) >> 30, "{gb} GB above the {bound} bytes this process may use");
        let available = lightcraft_sysmem::available().unwrap();
        assert!(available <= bound, "available {available} above the {bound} bytes this process may use");
    }

    /// What CI would size itself from here; run by hand inside and outside a limited scope.
    #[test]
    #[ignore = "diagnostic: prints the RAM and CI jobs this process sees"]
    fn prints_ci_sizing() {
        let (total, available) = (super::total_ram_gb(), super::available_ram_mb());
        let cpus = std::thread::available_parallelism().map_or(4, |n| n.get());
        println!("ram_total_gb {total:?}, ram_available_mb {available:?}, ci jobs {}", ci_jobs(available, cpus));
    }
}
