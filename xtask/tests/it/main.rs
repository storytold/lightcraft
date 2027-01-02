#![cfg(unix)]

use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

// Synthetic fixture: only the Cargo messages and libtest operations that xtask consumes.
// A separate child process lets each test control its workspace and env without touching the real ones.
struct Workspace(PathBuf);

impl Workspace {
    fn new(name: &str, map: &str) -> Self {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("xtask-shard-{}-{name}", std::process::id()));
        fs::create_dir_all(root.join("xtask")).unwrap();
        let workspace = Self(root);
        fs::write(workspace.0.join("xtask/Cargo.toml"), "").unwrap();
        fs::write(workspace.0.join("xtask/shard-map.json"), map).unwrap();
        workspace
    }

    fn executable(&self, name: &str, body: &str) {
        let path = self.0.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn fake_cargo(&self, targets: &[(&str, &str)]) {
        self.fake_cargo_for("xtask/Cargo.toml", "fixture", "test", targets);
    }

    fn fake_cargo_for(&self, manifest: &str, package: &str, kind: &str, targets: &[(&str, &str)]) {
        let manifest = self.0.join(manifest);
        let metadata = json!({"packages": [{"manifest_path": manifest, "name": package}]});
        let mut cargo = format!("case \"$1\" in\nmetadata) cat <<'JSON'\n{metadata}\nJSON\n;;\ntest) cat <<'JSON'\n");
        for (target, body) in targets {
            self.executable(target, body);
            let artifact = json!({
                "reason": "compiler-artifact", "profile": {"test": true},
                "executable": self.0.join(target), "manifest_path": manifest,
                "target": {"kind": [kind], "name": target},
            });
            cargo.push_str(&format!("{artifact}\n"));
        }
        cargo.push_str("JSON\n;;\n*) exit 7 ;;\nesac");
        self.executable("cargo", &cargo);
    }

    fn xtask(&self, args: &[&str]) -> Command {
        // The runtime path wins where the binary runs on another machine than the one that built it
        // (the Windows gate's prebuilt tests), as in apps/lightcraft-cli's tests.
        let mut command = Command::new(std::env::var_os("NEXTEST_BIN_EXE_xtask").unwrap_or_else(|| env!("CARGO_BIN_EXE_xtask").into()));
        command
            .args(args)
            .current_dir(&self.0)
            .env("CARGO_MANIFEST_DIR", self.0.join("xtask"))
            .env("CARGO", self.0.join("cargo"))
            .env("LIGHTCRAFT_CI_LOCK", "off")
            .env_remove("LIGHTCRAFT_NEXTEST");
        command
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn text(output: &Output) -> (String, String) {
    (String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned())
}

const REST_ONLY: &str = r#"{"shards": 2, "binaries": {}}"#;

#[test]
fn shard_one_runs_the_translation_report_in_the_ui_package() {
    // Only the report should start this binary on shard 1.
    let ws = Workspace::new("translation-gaps", REST_ONLY);
    fs::create_dir_all(ws.0.join("crates/ui-egui")).unwrap();
    ws.fake_cargo_for(
        "crates/ui-egui/Cargo.toml",
        "lightcraft-ui-egui",
        "lib",
        &[(
            "lightcraft_ui_egui",
            r#"
set -e
[ "$1" = --exact ]
[ "$2" = i18n::tests::translation_gaps_report ]
[ "$CARGO_MANIFEST_DIR" = "$(dirname "$0")/crates/ui-egui" ]
[ "$CARGO_MANIFEST_DIR" -ef . ]
[ "$CARGO_PKG_NAME" = lightcraft-ui-egui ]
echo ran-translation-report
exit 1 # The report is advisory.
"#,
        )],
    );
    let output = ws.xtask(&["ci", "--shard", "1/2"]).output().unwrap();
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.lines().any(|line| line == "ran-translation-report"), "{stdout}\n{stderr}");
    assert!(stderr.contains("note: the translation gaps report did not run"), "{stderr}");
}

#[test]
fn a_shard_runs_later_binaries_and_reports_listed_counts_after_listing_fails() {
    let ws = Workspace::new("list-failure", REST_ONLY);
    ws.fake_cargo(&[
        ("broken", "exit 5"),
        ("later", "if [ \"$1\" = --list ]; then printf '%s\\n' 'runs: test' 'ignored: test'; else echo ran-later; fi"),
    ]);
    let output = ws.xtask(&["ci", "--shard", "2/2"]).output().unwrap();
    let (stdout, stderr) = text(&output);
    assert!(!output.status.success() && stdout.contains("tests failed in fixture/test/broken"), "{stderr}");
    assert!(stdout.contains("ran-later"), "{stdout}\n{stderr}");
    assert!(stdout.lines().any(|line| line.trim() == "2  total listed"), "{stdout}");
}

#[test]
fn a_hung_shard_binary_is_stopped_at_the_test_binary_limit() {
    let ws = Workspace::new("timeout", REST_ONLY);
    // `exec`: the hung process is the one xtask started, so every Unix kill reaches it
    ws.fake_cargo(&[("hangs", "if [ \"$1\" = --list ]; then echo 'stuck: test'; else exec sleep 120; fi")]);
    // 3 seconds, far below the binary's own end: only the limit can end it this early
    let output = ws.xtask(&["ci", "--shard", "2/2"]).env("LIGHTCRAFT_TEST_BINARY_TIMEOUT", "0.05").output().unwrap();
    let (stdout, stderr) = text(&output);
    assert!(!output.status.success() && stdout.contains("tests failed in fixture/test/hangs"), "{stdout}\n{stderr}");
    assert!(stderr.contains("timed out after"), "{stderr}");
}

/// A binary can hang before it lists its tests (a static that opens a device, a loader waiting on a
/// scan): the shard names it and still runs the binaries after it.
#[test]
fn a_shard_binary_that_hangs_listing_its_tests_is_stopped_and_the_rest_run() {
    let ws = Workspace::new("list-timeout", REST_ONLY);
    ws.fake_cargo(&[("hangs", "exec sleep 120"), ("later", "if [ \"$1\" = --list ]; then echo 'runs: test'; else echo ran-later; fi")]);
    let output = ws.xtask(&["ci", "--shard", "2/2"]).env("LIGHTCRAFT_TEST_BINARY_TIMEOUT", "0.05").output().unwrap();
    let (stdout, stderr) = text(&output);
    assert!(!output.status.success() && stdout.contains("tests failed in fixture/test/hangs"), "{stdout}\n{stderr}");
    assert!(stderr.contains("fixture/test/hangs: --list timed out after"), "{stderr}");
    assert!(stdout.contains("ran-later"), "{stdout}\n{stderr}");
}

#[test]
fn a_corrupt_map_is_not_overwritten_as_if_it_were_missing() {
    let corrupt = "<<<<<<< HEAD";
    let ws = Workspace::new("corrupt-map", corrupt);
    ws.fake_cargo(&[("empty", "exit 0")]);
    let output = ws.xtask(&["shard-map"]).output().unwrap();
    assert!(!output.status.success() && text(&output).1.contains("bad JSON"), "{output:?}");
    assert_eq!(fs::read_to_string(ws.0.join("xtask/shard-map.json")).unwrap(), corrupt);
}

#[test]
fn a_map_check_cannot_start_cargo_when_the_ci_lock_is_unavailable() {
    let ws = Workspace::new("check-lock", REST_ONLY);
    ws.fake_cargo(&[("empty", "exit 0")]);
    let occupied_path = ws.0.join("not-a-directory");
    fs::write(&occupied_path, "").unwrap();
    let output = ws.xtask(&["shard-map", "--check"]).env("LIGHTCRAFT_CI_LOCK", occupied_path).output().unwrap();
    let (_, stderr) = text(&output);
    assert!(!output.status.success() && stderr.contains("ci lock:"), "{output:?}");
    assert!(!stderr.contains("$ cargo test"), "{stderr}");
}

#[test]
fn an_external_filter_match_is_not_necessarily_a_duplicate() {
    let ws = Workspace::new("overlap", r#"{"shards": 3, "binaries": {"fixture/test/sample": {"paint": 1}}}"#);
    ws.fake_cargo(&[("sample", "printf '%s\\n' 'paint::a: test' 'x::paint::b: test' 'plain: test'")]);
    let output = ws.xtask(&["shard-map", "--check"]).output().unwrap();
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains("0 in more than one shard"), "{stdout}");
    assert!(stderr.contains("outside") && !stderr.contains("run twice"), "{stderr}");

    fs::write(ws.0.join("xtask/shard-map.json"), r#"{"shards": 3, "binaries": {"fixture/test/sample": {"paint": 1, "x": 2}}}"#).unwrap();
    let output = ws.xtask(&["shard-map", "--check"]).output().unwrap();
    assert!(output.status.success() && text(&output).0.contains("1 in more than one shard"), "{output:?}");
}

#[test]
fn a_shard_explains_why_it_ignores_nextest_without_looking_for_it() {
    let ws = Workspace::new("nextest", REST_ONLY);
    ws.fake_cargo(&[("empty", "exit 0")]);
    let output = ws.xtask(&["ci", "--shard", "2/2"]).env("LIGHTCRAFT_NEXTEST", "1").output().unwrap();
    let (_, stderr) = text(&output);
    // The stub Cargo has no nextest: the explanation is about shard selection, not the install.
    assert!(output.status.success() && stderr.contains("LIGHTCRAFT_NEXTEST=1 is ignored"), "{output:?}");
    assert!(!stderr.contains("not installed"), "{stderr}");
}

#[test]
fn a_filter_that_counts_other_modules_does_not_inflate_the_split_budget() {
    let ws = Workspace::new("budget", REST_ONLY);
    ws.fake_cargo(&[("sample", "printf '%s\\n' 'big::child::a: test' 'big::b: test' 'tests::c: test' 'a::tests::d: test'")]);
    // Synthetic cached times keep the split decision independent of the test machine's speed.
    // Counting `tests::` again would make the budget large enough to keep `big` whole.
    let fingerprint: String = Sha256::digest(fs::read(ws.0.join("sample")).unwrap()).iter().map(|b| format!("{b:02x}")).collect();
    let key = format!("fixture/test/sample|{fingerprint}");
    let cache = json!({(key): {
        "big::": 12,
        "big::child::": 10,
        "a::": 2,
        "tests::": 100,
        "--skip big::child:: --skip a::": 11,
        "--skip big:: --skip a::": 11,
    }});
    fs::create_dir(ws.0.join("target")).unwrap();
    fs::write(ws.0.join("target/shard-times.json"), cache.to_string()).unwrap();
    let output = ws.xtask(&["shard-map"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let map: serde_json::Value = serde_json::from_slice(&fs::read(ws.0.join("xtask/shard-map.json")).unwrap()).unwrap();
    let units = &map["binaries"]["fixture/test/sample"];
    assert!(units["big::child"].is_number() && units["big"].is_null(), "{units}");
}

#[test]
fn a_rebuilt_binary_is_retimed_without_retiming_unchanged_binaries() {
    let ws = Workspace::new("rebuilt", REST_ONLY);
    let sample = |marker| format!("if [ \"$1\" = --list ]; then echo 'module::case: test'; else echo {marker} >> timed; fi");
    ws.fake_cargo(&[("changed", &sample("old")), ("stable", &sample("stable"))]);
    fs::create_dir(ws.0.join("target")).unwrap();
    let generate = || {
        let output = ws.xtask(&["shard-map"]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    generate();
    let binary = ws.0.join("changed");
    let modified = fs::metadata(&binary).unwrap().modified().unwrap();
    // Same path, size and mtime, but not the same executable content.
    ws.executable("changed", &sample("new"));
    fs::File::open(binary).unwrap().set_times(fs::FileTimes::new().set_modified(modified)).unwrap();
    generate();
    generate();
    let invocations = fs::read_to_string(ws.0.join("xtask/timed")).unwrap();
    assert_eq!(invocations.lines().collect::<Vec<_>>(), ["old", "stable", "new"]);
}

#[test]
fn a_failed_start_preserves_the_map_and_does_not_supply_a_timing() {
    let ws = Workspace::new("spawn-error", REST_ONLY);
    ws.fake_cargo(&[(
        "sample",
        r#"
if [ "$1" = --list ]; then
    echo 'module::case: test'
    if [ ! -e repaired ]; then chmod a-x "$0"; fi
else
    echo ran >> timed
    exit 5
fi"#,
    )]);
    fs::create_dir(ws.0.join("target")).unwrap();
    let generate = || ws.xtask(&["shard-map"]).output().unwrap();
    let failed = generate();
    let unchanged = fs::read_to_string(ws.0.join("xtask/shard-map.json")).unwrap() == REST_ONLY;
    assert!(!failed.status.success() && unchanged, "{failed:?}; map unchanged: {unchanged}");
    let (_, stderr) = text(&failed);
    assert!(stderr.contains("fixture/test/sample") && stderr.contains("failed to spawn"), "{stderr}");

    // Repair without changing the executable bytes. Once it starts, even a nonzero exit
    // remains a real sample, so the next rebalance should reuse it.
    fs::set_permissions(ws.0.join("sample"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(ws.0.join("xtask/repaired"), "").unwrap();
    for _ in 0..2 {
        let output = generate();
        assert!(output.status.success(), "{output:?}");
    }
    assert_eq!(fs::read_to_string(ws.0.join("xtask/timed")).unwrap(), "ran\n");
}
