//! What a server without a window does while no request comes.

use super::*;
use crate::{Backend, Headless};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicUsize;

const WAIT: Duration = Duration::from_secs(60);

/// The client's side of the server's input: it stays open while nothing is sent, and ends when the sender is dropped.
struct Requests {
    from: Receiver<String>,
    left: Vec<u8>,
}

impl Read for Requests {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.left.is_empty() {
            self.left = self.from.recv().unwrap_or_default().into_bytes();
        }
        let n = self.left.len().min(out.len());
        out[..n].copy_from_slice(&self.left[..n]);
        self.left.drain(..n);
        Ok(n)
    }
}

struct Replies(Sender<Vec<u8>>);

impl Write for Replies {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let _ = self.0.send(bytes.to_vec());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn run(id: u64, command: &str, params: &Value) -> String {
    let request = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"command_run","arguments":{"id":command,"params":params}}});
    format!("{request}\n")
}

fn reply(from: &Receiver<Vec<u8>>) -> Value {
    let mut line = Vec::new();
    while line.last() != Some(&b'\n') {
        line.extend(from.recv_timeout(WAIT).expect("a reply"));
    }
    let reply: Value = serde_json::from_slice(&line).unwrap();
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    reply["result"]["structuredContent"].clone()
}

/// A session with one raw (a DNG made here), and the raw's id.
fn session_with_a_raw(dir: &Path) -> (Headless, Value) {
    let mut h = Headless::new(lightcraft_engine::Session::new().with_fs());
    let png = dir.join("photo.png");
    let img = lightcraft_raster::Rgba8::from_fn(96, 64, |x, y| [(x * 2) as u8, (y * 3) as u8, 90, 255]);
    crate::write_image(&png, &img, 90).unwrap();
    let mut execute = |command: &str, params: Value| h.call("engine.execute", json!({"command": command, "params": params})).unwrap();
    let made_from = execute("library.import", json!({"paths": [png.to_string_lossy()]}))["imported"].clone();
    let dng = dir.join("photo.dng");
    execute("app.export", json!({"ids": made_from, "path": dng.to_string_lossy(), "format": "rendereddng"}));
    let raw = execute("library.import", json!({"paths": [dng.to_string_lossy()]}))["imported"].clone();
    assert!(h.session.catalog.photos().any(|p| json!([p.id.0]) == raw && p.develops_raw()), "{raw}");
    (h, raw)
}

/// A camera profile saved while previews are built leaves a photo for the build that follows. The client only asked for
/// the first one and sends nothing more: the server starts the second by itself.
#[test]
fn an_idle_server_builds_what_a_new_camera_profile_left_out() {
    const CHILD: &str = "LIGHTCRAFT_MCP_IDLE_RETRY_DIR";
    // (the camera profiles are the process's: a process of its own)
    let Some(dir) = std::env::var_os(CHILD).map(PathBuf::from) else {
        let _serial = crate::serial_sockets_and_children();
        let dir = std::env::temp_dir().join(format!("lc-mcp-idle-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("profiles")).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "server::progress::idle_tests::an_idle_server_builds_what_a_new_camera_profile_left_out", "--nocapture"])
            .env(CHILD, &dir)
            .env("LIGHTCRAFT_CONFIG_DIR", &dir)
            .env("LIGHTCRAFT_CAMERA_PROFILES", dir.join("profiles"))
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        return;
    };
    let (mut h, raw) = session_with_a_raw(&dir);
    let load = h.session.media.file_loader.take().unwrap();
    h.session.media.reduced_loader = None;
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = reads.clone();
    h.session.media.file_loader = Some(Arc::new(move |path, edge, raw| {
        // the profile comes during the first read; the folder is looked at once a second
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            std::fs::write(dir.join("profiles/new.json"), "{}").map_err(|e| e.to_string())?;
            std::thread::sleep(Duration::from_millis(1300));
        }
        load(path, edge, raw)
    }));

    let (requests, from) = std::sync::mpsc::channel();
    let (to, replies) = std::sync::mpsc::channel();
    let client = std::thread::spawn(move || {
        requests.send(run(1, "library.buildPreviews", &json!({"ids": raw, "edge": 256}))).unwrap();
        let _ = reply(&replies);
        let until = Instant::now() + WAIT;
        while reads.load(Ordering::SeqCst) < 2 {
            assert!(Instant::now() < until, "the build that follows started without another request");
            std::thread::sleep(Duration::from_millis(10));
        }
        loop {
            requests.send(run(2, "library.previewProgress", &json!({}))).unwrap();
            let progress = reply(&replies);
            if progress["running"] == false {
                return progress;
            }
            assert!(Instant::now() < until, "{progress}");
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    let requests = Requests { from, left: Vec::new() };
    Server::new(Box::new(h)).serve(BufReader::new(requests), Replies(to)).unwrap();
    let last = client.join().unwrap();
    assert_eq!((&last["done"], &last["again"], &last["failed"]), (&json!(1), &json!(0), &json!(0)), "{last}");
}
