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

#[test]
fn browse_select_and_import_round_trip_through_the_dialog() {
    let (base, seen, download) = start_gated_router(64).unwrap();
    let release_download = ReleaseOnDrop(download);
    let lib = temp_dir("e2e").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    session.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "k", "name": "Home"}})).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    // File ▸ Import from Immich… — through the same dispatch the menu uses.
    let r = h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::Immich { .. })));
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
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

    h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let found = h.step_until(SETTLE, |h| assets(h).len() == 4);
    assert!(found, "Home's page shows its four assets");
    // the grid fills the whole in-flight budget, and every worker is held by Home's gate
    let held = h.step_until(SETTLE, |h| h.app.immich_task.as_ref().is_some_and(|t| t.thumbs_in_flight() == 4));
    assert!(held, "Home's thumbnail workers hold the in-flight budget");
    let home_requests = home_seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for id in ["a1", "a2", "a3", "a4"] {
        assert!(
            home_requests.iter().any(|c| c.starts_with(&format!("GET /api/assets/{id}/thumbnail"))),
            "Home saw every gated thumbnail request: {home_requests:?}"
        );
    }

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
    assert_eq!(h.app.immich_task.as_ref().unwrap().thumbs_in_flight(), 0, "the old workers hold no budget");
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
    // The server accepts four thumbnail requests and withholds every response byte, so closing
    // the dialog cannot make those workers observe their cancellation and exit.
    let gate = DownloadGate::closed();
    let (base, seen) = start_held_thumb_router(32, FOUR_ASSETS, gate.clone()).unwrap();
    let release = ReleaseOnDrop(gate.clone());
    let lib = temp_dir("reopen-thumb-budget").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.execute("immich.servers", &json!({"add": {"url": base, "apiKey": "k", "name": "Home"}})).unwrap();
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

    crate::immich::close(&mut h.app);
    assert!(h.app.immich_task.is_none());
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
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.request("engine.execute", json!({"command": "file.importImmich"}), T);
    h.settle(SETTLE); // the dialog sizes itself on its first frame, like any new window
    let r = h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), T);
    assert_eq!(r["ok"], true, "{r}");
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
fn the_integrations_tab_adds_a_server_from_its_form() {
    let (base, _seen) = start_router(8).unwrap();
    let lib = temp_dir("addform").unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.immich_store = Some(lib.join("immich.json"));
    session.open_library(&lib, false).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);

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
    let mut session = lightcraft_engine::Session::new();
    session.immich_store = Some(lib.join("immich.json"));
    session.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:1", "apiKey": "k", "name": "Home"}})).unwrap();
    session.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": true})).unwrap();
    session.cancel_immich_import();
    assert!(
        session.immich_import.as_ref().is_some_and(|j| j.cancelled && j.finished.is_none()),
        "the cancelled run has not been polled to its finish yet"
    );
    let mut app = LightcraftApp::new(session, Services::default());
    assert!(!crate::panels::notices::may_close(&mut app), "a cancelled import is still joining what it downloaded");
    assert!(matches!(&app.quit_prompt, Some(crate::QuitPrompt::Tasks(text)) if text.contains("Importing from Immich")), "{:?}", app.quit_prompt);
    app.quit_confirmed = true;
    assert!(crate::panels::notices::may_close(&mut app), "Quit Anyway still gets the last word");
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
