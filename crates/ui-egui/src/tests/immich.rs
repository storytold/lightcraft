//! End-to-end Immich dialog: open it, browse a mock server, select and import into a real
//! library — workers, channel, dialog and catalog, driven through the control protocol only.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(60);

const ASSET: &str = r#"{"assets":{"total":2,"count":2,"items":[{"id":"a1","checksum":"c1","originalFileName":"IMG_1.JPG","fileCreatedAt":"2026-01-02T03:04:05.000Z","isFavorite":false,"rating":0,"width":48,"height":32},{"id":"b1","checksum":"c2","originalFileName":"BAD.JPG","fileCreatedAt":"2026-01-02T03:04:06.000Z","isFavorite":false,"rating":0,"width":48,"height":32}],"nextPage":null}}"#;

/// Four assets, so the grid fills the whole thumbnail in-flight budget.
const FOUR_ASSETS: &str = r#"{"assets":{"total":4,"count":4,"items":[{"id":"a1","checksum":"c1","originalFileName":"IMG_1.JPG","fileCreatedAt":"2026-01-02T03:04:05.000Z","isFavorite":false,"rating":0,"width":48,"height":32},{"id":"a2","checksum":"c2","originalFileName":"IMG_2.JPG","fileCreatedAt":"2026-01-02T03:04:06.000Z","isFavorite":false,"rating":0,"width":48,"height":32},{"id":"a3","checksum":"c3","originalFileName":"IMG_3.JPG","fileCreatedAt":"2026-01-02T03:04:07.000Z","isFavorite":false,"rating":0,"width":48,"height":32},{"id":"a4","checksum":"c4","originalFileName":"IMG_4.JPG","fileCreatedAt":"2026-01-02T03:04:08.000Z","isFavorite":false,"rating":0,"width":48,"height":32}],"nextPage":null}}"#;

/// A page with a movie in it: the photo browser must not show it, even if a server ignores the
/// search's `type` filter.
const MIXED_ASSETS: &str = r#"{"assets":{"total":2,"count":2,"items":[{"id":"a1","checksum":"c1","originalFileName":"IMG_1.JPG","type":"IMAGE","fileCreatedAt":"2026-01-02T03:04:05.000Z","isFavorite":false,"rating":0,"width":48,"height":32},{"id":"v1","checksum":"c2","originalFileName":"MOV.MP4","type":"VIDEO","fileCreatedAt":"2026-01-02T03:04:06.000Z","isFavorite":false,"rating":0,"width":48,"height":32}],"nextPage":null}}"#;

fn png(seed: u8) -> Option<Vec<u8>> {
    let (w, h) = (48usize, 32usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 5) as u8, (i / w * 7) as u8, seed, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).ok()
}

/// A response the test holds shut until its assertions are done. `release` is idempotent, and
/// the guard releases it on drop so a failing assertion cannot strand the server thread.
struct DownloadGate {
    open: Mutex<bool>,
    changed: std::sync::Condvar,
}

impl DownloadGate {
    fn closed() -> Arc<Self> {
        Arc::new(Self { open: Mutex::new(false), changed: std::sync::Condvar::new() })
    }

    fn wait(&self) {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        while !*open {
            open = self.changed.wait(open).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn release(&self) {
        *self.open.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.changed.notify_all();
    }

    fn is_open(&self) -> bool {
        *self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait_timeout(&self, timeout: Duration) {
        let open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        if !*open {
            let _ = self.changed.wait_timeout(open, timeout).unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct ReleaseOnDrop(Arc<DownloadGate>);

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// A mock Immich that answers by route (the dialog's workers race, so a fixed queue cannot).
/// Serves at most `max` connections so the listener thread always ends.
fn start_router(max: usize) -> Option<(String, Arc<Mutex<Vec<String>>>)> {
    start_router_with_gate(max, None)
}

fn start_gated_router(max: usize) -> Option<(String, Arc<Mutex<Vec<String>>>, Arc<DownloadGate>)> {
    let gate = DownloadGate::closed();
    let (base, seen) = start_router_with_gate(max, Some(gate.clone()))?;
    Some((base, seen, gate))
}

fn start_router_with_gate(max: usize, gate: Option<Arc<DownloadGate>>) -> Option<(String, Arc<Mutex<Vec<String>>>)> {
    start_router_by(max, move |head| route(head, gate.as_deref()))
}

/// A mock server whose connections are handled concurrently, so one gated response does not stop
/// the dialog's other requests. Serves at most `max` connections so the listener thread ends.
fn start_server_by(
    max: usize,
    serve: impl Fn(TcpStream, Arc<Mutex<Vec<String>>>) + Send + Sync + 'static,
) -> Option<(String, Arc<Mutex<Vec<String>>>)> {
    let listener = TcpListener::bind("127.0.0.1:0").ok()?;
    let Ok(addr) = listener.local_addr() else { return None };
    let base = format!("http://{addr}");
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    let serve = Arc::new(serve);
    std::thread::spawn(move || {
        let mut done = 0;
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let (serve, s) = (serve.clone(), s.clone());
            std::thread::spawn(move || serve(stream, s));
            done += 1;
            if done >= max {
                break;
            }
        }
    });
    Some((base, seen))
}

fn response_bytes(status: u16, ctype: &str, body: &[u8]) -> Vec<u8> {
    let mut response =
        format!("HTTP/1.1 {status} X\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).into_bytes();
    response.extend_from_slice(body);
    response
}

fn write_response(stream: &mut TcpStream, response: &[u8]) {
    let _ = stream.write_all(response);
    let _ = stream.flush();
}

/// A mock Immich whose route is chosen by the test (the dialog's workers race, so a fixed queue
/// cannot).
fn start_router_by(
    max: usize,
    route: impl Fn(&str) -> (u16, &'static str, Vec<u8>) + Send + Sync + 'static,
) -> Option<(String, Arc<Mutex<Vec<String>>>)> {
    start_server_by(max, move |mut stream, seen| {
        if let Some(head) = read_head(&mut stream) {
            seen.lock().unwrap_or_else(|e| e.into_inner()).push(head.clone());
            let (status, ctype, body) = route(&head);
            write_response(&mut stream, &response_bytes(status, ctype, &body));
        }
    })
}

/// A server whose search returns `assets`. Thumbnail responses trickle one byte per second until
/// `gate` opens, so the old server's workers stay in flight without hitting their stall timeout.
fn start_gated_thumb_router(max: usize, assets: &'static str, gate: Arc<DownloadGate>) -> Option<(String, Arc<Mutex<Vec<String>>>)> {
    start_server_by(max, move |mut stream, seen| {
        let Some(head) = read_head(&mut stream) else { return };
        seen.lock().unwrap_or_else(|e| e.into_inner()).push(head.clone());
        let path = head.split_whitespace().nth(1).unwrap_or_default();
        let (p, _query) = path.split_once('?').unwrap_or((path, ""));
        let (status, ctype, body) = match p {
            "/api/albums" => (200, "application/json", br#"[]"#.to_vec()),
            "/api/search/metadata" => (200, "application/json", assets.as_bytes().to_vec()),
            _ if p.ends_with("/thumbnail") => png(7).map_or((404, "text/plain", Vec::new()), |b| (200, "image/png", b)),
            _ => (404, "text/plain", Vec::new()),
        };
        let response = response_bytes(status, ctype, &body);
        if p.ends_with("/thumbnail") {
            let mut sent = 0;
            while sent < response.len() && !gate.is_open() {
                if stream.write_all(&response[sent..sent + 1]).is_err() {
                    return;
                }
                let _ = stream.flush();
                sent += 1;
                gate.wait_timeout(Duration::from_secs(1));
            }
            write_response(&mut stream, &response[sent..]);
        } else {
            write_response(&mut stream, &response);
        }
    })
}

/// A mock Immich whose thumbnail workers block before the first response byte until `gate` opens.
/// Unlike `start_gated_thumb_router`'s trickle, this models a read that cancellation cannot
/// interrupt: the worker stays in flight until the server answers.
fn start_held_thumb_router(max: usize, assets: &'static str, gate: Arc<DownloadGate>) -> Option<(String, Arc<Mutex<Vec<String>>>)> {
    start_server_by(max, move |mut stream, seen| {
        let Some(head) = read_head(&mut stream) else { return };
        seen.lock().unwrap_or_else(|e| e.into_inner()).push(head.clone());
        let path = head.split_whitespace().nth(1).unwrap_or_default();
        let (p, _query) = path.split_once('?').unwrap_or((path, ""));
        let (status, ctype, body) = match p {
            "/api/albums" => (200, "application/json", br#"[]"#.to_vec()),
            "/api/search/metadata" => (200, "application/json", assets.as_bytes().to_vec()),
            _ if p.ends_with("/thumbnail") => {
                gate.wait();
                png(7).map_or((404, "text/plain", Vec::new()), |b| (200, "image/png", b))
            }
            _ => (404, "text/plain", Vec::new()),
        };
        write_response(&mut stream, &response_bytes(status, ctype, &body));
    })
}

fn read_head(stream: &mut TcpStream) -> Option<String> {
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
    let len = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&buf[..len]).into_owned();
    let declared = head
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let have = buf.len() - (len + 4);
    let mut left = declared.saturating_sub(have);
    while left > 0 {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        left -= n.min(left);
    }
    Some(head.lines().next().unwrap_or_default().to_string())
}

fn route(head: &str, gate: Option<&DownloadGate>) -> (u16, &'static str, Vec<u8>) {
    let path = head.split_whitespace().nth(1).unwrap_or_default();
    let (p, _query) = path.split_once('?').unwrap_or((path, ""));
    match p {
        "/api/server/ping" => (200, "application/json", br#"{"res":"pong"}"#.to_vec()),
        "/api/server/version" => (200, "application/json", br#"{"major":1,"minor":135,"patch":3}"#.to_vec()),
        "/api/albums" => (200, "application/json", br#"[{"id":"al1","albumName":"Trip","assetCount":1}]"#.to_vec()),
        "/api/search/metadata" => (200, "application/json", ASSET.as_bytes().to_vec()),
        "/api/assets/a1" => (200, "application/json", r#"{"id":"a1","checksum":"c1","originalFileName":"IMG_1.JPG"}"#.as_bytes().to_vec()),
        "/api/assets/a1/thumbnail" => png(7).map_or((404, "text/plain", Vec::new()), |b| (200, "image/png", b)),
        // The gated e2e test holds this response while it checks that reopening cannot cancel the run.
        "/api/assets/a1/original" => {
            if let Some(gate) = gate {
                gate.wait();
            }
            png(9).map_or((404, "text/plain", Vec::new()), |b| (200, "image/png", b))
        }
        // a file the library cannot import: the download works, the bytes are not an image
        "/api/assets/b1" => (200, "application/json", r#"{"id":"b1","checksum":"c2","originalFileName":"BAD.JPG"}"#.as_bytes().to_vec()),
        "/api/assets/b1/thumbnail" => (404, "text/plain", Vec::new()),
        "/api/assets/b1/original" => (200, "application/octet-stream", b"not a jpeg, not anything".to_vec()),
        _ => (404, "text/plain", Vec::new()),
    }
}

fn temp_dir(tag: &str) -> Option<PathBuf> {
    let d = std::env::temp_dir().join(format!("lc-immich-ui-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).ok()?;
    Some(d)
}

fn assets(h: &Headless) -> Vec<String> {
    match &h.app.ui.dialog {
        Some(Dialog::Immich { opts }) => opts.assets.iter().map(|a| a.id.clone()).collect(),
        _ => Vec::new(),
    }
}

/// The File ▸ Import from Immich menu entry's enabled flag, from `ui.menu.list`.
fn menu_enabled(h: &mut Headless, id: &str) -> Option<bool> {
    let r = h.request("ui.menu.list", json!({}), T);
    r["result"].as_array()?.iter().find(|e| e["id"] == id).and_then(|e| e["enabled"].as_bool())
}

/// The browser opens verified servers only; the fixture's mock server is the one under test.
fn mark_all_verified(session: &mut lightcraft_engine::Session) {
    for server in &mut session.immich_servers {
        server.verified = true;
    }
}

#[test]
fn browse_select_and_import_round_trip_through_the_dialog() {
    let (base, seen, download) = start_gated_router(64).unwrap();
    let release_download = ReleaseOnDrop(download);
    let lib = temp_dir("e2e").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "k", "name": "Home"}})).unwrap();
    session.execute("immich.verify", &json!({"server": "Home"})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    // File ▸ Import from Immich… — through the same dispatch the menu uses.
    let r = h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::Immich { .. })));
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::Immich { opts }) if opts.page == 1), "pages count from 1 before the first search");
    h.settle(SETTLE); // let the window finish laying out before clicking it

    // Search: the page arrives over the worker channel, not on the UI thread.
    let r = h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let found = h.step_until(SETTLE, |h| assets(h).iter().any(|id| id == "a1"));
    assert!(found, "the browsed page shows the asset");
    h.settle(SETTLE); // the grid changes the window size; let it restabilize

    // Select the cell, then Import; the whole batch lands in the catalog.
    let r = h.request("ui.clickWidget", json!({"id": "immich:0"}), T);
    assert_eq!(r["ok"], true, "the cell is on screen: {r}");
    // the thumbnail arrived and released its in-flight slot (the bound must not drift open)
    let settled = h.step_until(SETTLE, |h| h.app.immich_task.as_ref().is_some_and(|t| !t.thumbs.is_empty() && t.thumbs_in_flight() == 0));
    assert!(settled, "the thumbnail loaded and the in-flight count returned to zero");
    let thumb_requests = seen.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|c| c.starts_with("GET /api/assets/a1/thumbnail")).count();
    assert_eq!(thumb_requests, 1, "the grid's per-frame requests must share one in-flight fetch");
    let r = h.request("ui.clickWidget", json!({"id": "button:immichImport"}), T);
    assert_eq!(r["ok"], true, "Import is enabled with a selection: {r}");
    // the dialog became a progress window the moment the button went down (the job is the
    // engine's: the dialog only shows it)
    let progressed =
        h.step_until(SETTLE, |h| h.app.session.immich_import.as_ref().is_some() || h.app.immich_task.as_ref().is_some_and(|t| t.import_done));
    assert!(progressed, "the import started");
    // Hold the download itself, not a timer: the reopen checks below run while the server has
    // the original-file request and the job is genuinely in flight.
    let requested =
        h.step_until(SETTLE, |_| seen.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|c| c.starts_with("GET /api/assets/a1/original")));
    assert!(requested, "the original-file request reached the server");
    // reopening the browser while the import runs is refused — it must never silently cancel it
    let running = h.step_until(SETTLE, |h| h.app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none() && !j.cancelled));
    assert!(running, "the import is in flight and not cancelled");
    let r = h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    assert_eq!(r["ok"], false, "reopening while an import runs is refused: {r}");
    assert!(r["error"].as_str().is_some_and(|e| e.contains("running")), "{r}");
    assert!(h.app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none() && !j.cancelled), "the running import was not cancelled");
    // and the import still lands once the server is allowed to answer
    drop(release_download);
    let done = h.step_until(SETTLE, |h| h.app.session.catalog.len() == 1);
    assert!(done, "the download and library.import completed");
    // the main window says what landed, even with the dialog already closed
    let toasted = h.step_until(SETTLE, |h| h.app.ui.toast.as_ref().is_some_and(|t| t.0.contains("Immich")));
    assert!(toasted, "a toast announced the import: {:?}", h.app.ui.toast);

    // it is a real file inside the library, like any other import
    let photo = h.app.session.catalog.photos().next().map(|p| p.source.clone());
    let Some(lightcraft_catalog::Source::File { path }) = photo else { panic!("{photo:?}") };
    assert!(std::path::Path::new(&path).starts_with(lib.join("Originals")) && std::path::Path::new(&path).exists(), "{path}");

    let got = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(got.iter().any(|c| c.starts_with("POST /api/search/metadata")), "{got:?}");
    assert!(got.iter().any(|c| c.starts_with("GET /api/assets/a1/original")), "{got:?}");
    h.settle(SETTLE);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn visible_and_automation_imports_are_refused_while_a_new_search_is_running() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // The first Search answers; the second stays in flight until the test has exercised both
    // Import entry points with the selection left over from the first page.
    let gate = DownloadGate::closed();
    let release_search = ReleaseOnDrop(gate.clone());
    let searches = Arc::new(AtomicUsize::new(0));
    let server_searches = searches.clone();
    let server_gate = gate.clone();
    let (base, seen) = start_server_by(64, move |mut stream, seen| {
        let Some(head) = read_head(&mut stream) else { return };
        seen.lock().unwrap_or_else(|e| e.into_inner()).push(head.clone());
        let path = head.split_whitespace().nth(1).unwrap_or_default();
        let (p, _) = path.split_once('?').unwrap_or((path, ""));
        let (status, ctype, body) = match p {
            "/api/albums" => (200, "application/json", br#"[]"#.to_vec()),
            "/api/search/metadata" => {
                if server_searches.fetch_add(1, Ordering::SeqCst) > 0 {
                    server_gate.wait();
                }
                (200, "application/json", ASSET.as_bytes().to_vec())
            }
            _ if p.ends_with("/thumbnail") => png(7).map_or((404, "text/plain", Vec::new()), |b| (200, "image/png", b)),
            _ => (404, "text/plain", Vec::new()),
        };
        write_response(&mut stream, &response_bytes(status, ctype, &body));
    })
    .unwrap();
    let lib = temp_dir("search-guard").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "k", "name": "Home"}})).unwrap();
    mark_all_verified(&mut session);
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    let r = h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(SETTLE, |h| assets(h).iter().any(|id| id == "a1")), "the first page loads");
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "immich:0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let selected = match &h.app.ui.dialog {
        Some(Dialog::Immich { opts }) => opts.selected_ids(),
        _ => Vec::new(),
    };
    assert_eq!(selected, vec!["a1"], "the old page's selection is in place");

    // A second Search leaves that selection in the dialog while its replacement is in flight.
    let r = h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(SETTLE, |_| searches.load(Ordering::SeqCst) >= 2), "the second search is blocked in flight");

    // The visible button is disabled. Its click path cannot queue the stale row.
    let r = h.request("ui.clickWidget", json!({"id": "button:immichImport"}), T);
    assert_eq!(r["ok"], true, "the disabled button is still laid out: {r}");
    assert!(h.app.session.immich_import.is_none(), "the visible Import button did not start an import");

    // Automation drives the same command as the button. It must be refused too, without closing
    // the browser or clearing the selection the user can import after the search completes.
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], false, "automation cannot confirm the stale selection: {r}");
    assert!(r["error"].as_str().is_some_and(|e| e.contains("search")), "{r}");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::Immich { .. })), "the browser stays open");
    assert!(h.app.session.immich_import.is_none(), "automation did not start an import either");
    let seen_now = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(!seen_now.iter().any(|c| c.starts_with("GET /api/assets/a1/original")), "no stale download started: {seen_now:?}");

    drop(release_search);
    h.settle(SETTLE);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn a_rejected_browser_server_request_keeps_the_open_browser_and_its_task() {
    let lib = temp_dir("open-validation").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:1", "apiKey": "k", "name": "Home"}})).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:2", "apiKey": "k", "name": "Work"}})).unwrap();
    session.immich_servers[0].verified = true;
    let app = LightcraftApp::new(session, Services::default());
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    let r = h.request("engine.execute", json!({"command": "file.importImmich", "params": {"server": "Home"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    // A non-default public field makes replacing the task observable from this integration test.
    h.app.immich_task.as_mut().unwrap().total = 42;

    for wanted in ["missing", "Work"] {
        let r = h.request("engine.execute", json!({"command": "file.importImmich", "params": {"server": wanted}}), T);
        assert_eq!(r["ok"], false, "{wanted} must not replace the current browser: {r}");
        let server = match &h.app.ui.dialog {
            Some(Dialog::Immich { opts }) => opts.server.clone(),
            _ => String::new(),
        };
        assert_eq!(server, "Home", "the old dialog remains after {wanted}");
        assert_eq!(h.app.immich_task.as_ref().map(|t| t.total), Some(42), "the old task was not closed and replaced");
    }
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn next_pages_the_last_applied_filters_not_the_edited_draft() {
    const PAGED: &str = r#"{"assets":{"total":2,"count":2,"items":[{"id":"a1","checksum":"c1","originalFileName":"IMG_1.JPG","fileCreatedAt":"2026-01-02T03:04:05.000Z","isFavorite":false,"rating":0,"width":48,"height":32}],"nextPage":"2"}}"#;
    let queries = Arc::new(Mutex::new(Vec::<Value>::new()));
    let server_queries = queries.clone();
    let (base, _seen) = start_server_by(64, move |mut stream, _seen| {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break at + 4;
            }
            let n = stream.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                return;
            }
            buf.extend_from_slice(&chunk[..n]);
        };
        let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
        let len = head
            .lines()
            .filter_map(|l| l.split_once(':'))
            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, v)| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        while buf.len() < header_end + len {
            let n = stream.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        let path = head.split_whitespace().nth(1).unwrap_or_default();
        let (p, _) = path.split_once('?').unwrap_or((path, ""));
        let (status, ctype, body) = match p {
            "/api/albums" => (200, "application/json", br#"[]"#.to_vec()),
            "/api/search/metadata" => {
                let query: Value = serde_json::from_slice(&buf[header_end..header_end + len]).unwrap_or(Value::Null);
                server_queries.lock().unwrap_or_else(|e| e.into_inner()).push(query);
                (200, "application/json", PAGED.as_bytes().to_vec())
            }
            _ if p.ends_with("/thumbnail") => png(7).map_or((404, "text/plain", Vec::new()), |b| (200, "image/png", b)),
            _ => (404, "text/plain", Vec::new()),
        };
        write_response(&mut stream, &response_bytes(status, ctype, &body));
    })
    .unwrap();
    let lib = temp_dir("applied-paging").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "k", "name": "Home"}})).unwrap();
    mark_all_verified(&mut session);
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    let r = h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(SETTLE, |h| assets(h) == vec!["a1"]), "the unfiltered first page loads");
    h.settle(SETTLE);

    // Favorites is now a draft: the page on screen (and its Next) still belongs to the old query.
    let r = h.request("ui.clickWidget", json!({"id": "check:immichFavorite"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.clickWidget", json!({"id": "button:immichNext"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(SETTLE, |_| queries.lock().unwrap_or_else(|e| e.into_inner()).len() >= 2), "Next requests another page");
    let queries = queries.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(queries[0].get("isFavorite"), None, "the first search was unfiltered");
    assert_eq!(queries[1].get("page"), Some(&json!(2)), "Next asks for page 2: {queries:?}");
    assert_eq!(queries[1].get("isFavorite"), None, "Next must reuse the applied filters, not the Favorites draft: {queries:?}");
    drop(queries);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn switching_servers_releases_the_old_servers_thumbnail_workers_and_state() {
    // Home's thumbnails never answer until the test releases them, so its workers stay in flight
    // across the switch. Work serves the same asset ids.
    let gate = DownloadGate::closed();
    let (home, home_seen) = start_gated_thumb_router(32, FOUR_ASSETS, gate.clone()).unwrap();
    let release_home = ReleaseOnDrop(gate);
    let work_gate = DownloadGate::closed();
    work_gate.release();
    let (work, work_seen) = start_gated_thumb_router(64, FOUR_ASSETS, work_gate).unwrap();
    let lib = temp_dir("server-switch-thumbs").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": home, "apiKey": "k", "name": "Home"}})).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": work, "apiKey": "k", "name": "Work"}})).unwrap();
    session.execute("immich.verify", &json!({"server": "Home"})).unwrap();
    session.execute("immich.verify", &json!({"server": "Work"})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let found = h.step_until(SETTLE, |h| assets(h).len() == 4);
    assert!(found, "Home's page shows its four assets");
    // the grid fills the whole in-flight budget, and every worker is held by Home's gate. Wait for
    // the requests themselves, not the counter: a worker claims its slot before it connects.
    let all_home_requests = |_h: &Headless| {
        let seen = home_seen.lock().unwrap_or_else(|e| e.into_inner());
        ["a1", "a2", "a3", "a4"].iter().all(|id| seen.iter().any(|c| c.starts_with(&format!("GET /api/assets/{id}/thumbnail"))))
    };
    let requested = h.step_until(SETTLE, all_home_requests);
    let home_requests = home_seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(requested, "Home saw every gated thumbnail request: {home_requests:?}");
    assert_eq!(h.app.immich_task.as_ref().unwrap().thumbs_in_flight(), 4, "Home's workers hold the in-flight budget");

    // switch the dialog to Work while Home's workers are still gated
    let r = h.request("ui.clickWidget", json!({"id": "combo:immichServer"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(crate::control::widget_hit(&h.app, "button:immichServer-Work").is_some(), "the server menu lists Work");
    let r = h.request("ui.clickWidget", json!({"id": "button:immichServer-Work"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);

    // Work's page uses the same asset ids; its thumbnails must not be suppressed by Home's
    // pending ids or blocked by Home's in-flight workers.
    let r = h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let found = h.step_until(SETTLE, |h| assets(h).len() == 4);
    assert!(found, "Work's page shows the same asset ids");
    // Home trickles its responses, so its workers cannot time out while the test waits for Work.
    let requested =
        h.step_until(T, |_| work_seen.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|c| c.starts_with("GET /api/assets/a1/thumbnail")));
    assert!(requested, "Work is asked for the thumbnail while Home's workers are still gated");
    let loaded =
        h.step_until(SETTLE, |h| h.app.immich_task.as_ref().is_some_and(|t| ["a1", "a2", "a3", "a4"].iter().all(|id| t.thumbs.contains_key(*id))));
    assert!(loaded, "Work's thumbnails load while Home's workers are still gated");
    // A worker sends its thumbnail event just before dropping its budget slot, so the last pixel
    // can be visible one frame before the counter returns to zero.
    let released = h.step_until(SETTLE, |h| h.app.immich_task.as_ref().is_some_and(|t| t.thumbs_in_flight() == 0));
    assert!(released, "the old workers release the whole thumbnail budget");
    let work_requests = work_seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for id in ["a1", "a2", "a3", "a4"] {
        assert!(
            work_requests.iter().any(|c| c.starts_with(&format!("GET /api/assets/{id}/thumbnail"))),
            "Work saw every thumbnail request: {work_requests:?}"
        );
    }

    drop(release_home);
    h.settle(SETTLE);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn closing_and_reopening_shares_the_thumbnail_budget_until_old_workers_exit() {
    // The server accepts four thumbnail requests and withholds every response byte, so those
    // workers stay in flight until the test lets the server answer.
    let gate = DownloadGate::closed();
    let (base, seen) = start_held_thumb_router(32, FOUR_ASSETS, gate.clone()).unwrap();
    let release = ReleaseOnDrop(gate.clone());
    let lib = temp_dir("reopen-thumb-budget").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "k", "name": "Home"}})).unwrap();
    session.execute("immich.verify", &json!({"server": "Home"})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let thumb_requests = || seen.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|c| c.contains("/thumbnail")).count();

    h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(SETTLE, |h| assets(h).len() == 4), "the first dialog shows its assets");
    assert!(
        h.step_until(SETTLE, |h| h.app.immich_task.as_ref().is_some_and(|t| t.thumbs_in_flight() == 4)),
        "the first dialog fills the thumbnail budget"
    );
    assert!(h.step_until(SETTLE, |_| thumb_requests() == 4), "all four requests reached the server");

    // The first dialog goes away with its four workers still reading: `immich::close` would also
    // cancel them, and a cancelled worker leaves at its next socket poll (250 ms), so how long it
    // would still hold its slot depends on the machine. Dropping the task alone leaves them in
    // flight until the server answers, the state the shared budget has to hold against.
    h.app.immich_task = None;
    let r = h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    assert_eq!(r["ok"], true, "{r}");
    // The reopened task sees the same app-wide budget, still held by the four blocked workers.
    assert_eq!(h.app.immich_task.as_ref().unwrap().thumbs_in_flight(), 4, "reopening must not create a second thumbnail budget");

    let r = h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(SETTLE, |h| assets(h).len() == 4), "the reopened dialog shows its assets");
    assert!(h.settle(SETTLE), "the reopened grid finishes its layout");
    assert_eq!(thumb_requests(), 4, "the reopened grid admits no requests while the old four are blocked");

    // Once the old workers can finish, their slots return to the shared budget and the reopened
    // dialog fetches the same asset ids (its pending set is independent of the old task's).
    gate.release();
    assert!(
        h.step_until(SETTLE, |h| h.app.immich_task.as_ref().is_some_and(|t| t.thumbs.len() == 4 && t.thumbs_in_flight() == 0)),
        "the reopened dialog loads its thumbnails after the old workers exit"
    );
    assert_eq!(thumb_requests(), 8, "only the reopened dialog's four requests were added");

    drop(release);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn an_unreachable_server_shows_an_actionable_error_and_survives() {
    let dead = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = l.local_addr().unwrap();
        drop(l); // nothing listens: connecting is refused at once
        format!("http://{a}")
    };
    let lib = temp_dir("dead").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.execute("immich.servers", &json!({"add": {"url": dead, "apiKey": "k", "name": "Dead"}})).unwrap();
    // It passed Test earlier; the server has since gone away. Seed that state directly: this
    // test is about the dead connection, not about the verification command.
    session.immich_servers[0].verified = true;
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    h.settle(SETTLE); // the dialog sizes itself on its first frame, like any new window
    // The album request fails too. Wait for that error, then clear it so the search's own failure
    // is the only one that can put the line back.
    let album_failed = h.step_until(SETTLE, |h| crate::control::widget_rect(&h.app, "label:immichError").is_some());
    assert!(album_failed, "the dead server's album request reports its error");
    if let Some(Dialog::Immich { opts }) = h.app.ui.dialog.as_mut() {
        opts.error = None;
    }
    let cleared = h.step_until(SETTLE, |h| crate::control::widget_rect(&h.app, "label:immichError").is_none());
    assert!(cleared, "the album error was cleared");
    let r = h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    assert_eq!(r["ok"], true, "{r}");
    // Wait for the search worker to finish, then check the visible error, not only the dialog.
    let searched = h.step_until(SETTLE, |h| crate::control::widget_rect(&h.app, "label:immichError").is_some());
    assert!(searched, "the failed search finishes and shows its error");
    let error = match &h.app.ui.dialog {
        Some(Dialog::Immich { opts }) => opts.error.clone(),
        _ => None,
    };
    assert!(error.as_deref().is_some_and(|e| !e.is_empty()), "the search error is visible: {error:?}");
    // the app keeps ticking: frames advance, nothing panics, the dialog is still there
    for _ in 0..30 {
        h.step();
    }
    assert!(matches!(h.app.ui.dialog, Some(Dialog::Immich { .. })), "a dead server keeps the dialog open");
    h.settle(SETTLE);
}

#[test]
fn import_from_immich_unlocks_only_after_the_settings_test_passes() {
    let (base, seen) = start_router(64).unwrap();
    let lib = temp_dir("settings").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    // no server: the menu item is locked, and the dialog's empty state has no Test button
    assert_eq!(menu_enabled(&mut h, "file.importImmich"), Some(false), "locked with no server configured");
    h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "button:immichTest"}), T);
    assert_eq!(r["ok"], false, "the empty state points at Settings instead: {r}");

    // configured but untested: still locked
    h.request("engine.execute", json!({"command": "immich.servers", "params": {"add": {"url": base, "apiKey": "k", "name": "Home"}}}), T);
    assert_eq!(h.app.session.immich_servers.len(), 1);
    assert_eq!(menu_enabled(&mut h, "file.importImmich"), Some(false), "locked until the test passes");

    // Settings ▸ Integrations: the Test button runs on a worker and unlocks the server
    h.app.ui.dialog = Some(Dialog::Settings { tab: "integrations".into() });
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "button:immichSettingsTest-Home"}), T);
    assert_eq!(r["ok"], true, "the settings row has a Test button: {r}");
    let unlocked = h.step_until(SETTLE, |h| h.app.session.immich_servers.first().is_some_and(|s| s.verified));
    assert!(unlocked, "the passing test marked the server verified");
    assert_eq!(menu_enabled(&mut h, "file.importImmich"), Some(true), "unlocked after the test");
    let got = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(got.iter().any(|c| c.starts_with("GET /api/server/ping")), "{got:?}");
    assert!(got.iter().any(|c| c.starts_with("GET /api/server/version")), "{got:?}");

    // the dialog opens against the tested server and loads its albums
    h.app.ui.dialog = None;
    h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    let albums = h.step_until(SETTLE, |h| h.app.immich_task.as_ref().is_some_and(|t| !t.albums.is_empty()));
    assert!(albums, "the dialog browses the tested server");

    // removing the server locks the menu again
    h.app.ui.dialog = Some(Dialog::Settings { tab: "integrations".into() });
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "button:immichSettingsRemove-Home"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.session.immich_servers.is_empty(), "the server is gone");
    assert_eq!(menu_enabled(&mut h, "file.importImmich"), Some(false), "locked again with no server");
    h.settle(SETTLE);
    let _ = std::fs::remove_dir_all(&lib);
}

fn session_with_an_untested_first_server(tag: &str) -> (lightcraft_engine::Session, PathBuf) {
    let lib = temp_dir(tag).unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:1", "apiKey": "k", "name": "Home"}})).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:2", "apiKey": "k", "name": "Work"}})).unwrap();
    session.immich_servers[1].verified = true;
    (session, lib)
}

#[test]
fn the_browser_defaults_to_a_verified_server() {
    let (session, lib) = session_with_an_untested_first_server("verified-default");
    let app = LightcraftApp::new(session, Services::default());
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    let r = h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let server = match &h.app.ui.dialog {
        Some(Dialog::Immich { opts }) => opts.server.clone(),
        _ => String::new(),
    };
    assert_eq!(server, "Work", "the first tested server is the default, not the untested first entry");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn the_server_dropdown_only_offers_verified_choices() {
    let (session, lib) = session_with_an_untested_first_server("verified-choices");
    let app = LightcraftApp::new(session, Services::default());
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    let r = h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "combo:immichServer"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(crate::control::widget_hit(&h.app, "button:immichServer-Work").is_some(), "the verified server is a choice");
    assert!(crate::control::widget_hit(&h.app, "button:immichServer-Home").is_none(), "an untested server is not a browser choice");

    let r = h.request("engine.execute", json!({"command": "file.importImmich", "params": {"server": "Home"}}), T);
    assert_eq!(r["ok"], false, "an explicit untested server is refused: {r}");
    assert!(r["error"].as_str().is_some_and(|e| e.contains("has not passed Test")), "{r}");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn only_untested_servers_get_test_guidance_instead_of_an_empty_search() {
    let lib = temp_dir("untested-only").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:1", "apiKey": "k", "name": "Home"}})).unwrap();
    let app = LightcraftApp::new(session, Services::default());
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    // The menu is locked, but a custom shortcut can still invoke the command. It must explain
    // what to do rather than offer a Search button backed by the empty server selection.
    let r = h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let painted = h.painted_text().join("\n");
    assert!(
        painted.contains("No tested Photo Server") && painted.contains("Test one in Settings"),
        "the dialog explains how to make the server usable: {painted:?}"
    );
    let r = h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    assert_eq!(r["ok"], false, "Search is not offered without a tested server: {r}");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn the_settings_tab_warns_when_heic_cannot_open_in_this_build() {
    // iPhone photos are HEIC; when this build has no HEIF decoder the Immich settings tab must
    // say so (and how to get it) — the user sees it where they configure the import, not only
    // when a photo fails to open. The hint is gated on the same check the decoder uses.
    let lib = temp_dir("heichint").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.dialog = Some(Dialog::Settings { tab: "integrations".into() });
    h.settle(SETTLE);

    // how the build behaves decides what the tab says
    let can_heic = lightcraft_codecs::Format::Heif.can_decode();
    let widgets = h.request("ui.widgets", json!({}), T);
    let ids: Vec<&str> =
        widgets.get("result").and_then(Value::as_array).into_iter().flatten().filter_map(|x| x.get("id").and_then(Value::as_str)).collect();
    let hint = ids.iter().any(|id| id.contains("label:immichSettingsHeifHint"));
    assert_eq!(hint, !can_heic, "the hint is shown exactly when this build cannot decode HEIC (can_decode={can_heic})");
    h.settle(SETTLE);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn a_file_the_library_cannot_import_names_the_reason() {
    let (base, _seen) = start_router(64).unwrap();
    let lib = temp_dir("badfile").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "k", "name": "Home"}})).unwrap();
    session.execute("immich.verify", &json!({"server": "Home"})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    h.settle(SETTLE);
    h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    let found = h.step_until(SETTLE, |h| assets(h).iter().any(|id| id == "b1"));
    assert!(found, "the page shows the bad asset");
    h.settle(SETTLE); // the grid changes the window size; let it restabilize
    let r = h.request("ui.clickWidget", json!({"id": "immich:1"}), T);
    assert_eq!(r["ok"], true, "the second cell is on screen: {r}");
    h.request("ui.clickWidget", json!({"id": "button:immichImport"}), T);
    let done = h.step_until(SETTLE, |h| h.app.immich_task.as_ref().is_some_and(|t| t.import_done));
    assert!(done, "the import finished");
    let failed = h.app.immich_task.as_ref().unwrap().failed.clone();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].starts_with("BAD.JPG"), "the file is named: {failed:?}");
    assert!(!failed[0].ends_with("import failed"), "the library's own reason, not the generic stand-in: {failed:?}");
    assert_eq!(h.app.session.catalog.len(), 0, "nothing was imported");
    h.settle(SETTLE);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn the_search_grid_shows_only_images() {
    let (base, _seen) = start_router_by(32, |head| {
        let path = head.split_whitespace().nth(1).unwrap_or_default();
        let (p, _query) = path.split_once('?').unwrap_or((path, ""));
        match p {
            "/api/albums" => (200, "application/json", br#"[]"#.to_vec()),
            "/api/search/metadata" => (200, "application/json", MIXED_ASSETS.as_bytes().to_vec()),
            _ => (404, "text/plain", Vec::new()),
        }
    })
    .unwrap();
    let lib = temp_dir("imagesonly").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "k", "name": "Home"}})).unwrap();
    session.execute("immich.verify", &json!({"server": "Home"})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    h.settle(SETTLE);
    h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    let found = h.step_until(SETTLE, |h| !assets(h).is_empty());
    assert!(found, "the page loads");
    assert_eq!(assets(&h), vec!["a1".to_string()], "the movie is not offered: {:?}", assets(&h));
    h.settle(SETTLE);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn the_integrations_tab_adds_a_server_from_its_form() {
    let (base, _seen) = start_router(8).unwrap();
    let lib = temp_dir("addform").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.view.ctx.enable_accesskit();

    h.app.ui.dialog = Some(Dialog::Settings { tab: "integrations".into() });
    h.settle(SETTLE);
    // Add with empty fields does nothing (the button is disabled)
    let r = h.request("ui.clickWidget", json!({"id": "button:immichSettingsAdd"}), T);
    assert_eq!(r["ok"], true, "the button is on screen: {r}");
    assert!(h.app.session.immich_servers.is_empty(), "nothing added from empty fields");
    // fill the form — the fields live in egui memory, exactly where the UI keeps them
    let api_key = "secret-api-key-123";
    h.view.ctx.data_mut(|d| {
        d.insert_temp(egui::Id::unique("immich-settings-url"), base.clone());
        d.insert_temp(egui::Id::unique("immich-settings-key"), api_key.to_string());
    });
    h.settle(SETTLE);
    assert!(!h.painted_text().iter().any(|text| text.contains(api_key)), "the API key must be masked while it is on screen: {:?}", h.painted_text());
    let tree = h.view.accesskit.as_ref().expect("AccessKit is on");
    let value = |widget: &str| {
        let id = crate::text_field::id(widget).accesskit_id();
        let (_, node) = tree.nodes.iter().find(|(node_id, _)| *node_id == id).expect("the field has an AccessKit node");
        node.value()
    };
    assert_eq!(value("field:immichSettingsUrl"), Some(base.as_str()), "the server field exposes its value");
    assert_eq!(value("field:immichSettingsKey"), None, "the masked API key exposes no value to assistive technology");
    let r = h.request("ui.clickWidget", json!({"id": "button:immichSettingsAdd"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.session.immich_servers.len(), 1, "the server was added");
    assert_eq!(h.app.session.immich_servers[0].url, base);
    assert_eq!(
        h.app.session.immich_servers[0].name,
        base.split("//").nth(1).map(|rest| rest.split('/').next().unwrap_or_default()).unwrap_or_default(),
        "without a name, the address's host is the name"
    );
    assert!(!h.app.session.immich_servers[0].verified, "a fresh server still needs its test");

    // a name the user typed overrides the host — and lets a second server on the same host
    // (a reverse-proxy prefix) use a distinct name
    h.view.ctx.data_mut(|d| {
        d.insert_temp(egui::Id::unique("immich-settings-name"), "Work".to_string());
        d.insert_temp(egui::Id::unique("immich-settings-url"), format!("{base}/photos"));
        d.insert_temp(egui::Id::unique("immich-settings-key"), "k".to_string());
    });
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "button:immichSettingsAdd"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.session.immich_servers.len(), 2, "two prefixes of one host, two servers: {r}");
    assert_eq!(h.app.session.immich_servers[1].name, "Work", "the typed name is used: {r}");
    h.settle(SETTLE);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn a_cancelled_immich_import_still_asks_before_quit_until_it_is_polled() {
    let lib = temp_dir("quit-cancelled").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:1", "apiKey": "k", "name": "Home"}})).unwrap();
    session.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": true})).unwrap();
    session.cancel_immich_import();
    assert!(
        session.immich_import.as_ref().is_some_and(|j| j.cancelled && j.finished.is_none()),
        "the cancelled run has not been polled to its finish yet"
    );
    let mut app = LightcraftApp::new(session, Services::default());
    assert!(!crate::panels::notices::may_close(&mut app), "a cancelled import is still joining what it downloaded");
    assert!(
        matches!(&app.quit_prompt, Some(crate::QuitPrompt::Tasks(text)) if text.contains("Importing from Photo Server")),
        "{:?}",
        app.quit_prompt
    );
    app.quit_confirmed = true;
    assert!(crate::panels::notices::may_close(&mut app), "Quit Anyway still gets the last word");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn quit_anyway_button_accepts_the_cancelled_immich_warning_once() {
    let lib = temp_dir("quit-button").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:1", "apiKey": "k", "name": "Home"}})).unwrap();
    session.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": true})).unwrap();
    session.cancel_immich_import();
    assert!(session.immich_import.as_ref().is_some_and(|j| j.cancelled && j.finished.is_none()));
    let app = LightcraftApp::new(session, Services::default());
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    assert!(!crate::panels::notices::may_close(&mut h.app), "the cancelled import still has downloads to join");
    assert!(matches!(h.app.quit_prompt, Some(crate::QuitPrompt::Tasks(_))), "{:?}", h.app.quit_prompt);
    h.step();
    assert!(h.step_until(T, |h| h.app.widgets.iter().any(|(id, _)| id == "button:quitAnyway")), "the real prompt button is laid out");
    let r = h.request("ui.clickWidget", json!({"id": "button:quitAnyway"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.quit_prompt.is_none(), "the task warning is not shown a second time: {:?}", h.app.quit_prompt);
    assert!(h.quit_requested(), "Quit Anyway proceeds to the unsaved-data check and closes");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn a_background_import_without_a_dialog_requests_repaints_until_it_finishes() {
    let (base, seen, download) = start_gated_router(64).unwrap();
    let release_download = ReleaseOnDrop(download);
    let lib = temp_dir("background-repaint").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "k", "name": "Home"}})).unwrap();
    session.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": true})).unwrap();
    let mut app = LightcraftApp::new(session, Services::default());
    assert!(app.immich_task.is_none(), "a background import has no dialog task");
    let deadline = std::time::Instant::now() + T;
    while !seen.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|c| c.starts_with("GET /api/assets/a1/original")) {
        assert!(std::time::Instant::now() < deadline, "the worker reached the gated download");
        std::thread::sleep(Duration::from_millis(1));
    }
    let ctx = egui::Context::default();
    // let the context's own first-frame repaint requests go by
    for _ in 0..4 {
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear();
    }
    let mut repaint = false;
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        crate::immich::tick(&mut app, ui.ctx());
        repaint = ui.ctx().has_requested_repaint();
    });
    out.textures_delta.clear();
    assert!(app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none()), "the download is still gated");
    assert!(repaint, "the frame must poll the background import again");
    drop(release_download);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Like [`read_head`], but keeps the headers: the key-replacement test must see which API key
/// authenticated each request.
fn read_full_head(stream: &mut TcpStream) -> Option<String> {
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
    let len = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&buf[..len]).into_owned();
    let declared = head
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let have = buf.len() - (len + 4);
    let mut left = declared.saturating_sub(have);
    while left > 0 {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        left -= n.min(left);
    }
    Some(head)
}

fn header_value<'a>(head: &'a str, name: &str) -> &'a str {
    head.lines().skip(1).filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case(name)).map(|(_, v)| v.trim()).unwrap_or("")
}

const OLD_KEY_ASSETS: &str = r#"{"assets":{"total":1,"count":1,"items":[{"id":"old1","checksum":"co","originalFileName":"OLD.JPG","fileCreatedAt":"2026-01-02T03:04:05.000Z","isFavorite":false,"rating":0,"width":48,"height":32}],"nextPage":null}}"#;
const NEW_KEY_ASSETS: &str = r#"{"assets":{"total":1,"count":1,"items":[{"id":"new1","checksum":"cn","originalFileName":"NEW.JPG","fileCreatedAt":"2026-01-02T03:04:05.000Z","isFavorite":false,"rating":0,"width":48,"height":32}],"nextPage":null}}"#;

#[test]
fn closing_the_browser_leaves_an_automation_import_running() {
    let (base, seen, download) = start_gated_router(64).unwrap();
    let release_download = ReleaseOnDrop(download);
    let lib = temp_dir("automation-close").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "k", "name": "Home"}})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    let r = h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    // an automation client starts the import, not the dialog
    let r = h.request("engine.execute", json!({"command": "immich.import", "params": {"server": "Home", "ids": ["a1"], "background": true}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let requested =
        h.step_until(SETTLE, |_| seen.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|c| c.starts_with("GET /api/assets/a1/original")));
    assert!(requested, "the automation import reached its gated download");
    assert!(h.app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none() && !j.cancelled));

    let r = h.request("ui.dialog.cancel", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.ui.dialog.is_none(), "the browser closes");
    assert!(h.app.immich_task.is_none(), "its workers are let go");
    let job = h.app.session.immich_import.as_ref().expect("the automation import is not the dialog's to drop");
    assert!(job.finished.is_none() && !job.cancelled, "closing the browser neither abandons nor cancels it");

    drop(release_download);
    let done = h.step_until(SETTLE, |h| h.app.session.catalog.len() == 1);
    assert!(done, "the automation import still lands");
    assert!(h.app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_some() && !j.cancelled));
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn an_automation_import_is_not_shown_as_the_dialogs_progress() {
    let (base, seen, download) = start_gated_router(64).unwrap();
    let release_download = ReleaseOnDrop(download);
    let lib = temp_dir("automation-progress").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "k", "name": "Home"}})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    h.settle(SETTLE);
    let r = h.request("engine.execute", json!({"command": "immich.import", "params": {"server": "Home", "ids": ["a1"], "background": true}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let requested =
        h.step_until(SETTLE, |_| seen.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|c| c.starts_with("GET /api/assets/a1/original")));
    assert!(requested, "the automation import reached its gated download");

    let job_id = h.app.session.immich_import.as_ref().map(|j| j.id).expect("the automation job runs");
    let inspect = h.request("ui.inspect", json!({}), T);
    assert_eq!(inspect["result"]["immich"]["phase"], "browsing", "{inspect}");
    assert_eq!(inspect["result"]["immichImport"]["id"], job_id, "{inspect}");
    assert_eq!(inspect["result"]["immichImport"]["total"], 1, "{inspect}");
    assert!(inspect["result"]["immichImport"]["finished"].is_null(), "{inspect}");
    let widgets = h.request("ui.widgets", json!({"filter": "immich"}), T);
    let ids: Vec<&str> = widgets["result"].as_array().into_iter().flatten().filter_map(|w| w["id"].as_str()).collect();
    assert!(!ids.iter().any(|id| id.contains("immichProgressHead")), "{ids:?}");
    assert!(!ids.iter().any(|id| id.contains("immichCancel")), "{ids:?}");

    drop(release_download);
    let finished = h.step_until(SETTLE, |h| h.app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_some()));
    assert!(finished, "the automation import finishes");
    assert!(!h.app.immich_task.as_ref().is_some_and(|t| t.import_done), "the dialog does not reflect it");
    assert!(!h.app.ui.toast.as_ref().is_some_and(|t| t.0.contains("from Immich")), "{:?}", h.app.ui.toast);
    let inspect = h.request("ui.inspect", json!({}), T);
    assert_eq!(inspect["result"]["immichImport"]["id"], job_id, "{inspect}");
    assert_eq!(inspect["result"]["immichImport"]["finished"]["report"]["imported"].as_array().map(Vec::len), Some(1), "{inspect}");

    let r = h.request("ui.dialog.cancel", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.ui.dialog.is_none(), "the browser closes");
    assert!(h.app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_some()), "the finished automation job is left in the session");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn a_dialog_owned_import_cancels_and_its_finished_job_is_let_go() {
    let (base, seen, download) = start_gated_router(64).unwrap();
    let release_download = ReleaseOnDrop(download);
    let lib = temp_dir("owned-cancel").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "k", "name": "Home"}})).unwrap();
    session.execute("immich.verify", &json!({"server": "Home"})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    h.settle(SETTLE);
    h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    assert!(h.step_until(SETTLE, |h| assets(h).iter().any(|id| id == "a1")), "the page loads");
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "immich:0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.clickWidget", json!({"id": "button:immichImport"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let requested =
        h.step_until(SETTLE, |_| seen.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|c| c.starts_with("GET /api/assets/a1/original")));
    assert!(requested, "the dialog's own import reached its gated download");

    let r = h.request("ui.clickWidget", json!({"id": "button:immichCancel"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let cancelled = h.step_until(SETTLE, |h| h.app.session.immich_import.as_ref().is_some_and(|j| j.cancelled));
    assert!(cancelled, "Cancel reaches the dialog's own job");

    drop(release_download);
    let done = h.step_until(SETTLE, |h| h.app.immich_task.as_ref().is_some_and(|t| t.import_done));
    assert!(done, "the owned import finishes");
    let r = h.request("ui.dialog.cancel", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.ui.dialog.is_none(), "the browser closes");
    assert!(h.app.session.immich_import.is_none(), "the finished job the dialog owns is released on close");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn the_footer_cancel_stops_the_owned_import_without_discarding_it() {
    let (base, seen, download) = start_gated_router(64).unwrap();
    let release_download = ReleaseOnDrop(download);
    let lib = temp_dir("footer-cancel").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "k", "name": "Home"}})).unwrap();
    session.execute("immich.verify", &json!({"server": "Home"})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    h.settle(SETTLE);
    h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    assert!(h.step_until(SETTLE, |h| assets(h).iter().any(|id| id == "a1")), "the page loads");
    h.settle(SETTLE);
    h.request("ui.clickWidget", json!({"id": "immich:0"}), T);
    let r = h.request("ui.clickWidget", json!({"id": "button:immichImport"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let requested =
        h.step_until(SETTLE, |_| seen.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|c| c.starts_with("GET /api/assets/a1/original")));
    assert!(requested, "the dialog's own import reached its gated download");
    let job_id = h.app.session.immich_import.as_ref().map(|j| j.id).expect("the job is running");

    // The footer says Cancel too. It must take the same stop-and-keep path as the progress
    // view's Cancel, not close the dialog and abandon the run.
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogCancel"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::Immich { .. })), "the browser stays open while the run stops");
    assert!(h.app.immich_task.is_some(), "its task is not dropped");
    let job_state = h.app.session.immich_import.as_ref().map(|j| (j.id, j.cancelled, j.finished.is_some()));
    assert_eq!(job_state, Some((job_id, true, false)), "the same engine job is stopping, not abandoned");

    drop(release_download);
    assert!(h.step_until(SETTLE, |h| h.app.immich_task.as_ref().is_some_and(|t| t.import_done)), "the stopped run finishes");
    let r = h.request("ui.dialog.cancel", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.ui.dialog.is_none(), "Close dismisses the finished browser");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn stale_cancel_flags_are_consumed_without_cancelling_an_automation_import() {
    let (base, seen, download) = start_gated_router(64).unwrap();
    let release_download = ReleaseOnDrop(download);
    let lib = temp_dir("stale-cancel").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "k", "name": "Home"}})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    h.settle(SETTLE);
    let r = h.request("engine.execute", json!({"command": "immich.import", "params": {"server": "Home", "ids": ["a1"], "background": true}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let requested =
        h.step_until(SETTLE, |_| seen.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|c| c.starts_with("GET /api/assets/a1/original")));
    assert!(requested, "the automation import reached its gated download");

    let flag = egui::Id::unique("immich-cancel-requested");
    h.view.ctx.data_mut(|d| d.insert_temp(flag, true));
    h.step();
    assert!(!h.view.ctx.data(|d| d.get_temp::<bool>(flag).unwrap_or(false)), "the frame consumes the stale flag");
    assert!(h.app.session.immich_import.as_ref().is_some_and(|j| !j.cancelled), "an automation import is not the dialog's to cancel");

    let r = h.request("ui.dialog.cancel", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.ui.dialog.is_none(), "the browser closes");
    h.view.ctx.data_mut(|d| d.insert_temp(flag, true));
    h.step();
    assert!(!h.view.ctx.data(|d| d.get_temp::<bool>(flag).unwrap_or(false)), "the no-dialog tick consumes it too");
    assert!(h.app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none() && !j.cancelled));

    drop(release_download);
    let done = h.step_until(SETTLE, |h| h.app.session.catalog.len() == 1);
    assert!(done, "the automation import still lands");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn replacing_a_server_key_invalidates_results_and_rejects_a_stale_import() {
    let (base, seen) = start_server_by(128, move |mut stream, seen| {
        let Some(head) = read_full_head(&mut stream) else { return };
        let path = head.split_whitespace().nth(1).unwrap_or_default().to_string();
        let (p, _) = path.split_once('?').unwrap_or((path.as_str(), ""));
        let key = header_value(&head, "x-api-key").to_string();
        seen.lock().unwrap_or_else(|e| e.into_inner()).push(format!("{p} key={key}"));
        let (status, ctype, body) = match (p, key.as_str()) {
            ("/api/albums", _) => (200, "application/json", br#"[]"#.to_vec()),
            ("/api/search/metadata", "old") => (200, "application/json", OLD_KEY_ASSETS.as_bytes().to_vec()),
            ("/api/search/metadata", "new") => (200, "application/json", NEW_KEY_ASSETS.as_bytes().to_vec()),
            ("/api/assets/old1", "old") => (200, "application/json", br#"{"id":"old1","checksum":"co","originalFileName":"OLD.JPG"}"#.to_vec()),
            ("/api/assets/old1/thumbnail", _) => png(7).map_or((404, "text/plain", Vec::new()), |b| (200, "image/png", b)),
            ("/api/assets/old1/original", _) => png(9).map_or((404, "text/plain", Vec::new()), |b| (200, "image/png", b)),
            ("/api/assets/new1", "new") => (200, "application/json", br#"{"id":"new1","checksum":"cn","originalFileName":"NEW.JPG"}"#.to_vec()),
            ("/api/assets/new1/thumbnail", _) => png(7).map_or((404, "text/plain", Vec::new()), |b| (200, "image/png", b)),
            ("/api/assets/new1/original", "new") => png(9).map_or((404, "text/plain", Vec::new()), |b| (200, "image/png", b)),
            _ => (404, "text/plain", Vec::new()),
        };
        write_response(&mut stream, &response_bytes(status, ctype, &body));
    })
    .unwrap();
    let lib = temp_dir("key-replacement").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "old", "name": "Home"}})).unwrap();
    session.execute("immich.verify", &json!({"server": "Home"})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    h.settle(SETTLE);
    h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    assert!(h.step_until(SETTLE, |h| assets(h) == vec!["old1"]), "the old key's page loads");
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "immich:0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let d = match &h.app.ui.dialog {
        Some(Dialog::Immich { opts }) => (**opts).clone(),
        _ => panic!("the Immich dialog is open"),
    };
    assert_eq!(d.selected_ids(), vec!["old1"]);

    // Same name and URL, a new key: the engine replaces the entry, and no frame runs before the
    // Import the old results would have started.
    let r = h.request("engine.execute", json!({"command": "immich.servers", "params": {"add": {"name": "Home", "url": base, "apiKey": "new"}}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let err = crate::immich::start_import(&mut h.app, &d).unwrap_err();
    assert!(err.contains("settings changed") || err.contains("Search again"), "{err}");
    assert!(
        !seen.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|c| c == "/api/assets/old1/original key=new"),
        "the stale selection is not downloaded with the new key"
    );

    h.step();
    assert!(assets(&h).is_empty(), "the next frame clears the old key's results");
    let now = match &h.app.ui.dialog {
        Some(Dialog::Immich { opts }) => (**opts).clone(),
        _ => panic!("the Immich dialog is open"),
    };
    assert!(now.checked.is_empty(), "the stale selection is cleared");
    assert_eq!(now.page, 1);
    assert!(now.album_id.is_empty());

    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(SETTLE, |h| assets(h) == vec!["new1"]), "the new key's page loads");
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "immich:0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.clickWidget", json!({"id": "button:immichImport"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let done = h.step_until(SETTLE, |h| h.app.immich_task.as_ref().is_some_and(|t| t.import_done));
    assert!(done, "the re-searched import completes");
    let seen = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(seen.iter().any(|c| c == "/api/assets/new1/original key=new"), "{seen:?}");
    assert_eq!(h.app.session.catalog.len(), 1);
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn re_adding_the_same_server_configuration_keeps_results_and_imports() {
    let (base, _seen) = start_router(64).unwrap();
    let lib = temp_dir("same-config").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "k", "name": "Home"}})).unwrap();
    session.execute("immich.verify", &json!({"server": "Home"})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    h.settle(SETTLE);
    h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    assert!(h.step_until(SETTLE, |h| assets(h).iter().any(|id| id == "a1")), "the page loads");
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "immich:0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let before = assets(&h);

    // The same name, URL and key (only `verified` resets) is not a new producing configuration.
    let r = h.request("engine.execute", json!({"command": "immich.servers", "params": {"add": {"name": "Home", "url": base, "apiKey": "k"}}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(assets(&h), before, "the results stay on screen");
    let d = match &h.app.ui.dialog {
        Some(Dialog::Immich { opts }) => (**opts).clone(),
        _ => panic!("the Immich dialog is open"),
    };
    assert_eq!(d.selected_ids(), vec!["a1"], "the selection stays");
    let r = crate::immich::start_import(&mut h.app, &d);
    assert!(r.is_ok(), "the unchanged configuration still imports: {r:?}");
    let done = h.step_until(SETTLE, |h| h.app.immich_task.as_ref().is_some_and(|t| t.import_done));
    assert!(done, "the import completes");
    assert_eq!(h.app.session.catalog.len(), 1);
    let _ = std::fs::remove_dir_all(&lib);
}

/// A library-backed app with the mock server `base` added as `Home` (verified, as a tested server is).
fn app_with_home(base: &str, tag: &str) -> (Headless, PathBuf) {
    let lib = temp_dir(tag).unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "k", "name": "Home"}})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    (Headless::new(app, [1200.0, 800.0], 1.0), lib)
}

#[test]
fn an_import_asked_over_the_control_channel_is_answered_when_its_run_ends() {
    let (base, seen, download) = start_gated_router(64).unwrap();
    let release_download = ReleaseOnDrop(download.clone());
    // (were the download waited for on the UI thread, this frees it after a while and the test fails below instead of hanging)
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(20));
        download.release();
    });
    let (mut h, lib) = app_with_home(&base, "control-import");

    let rx = h.send("engine.execute", json!({"command": "immich.import", "params": {"server": "Home", "ids": ["a1"]}})).unwrap();
    let requested =
        h.step_until(SETTLE, |_| seen.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|c| c.starts_with("GET /api/assets/a1/original")));
    assert!(requested, "the import reached its held download while frames were still being drawn");
    assert!(rx.try_recv().is_err(), "the request is not answered before its run ends");
    assert!(h.app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none()), "it runs as the background run the dialog starts");
    let rows = h.app.session.activity.list();
    assert!(rows.iter().any(|r| r.kind == "import"), "and has a row that can be cancelled: {rows:?}");

    drop(release_download);
    let reply = std::cell::RefCell::new(None);
    let answered = h.step_until(SETTLE, |_| {
        if reply.borrow().is_none() {
            *reply.borrow_mut() = rx.try_recv().ok();
        }
        reply.borrow().is_some()
    });
    assert!(answered, "the request is answered when the run ends");
    let reply = reply.into_inner().expect("an answer");
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(reply["result"]["report"]["imported"].as_array().is_some_and(|a| a.len() == 1), "{reply}");
    assert_eq!(h.app.session.catalog.len(), 1);
    assert!(h.app.immich_replies.is_empty());
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn an_import_that_fails_over_the_control_channel_answers_with_the_reason() {
    let (base, _seen) = start_router(16).unwrap();
    let (mut h, lib) = app_with_home(&base, "control-import-fails");
    // no such asset on the server: nothing can be downloaded, which the run ends with
    let r = h.request("engine.execute", json!({"command": "immich.import", "params": {"server": "Home", "ids": ["nope"]}}), SETTLE);
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().is_some_and(|e| e.contains("immich.import")), "{r}");
    assert!(h.app.immich_replies.is_empty());
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn photo_server_lookups_asked_over_the_control_channel_do_not_hold_the_window() {
    let gate = DownloadGate::closed();
    let held = gate.clone();
    let (base, seen) = start_server_by(16, move |mut stream, seen| {
        let Some(head) = read_head(&mut stream) else { return };
        seen.lock().unwrap_or_else(|e| e.into_inner()).push(head.clone());
        if head.contains("/api/albums") {
            held.wait();
        }
        let (status, ctype, body) = route(&head, None);
        write_response(&mut stream, &response_bytes(status, ctype, &body));
    })
    .unwrap();
    let release = ReleaseOnDrop(gate.clone());
    let (mut h, lib) = app_with_home(&base, "control-lookups");
    // (were the server waited for on the UI thread, this frees it after a while and the test fails below instead of hanging)
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(20));
        gate.release();
    });

    let test = h.send("engine.execute", json!({"command": "immich.test", "params": {"server": "Home"}})).unwrap();
    let albums = h.send("engine.execute", json!({"command": "immich.albums", "params": {"server": "Home"}})).unwrap();
    let asked = h.step_until(SETTLE, |_| seen.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|c| c.contains("/api/albums")).count() >= 2);
    assert!(asked, "both requests reached the server, which holds its album list");
    assert!(test.try_recv().is_err() && albums.try_recv().is_err(), "neither is answered before the server answers");
    assert!(!h.app.session.immich_servers[0].verified, "a test that has not ended verifies nothing");

    drop(release);
    let (test_reply, albums_reply) = (std::cell::RefCell::new(None), std::cell::RefCell::new(None));
    let answered = h.step_until(SETTLE, |_| {
        for (slot, rx) in [(&test_reply, &test), (&albums_reply, &albums)] {
            if slot.borrow().is_none() {
                *slot.borrow_mut() = rx.try_recv().ok();
            }
        }
        test_reply.borrow().is_some() && albums_reply.borrow().is_some()
    });
    assert!(answered, "both are answered once the server is");
    let (test_reply, albums_reply) = (test_reply.into_inner().unwrap(), albums_reply.into_inner().unwrap());
    assert_eq!(test_reply["ok"], true, "{test_reply}");
    assert_eq!(test_reply["result"]["ok"], true, "{test_reply}");
    assert!(h.app.session.immich_servers[0].verified, "a passed test marks the server it tested");
    assert_eq!(albums_reply["result"]["albums"][0]["name"], "Trip", "{albums_reply}");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn a_lookup_of_a_server_that_is_not_configured_is_refused_at_once() {
    let (base, _seen) = start_router(4).unwrap();
    let (mut h, lib) = app_with_home(&base, "control-no-server");
    let r = h.request("engine.execute", json!({"command": "immich.browse", "params": {"server": "Nope"}}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().is_some_and(|e| e.contains("immich.browse")), "{r}");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn an_import_asked_over_the_control_channel_is_refused_while_an_ordinary_import_runs() {
    let (base, seen) = start_router(8).unwrap();
    let (mut h, lib) = app_with_home(&base, "control-import-overlap");
    // an import review's scan is under way: its undo step is closed by length, so a Photo Server batch committed meanwhile would fold into it
    let _scan = crate::dialogs::import::scan_by_hand(&mut h.app, false);
    let r = h.request("engine.execute", json!({"command": "immich.import", "params": {"server": "Home", "ids": ["a1"]}}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().is_some_and(|e| e.contains("An import is running")), "{r}");
    let r = h.request("engine.execute", json!({"command": "immich.import", "params": {"server": "Home", "ids": ["a1"], "background": true}}), T);
    assert_eq!(r["ok"], false, "the background form is refused too: {r}");
    assert!(h.app.session.immich_import.is_none(), "no run started");
    assert!(seen.lock().unwrap_or_else(|e| e.into_inner()).is_empty(), "nothing was asked of the server");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn an_import_with_params_that_are_not_an_object_is_refused_not_a_crash() {
    let (base, seen) = start_router(8).unwrap();
    let (mut h, lib) = app_with_home(&base, "control-import-params");
    for params in [json!([]), json!("x"), json!(7), json!(true)] {
        let r = h.request("engine.execute", json!({"command": "immich.import", "params": params}), T);
        assert_eq!(r["ok"], false, "{params}: {r}");
    }
    assert!(h.app.session.immich_import.is_none(), "no run started");
    assert!(seen.lock().unwrap_or_else(|e| e.into_inner()).is_empty(), "nothing was asked of the server");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn the_dialog_refuses_to_import_while_a_folder_is_being_synchronized() {
    let (base, seen) = start_router(8).unwrap();
    let (mut h, lib) = app_with_home(&base, "dialog-import-sync");
    let run = crate::sync::stall_run(&mut h.app, "trip");
    let r = crate::immich::start_import(&mut h.app, &crate::immich::ImmichDialog::default());
    assert!(r.as_ref().is_err_and(|e| e.contains("synchronized")), "{r:?}");
    h.app.sync_run = None;
    drop(run);
    assert!(h.app.session.immich_import.is_none(), "no run started");
    assert!(seen.lock().unwrap_or_else(|e| e.into_inner()).is_empty(), "nothing was asked of the server");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn a_folder_synchronize_is_refused_while_a_photo_server_import_runs() {
    let (base, _seen, download) = start_gated_router(64).unwrap();
    let _release = ReleaseOnDrop(download);
    let (mut h, lib) = app_with_home(&base, "sync-during-import");
    h.app.session.execute("immich.verify", &json!({"server": "Home"})).unwrap();
    h.app.session.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": true})).unwrap();
    assert!(h.app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none()), "the run is under way");
    let lib_path = lib.to_string_lossy().to_string();
    let r = h.request("engine.execute", json!({"command": "folder.synchronize", "params": {"path": lib_path}}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().is_some_and(|e| e.contains("Photo Server import is running")), "{r}");
    assert!(h.app.sync_run.is_none(), "no synchronize started");
    let _ = std::fs::remove_dir_all(&lib);
}
