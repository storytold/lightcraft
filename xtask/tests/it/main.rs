#![cfg(unix)]

use serde_json::json;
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
        let manifest = self.0.join("xtask/Cargo.toml");
        let metadata = json!({"packages": [{"manifest_path": manifest, "name": "fixture"}]});
        let mut cargo = format!("case \"$1\" in\nmetadata) cat <<'JSON'\n{metadata}\nJSON\n;;\ntest) cat <<'JSON'\n");
        for (target, body) in targets {
            self.executable(target, body);
            let artifact = json!({
                "reason": "compiler-artifact", "profile": {"test": true},
                "executable": self.0.join(target), "manifest_path": manifest,
                "target": {"kind": ["test"], "name": target},
            });
            cargo.push_str(&format!("{artifact}\n"));
        }
        cargo.push_str("JSON\n;;\n*) exit 7 ;;\nesac");
        self.executable("cargo", &cargo);
    }

    fn xtask(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_xtask"));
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
    let cache = json!({
        "fixture/test/sample|big::": 12,
        "fixture/test/sample|big::child::": 10,
        "fixture/test/sample|a::": 2,
        "fixture/test/sample|tests::": 100,
        "fixture/test/sample|--skip big::child:: --skip a::": 11,
        "fixture/test/sample|--skip big:: --skip a::": 11,
    });
    fs::create_dir(ws.0.join("target")).unwrap();
    fs::write(ws.0.join("target/shard-times.json"), cache.to_string()).unwrap();
    let output = ws.xtask(&["shard-map"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let map: serde_json::Value = serde_json::from_slice(&fs::read(ws.0.join("xtask/shard-map.json")).unwrap()).unwrap();
    let units = &map["binaries"]["fixture/test/sample"];
    assert!(units["big::child"].is_number() && units["big"].is_null(), "{units}");
}
