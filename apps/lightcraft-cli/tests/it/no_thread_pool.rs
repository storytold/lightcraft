//! Where rayon's worker threads can't start (a container's or a user's thread limit), a session that
//! only talks to a running app and the lists of commands and controls work, and work on photos in this
//! process says why it can't run.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

/// Address space for the CLI, in KiB: room for it and the few threads of an MCP session, not for a pool
/// of 64. A limit on the number of threads would not hold for root, which some CI containers run as.
const ADDRESS_SPACE_KIB: &str = "6291456";
/// Stack of each pool thread: rayon sets none of its own, so the standard library's `RUST_MIN_STACK` applies.
const STACK_BYTES: &str = "268435456";

/// The CLI with `args`, in a process whose rayon pool can't start.
fn cli(args: &[&str]) -> Command {
    let mut c = Command::new("sh");
    c.args(["-c", r#"ulimit -v "$0" && exec "$@""#, ADDRESS_SPACE_KIB]).arg(super::binary()).args(args);
    c.env("RUST_MIN_STACK", STACK_BYTES).env("RAYON_NUM_THREADS", "64");
    c
}

fn can_limit() -> bool {
    let set = Command::new("sh").args(["-c", r#"ulimit -v "$0""#, ADDRESS_SPACE_KIB]).stderr(Stdio::null()).status();
    set.is_ok_and(|s| s.success())
}

struct Mcp {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Mcp {
    fn start(c: &mut Command) -> Self {
        let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let (stdin, stdout) = (child.stdin.take().unwrap(), BufReader::new(child.stdout.take().unwrap()));
        let mut mcp = Mcp { child, stdin, stdout };
        let client = json!({"name": "cli-test", "version": "0"});
        mcp.rpc("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": client}));
        mcp
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        writeln!(self.stdin, "{}", json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})).unwrap();
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("{method}: {e}: {line:?}"))
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        self.rpc("tools/call", json!({"name": name, "arguments": arguments}))["result"].take()
    }

    fn end(mut self) {
        drop(self.stdin);
        assert!(self.child.wait().unwrap().success());
    }
}

/// The tool failed because the pool could not start.
fn says_why(result: &Value) -> bool {
    result["isError"] == true && result["content"][0]["text"].as_str().is_some_and(|t| t.contains("worker threads could not start"))
}

/// A stand-in for the app: it answers every request, and `ui.render` writes the file asked for.
fn app() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut out = stream.unwrap();
            for line in BufReader::new(out.try_clone().unwrap()).lines().map_while(Result::ok) {
                let request: Value = serde_json::from_str(&line).unwrap();
                let result = match request["method"].as_str() {
                    Some("engine.commands") => json!([]),
                    Some("ui.render") => {
                        std::fs::write(request["params"]["path"].as_str().unwrap(), b"the app's PNG").unwrap();
                        json!({"width": 8, "height": 8})
                    }
                    _ => json!({"from": "the app"}),
                };
                writeln!(out, "{}", json!({"id": request["id"], "ok": true, "result": result})).unwrap();
            }
        }
    });
    addr
}

#[test]
fn a_running_app_is_reached_without_a_thread_pool() {
    if !can_limit() {
        lightcraft_testkit::skip!(System, "`ulimit -v` can't set the address space limit that keeps rayon's threads from starting");
        return;
    }
    // the limit does what it is for: work in this process is refused
    let local = cli(&["run", "--demo", "library.info"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&local.stderr);
    assert!(!local.status.success() && stderr.contains("worker threads could not start"), "{stderr}");

    let addr = app();
    let run = cli(&["run", "--connect", &addr, "library.info"]).output().unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));

    let mut mcp = Mcp::start(&mut cli(&["mcp", "--connect", &addr]));
    let r = mcp.tool("command_run", json!({"id": "library.info"}));
    assert!(r["isError"] == false && r.to_string().contains("the app"), "{r}");
    let r = mcp.tool("render_photo", json!({"id": 1}));
    assert_eq!(r["isError"], false, "a picture passed on as it came: {r}");
    let r = mcp.tool("render_photo", json!({"id": 1, "format": "jpeg"}));
    assert!(says_why(&r), "a picture converted here: {r}");
    mcp.end();
}

#[test]
fn commands_and_controls_are_listed_without_a_thread_pool() {
    if !can_limit() {
        lightcraft_testkit::skip!(System, "`ulimit -v` can't set the address space limit that keeps rayon's threads from starting");
        return;
    }
    for list in ["commands", "controls"] {
        let out = cli(&[list, "--json"]).output().unwrap();
        assert!(out.status.success(), "{list}: {}", String::from_utf8_lossy(&out.stderr));
        let items: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(items.as_array().is_some_and(|i| !i.is_empty()), "{list}: {items}");
    }
}

/// The session without a window is asked for again after it failed: the second answer is the first
/// one, not a session that panics in rayon.
#[test]
fn a_session_without_a_window_says_each_time_that_it_cannot_start() {
    if !can_limit() {
        lightcraft_testkit::skip!(System, "`ulimit -v` can't set the address space limit that keeps rayon's threads from starting");
        return;
    }
    let config = std::env::temp_dir().join(format!("lightcraft-cli-no-pool-{}", std::process::id()));
    std::fs::create_dir_all(&config).unwrap();
    let mut mcp = Mcp::start(cli(&["mcp", "--when-closed", "headless"]).env("CRAFT_FLAGS", "AI-MCP").env("LIGHTCRAFT_CONFIG_DIR", &config));
    // listing the tools does no work here
    assert!(mcp.rpc("tools/list", json!({}))["result"]["tools"].as_array().is_some_and(|t| !t.is_empty()));
    for _ in 0..2 {
        let r = mcp.tool("command_run", json!({"id": "library.info"}));
        assert!(says_why(&r), "{r}");
    }
    mcp.end();
    let _ = std::fs::remove_dir_all(&config);
}
