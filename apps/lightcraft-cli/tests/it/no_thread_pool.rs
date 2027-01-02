//! Where rayon's worker threads can't start (a container's or a user's thread limit), a session that
//! only talks to a running app and the lists of commands and controls work, and work on photos in this
//! process says why it can't run.

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;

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

/// A folder that this test made, only its user's, removed with what is in it when dropped.
struct PrivateDir(PathBuf);

impl PrivateDir {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let temp = std::env::temp_dir();
        let name = || format!("lightcraft-cli-no-pool-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
        Self::first_free(std::iter::repeat_with(|| temp.join(name())))
    }

    /// The first of `candidates` that nobody has made yet: one that exists, a link included, is left alone.
    fn first_free(mut candidates: impl Iterator<Item = PathBuf>) -> Self {
        let made = candidates.find(|dir| match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => true,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => false,
            Err(e) => panic!("{}: {e}", dir.display()),
        });
        PrivateDir(made.unwrap())
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A folder left by an earlier process with this one's id is neither used nor removed.
#[test]
fn a_private_folder_is_never_one_that_exists() {
    let parent = PrivateDir::new();
    let (taken, free) = (parent.0.join("taken"), parent.0.join("free"));
    std::fs::create_dir(&taken).unwrap();
    std::fs::write(taken.join("sentinel"), b"sentinel").unwrap();
    let made = PrivateDir::first_free([taken.clone(), free.clone()].into_iter());
    assert_eq!(made.0, free);
    drop(made);
    assert!(!free.exists(), "the folder made here is removed");
    assert_eq!(std::fs::read(taken.join("sentinel")).unwrap(), b"sentinel");
}

/// A stand-in for the app: it answers every request, and `ui.render` writes the picture a CLI run with
/// [`App::temp`] as its temporary folder asks for, and no other file. Dropped, it stops listening
/// and its folder is removed; the CLIs it serves end first, so declare them after it.
struct App {
    addr: String,
    /// A folder of this app's own, holding `temp`.
    dir: PrivateDir,
    stop: Arc<AtomicBool>,
    listener: Option<JoinHandle<()>>,
}

impl App {
    fn start() -> Self {
        let dir = PrivateDir::new();
        std::fs::create_dir(dir.0.join("tmp")).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let (stopped, temp) = (stop.clone(), dir.0.join("tmp"));
        let listener = std::thread::spawn(move || {
            for stream in listener.incoming().take_while(|_| !stopped.load(Ordering::SeqCst)) {
                serve(stream.unwrap(), &temp);
            }
        });
        App { addr, dir, stop, listener: Some(listener) }
    }

    /// The temporary folder for the CLIs that render through this app.
    fn temp(&self) -> PathBuf {
        self.dir.0.join("tmp")
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // a connection wakes the listener, which then sees that it is to stop
        if TcpStream::connect(&self.addr).is_ok()
            && let Some(listener) = self.listener.take()
        {
            let _ = listener.join();
        }
    }
}

/// Answers the requests of one connection until it is closed.
fn serve(mut out: TcpStream, temp: &Path) {
    for line in BufReader::new(out.try_clone().unwrap()).lines().map_while(Result::ok) {
        let request: Value = serde_json::from_str(&line).unwrap();
        let result = match request["method"].as_str() {
            Some("engine.commands") => Ok(json!([])),
            Some("ui.render") => {
                write_render(Path::new(request["params"]["path"].as_str().unwrap()), temp).map(|()| json!({"width": 8, "height": 8}))
            }
            _ => Ok(json!({"from": "the app"})),
        };
        let answer = match result {
            Ok(result) => json!({"id": request["id"], "ok": true, "result": result}),
            Err(error) => json!({"id": request["id"], "ok": false, "error": error}),
        };
        if writeln!(out, "{answer}").is_err() {
            return;
        }
    }
}

/// Writes the picture to `path` when that is a new `render.png` in a folder the CLI made in `temp`.
fn write_render(path: &Path, temp: &Path) -> Result<(), String> {
    let folder = path.parent().unwrap_or(path);
    let made_by_the_cli = folder.file_name().is_some_and(|n| n.to_string_lossy().starts_with("lightcraft-mcp-"));
    if !(path.ends_with("render.png") && made_by_the_cli && folder.parent() == Some(temp)) {
        return Err(format!("not a render of this test: {}", path.display()));
    }
    let file = std::fs::OpenOptions::new().write(true).create_new(true).open(path);
    file.and_then(|mut f| f.write_all(b"the app's PNG")).map_err(|e| format!("{}: {e}", path.display()))
}

/// The stand-in writes only the pictures its own CLIs ask for: a file elsewhere, or one that is
/// already there, keeps what it holds.
#[test]
fn the_stand_in_app_leaves_existing_files_alone() {
    let app = App::start();
    let made = app.temp().join("lightcraft-mcp-1");
    std::fs::create_dir(&made).unwrap();
    let mut stream = TcpStream::connect(&app.addr).unwrap();
    let mut answers = BufReader::new(stream.try_clone().unwrap()).lines();
    let mut render = |path: &Path| -> Value {
        writeln!(stream, "{}", json!({"id": 1, "method": "ui.render", "params": {"path": path}})).unwrap();
        serde_json::from_str(&answers.next().unwrap().unwrap()).unwrap()
    };
    for path in [app.dir.0.join("render.png"), app.temp().join("render.png"), made.join("other.png"), made.join("render.png")] {
        std::fs::write(&path, b"sentinel").unwrap();
        let answer = render(&path);
        assert_eq!(answer["ok"], false, "{}: {answer}", path.display());
        assert_eq!(std::fs::read(&path).unwrap(), b"sentinel", "{}", path.display());
    }
    let elsewhere = app.dir.0.join("new.png");
    assert_eq!(render(&elsewhere)["ok"], false);
    assert!(!elsewhere.exists(), "nor does it make a file elsewhere");
    std::fs::remove_file(made.join("render.png")).unwrap();
    assert_eq!(render(&made.join("render.png"))["ok"], true);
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

    let app = App::start();
    let run = cli(&["run", "--connect", &app.addr, "library.info"]).output().unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));

    let mut mcp = Mcp::start(cli(&["mcp", "--connect", &app.addr]).env("TMPDIR", app.temp()));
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
    let config = PrivateDir::new();
    let mut mcp = Mcp::start(cli(&["mcp", "--when-closed", "headless"]).env("CRAFT_FLAGS", "AI-MCP").env("LIGHTCRAFT_CONFIG_DIR", &config.0));
    // listing the tools does no work here
    assert!(mcp.rpc("tools/list", json!({}))["result"]["tools"].as_array().is_some_and(|t| !t.is_empty()));
    for _ in 0..2 {
        let r = mcp.tool("command_run", json!({"id": "library.info"}));
        assert!(says_why(&r), "{r}");
    }
    mcp.end();
}
