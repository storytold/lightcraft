//! Immich import: server configuration (the key is never echoed), paged browse and a
//! download-then-import round against a local mock Immich server (`std::net`; never the internet).

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::Session;

struct Reply {
    status: u16,
    ctype: &'static str,
    body: Vec<u8>,
}

fn reply_json(status: u16, body: &str) -> Reply {
    Reply { status, ctype: "application/json", body: body.as_bytes().to_vec() }
}

fn reply_bytes(status: u16, ctype: &'static str, body: Vec<u8>) -> Reply {
    Reply { status, ctype, body }
}

struct Captured {
    method: String,
    path: String,
    body: Vec<u8>,
}

struct MockServer {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl MockServer {
    fn join(mut self) -> std::thread::Result<()> {
        self.stop.store(true, Ordering::Relaxed);
        self.handle.take().unwrap().join()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Serve `replies`, one per connection, capturing each request. Joining or dropping the server
/// stops it; if any expected requests never arrived, the join reports the missing count.
fn start(replies: Vec<Reply>) -> (String, Arc<Mutex<Vec<Captured>>>, MockServer) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{listener_addr}", listener_addr = listener.local_addr().unwrap());
    let total = replies.len();
    let queue = Arc::new(Mutex::new(VecDeque::from(replies)));
    let seen: Arc<Mutex<Vec<Captured>>> = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let (q, s, done_stop) = (queue.clone(), seen.clone(), stop.clone());
    let handle = std::thread::spawn(move || {
        let mut done = 0;
        while done < total {
            if done_stop.load(Ordering::Relaxed) {
                break;
            }
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // macOS accepts the listener's O_NONBLOCK mode onto the connection. Restore
                    // blocking I/O for the request, with finite timeouts so a stalled client
                    // cannot hang the mock or its drop.
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
                    stream.set_write_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
                    if let Some(c) = read_request(&mut stream) {
                        // captured before the reply is written: the client cannot finish the call
                        // before the capture is visible to the test (a large body may block the write)
                        s.lock().unwrap_or_else(|e| e.into_inner()).push(c);
                        if let Some(r) = q.lock().unwrap_or_else(|e| e.into_inner()).pop_front() {
                            write_reply(&mut stream, &r);
                        }
                    }
                    done += 1;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Err(_) => break,
            }
        }
        assert_eq!(done, total, "expected {total} requests, observed {done}");
    });
    (base, seen, MockServer { stop, handle: Some(handle) })
}

/// Serve replies by request path, in whatever order the client asks, for at most `max`
/// connections. For flows whose request order is not the contract (the import preflight may
/// look up every asset before downloading any). `join`/drop stops it early; the test asserts
/// which requests arrived.
fn start_routes(max: usize, route: impl Fn(&str) -> Option<Reply> + Send + Sync + 'static) -> (String, Arc<Mutex<Vec<Captured>>>, MockServer) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<Captured>>> = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let (s, done_stop) = (seen.clone(), stop.clone());
    let handle = std::thread::spawn(move || {
        let mut done = 0;
        while done < max {
            if done_stop.load(Ordering::Relaxed) {
                break;
            }
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // macOS accepts the listener's O_NONBLOCK mode onto the connection. Restore
                    // blocking I/O for the request, with finite timeouts so a stalled client
                    // cannot hang the mock or its drop.
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
                    stream.set_write_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
                    if let Some(c) = read_request(&mut stream) {
                        let path = c.path.clone();
                        s.lock().unwrap_or_else(|e| e.into_inner()).push(c);
                        if let Some(r) = route(&path) {
                            write_reply(&mut stream, &r);
                        }
                    }
                    done += 1;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Err(_) => break,
            }
        }
    });
    (base, seen, MockServer { stop, handle: Some(handle) })
}

fn read_request(stream: &mut TcpStream) -> Option<Captured> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > 64 * 1024 {
            return None;
        }
    }
    let head_len = buf.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    let head = String::from_utf8_lossy(&buf[..head_len]).into_owned();
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or_default().split_whitespace();
    let method = first.next().unwrap_or_default().to_string();
    let path = first.next().unwrap_or_default().to_string();
    let declared = head
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = buf[head_len..].to_vec();
    while body.len() < declared {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Some(Captured { method, path, body })
}

fn write_reply(stream: &mut TcpStream, r: &Reply) {
    let head = format!("HTTP/1.1 {} X\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", r.status, r.ctype, r.body.len());
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&r.body);
    let _ = stream.flush();
}

fn take(seen: &Arc<Mutex<Vec<Captured>>>) -> Vec<Captured> {
    std::mem::take(&mut *seen.lock().unwrap_or_else(|e| e.into_inner()))
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-immich-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A small procedural PNG (distinct per seed), as the import pipeline expects to receive.
fn png(seed: u8) -> Vec<u8> {
    let (w, h) = (48usize, 32usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 5) as u8, (i / w * 7) as u8, seed, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap()
}

fn add_server(s: &mut Session, base: &str) {
    s.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "k", "name": "Home"}})).unwrap();
}

#[test]
fn the_mock_captures_a_request_before_a_slow_response_can_block() {
    // A client that never reads the body fills the server's send buffer: the reply write blocks.
    // The capture must already be visible, because the real client can return as soon as it has
    // the reply while a test immediately asserts on the captured request.
    let (base, seen, h) = start(vec![reply_bytes(200, "application/octet-stream", vec![b'x'; 8 * 1024 * 1024])]);
    let addr = base.strip_prefix("http://").unwrap();
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.write_all(b"GET /api/slow HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while seen.lock().unwrap_or_else(|e| e.into_inner()).is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(seen.lock().unwrap_or_else(|e| e.into_inner()).len(), 1, "the request was captured before the reply");
    drop(stream);
    h.join().unwrap();
}

#[test]
fn the_mock_reports_a_missing_request_instead_of_waiting_for_it() {
    let (_base, _seen, server) = start(vec![reply_json(200, "{}"), reply_json(200, "{}")]);
    let panic = server.join().expect_err("a missing request must fail the join");
    let message = panic.downcast_ref::<String>().map(String::as_str).or_else(|| panic.downcast_ref::<&str>().copied()).unwrap_or_default();
    assert!(message.contains("expected 2 requests, observed 0"), "{message}");
}

#[test]
fn servers_are_configured_without_ever_echoing_the_key() {
    let lib = temp_dir("srv");
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    let r = s.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:9", "apiKey": "s3cr3t", "name": "Home"}})).unwrap();
    assert_eq!(r["servers"][0]["name"], "Home", "{r}");
    assert_eq!(r["servers"][0]["insecure"], true, "http shows as not encrypted");
    assert!(!r.to_string().contains("s3cr3t"), "{r}");
    // the key lands in the per-user settings file (scratch path here), never in the library
    let store = std::fs::read_to_string(lib.join("immich.json")).unwrap();
    assert!(store.contains("s3cr3t"), "stored in the settings file (plaintext in v1, labelled so)");
    assert!(
        !std::fs::read_to_string(lib.join("prefs.json")).unwrap_or_default().contains("s3cr3t"),
        "the library's prefs.json must not carry the key"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(lib.join("immich.json")).unwrap().permissions().mode() & 0o777, 0o600, "private by creation");
    }
    // re-adding the same url replaces the entry (fixing a key shouldn't pile up servers)
    let r = s.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:9", "apiKey": "new", "name": "Home"}})).unwrap();
    assert_eq!(r["servers"].as_array().map(Vec::len), Some(1), "{r}");
    let r = s.execute("immich.servers", &json!({"remove": {"name": "home"}})).unwrap();
    assert_eq!(r["servers"].as_array().map(Vec::len), Some(0), "{r}");
    let e = s.execute("immich.browse", &json!({"server": "Nope"})).unwrap_err().to_string();
    assert!(e.contains("no Immich server"), "{e}");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn combined_server_changes_are_saved_once_and_fail_together() {
    let lib = temp_dir("serveratomic");
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    s.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:9", "apiKey": "k", "name": "Home"}})).unwrap();
    let before = std::fs::read_to_string(lib.join("immich.json")).unwrap();
    let e = s
        .execute(
            "immich.servers",
            &json!({
                "add": {"url": "http://127.0.0.1:10", "apiKey": "k2", "name": "Work"},
                "remove": {"name": "does-not-exist"}
            }),
        )
        .unwrap_err()
        .to_string();
    assert!(e.contains("no Immich server"), "{e}");
    assert_eq!(s.immich_servers.len(), 1, "the failed removal also rolls back the add");
    assert_eq!(s.immich_servers[0].name, "Home");
    assert_eq!(std::fs::read_to_string(lib.join("immich.json")).unwrap(), before, "the file is unchanged");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn a_passing_test_marks_the_server_verified_and_readding_resets_it() {
    let lib = temp_dir("verifymark");
    let (base, _seen, _h) = start(vec![
        reply_json(200, r#"{"res":"pong"}"#),
        reply_json(200, r#"{"major":1,"minor":135,"patch":3}"#),
        reply_json(200, "[]"), // albums: the authenticated call a passing test requires
        // a bad-key round: ping/version pass (public endpoints), the album list answers 401
        reply_json(200, r#"{"res":"pong"}"#),
        reply_json(200, r#"{"major":1,"minor":135,"patch":3}"#),
        reply_json(401, r#"{"message":"Invalid API key"}"#),
    ]);
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    add_server(&mut s, &base);
    assert!(!s.immich_servers[0].verified, "a fresh server is not verified");
    let r = s.execute("immich.test", &json!({})).unwrap();
    assert_eq!(r["version"], "1.135.3", "{r}");
    assert!(s.immich_servers[0].verified, "a passing test verifies the server");
    assert!(std::fs::read_to_string(lib.join("immich.json")).unwrap().contains("\"verified\": true"), "the flag is persisted");
    // re-adding the same url replaces the entry — a changed key or URL needs a new test
    let r = s.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "k2", "name": "Home"}})).unwrap();
    assert_eq!(r["servers"].as_array().map(Vec::len), Some(1), "{r}");
    assert!(!s.immich_servers[0].verified, "a re-added server starts unverified");
    // ping and version are public on Immich: a test has to prove the key itself (the album
    // list must answer) — a rejected key must not mark a server ready
    let e = s.execute("immich.test", &json!({})).unwrap_err().to_string();
    assert!(e.contains("rejected the API key"), "{e}");
    assert!(!s.immich_servers[0].verified, "a failing test does not verify");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn verify_records_a_passed_test_without_touching_the_network() {
    // nothing listens on port 9 — `verify` only records a result, it must not dial anything
    let mut s = Session::new().with_fs();
    s.immich_store = Some(temp_dir("verify").join("immich.json"));
    add_server(&mut s, "http://127.0.0.1:9");
    let r = s.execute("immich.verify", &json!({"server": "Home"})).unwrap();
    assert_eq!(r["servers"][0]["verified"], true, "{r}");
    assert!(s.immich_servers[0].verified);
    let e = s.execute("immich.verify", &json!({"server": "Nope"})).unwrap_err().to_string();
    assert!(e.contains("unknown Immich server"), "{e}");
    let e = s.execute("immich.verify", &json!({})).unwrap_err().to_string();
    assert!(e.contains("`server`"), "{e}");
}

#[test]
fn adding_two_servers_with_one_name_is_refused() {
    // no server is dialled: immich.servers {add} touches only the local settings file
    let lib = temp_dir("namecollide");
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    let url1 = "http://127.0.0.1:9";
    let url2 = "http://127.0.0.1:10";
    s.execute("immich.servers", &json!({"add": {"url": url1, "apiKey": "k", "name": "Both"}})).unwrap();
    // a different URL may not take a name another server already has
    let e = s.execute("immich.servers", &json!({"add": {"url": url2, "apiKey": "k", "name": "Both"}})).unwrap_err().to_string();
    assert!(e.contains("already exists"), "{e}");
    assert_eq!(s.immich_servers.len(), 1);
    // …and a replacement of url1 may not take a name url2 holds (one host, several prefixes)
    s.execute("immich.servers", &json!({"add": {"url": url2, "apiKey": "k", "name": "Other"}})).unwrap();
    let e = s.execute("immich.servers", &json!({"add": {"url": url1, "apiKey": "k", "name": "Other"}})).unwrap_err().to_string();
    assert!(e.contains("already exists"), "{e}");
    // a rename to a free name still replaces by URL (a changed key needs its test again)
    let r = s.execute("immich.servers", &json!({"add": {"url": url1, "apiKey": "k", "name": "Cam"}})).unwrap();
    assert_eq!(r["servers"].as_array().map(Vec::len), Some(2), "{r}");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn a_session_without_a_library_loads_the_saved_servers() {
    let dir = temp_dir("nolibload");
    let store = dir.join("immich.json");
    let mut writer = Session::new().with_fs();
    writer.immich_store = Some(store.clone());
    writer.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:9", "apiKey": "secret", "name": "Home"}})).unwrap();

    let mut s = Session::new().with_fs();
    s.immich_store = Some(store);
    assert!(s.immich_servers.is_empty(), "a new session starts empty");
    s.load_immich();
    let listed = s.execute("immich.servers", &json!({})).unwrap();
    assert_eq!(listed["servers"][0]["name"], "Home", "{listed}");
    assert_eq!(s.immich_servers[0].api_key, "secret", "the key is loaded for requests");
    assert!(listed["servers"][0].get("apiKey").is_none(), "the key is never echoed: {listed}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn browse_resolves_the_album_by_name_and_maps_the_page() {
    let (base, seen, h) = start(vec![
        reply_json(200, r#"[{"id":"al1","albumName":"Trip","assetCount":2}]"#),
        reply_json(
            200,
            r#"{"assets":{"total":1,"count":1,"items":[{"id":"a1","checksum":"cafe","originalFileName":"IMG_1.JPG","fileCreatedAt":"2026-01-02T03:04:05.000Z","isFavorite":true,"rating":4,"other":1}],"nextPage":null}}"#,
        ),
    ]);
    let mut s = Session::new().with_fs();
    s.immich_store = Some(temp_dir("browse").join("immich.json"));
    add_server(&mut s, &base);
    let r = s.execute("immich.browse", &json!({"server": "Home", "album": "trip", "isFavorite": true, "rating": 4, "pageSize": 1})).unwrap();
    let got = take(&seen);
    h.join().unwrap();
    assert_eq!(r["assets"][0]["id"], "a1", "{r}");
    assert_eq!(r["assets"][0]["fileName"], "IMG_1.JPG", "{r}");
    assert_eq!(r["assets"][0]["rating"], 4, "{r}");
    assert_eq!(r["maybeMore"], true, "a full page means another one may exist");
    assert_eq!(got.first().map(|c| (c.method.as_str(), c.path.as_str())), Some(("GET", "/api/albums")));
    let search = got.iter().find(|c| c.path == "/api/search/metadata").expect("a search ran");
    let sent: Value = serde_json::from_slice(&search.body).unwrap();
    assert!(sent.get("query").is_none(), "the search DTO is the body itself: {sent}");
    assert_eq!(sent["albumIds"][0], "al1");
    assert_eq!(sent["isFavorite"], true);
    assert_eq!(sent["rating"], 4);
    assert_eq!(sent["size"], 1);
}

#[test]
fn import_downloads_then_runs_the_library_import_pipeline() {
    let lib = temp_dir("imp");
    let (base, seen, h) = start(vec![
        reply_json(200, r#"{"id":"a1","checksum":"c1","originalFileName":"IMG_1.JPG"}"#),
        reply_json(200, r#"{"id":"a2","checksum":"c2","originalFileName":"sub/IMG 2.JPG"}"#),
        reply_bytes(200, "image/png", png(1)),
        reply_bytes(200, "image/png", png(2)),
    ]);
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    add_server(&mut s, &base);
    let r = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1", "a2"]})).unwrap();
    let got = take(&seen);
    h.join().unwrap();
    assert_eq!(r["report"]["imported"].as_array().map(Vec::len), Some(2), "{r}");
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(0), "{r}");
    assert_eq!(s.catalog.len(), 2);
    // the originals landed inside the library (copy mode is the default)…
    let originals = lib.join("Originals");
    let paths: Vec<String> = s
        .catalog
        .photos()
        .map(|ph| match &ph.source {
            lightcraft_catalog::Source::File { path } => path.clone(),
            _ => String::from("<not a file>"),
        })
        .collect();
    for p in &paths {
        assert!(std::path::Path::new(p).starts_with(&originals) && std::path::Path::new(p).exists(), "{p} outside {originals:?} or missing");
    }
    // …and nothing of the import was left lying around in the library itself
    let stray = std::fs::read_dir(&lib)
        .map(|rd| rd.filter_map(Result::ok).filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("jpg"))).count())
        .unwrap_or(0);
    assert_eq!(stray, 0, "no stray downloads in the library folder");
    // one undo step for the whole import, like any other import
    s.execute("edit.undo", &Value::Null).unwrap();
    assert_eq!(s.catalog.len(), 0);
    // every id's metadata is read before any original downloads, by its own path
    let paths: Vec<&str> = got.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(paths, vec!["/api/assets/a1", "/api/assets/a2", "/api/assets/a1/original", "/api/assets/a2/original"]);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn a_background_import_registers_an_activity_row_and_releases_it() {
    // the dialog's path runs as one activity-stack task (docs/background-tasks.md): a row while
    // it runs, cancellable through the stack, gone once the run ends
    let lib = temp_dir("impact");
    let (base, _seen, h) =
        start(vec![reply_json(200, r#"{"id":"a1","checksum":"c1","originalFileName":"ACT_1.JPG"}"#), reply_bytes(200, "image/png", png(5))]);
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    add_server(&mut s, &base);
    let r = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": true})).unwrap();
    assert_eq!(r["importing"], 1, "{r}");
    let job_id = r["jobId"].as_u64().unwrap_or_else(|| panic!("the background response names its job: {r}"));
    assert_eq!(s.immich_import.as_ref().map(|j| j.id), Some(job_id), "the id is the job's stable identity");
    let rows: Vec<_> = s.activity.list().into_iter().filter(|t| t.kind == "import").collect();
    assert_eq!(rows.len(), 1, "one activity row while the import runs: {:?}", s.activity.list());
    assert_eq!(rows[0].label, "Importing from Photo Server");
    assert_eq!(rows[0].unit, crate::activity::Unit::Bytes);
    // this fixture's server omits EXIF, so the whole-run total is indeterminate
    assert_eq!(rows[0].total, 0);
    assert!(rows[0].cancellable, "the row can be cancelled (its ✕ sets the client's flag)");
    // poll the run to completion, then the row must be gone
    for _ in 0..1000 {
        s.poll_immich_import();
        if s.immich_import.as_ref().is_some_and(|j| j.finished.is_some()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(s.immich_import.as_ref().is_some_and(|j| j.finished.is_some()), "the import finished");
    assert_eq!(s.immich_import.as_ref().map(|j| j.id), Some(job_id), "finish drops the activity row, not the job's identity");
    assert!(!s.activity.list().iter().any(|t| t.kind == "import"), "the row is released at the end: {:?}", s.activity.list());
    assert_eq!(s.catalog.len(), 1);
    h.join().unwrap();
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn an_import_rejects_non_images_before_any_download() {
    let lib = temp_dir("imgonly");
    let image = png(11);
    let movie = b"not really a movie".to_vec();
    let (base, seen, h) = start_routes(8, {
        let image = image.clone();
        let movie = movie.clone();
        move |path| match path {
            "/api/assets/a1" => Some(reply_json(
                200,
                r#"{"id":"a1","checksum":"c1","originalFileName":"IMG_1.JPG","type":"IMAGE","exifInfo":{"fileSizeInByte":123}}"#,
            )),
            "/api/assets/v1" => {
                Some(reply_json(200, r#"{"id":"v1","checksum":"c2","originalFileName":"MOV.MP4","type":"VIDEO","exifInfo":{"fileSizeInByte":18}}"#))
            }
            "/api/assets/a1/original" => Some(reply_bytes(200, "image/png", image.clone())),
            "/api/assets/v1/original" => Some(reply_bytes(200, "video/mp4", movie.clone())),
            _ => None,
        }
    });
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    add_server(&mut s, &base);
    let r = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1", "v1"]})).unwrap();
    let got = take(&seen);
    h.join().unwrap();
    assert_eq!(r["report"]["imported"].as_array().map(Vec::len), Some(1), "{r}");
    let failed = r["failed"].as_array().cloned().unwrap_or_default();
    assert_eq!(failed.len(), 1, "{r}");
    assert_eq!(failed[0]["id"], "v1", "{r}");
    assert!(failed[0]["error"].as_str().is_some_and(|e| e.contains("image")), "{r}");
    let paths: Vec<&str> = got.iter().map(|c| c.path.as_str()).collect();
    assert!(paths.contains(&"/api/assets/v1"), "the movie's metadata is checked: {paths:?}");
    assert!(!paths.contains(&"/api/assets/v1/original"), "a non-image is never downloaded: {paths:?}");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn browse_admits_only_images() {
    let (base, seen, h) = start(vec![reply_json(
        200,
        r#"{"assets":{"total":2,"count":2,"items":[{"id":"a1","checksum":"c1","originalFileName":"IMG.JPG","type":"IMAGE"},{"id":"v1","checksum":"c2","originalFileName":"MOV.MP4","type":"VIDEO"}],"nextPage":null}}"#,
    )]);
    let mut s = Session::new().with_fs();
    s.immich_store = Some(temp_dir("browseimg").join("immich.json"));
    add_server(&mut s, &base);
    let r = s.execute("immich.browse", &json!({"server": "Home"})).unwrap();
    let got = take(&seen);
    h.join().unwrap();
    let ids: Vec<&str> = r["assets"].as_array().into_iter().flatten().filter_map(|a| a["id"].as_str()).collect();
    assert_eq!(ids, vec!["a1"], "{r}");
    let sent: Value = serde_json::from_slice(&got[0].body).unwrap();
    assert_eq!(sent["type"], "IMAGE", "{sent}");
    assert_eq!(sent["withExif"], true, "{sent}");
}

#[test]
fn a_background_import_reports_whole_run_bytes() {
    use std::time::Duration;
    let lib = temp_dir("impbytes");
    let payload = png(3);
    let size = payload.len() as u64;
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let route_release = release_rx.clone();
    let (base, _seen, h) = start_routes(8, {
        let payload = payload.clone();
        move |path| match path {
            "/api/assets/a1" => Some(reply_json(
                200,
                &format!(r#"{{"id":"a1","checksum":"c1","originalFileName":"IMG_1.JPG","type":"IMAGE","exifInfo":{{"fileSizeInByte":{size}}}}}"#),
            )),
            "/api/assets/a1/original" => {
                let _ = route_release.lock().unwrap_or_else(|e| e.into_inner()).recv_timeout(Duration::from_secs(20));
                Some(reply_bytes(200, "image/png", payload.clone()))
            }
            _ => None,
        }
    });
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    add_server(&mut s, &base);
    let r = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": true})).unwrap();
    assert_eq!(r["importing"], 1, "{r}");
    let mut planned = false;
    for _ in 0..200 {
        s.poll_immich_import();
        if let Some(row) = s.activity.list().into_iter().find(|t| t.kind == "import")
            && row.unit == crate::activity::Unit::Bytes
            && row.total == size
        {
            planned = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = release_tx.send(());
    assert!(planned, "the row plans the whole run in bytes: {:?}", s.activity.list());
    for _ in 0..1000 {
        s.poll_immich_import();
        if s.immich_import.as_ref().is_some_and(|j| j.finished.is_some()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(s.immich_import.as_ref().is_some_and(|j| j.finished.is_some()), "the import finished");
    h.join().unwrap();
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn a_background_import_with_an_unknown_size_keeps_the_byte_total_indeterminate() {
    use std::time::Duration;
    let lib = temp_dir("impbytesunknown");
    let payload = png(4);
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let route_release = release_rx.clone();
    let (base, seen, h) = start_routes(8, {
        let payload = payload.clone();
        move |path| match path {
            "/api/assets/a1" => Some(reply_json(
                200,
                &format!(
                    r#"{{"id":"a1","checksum":"c1","originalFileName":"IMG_1.JPG","type":"IMAGE","exifInfo":{{"fileSizeInByte":{}}}}}"#,
                    payload.len()
                ),
            )),
            // an older server (or one with no EXIF) does not say how big the file is
            "/api/assets/a2" => Some(reply_json(200, r#"{"id":"a2","checksum":"c2","originalFileName":"IMG_2.JPG","type":"IMAGE"}"#)),
            "/api/assets/a1/original" | "/api/assets/a2/original" => {
                let _ = route_release.lock().unwrap_or_else(|e| e.into_inner()).recv_timeout(Duration::from_secs(20));
                Some(reply_bytes(200, "image/png", payload.clone()))
            }
            _ => None,
        }
    });
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    add_server(&mut s, &base);
    let r = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1", "a2"], "background": true})).unwrap();
    assert_eq!(r["importing"], 2, "{r}");
    let mut downloading = false;
    for _ in 0..200 {
        s.poll_immich_import();
        let started = {
            let paths = seen.lock().unwrap_or_else(|e| e.into_inner());
            paths.iter().any(|c| c.path == "/api/assets/a1/original")
        };
        if started {
            downloading = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(downloading, "the first original was requested");
    s.poll_immich_import();
    let row = s.activity.list().into_iter().find(|t| t.kind == "import").expect("the import's activity row");
    let _ = release_tx.send(());
    let _ = release_tx.send(());
    assert_eq!(row.unit, crate::activity::Unit::Bytes, "the row is byte-based: {row:?}");
    assert_eq!(row.total, 0, "one unknown size makes the whole-run total indeterminate: {row:?}");
    for _ in 0..1000 {
        s.poll_immich_import();
        if s.immich_import.as_ref().is_some_and(|j| j.finished.is_some()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(s.immich_import.as_ref().is_some_and(|j| j.finished.is_some()), "the import finished");
    h.join().unwrap();
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn cancelling_the_activity_row_stops_the_downloads_and_keeps_the_finished_ones() {
    let lib = temp_dir("rowcancel");
    let (first, second) = (png(41), png(42));
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let gate = Mutex::new((entered_tx, release_rx));
    let (base, seen, h) = start_routes(6, move |path| {
        if let Some(id) = path.strip_prefix("/api/assets/").filter(|id| !id.contains('/')) {
            return Some(reply_json(200, &format!(r#"{{"id":"{id}","checksum":"{id}","originalFileName":"{id}.png","type":"IMAGE"}}"#)));
        }
        match path {
            "/api/assets/a1/original" => Some(reply_bytes(200, "image/png", first.clone())),
            "/api/assets/a2/original" => {
                // hold the second transfer until the run has been cancelled
                let gate = gate.lock().unwrap_or_else(|e| e.into_inner());
                let _ = gate.0.send(());
                let _ = gate.1.recv_timeout(std::time::Duration::from_secs(10));
                Some(reply_bytes(200, "image/png", second.clone()))
            }
            _ => None,
        }
    });
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    add_server(&mut s, &base);
    s.execute("immich.import", &json!({"server": "Home", "ids": ["a1", "a2", "a3"], "background": true})).unwrap();
    entered_rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the second download started");
    let row = s.activity.list().into_iter().find(|t| t.kind == "import").expect("the run's activity row");
    s.execute("activity.cancel", &json!({"id": row.id})).unwrap();
    s.poll_immich_import();
    assert!(s.immich_import.as_ref().is_some_and(|j| j.cancelled), "the job knows it is stopping");
    release_tx.send(()).unwrap();
    let finished = wait_for_import(&mut s);
    assert_eq!(finished["report"]["imported"].as_array().map(Vec::len), Some(1), "the finished download joined: {finished}");
    assert_eq!(s.catalog.len(), 1);
    assert!(!s.activity.list().iter().any(|t| t.kind == "import"), "the row is released: {:?}", s.activity.list());
    let paths: Vec<String> = take(&seen).into_iter().map(|c| c.path).collect();
    assert!(!paths.iter().any(|p| p == "/api/assets/a3/original"), "no new transfer started: {paths:?}");
    h.join().unwrap();
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn a_cancelled_run_still_imports_what_was_downloaded() {
    // Cancel's promise ("the finished downloads still join") holds against the commit half too:
    // the commit worker runs with its own flag, so a cancel that lands while the downloaded
    // files are being prepared keeps them on their way into the library.
    let lib = temp_dir("impcancel");
    let (base, _seen, h) =
        start(vec![reply_json(200, r#"{"id":"a1","checksum":"c1","originalFileName":"CANCEL_ME_1.JPG"}"#), reply_bytes(200, "image/png", png(6))]);
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    add_server(&mut s, &base);
    // Hold the commit worker inside its probe until after the cancel. The ordinary probe runs
    // once released, so the test observes a cancel during preparation, not a finished race.
    let probe = s.media.file_probe.clone().expect("the native file probe");
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    let gated = std::sync::atomic::AtomicBool::new(false);
    s.media.file_probe = Some(std::sync::Arc::new(move |path: &str| {
        if path.contains("CANCEL_ME_1.JPG") && !gated.swap(true, std::sync::atomic::Ordering::Relaxed) {
            let _ = entered_tx.send(());
            let _ = release_rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
        }
        probe(path)
    }));
    let r = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": true})).unwrap();
    assert_eq!(r["importing"], 1, "{r}");
    // Poll the download half while the gate holds the commit worker inside its probe.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut entered = false;
    while std::time::Instant::now() < deadline {
        s.poll_immich_import();
        if entered_rx.try_recv().is_ok() {
            entered = true;
            break;
        }
        std::thread::yield_now();
    }
    assert!(entered, "the commit worker reached its probe");
    assert!(s.immich_import.as_ref().is_some_and(|j| j.commit_parts().is_ok()), "the commit worker is running");
    s.cancel_immich_import();
    assert!(s.immich_import.as_ref().is_some_and(|j| j.cancelled), "the run observes the cancel");
    release_tx.send(()).unwrap();
    let finished = wait_for_import(&mut s);
    assert_eq!(s.catalog.len(), 1, "the downloaded file joined despite the cancel: {finished}");
    assert_eq!(s.immich_import.as_ref().and_then(|j| j.finished.as_ref()).and_then(|f| f.get("error")), None, "{finished}");
    h.join().unwrap();
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn restoring_a_trashed_immich_photo_keeps_a_library_copy_when_its_original_is_gone() {
    // The download is staged in temp, so restoring a trashed content match must not relink the
    // photo to that path: both import paths remove staging as soon as the import ends.
    for background in [false, true] {
        let lib = temp_dir(if background { "imprestore-bg" } else { "imprestore-sync" });
        let src = temp_dir(if background { "imprestore-bg-src" } else { "imprestore-sync-src" });
        let bytes = png(31);
        let original = src.join("IMG_RESTORE.png");
        std::fs::write(&original, &bytes).unwrap();
        let mut s = Session::new().with_fs();
        s.immich_store = Some(lib.join("immich.json"));
        s.open_library(&lib, false).unwrap();
        let imported = s.execute("library.import", &json!({"paths": [original.to_string_lossy()]})).unwrap();
        let id = imported["imported"][0].as_u64().unwrap();
        s.execute("photo.delete", &json!({"ids": [id]})).unwrap();
        std::fs::remove_file(&original).unwrap();
        assert!(!original.exists(), "the trashed photo's original is gone");

        let (base, _seen, h) = start(vec![
            reply_json(200, r#"{"id":"a1","checksum":"c1","originalFileName":"IMG_RESTORE.png"}"#),
            reply_bytes(200, "image/png", bytes.clone()),
        ]);
        add_server(&mut s, &base);
        let r = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": background})).unwrap();
        let report = if background {
            assert_eq!(r["importing"], 1, "{r}");
            wait_for_import(&mut s)["report"].clone()
        } else {
            r["report"].clone()
        };
        assert_eq!(report["restored"], json!([id]), "{report}");
        let photo = s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap();
        assert!(!photo.deleted, "the photo is restored");
        let lightcraft_catalog::Source::File { path } = &photo.source else {
            panic!("restored photo has no file: {photo:?}");
        };
        let path = std::path::PathBuf::from(path);
        assert!(path.starts_with(lib.join("Originals")), "relinked outside the library: {}", path.display());
        assert!(path.is_file(), "the relinked library copy exists: {}", path.display());
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "the durable copy holds the downloaded bytes");
        h.join().unwrap();
        let _ = std::fs::remove_dir_all(&lib);
        let _ = std::fs::remove_dir_all(&src);
    }
}

#[test]
fn restoring_a_missing_original_from_two_identical_assets_restores_once_to_a_library_copy() {
    // Both downloads have the same bytes. The first makes the durable copy; the second must stay
    // a duplicate instead of relinking the record to its staging path.
    for background in [false, true] {
        let lib = temp_dir(if background { "imprestore-twice-bg" } else { "imprestore-twice-sync" });
        let src = temp_dir(if background { "imprestore-twice-bg-src" } else { "imprestore-twice-sync-src" });
        let bytes = png(32);
        let original = src.join("IMG_TWICE.png");
        std::fs::write(&original, &bytes).unwrap();
        let mut s = Session::new().with_fs();
        s.immich_store = Some(lib.join("immich.json"));
        s.open_library(&lib, false).unwrap();
        let imported = s.execute("library.import", &json!({"paths": [original.to_string_lossy()]})).unwrap();
        let id = imported["imported"][0].as_u64().unwrap();
        s.execute("photo.delete", &json!({"ids": [id]})).unwrap();
        std::fs::remove_file(&original).unwrap();

        let (base, _seen, h) = start(vec![
            reply_json(200, r#"{"id":"a1","checksum":"c1","originalFileName":"IMG_TWICE.png"}"#),
            reply_json(200, r#"{"id":"a2","checksum":"c2","originalFileName":"IMG_TWICE_COPY.png"}"#),
            reply_bytes(200, "image/png", bytes.clone()),
            reply_bytes(200, "image/png", bytes.clone()),
        ]);
        add_server(&mut s, &base);
        let r = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1", "a2"], "background": background})).unwrap();
        let staging = background.then(|| s.immich_import.as_ref().unwrap().staging().to_path_buf());
        let report = if background { wait_for_import(&mut s)["report"].clone() } else { r["report"].clone() };
        h.join().unwrap();

        assert_eq!(report["restored"], json!([id]), "{report}");
        assert_eq!(report["imported"], json!([]), "{report}");
        let photo = s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap();
        assert!(!photo.deleted);
        let lightcraft_catalog::Source::File { path } = &photo.source else { panic!("not a file") };
        let path = std::path::PathBuf::from(path);
        assert!(path.starts_with(lib.join("Originals")), "relinked outside the library: {}", path.display());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        if let Some(staging) = staging {
            assert!(!staging.exists(), "staging was not removed: {}", staging.display());
        }
        let _ = std::fs::remove_dir_all(&lib);
        let _ = std::fs::remove_dir_all(&src);
    }
}

#[test]
fn a_failed_restore_copy_does_not_restore_to_the_staging_path() {
    // A destination that cannot be created fails the durable copies. Neither download may then
    // restore the record to its staging file, which the import removes on the way out.
    for background in [false, true] {
        let lib = temp_dir(if background { "imprestore-copyfail-bg" } else { "imprestore-copyfail-sync" });
        let src = temp_dir(if background { "imprestore-copyfail-bg-src" } else { "imprestore-copyfail-sync-src" });
        let bytes = png(33);
        let original = src.join("IMG_COPYFAIL.png");
        std::fs::write(&original, &bytes).unwrap();
        let mut s = Session::new().with_fs();
        s.immich_store = Some(lib.join("immich.json"));
        s.open_library(&lib, false).unwrap();
        let imported = s.execute("library.import", &json!({"paths": [original.to_string_lossy()]})).unwrap();
        let id = imported["imported"][0].as_u64().unwrap();
        s.execute("photo.delete", &json!({"ids": [id]})).unwrap();
        std::fs::remove_file(&original).unwrap();
        let _ = std::fs::remove_dir_all(lib.join("Originals"));
        std::fs::write(lib.join("Originals"), b"not a folder").unwrap();

        let (base, _seen, h) = start(vec![
            reply_json(200, r#"{"id":"a1","checksum":"c1","originalFileName":"IMG_COPYFAIL.png"}"#),
            reply_json(200, r#"{"id":"a2","checksum":"c2","originalFileName":"IMG_COPYFAIL_COPY.png"}"#),
            reply_bytes(200, "image/png", bytes.clone()),
            reply_bytes(200, "image/png", bytes.clone()),
        ]);
        add_server(&mut s, &base);
        let r = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1", "a2"], "background": background})).unwrap();
        let staging = background.then(|| s.immich_import.as_ref().unwrap().staging().to_path_buf());
        let report = if background { wait_for_import(&mut s)["report"].clone() } else { r["report"].clone() };
        h.join().unwrap();

        assert!(report["restored"].as_array().is_none_or(Vec::is_empty), "no restore may point at staging: {report}");
        assert_eq!(report["failed"].as_array().map(Vec::len), Some(2), "both durable copies were attempted: {report}");
        let photo = s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap();
        assert!(photo.deleted, "a failed copy must leave the photo in Recently Deleted");
        if let Some(staging) = staging {
            assert!(!staging.exists(), "staging was not removed: {}", staging.display());
        }
        let _ = std::fs::remove_dir_all(&lib);
        let _ = std::fs::remove_dir_all(&src);
    }
}

/// Poll a background import until it lands, then hand back its `finished` value.
fn wait_for_import(s: &mut Session) -> Value {
    for _ in 0..1000 {
        s.poll_immich_import();
        if let Some(finished) = s.immich_import.as_ref().and_then(|j| j.finished.clone()) {
            return finished;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the import never finished");
}

#[test]
fn a_background_import_refuses_to_join_a_library_switched_under_it() {
    // photo ids belong to one library: a run started in library A must not commit into library
    // B, however the switch happened (the UI refuses; the engine makes sure on its own)
    let lib = temp_dir("impswitch");
    let lib2 = temp_dir("impswitch2");
    let (base, _seen, h) =
        start(vec![reply_json(200, r#"{"id":"a1","checksum":"c1","originalFileName":"SWITCH_ME_1.JPG"}"#), reply_bytes(200, "image/png", png(7))]);
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    add_server(&mut s, &base);
    let r = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": true})).unwrap();
    assert_eq!(r["importing"], 1, "{r}");
    // switch before polling the run in: the download may even be done by then — the run still
    // cannot commit
    s.open_library(&lib2, false).unwrap();
    let finished = wait_for_import(&mut s);
    assert!(finished["error"].as_str().is_some_and(|e| e.contains("the library was switched")), "{finished}");
    assert_eq!(s.catalog.len(), 0, "nothing joined the second library");
    h.join().unwrap();
    let _ = std::fs::remove_dir_all(&lib);
    let _ = std::fs::remove_dir_all(&lib2);
}

#[test]
fn a_background_import_joins_the_album_it_was_started_with() {
    let lib = temp_dir("impalbum");
    let (base, _seen, h) =
        start(vec![reply_json(200, r#"{"id":"a1","checksum":"c1","originalFileName":"ALBUM_ME_1.JPG"}"#), reply_bytes(200, "image/png", png(8))]);
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    add_server(&mut s, &base);
    let album = s.execute("album.create", &json!({"name": "Trip"})).unwrap();
    let album = album["id"].as_u64().unwrap();
    // a bad album id fails before anything downloads
    let e = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": true, "album": album + 1000})).unwrap_err().to_string();
    assert!(e.contains("album must be a regular album"), "{e}");
    let r = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": true, "album": album})).unwrap();
    assert_eq!(r["importing"], 1, "{r}");
    let finished = wait_for_import(&mut s);
    assert_eq!(finished["report"]["album"].as_u64(), Some(album), "{finished}");
    assert_eq!(finished["report"]["imported"].as_array().map(Vec::len), Some(1), "{finished}");
    h.join().unwrap();
    let _ = std::fs::remove_dir_all(&lib);
}

/// The background run stacks RAW+JPEG pairs as the preference says, like the synchronous one, in its one undo step.
#[test]
fn a_background_import_stacks_raw_jpeg_pairs() {
    let lib = temp_dir("imppairs");
    let (raw, jpg) = (lib.join("raw.bin"), lib.join("jpg.bin"));
    super::raw_jpeg::write_raw(&raw);
    super::raw_jpeg::write_jpeg(&jpg, 90);
    let (raw, jpg) = (std::fs::read(raw).unwrap(), std::fs::read(jpg).unwrap());
    let (base, _seen, _h) = start_routes(8, move |path| {
        let (id, name, bytes) = if path.contains("a1") { ("a1", "DSC_0001.DNG", &raw) } else { ("a2", "DSC_0001.JPG", &jpg) };
        Some(if path.contains("original") {
            reply_bytes(200, "application/octet-stream", bytes.clone())
        } else {
            reply_json(200, &json!({"id": id, "checksum": id, "originalFileName": name}).to_string())
        })
    });
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    add_server(&mut s, &base);
    s.execute("stack.keepRawJpegPairs", &json!({"on": true})).unwrap();
    let steps = s.undo.len();
    s.execute("immich.import", &json!({"server": "Home", "ids": ["a1", "a2"], "background": true})).unwrap();
    let finished = wait_for_import(&mut s);
    assert_eq!((finished["report"]["imported"].as_array().map(Vec::len), &finished["report"]["paired"]), (Some(2), &json!(1)), "{finished}");
    assert_eq!((s.catalog.stacks().count(), s.undo.len()), (1, steps + 1));
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn an_import_targets_the_regular_album_that_is_current_when_it_starts() {
    for background in [false, true] {
        let lib = temp_dir(if background { "impcurrentalbum-bg" } else { "impcurrentalbum-sync" });
        let (base, _seen, h) = start(vec![
            reply_json(200, r#"{"id":"a1","checksum":"c1","originalFileName":"CURRENT_ALBUM.png"}"#),
            reply_bytes(200, "image/png", png(10)),
        ]);
        let mut s = Session::new().with_fs();
        s.immich_store = Some(lib.join("immich.json"));
        s.open_library(&lib, false).unwrap();
        add_server(&mut s, &base);
        let album = s.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
        s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();

        let r = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": background})).unwrap();
        if background {
            // the target belongs to the run, not to whichever view is open when it lands
            s.execute("library.source", &json!({"kind": "all"})).unwrap();
        }
        let report = if background { wait_for_import(&mut s)["report"].clone() } else { r["report"].clone() };
        h.join().unwrap();

        assert_eq!(report["album"].as_u64(), Some(album), "{report}");
        let photo = report["imported"][0].as_u64().expect("the photo was imported");
        assert!(s.catalog.album(lightcraft_catalog::AlbumId(album)).unwrap().photos.contains(&lightcraft_catalog::PhotoId(photo)), "{report}");
        let _ = std::fs::remove_dir_all(&lib);
    }
}

#[test]
fn an_import_targets_the_browsed_folder_it_started_in() {
    for background in [false, true] {
        let lib = temp_dir(if background { "impcurrentfolder-bg-lib" } else { "impcurrentfolder-sync-lib" });
        let folder = temp_dir(if background { "impcurrentfolder-bg-src" } else { "impcurrentfolder-sync-src" });
        std::fs::create_dir_all(&folder).unwrap();
        let (base, _seen, h) = start(vec![
            reply_json(200, r#"{"id":"a1","checksum":"c1","originalFileName":"CURRENT_FOLDER.png"}"#),
            reply_bytes(200, "image/png", png(11)),
        ]);
        let mut s = Session::new().with_fs();
        s.immich_store = Some(lib.join("immich.json"));
        s.open_library(&lib, false).unwrap();
        add_server(&mut s, &base);
        s.execute("library.browse", &json!({"path": folder.to_string_lossy()})).unwrap();

        let r = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": background})).unwrap();
        if background {
            s.execute("library.source", &json!({"kind": "all"})).unwrap();
        }
        let report = if background { wait_for_import(&mut s)["report"].clone() } else { r["report"].clone() };
        h.join().unwrap();

        let photo = report["imported"][0].as_u64().expect("the photo was imported");
        match &s.catalog.photo(lightcraft_catalog::PhotoId(photo)).unwrap().source {
            lightcraft_catalog::Source::File { path } => {
                assert_eq!(std::path::Path::new(path), folder.join("CURRENT_FOLDER.png"), "{report}")
            }
            other => panic!("unexpected source: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&lib);
        let _ = std::fs::remove_dir_all(&folder);
    }
}

#[test]
fn an_import_targets_the_library_folder_it_started_in() {
    for background in [false, true] {
        let lib = temp_dir(if background { "implibfolder-bg-lib" } else { "implibfolder-sync-lib" });
        let folder = temp_dir(if background { "implibfolder-bg-dest" } else { "implibfolder-sync-dest" });
        let src = temp_dir(if background { "implibfolder-bg-src" } else { "implibfolder-sync-src" });
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("SEED.png"), png(3)).unwrap();
        let (base, _seen, h) = start(vec![
            reply_json(200, r#"{"id":"a1","checksum":"c1","originalFileName":"LIBRARY_FOLDER.png"}"#),
            reply_bytes(200, "image/png", png(12)),
        ]);
        let mut s = Session::new().with_fs();
        s.immich_store = Some(lib.join("immich.json"));
        s.open_library(&lib, false).unwrap();
        add_server(&mut s, &base);
        s.execute(
            "library.import",
            &json!({"paths": [src.join("SEED.png").to_string_lossy()], "mode": "copy", "destination": folder.to_string_lossy(), "organize": "flat"}),
        )
        .unwrap();
        s.execute("library.source", &json!({"kind": "libraryFolder", "path": folder.to_string_lossy()})).unwrap();

        let r = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": background})).unwrap();
        if background {
            s.execute("library.source", &json!({"kind": "all"})).unwrap();
        }
        let report = if background { wait_for_import(&mut s)["report"].clone() } else { r["report"].clone() };
        h.join().unwrap();

        let photo = report["imported"][0].as_u64().expect("the photo was imported");
        match &s.catalog.photo(lightcraft_catalog::PhotoId(photo)).unwrap().source {
            lightcraft_catalog::Source::File { path } => {
                let path = std::path::Path::new(path);
                assert!(path.starts_with(&folder), "the copy stayed in the library folder: {path:?}");
                assert!(!path.starts_with(lib.join("Originals")), "not the default destination: {path:?}");
            }
            other => panic!("unexpected source: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&lib);
        let _ = std::fs::remove_dir_all(&folder);
        let _ = std::fs::remove_dir_all(&src);
    }
}

#[test]
fn an_explicit_destination_imports_without_an_open_library() {
    for background in [false, true] {
        let root = temp_dir(if background { "impnolib-bg" } else { "impnolib-sync" });
        let dest = root.join("destination");
        std::fs::create_dir_all(&dest).unwrap();
        let name = format!("NO_LIBRARY_{}.png", background as u8);
        let (base, _seen, h) = start(vec![
            reply_json(200, &format!(r#"{{"id":"a1","checksum":"c1","originalFileName":"{name}","type":"IMAGE"}}"#)),
            reply_bytes(200, "image/png", png(21)),
        ]);
        let mut s = Session::new().with_fs();
        s.immich_store = Some(root.join("immich.json"));
        add_server(&mut s, &base);

        let response = s.execute(
            "immich.import",
            &json!({"server": "Home", "ids": ["a1"], "background": background, "destination": dest.to_string_lossy(), "organize": "flat"}),
        );
        assert!(response.is_ok(), "an explicit destination must not require an open library: {response:?}");
        let response = response.unwrap();
        let report = if background {
            assert_eq!(response["importing"], 1, "{response}");
            let finished = wait_for_import(&mut s);
            assert!(finished.get("error").is_none(), "{finished}");
            finished["report"].clone()
        } else {
            response["report"].clone()
        };

        assert_eq!(report["imported"].as_array().map(Vec::len), Some(1), "{report}");
        let photo = lightcraft_catalog::PhotoId(report["imported"][0].as_u64().expect("the imported id"));
        match &s.catalog.photo(photo).expect("the catalog record").source {
            lightcraft_catalog::Source::File { path } => {
                assert_eq!(std::path::Path::new(path), dest.join(&name), "{report}");
                assert!(std::path::Path::new(path).is_file(), "the imported file exists: {path}");
            }
            other => panic!("unexpected source: {other:?}"),
        }
        h.join().unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[test]
fn a_folder_template_the_library_import_refuses_is_refused_in_both_modes_before_any_download() {
    let root = temp_dir("imptemplate");
    let mut s = Session::new().with_fs();
    s.immich_store = Some(root.join("immich.json"));
    // nothing listens here: a run that got as far as a download would fail differently
    add_server(&mut s, "http://127.0.0.1:1");
    let template = "../{date:%Y}";
    let expected = crate::rename::folder_template_error(template).expect("the template is invalid");
    for background in [false, true] {
        let params = json!({"server": "Home", "ids": ["a1"], "background": background, "destination": root.to_string_lossy(), "organize": template});
        let err = s.execute("immich.import", &params).expect_err("the template is refused").to_string();
        assert!(err.contains(&expected), "background={background}: {err} vs {expected}");
        assert!(s.immich_import.is_none(), "nothing was started");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_import_destination_that_contains_temp_does_not_delete_the_imported_file() {
    for background in [false, true] {
        let lib = temp_dir(if background { "impdesttemp-bg-lib" } else { "impdesttemp-sync-lib" });
        let destination = std::env::temp_dir();
        let name = format!("LC_IMMICH_DEST_{}_{}.png", std::process::id(), background as u8);
        let expected = destination.join(&name);
        let _ = std::fs::remove_file(&expected);
        let (base, _seen, h) = start(vec![
            reply_json(200, &format!(r#"{{"id":"a1","checksum":"c1","originalFileName":"{name}","type":"IMAGE"}}"#)),
            reply_bytes(200, "image/png", png(22)),
        ]);
        let mut s = Session::new().with_fs();
        s.immich_store = Some(lib.join("immich.json"));
        s.open_library(&lib, false).unwrap();
        add_server(&mut s, &base);

        let response = s.execute(
            "immich.import",
            &json!({"server": "Home", "ids": ["a1"], "background": background, "destination": destination.to_string_lossy(), "organize": "flat"}),
        );
        assert!(response.is_ok(), "the import starts: {response:?}");
        let response = response.unwrap();
        let staging = if background {
            assert_eq!(response["importing"], 1, "{response}");
            Some(s.immich_import.as_ref().expect("the background job").staging().to_path_buf())
        } else {
            None
        };
        let finished = if background { wait_for_import(&mut s) } else { Value::Null };
        let report = if background { finished["report"].clone() } else { response["report"].clone() };
        h.join().unwrap();

        if let Some(staging) = staging {
            let (staging_key, destination_key) = (crate::import_move::compare_key(&staging), crate::import_move::compare_key(&destination));
            assert!(!staging_key.starts_with(&destination_key), "staging {staging:?} is outside the destination {destination:?}");
        }
        assert_eq!(report["imported"].as_array().map(Vec::len), Some(1), "{report}");
        let photo = lightcraft_catalog::PhotoId(report["imported"][0].as_u64().expect("the imported id"));
        match &s.catalog.photo(photo).expect("the catalog record").source {
            lightcraft_catalog::Source::File { path } => {
                assert_eq!(std::path::Path::new(path), expected, "the catalog keeps the durable destination, not staging: {report}");
                assert!(std::path::Path::new(path).is_file(), "the catalog path survives staging cleanup: {path}");
            }
            other => panic!("unexpected source: {other:?}"),
        }
        let _ = std::fs::remove_file(&expected);
        let _ = std::fs::remove_dir_all(&lib);
    }
}

#[test]
fn a_background_import_creates_and_joins_the_album_named_at_start() {
    let lib = temp_dir("impalbumname");
    let (base, _seen, h) =
        start(vec![reply_json(200, r#"{"id":"a1","checksum":"c1","originalFileName":"ALBUM_NAME_1.JPG"}"#), reply_bytes(200, "image/png", png(9))]);
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    add_server(&mut s, &base);
    let r = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": true, "albumName": "  Iceland  "})).unwrap();
    assert_eq!(r["importing"], 1, "{r}");
    let finished = wait_for_import(&mut s);
    let album = finished["report"]["album"].as_u64().expect("the named album was created");
    let photo = finished["report"]["imported"][0].as_u64().expect("the photo was imported");
    let album = s.catalog.album(lightcraft_catalog::AlbumId(album)).unwrap();
    assert_eq!(album.name, "Iceland", "the name is trimmed");
    assert_eq!(album.photos, vec![lightcraft_catalog::PhotoId(photo)], "the imported photo joined it");
    h.join().unwrap();
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn a_background_import_is_not_blocked_by_a_local_only_twin() {
    let lib = temp_dir("implocaltwin-lib");
    let src = temp_dir("implocaltwin-src");
    let bytes = png(9);
    let local_path = src.join("browsed.png");
    std::fs::write(&local_path, &bytes).unwrap();
    let (base, _seen, h) =
        start(vec![reply_json(200, r#"{"id":"a1","checksum":"c1","originalFileName":"LOCAL_TWIN.png"}"#), reply_bytes(200, "image/png", bytes)]);
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    let r = s.execute("library.import", &json!({"paths": [local_path.to_string_lossy()], "local": true})).unwrap();
    let local = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    let before = s.catalog.photo(local).unwrap().clone();
    assert!(before.local, "the twin is only browsed in Local");
    add_server(&mut s, &base);

    let r = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": true})).unwrap();
    assert_eq!(r["importing"], 1, "{r}");
    let finished = wait_for_import(&mut s);

    assert_eq!(finished["report"]["imported"].as_array().map(Vec::len), Some(1), "{finished}");
    assert_eq!(finished["report"]["duplicates"].as_array().map(Vec::len), Some(0), "{finished}");
    let imported = lightcraft_catalog::PhotoId(finished["report"]["imported"][0].as_u64().unwrap());
    assert_ne!(imported, local);
    assert_eq!(s.catalog.photo(local).unwrap(), &before, "the Local browse record is unchanged");
    let photo = s.catalog.photo(imported).unwrap();
    assert!(photo.in_library(), "the Immich bytes joined the library");
    match &photo.source {
        lightcraft_catalog::Source::File { path } => {
            assert_ne!(std::path::Path::new(path), local_path);
            assert!(std::path::Path::new(path).is_file(), "the prepared library copy was cataloged");
        }
        other => panic!("unexpected source: {other:?}"),
    }
    assert_eq!(s.catalog.photos().filter(|p| p.in_library()).count(), 1);
    h.join().unwrap();
    let _ = std::fs::remove_dir_all(&lib);
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn a_background_album_import_is_one_undo_step_when_history_is_full() {
    let lib = temp_dir("impundocap");
    let (base, _seen, h) =
        start(vec![reply_json(200, r#"{"id":"a1","checksum":"c1","originalFileName":"UNDO_CAP_1.JPG"}"#), reply_bytes(200, "image/png", png(12))]);
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    add_server(&mut s, &base);
    for i in 0..crate::UNDO_LIMIT {
        s.execute("album.create", &json!({"name": format!("old {i}")})).unwrap();
    }
    let album = s.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
    assert_eq!(s.undo.len(), crate::UNDO_LIMIT, "the history is at its cap");
    let r = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": true, "album": album})).unwrap();
    assert_eq!(r["importing"], 1, "{r}");
    let finished = wait_for_import(&mut s);
    assert_eq!(finished["report"]["album"].as_u64(), Some(album), "{finished}");
    assert!(s.undo.len() <= crate::UNDO_LIMIT, "the history stays capped: {}", s.undo.len());
    s.execute("edit.undo", &Value::Null).unwrap();
    assert_eq!(s.catalog.len(), 0, "one undo removes both album membership and the imported photo");
    h.join().unwrap();
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn import_is_always_a_copy_and_rejects_add() {
    // `add` would keep files where they are — but the downloads are staged in the system temp
    // folder, so the import is always a copy into the library: `add` is refused outright.
    let lib = temp_dir("impstage");
    let (base, _seen, h) =
        start(vec![reply_json(200, r#"{"id":"a1","checksum":"c1","originalFileName":"STAGE_ME_42.JPG"}"#), reply_bytes(200, "image/png", png(4))]);
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    add_server(&mut s, &base);
    let e = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "mode": "add"})).unwrap_err().to_string();
    assert!(e.contains("copy"), "add is refused: {e}");
    assert_eq!(s.catalog.len(), 0, "the refused import changed nothing");
    // a copy import lands in the library, and this run's staging folder is gone afterwards
    let r = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": true})).unwrap();
    assert_eq!(r["importing"], 1, "{r}");
    let staging = s.immich_import.as_ref().unwrap().staging().to_path_buf();
    assert!(staging.is_dir(), "the background run created {}", staging.display());
    let finished = wait_for_import(&mut s);
    h.join().unwrap();
    assert_eq!(finished["report"]["imported"].as_array().map(Vec::len), Some(1), "{finished}");
    assert_eq!(s.catalog.len(), 1);
    assert!(!staging.exists(), "this run's staging folder was removed: {}", staging.display());
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn import_with_a_multibyte_id_and_no_file_name_does_not_panic() {
    // the asset's id is agent-supplied and may be multi-byte text: with an empty file name the
    // fallback `immich-<id…>` must cut at a char boundary. A 3-byte char at 150 bytes puts the
    // old byte cut `id[..64]` mid-character, which panicked before the fix.
    let lib = temp_dir("impmb");
    let id = "€".repeat(80);
    let (base, _seen, h) = start(vec![reply_json(200, r#"{"id":"x","checksum":"c1","originalFileName":""}"#), reply_bytes(200, "image/png", png(3))]);
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    add_server(&mut s, &base);
    let r = s.execute("immich.import", &json!({"server": "Home", "ids": [id]})).unwrap();
    h.join().unwrap();
    assert_eq!(r["report"]["imported"].as_array().map(Vec::len), Some(1), "{r}");
    let want = format!("immich-{}", "€".repeat(53)); // 160 bytes, back at a char boundary
    let name = s
        .catalog
        .photos()
        .find_map(|ph| match &ph.source {
            lightcraft_catalog::Source::File { path } => std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()),
            _ => None,
        })
        .unwrap_or_default();
    assert_eq!(name, want, "the fallback name is the id cut to 160 bytes, at a char boundary");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn import_needs_ids_and_names_what_it_could_not_fetch() {
    let lib = temp_dir("impfail");
    let (base, _seen, _h) = start(vec![reply_json(500, r#"{"message":"volume full"}"#)]);
    let mut s = Session::new().with_fs();
    s.immich_store = Some(lib.join("immich.json"));
    s.open_library(&lib, false).unwrap();
    add_server(&mut s, &base);
    let e = s.execute("immich.import", &json!({"server": "Home", "ids": []})).unwrap_err().to_string();
    assert!(e.contains("ids"), "{e}");
    // nothing can be fetched: an actionable error, no partial import
    let e = s.execute("immich.import", &json!({"server": "Home", "ids": ["a1"]})).unwrap_err().to_string();
    assert!(e.contains("a1"), "{e}");
    assert_eq!(s.catalog.len(), 0);
    let _ = std::fs::remove_dir_all(&lib);
}
