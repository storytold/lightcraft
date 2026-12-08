//! File ▸ Import from Immich…: browse a self-hosted [Immich](https://immich.app) server and
//! import the chosen assets into the library.
//!
//! The dialog is the state (filters, the browsed page, the selection — it travels with
//! [`crate::state::Dialog`] so it serializes with the UI state); its workers are the app-level
//! [`ImmichTask`], like the import review's [`crate::import::ImportTask`]: every network call
//! runs on a worker thread ([`lightcraft_immich`], native only) and its results arrive over a
//! channel that [`tick`] drains between frames — the UI thread never waits for the network.
//!
//! The import itself goes through the engine's `immich.import` command in background mode — the
//! same command the CLI and MCP run — where the engine's worker downloads and the session joins
//! the files through `library.import`, so de-duplication, the undo step and the durable save
//! behave exactly like any other import. This module only shows that run's progress and Cancel.
//!
//! Cancel is a flag: an in-flight transfer stops at its next chunk, the finished downloads still
//! join, and nothing new is started.
//!
//! Server entries (URL + API key) are the engine's `immich.servers` command's business; this
//! module only reads [`lightcraft_engine::Session::immich_servers`]. Keys never enter a log line,
//! a widget id or an error the dialog shows — the client crate's `Error` Display already keeps
//! them out.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender};

use egui::{Align2, Color32, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use lightcraft_immich::{Client, Limits, SearchQuery};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::panels::dialogs::field;
use crate::state::Dialog;
use crate::theme::Tokens;
use crate::widgets::register;

/// Assets browsed per page (the engine's own default for `immich.browse`).
const PAGE_SIZE: u32 = 60;
/// Thumbnails fetched at once; the rest wait for the next frame.
const THUMB_IN_FLIGHT: usize = 4;
/// The selection cap, as in the engine's `immich.import`.
const MAX_IMPORT_IDS: usize = 10_000;
/// Longest thumbnail edge fetched and decoded.
const THUMB_EDGE: u32 = 192;

/// The dialog's state: filters, the browsed page, the selection. The workers, the textures and
/// the import progress live in [`ImmichTask`] (app-level); this is what [`Dialog::Immich`] carries.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImmichDialog {
    /// The chosen server (its name); "" when none is configured.
    pub server: String,
    /// The album to browse (its id); "" = all of the server.
    pub album_id: String,
    /// …and its name, for the combo's label.
    pub album_name: String,
    /// Favorites only.
    pub favorite: bool,
    /// 0 = any, else 1…5.
    pub rating: u32,
    /// "From" date, typed as `YYYY-MM-DD` (sent as the search's `createdAfter`).
    pub from_date: String,
    /// The page currently shown.
    pub assets: Vec<ImmichAsset>,
    /// Per asset: selected for import.
    pub checked: Vec<bool>,
    /// The asset clicked last: where a Shift-click range starts (as in [`crate::import::ImportDialog::click`]).
    #[serde(skip)]
    pub last_clicked: Option<usize>,
    /// The 1-based page on screen.
    pub page: u32,
    /// A full page came back: Next is worth a click.
    pub maybe_more: bool,
    /// The inline error line (a bad key, an unreachable server, a bad date).
    pub error: Option<String>,
    /// The inline status line (the Test button's answer, …).
    pub info: Option<String>,
}

/// One browsed asset, as far as the grid cares.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImmichAsset {
    pub id: String,
    pub file_name: String,
    pub created_at: Option<String>,
    pub is_favorite: bool,
    pub rating: Option<u32>,
}

/// Parse the dialog's "from" date: `YYYY`, `YYYY-MM` or `YYYY-MM-DD` — a partial date means the
/// start of that year or month ("2024" is 2024-01-01, "2024-06" is 2024-06-01). `None` for
/// anything else (an empty field is not an error — the caller only calls this on non-empty text).
pub fn parse_date(text: &str) -> Option<String> {
    let t = text.trim();
    let b = t.as_bytes();
    // the separators each present length has, and the month/day it defaults to
    let (month, day) = match b.len() {
        4 => ("01", "01"),
        7 => (t.get(5..7)?, "01"),
        10 => (t.get(5..7)?, t.get(8..10)?),
        _ => return None,
    };
    if (b.len() >= 7 && b.get(4) != Some(&b'-')) || (b.len() == 10 && b.get(7) != Some(&b'-')) {
        return None;
    }
    let num = |part: &str| {
        if part.is_empty() || !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        part.parse::<u32>().ok()
    };
    let (year, month, day) = (num(t.get(0..4)?)?, num(month)?, num(day)?);
    let last_day = (1900..=2999).contains(&year).then(|| u32::from(crate::widgets::date_picker::days_in_month(year as i32, month as u8)))?;
    if (1..=12).contains(&month) && (1..=last_day).contains(&day) { Some(format!("{year:04}-{month:02}-{day:02}")) } else { None }
}

impl ImmichDialog {
    /// A click on asset `i` toggles its checkbox; with `shift`, every asset from the last clicked
    /// one to `i` takes `i`'s new state (the file-manager gesture, like [`crate::import::ImportDialog::click`]).
    pub fn click(&mut self, i: usize, shift: bool) {
        if i >= self.assets.len() {
            return;
        }
        let Some(on) = self.checked.get(i).map(|c| !c) else { return };
        let from = if shift { self.last_clicked.filter(|a| *a < self.checked.len()).unwrap_or(i) } else { i };
        for k in from.min(i)..=from.max(i) {
            if let Some(c) = self.checked.get_mut(k) {
                *c = on;
            }
        }
        self.last_clicked = Some(i);
    }
    /// The selected asset ids (in grid order).
    pub fn selected_ids(&self) -> Vec<String> {
        self.assets.iter().zip(&self.checked).filter(|(_, on)| **on).map(|(a, _)| a.id.clone()).collect()
    }
    /// The dialog's filters as a search, for `page` (1-based, clamped). The mapping is pure so it
    /// is testable without a server.
    pub fn query_for(&self, page: u32) -> SearchQuery {
        SearchQuery {
            album_ids: if self.album_id.is_empty() { Vec::new() } else { vec![self.album_id.clone()] },
            is_favorite: self.favorite.then_some(true),
            rating: (self.rating >= 1 && self.rating <= 5).then_some(self.rating),
            // Immich validates createdAfter as an ISO datetime, not a date-only value.
            created_after: parse_date(&self.from_date).map(|d| format!("{d}T00:00:00Z")),
            // LightCraft is a photo app: movies belong to the movie editors, not here
            asset_type: Some("IMAGE".into()),
            page: page.clamp(1, 100_000),
            page_size: PAGE_SIZE.min(1000),
            ..Default::default()
        }
    }
}

/// One album as the combo shows it: (id, name, asset count).
type AlbumRow = (String, String, u32);

/// What a worker brought back for the UI thread to apply.
enum Event {
    Albums {
        generation: u64,
        result: Result<Vec<AlbumRow>, String>,
    },
    Search {
        generation: u64,
        page: u32,
        result: Result<(Vec<ImmichAsset>, bool), String>,
    },
    /// A thumbnail's decoded pixels; `None` = fetch or decode failed (noted, not retried).
    /// `generation` is the server it was asked against — a late answer from a server we left is
    /// not mixed into the current one's cache.
    Thumb {
        generation: u64,
        id: String,
        image: Option<lightcraft_raster::Rgba8>,
        /// Keeps the asset in `thumb_pending` until this event is applied (or dropped with a
        /// worker that could not deliver it).
        ticket: ThumbTicket,
    },
}

/// The Immich dialog's workers and their state (native only — `lightcraft-immich` does not exist
/// on wasm). The dialog opens with it; closing the dialog calls [`close`], which signals the
/// workers' HTTP clients and drops it.
pub struct ImmichTask {
    /// Bumped on every server switch: late answers from the old server are dropped.
    generation: Arc<AtomicU64>,
    rx: Receiver<Event>,
    tx: Sender<Event>,
    /// The server's albums.
    pub albums: Vec<AlbumRow>,
    albums_busy: bool,
    /// A search is in flight.
    searching: bool,
    /// Reload the album list on the next tick (the dialog opened, or the server changed).
    need_albums: bool,
    /// The thumbnails that arrived, by asset id.
    pub thumbs: HashMap<String, egui::TextureHandle>,
    thumb_failed: HashSet<String>,
    thumb_busy: Arc<AtomicUsize>,
    /// Asset ids with a thumbnail request in flight or waiting in the event queue.
    thumb_pending: Arc<Mutex<HashSet<String>>>,
    /// Every worker's HTTP client, so closing the dialog stops the transfers too.
    workers: WorkerCancel,
    /// The last import joined the library (the dialog shows its summary until closed).
    pub(crate) import_done: bool,
    pub total: usize,
    pub done: usize,
    pub imported: usize,
    /// Duplicates the import skipped (already in the library).
    skipped: usize,
    /// One line per asset that could not be imported.
    pub failed: Vec<String>,
    cancelled: bool,
    /// `(url, api key)` the dialog's current server — the workers' target and the thumbs'.
    server_url: String,
    server_key: String,
}

impl std::fmt::Debug for ImmichTask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImmichTask").field("searching", &self.searching).finish()
    }
}

/// The dialog workers' HTTP clients, stopped together by [`close`]. A client registers itself
/// after `Client::new`; if the dialog closed first, it starts already cancelled.
#[derive(Clone, Default)]
struct WorkerCancel {
    state: Arc<Mutex<WorkerCancelState>>,
}

#[derive(Default)]
struct WorkerCancelState {
    closed: bool,
    clients: Vec<Arc<AtomicBool>>,
}

impl WorkerCancel {
    fn register(&self, client: &Client) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            client.set_cancelled(true);
        } else {
            state.clients.push(client.cancel_flag());
        }
    }

    fn cancel(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        for client in state.clients.drain(..) {
            client.store(true, Ordering::Relaxed);
        }
    }
}

/// One asset's place in the thumbnail queue. It travels with [`Event::Thumb`] and leaves the
/// pending set when the event is applied (or when a worker that could not deliver it exits).
struct ThumbTicket {
    pending: Arc<Mutex<HashSet<String>>>,
    id: String,
}

impl Drop for ThumbTicket {
    fn drop(&mut self) {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
    }
}

/// One claimed slot of the in-flight thumbnail budget ([`THUMB_IN_FLIGHT`]). The guard is the
/// *only* release point: it is dropped at the end of the worker thread — even when the worker
/// dies before it answers — so the counter can neither drift open (a dead worker holding its
/// slot forever, repaint after repaint) nor underflow (two threads releasing one claim).
struct ThumbSlot {
    busy: Arc<AtomicUsize>,
}

impl Drop for ThumbSlot {
    fn drop(&mut self) {
        self.busy.fetch_sub(1, Ordering::Relaxed);
    }
}

impl ImmichTask {
    /// `{phase, total, done, failed}` for `ui.inspect`.
    pub fn status(&self, importing: bool) -> Value {
        let phase = if importing {
            "importing"
        } else if self.import_done {
            "finished"
        } else {
            "browsing"
        };
        json!({"phase": phase, "total": self.total, "done": self.done, "failed": self.failed.len()})
    }

    /// A worker is still expected to answer (keep asking for frames).
    fn busy(&self) -> bool {
        self.searching || self.albums_busy || self.thumb_busy.load(Ordering::Relaxed) > 0
    }

    /// Ask for one cell's thumbnail, bounded to [`THUMB_IN_FLIGHT`] at once; the grid asks every
    /// frame, so a request already in flight (or waiting in the event queue) is not repeated.
    fn request_thumb(&mut self, id: &str, ctx: &egui::Context) {
        if self.server_url.is_empty() || self.thumbs.contains_key(id) || self.thumb_failed.contains(id) {
            return;
        }
        {
            let mut pending = self.thumb_pending.lock().unwrap_or_else(|e| e.into_inner());
            if pending.contains(id) {
                return;
            }
            // claim a slot (check and add are one step, so the bound holds between frames)
            if self.thumb_busy.fetch_add(1, Ordering::Relaxed) >= THUMB_IN_FLIGHT {
                self.thumb_busy.fetch_sub(1, Ordering::Relaxed);
                return;
            }
            pending.insert(id.to_string());
        }
        let tx = self.tx.clone();
        let (id, url, key) = (id.to_string(), self.server_url.clone(), self.server_key.clone());
        let generation = self.generation.load(Ordering::Relaxed);
        // The slot guard releases the budget when the worker exits. The ticket travels with the
        // event, so a successful send stays pending until tick applies the pixels; a failed send
        // (or a worker that dies first) drops it right here.
        let slot = ThumbSlot { busy: self.thumb_busy.clone() };
        let ticket = ThumbTicket { pending: self.thumb_pending.clone(), id: id.clone() };
        let workers = self.workers.clone();
        let _ = spawn("lc-immich-thumb", ctx, move || {
            let image = lightcraft_engine::guard::catch("immich thumbnail", || {
                let c = Client::new(&url, &key, Limits::default()).map_err(|e| e.to_string())?;
                workers.register(&c);
                let mut buf: Vec<u8> = Vec::new();
                c.thumbnail(&id, "preview", &mut buf, |_| {}).map_err(|e| e.to_string())?;
                lightcraft_codecs::decode_thumbnail(&buf, THUMB_EDGE).map(|th| th.image).map_err(|e| e.to_string())
            })
            .flatten()
            .ok();
            let _ = tx.send(Event::Thumb { generation, id, image, ticket });
            drop(slot);
        });
        // a failed spawn drops the closure (and both guards) right here — the slot and the
        // pending id are released either way, exactly once
    }

    /// Thumbnails asked for but not answered yet (for tests: the bound must hold).
    pub fn thumbs_in_flight(&self) -> usize {
        self.thumb_busy.load(Ordering::Relaxed)
    }
}

/// The configured server a dialog names (by name, or the lone one when it names none).
fn server_url_key(session: &lightcraft_engine::Session, sel: &str) -> Result<(String, String), String> {
    let list = &session.immich_servers;
    if list.is_empty() {
        return Err("no Immich server is configured yet — add and test one in Settings → Integrations".into());
    }
    let sel = sel.trim();
    let found = if sel.is_empty() {
        list.first()
    } else {
        list.iter().find(|s| s.name.eq_ignore_ascii_case(sel) || s.url.trim_end_matches('/') == sel.trim_end_matches('/'))
    };
    let s = found.ok_or_else(|| {
        format!("unknown Immich server `{sel}` (configured: {})", list.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", "))
    })?;
    Ok((s.url.clone(), s.api_key.clone()))
}

/// Spawn `f` on its own thread; it repaints once it is done. A spawn failure is an error the
/// caller shows (no thread silently missing).
fn spawn(name: &str, ctx: &egui::Context, f: impl FnOnce() + Send + 'static) -> Result<(), String> {
    let ctx = ctx.clone();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            f();
            ctx.request_repaint();
        })
        .map(|_| ())
        .map_err(|e| format!("could not start: {e}"))
}

/// Write an error / status line into the open Immich dialog (if it is still the open one).
fn set_dialog_lines(app: &mut LightcraftApp, error: Option<String>, info: Option<String>) {
    if let Some(Dialog::Immich { opts }) = app.ui.dialog.as_mut() {
        opts.error = error;
        opts.info = info;
    }
}

/// Ask for the albums of `url` on a worker ([`tick`] applies [`Event::Albums`]).
fn start_albums(task: &mut ImmichTask, ctx: &egui::Context) {
    let (generation, tx) = (task.generation.load(Ordering::Relaxed), task.tx.clone());
    let (url, key) = (task.server_url.clone(), task.server_key.clone());
    let workers = task.workers.clone();
    task.albums_busy = true;
    if let Err(e) = spawn("lc-immich-albums", ctx, move || {
        let r = lightcraft_engine::guard::catch("immich albums", move || {
            let c = Client::new(&url, &key, Limits::default()).map_err(|e| e.to_string())?;
            workers.register(&c);
            let list = c.albums().map_err(|e| e.to_string())?;
            Ok(list.into_iter().map(|a| (a.id, a.album_name, a.asset_count)).collect::<Vec<_>>())
        });
        let _ = tx.send(Event::Albums { generation, result: r.flatten() });
    }) {
        task.albums_busy = false;
        log::warn!("immich: {e}");
    }
}

/// Ask for one search page on a worker ([`tick`] applies [`Event::Search`]).
fn start_search(task: &mut ImmichTask, query: SearchQuery, ctx: &egui::Context) {
    let (generation, tx) = (task.generation.load(Ordering::Relaxed), task.tx.clone());
    let (url, key) = (task.server_url.clone(), task.server_key.clone());
    let page = query.page;
    let workers = task.workers.clone();
    task.searching = true;
    if let Err(e) = spawn("lc-immich-search", ctx, move || {
        let r = lightcraft_engine::guard::catch("immich search", move || {
            let c = Client::new(&url, &key, Limits::default()).map_err(|e| e.to_string())?;
            workers.register(&c);
            let paged = c.search(&query).map_err(|e| e.to_string())?;
            let assets = paged
                .items
                .into_iter()
                .map(|a| ImmichAsset {
                    id: a.id,
                    file_name: a.original_file_name,
                    created_at: a.file_created_at,
                    is_favorite: a.is_favorite,
                    rating: a.rating,
                })
                .collect();
            Ok((assets, paged.maybe_more))
        });
        let _ = tx.send(Event::Search { generation, page, result: r.flatten() });
    }) {
        task.searching = false;
        log::warn!("immich: {e}");
    }
}

/// Open the dialog (File ▸ Import from Immich…). A running import is left running — the browser
/// must not silently cancel a transfer a user is watching — so opening it while one is in flight
/// is refused (cancel from the activity stack, or wait); otherwise the dialog opens fresh.
pub fn open(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    if app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none()) {
        return Err(crate::i18n::tr("An Immich import is running — wait for it to finish, or cancel it.").to_string());
    }
    close(app);
    let wanted = p.get("server").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let server = if wanted.is_empty() {
        app.session.immich_servers.first().map(|s| s.name.clone()).unwrap_or_default()
    } else {
        server_url_key(&app.session, &wanted)?;
        wanted
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let (url, key) = server_url_key(&app.session, &server).unwrap_or_default();
    app.immich_task = Some(ImmichTask {
        generation: Arc::new(AtomicU64::new(1)),
        rx,
        tx,
        albums: Vec::new(),
        albums_busy: false,
        searching: false,
        need_albums: !server.is_empty(),
        thumbs: HashMap::new(),
        thumb_failed: HashSet::new(),
        thumb_busy: app.immich_thumb_busy.clone(),
        thumb_pending: Arc::new(Mutex::new(HashSet::new())),
        workers: WorkerCancel::default(),
        import_done: false,
        total: 0,
        done: 0,
        imported: 0,
        skipped: 0,
        failed: Vec::new(),
        cancelled: false,
        server_url: url,
        server_key: key,
    });
    app.ui.dialog = Some(Dialog::Immich { opts: Box::new(ImmichDialog { server, ..Default::default() }) });
    Ok(json!({"dialog": "immich"}))
}

/// Close the dialog: stop any running worker and let go of the task. A running import stops
/// with it (its uncommitted downloads are dropped with it); completed ones stay imported — they
/// joined the catalog through `library.import` as the engine committed them.
pub fn close(app: &mut LightcraftApp) {
    if let Some(mut job) = app.session.immich_import.take().filter(|j| j.finished.is_none()) {
        job.abandon(&mut app.session);
    }
    if let Some(task) = app.immich_task.take() {
        task.workers.cancel();
    }
}

/// Start importing the selected assets (the dialog's Import button / `ui.dialog.confirm`); the
/// dialog stays open and shows the progress. The work goes through the engine's `immich.import`
/// in background mode — the same command the CLI and MCP run — so there is one import path.
pub fn start_import(app: &mut LightcraftApp, d: &ImmichDialog) -> Result<Value, String> {
    let ids = d.selected_ids();
    if ids.is_empty() {
        return Err("no photos selected".into());
    }
    if ids.len() > MAX_IMPORT_IDS {
        return Err(format!("too many photos selected ({}); select at most {MAX_IMPORT_IDS}", ids.len()));
    }
    if app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none()) {
        return Err("the import is already running".into());
    }
    server_url_key(&app.session, &d.server)?;
    // reset the dialog's import state, then dispatch the engine command (which needs the whole
    // app, so the borrow above must end first)
    {
        let task = app.immich_task.as_mut().ok_or("the Immich dialog is not open")?;
        task.import_done = false;
        task.total = ids.len();
        task.done = 0;
        task.imported = 0;
        task.skipped = 0;
        task.failed.clear();
        task.cancelled = false;
    }
    if let Some(Dialog::Immich { opts }) = app.ui.dialog.as_mut() {
        // the previous run's failure must not be shown over this run's progress
        opts.error = None;
    }
    app.run("immich.import", json!({ "server": d.server, "ids": ids, "background": true }))
}

/// Advance the Immich dialog (called every frame): start the jobs the dialog asked for, apply
/// what its workers brought back, and take in the import run the engine drives.
pub fn tick(app: &mut LightcraftApp, ctx: &egui::Context) {
    // a settings-tab Test that finished while nobody was looking gets its verify here
    verify_fresh_settings_tests(app, ctx);
    // the import runs in the engine (its worker downloads, the session commits): take in what it
    // brought back whether or not the dialog is open
    app.session.poll_immich_import();
    let Some(mut task) = app.immich_task.take() else {
        // a background import has no dialog task to keep the frames coming
        if app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none()) {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }
        return;
    };
    // the Cancel button asks for this; the work happens here, not in the paint pass
    if take_flag(ctx, CANCEL_FLAG) {
        task.cancelled = true;
        app.session.cancel_immich_import();
    }
    // (re)load the albums when the dialog opened or the server changed
    if task.need_albums && !task.albums_busy && !task.server_url.is_empty() {
        task.need_albums = false;
        start_albums(&mut task, ctx);
    }
    // reflect the engine's import job in the dialog, and close it out when it ends
    if let Some(job) = app.session.immich_import.as_ref() {
        task.done = job.done;
        task.cancelled = job.cancelled;
        if let Some(finished) = job.finished.as_ref() {
            reflect_finished(app, &mut task, ctx, finished.clone());
        }
    }
    let mut handled = 0usize;
    while let Ok(ev) = task.rx.try_recv() {
        handled += 1;
        match ev {
            Event::Albums { generation, result } => {
                if generation != task.generation.load(Ordering::Relaxed) {
                    continue;
                }
                task.albums_busy = false;
                match result {
                    Ok(list) => task.albums = list,
                    Err(e) => set_dialog_lines(app, Some(e), None),
                }
            }
            Event::Search { generation, page, result } => {
                if generation != task.generation.load(Ordering::Relaxed) {
                    continue;
                }
                task.searching = false;
                match result {
                    Ok((assets, more)) => {
                        if let Some(Dialog::Immich { opts }) = app.ui.dialog.as_mut() {
                            opts.assets = assets;
                            opts.checked = vec![false; opts.assets.len()];
                            opts.last_clicked = None;
                            opts.page = page;
                            opts.maybe_more = more;
                            opts.error = None;
                        }
                    }
                    Err(e) => set_dialog_lines(app, Some(e), None),
                }
            }
            Event::Thumb { generation, id, image, ticket } => {
                // the budget slot was already released by the worker's guard — applying the
                // event must not touch the counter again
                if generation != task.generation.load(Ordering::Relaxed) {
                    continue;
                }
                match image {
                    Some(img) => {
                        let color = std::sync::Arc::new(egui::ColorImage::from_rgba_unmultiplied([img.width, img.height], &img.as_bytes()));
                        let tex = ctx.load_texture(format!("immich-thumb-{id}"), color, egui::TextureOptions::LINEAR);
                        if task.thumbs.len() > 3000 {
                            task.thumbs.clear();
                        }
                        task.thumbs.insert(id, tex);
                    }
                    None => {
                        task.thumb_failed.insert(id);
                    }
                }
                // the pixels are in the cache now; a later frame may ask for this id again
                drop(ticket);
            }
        }
        if handled >= 64 {
            ctx.request_repaint();
            break;
        }
    }
    // the import job repaints itself while it moves (like the search and album workers do); a
    // finished job stays in the session until the dialog closes, but has nothing left to poll
    if task.busy() || app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none()) {
        ctx.request_repaint_after(std::time::Duration::from_millis(80));
    }
    app.immich_task = Some(task);
}

/// The engine finished the import (or gave up): fold its result into the dialog's summary. The
/// engine has already merged exactly its own commits into one undo step, so the UI must not merge
/// anything here — an Auto Import that landed during the download keeps its own step.
fn reflect_finished(app: &mut LightcraftApp, task: &mut ImmichTask, ctx: &egui::Context, finished: Value) {
    if task.import_done {
        return;
    }
    task.import_done = true;
    task.done = task.total;
    if let Some(report) = finished.get("report") {
        let len = |k: &str| report[k].as_array().map_or(0, Vec::len);
        // a photo brought back from the trash joins the library just like a new import
        task.imported += len("imported") + len("restored");
        task.skipped += len("duplicates");
        for entry in report["failed"].as_array().into_iter().flatten() {
            // the report's `failed` is (path, reason) pairs: the file name and the library's
            // own reason ("Heif files are not supported yet"), never a generic stand-in
            let (path, reason) = entry
                .as_array()
                .map(|a| (a.first().and_then(Value::as_str).unwrap_or(""), a.get(1).and_then(Value::as_str).unwrap_or("import failed")))
                .unwrap_or(("", "import failed"));
            let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
            task.failed.push(format!("{name}: {reason}"));
        }
    }
    // the fetch failures: the server's own words, per asset
    for f in finished.get("failed").and_then(Value::as_array).into_iter().flatten() {
        let id = f.get("id").and_then(Value::as_str).unwrap_or("");
        let error = f.get("error").and_then(Value::as_str).unwrap_or("the download failed");
        task.failed.push(format!("{id}: {error}"));
    }
    if let Some(e) = finished.get("error") {
        set_dialog_lines(app, Some(e.as_str().unwrap_or("the import failed").to_string()), None);
    }
    if task.imported > 0 {
        let plural = if task.imported == 1 { "" } else { "s" };
        app.toast(ctx, crate::i18n::tr_format!("Added {} photo{} from Immich.", task.imported, plural));
    }
}

/// The dialog body: server / album / filters, the paged asset grid with selectable thumbnails,
/// and the footer. While importing it shows the progress instead.
pub fn body(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImmichDialog) {
    let t = Tokens::get(ui.ctx());
    let importing = app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none());
    let finished = app.immich_task.as_ref().is_some_and(|x| x.import_done);
    if importing || finished {
        let error = if finished { d.error.as_deref() } else { None };
        import_progress(app, ui, error);
        return;
    }

    let servers: Vec<String> = app.session.immich_servers.iter().map(|s| s.name.clone()).collect();
    let albums: Vec<AlbumRow> = app.immich_task.as_ref().map(|x| x.albums.clone()).unwrap_or_default();
    let searching = app.immich_task.as_ref().is_some_and(|x| x.searching);

    if servers.is_empty() {
        ui.label(egui::RichText::new(crate::i18n::tr("No Immich server is configured yet.")).color(t.text_label));
        ui.label(
            egui::RichText::new(crate::i18n::tr(
                "Add your server in Settings → Integrations, then Test it — File → Import from Immich unlocks once it answers.",
            ))
            .color(t.text_dim)
            .small(),
        );
        return;
    }

    // Row 1: the server, and Test against it
    let mut picked_server: Option<String> = None;
    field(ui, "Server", |ui| {
        let cur = if d.server.is_empty() { crate::i18n::tr("None").to_string() } else { d.server.clone() };
        crate::widgets::dropdown_menu(ui, "combo:immichServer", "Server", &cur, None, |ui| {
            for name in &servers {
                let id = format!("button:immichServer-{name}");
                if crate::widgets::menu_row(ui, ("immich-server", name.as_str()), Some(&id), name, None, &d.server == name, true) {
                    picked_server = Some(name.clone());
                }
            }
        });
    });
    if let Some(name) = picked_server {
        d.server = name;
        d.album_id.clear();
        d.album_name.clear();
        d.assets.clear();
        d.checked.clear();
        d.page = 1;
        d.maybe_more = false;
        d.error = None;
        d.info = None;
        if let Some(task) = app.immich_task.as_mut() {
            task.generation.fetch_add(1, Ordering::Relaxed);
            // The old server's workers may still be finishing. Cancel them and give the new
            // server its own dedupe set: late events are stale by generation, and their tickets
            // must not suppress the same asset ids on the new server. The budget stays app-wide,
            // so old workers keep their claimed slots until they exit.
            task.workers.cancel();
            task.workers = WorkerCancel::default();
            task.thumb_pending = Arc::new(Mutex::new(HashSet::new()));
            task.albums.clear();
            task.albums_busy = false;
            task.thumbs.clear();
            task.thumb_failed.clear();
            task.searching = false;
            match server_url_key(&app.session, &d.server) {
                Ok((u, k)) => {
                    task.server_url = u;
                    task.server_key = k;
                    task.need_albums = true;
                }
                Err(e) => d.error = Some(e),
            }
        }
    }
    // Row 2: the album to browse
    let mut picked_album: Option<Option<(String, String)>> = None;
    field(ui, "Album", |ui| {
        let cur = if d.album_id.is_empty() { crate::i18n::tr("All").to_string() } else { d.album_name.clone() };
        crate::widgets::dropdown_menu(ui, "combo:immichAlbum", "Album", &cur, None, |ui| {
            if crate::widgets::menu_row(
                ui,
                "immich-album-all",
                Some("button:immichAlbum-all"),
                crate::i18n::tr("All albums"),
                None,
                d.album_id.is_empty(),
                true,
            ) {
                picked_album = Some(None);
            }
            for (id, name, count) in &albums {
                let label = format!("{name} ({count})");
                let widget = format!("button:immichAlbum-{id}");
                if crate::widgets::menu_row(ui, ("immich-album", id.as_str()), Some(&widget), &label, None, &d.album_id == id, true) {
                    picked_album = Some(Some((id.clone(), name.clone())));
                }
            }
        });
    });
    match picked_album {
        Some(None) => {
            d.album_id.clear();
            d.album_name.clear();
        }
        Some(Some((id, name))) => {
            d.album_id = id;
            d.album_name = name;
        }
        None => {}
    }
    // Row 3: favorite · rating · from · Search
    let mut search_page: Option<u32> = None;
    ui.horizontal(|ui| {
        let r = ui.checkbox(&mut d.favorite, crate::i18n::tr("Favorites only"));
        register(ui, "check:immichFavorite", r.rect);
        let cur = if d.rating == 0 { crate::i18n::tr("Any rating").to_string() } else { "★".repeat(d.rating as usize) };
        let mut rate: Option<u32> = None;
        crate::widgets::dropdown_menu(ui, "combo:immichRating", "Rating", &cur, None, |ui| {
            if crate::widgets::menu_row(
                ui,
                "immich-rating-any",
                Some("button:immichRating-any"),
                crate::i18n::tr("Any rating"),
                None,
                d.rating == 0,
                true,
            ) {
                rate = Some(0);
            }
            for n in 1..=5u32 {
                let label = "★".repeat(n as usize);
                let id = format!("button:immichRating-{n}");
                if crate::widgets::menu_row(ui, ("immich-rating", n), Some(&id), &label, None, d.rating == n, true) {
                    rate = Some(n);
                }
            }
        });
        if let Some(n) = rate {
            d.rating = n;
        }
        let r = ui
            .add(egui::TextEdit::singleline(&mut d.from_date).hint_text(crate::i18n::tr("From (YYYY, YYYY-MM or YYYY-MM-DD)")).desired_width(170.0));
        register(ui, "field:immichFrom", r.rect);
        let r = ui.add_enabled(!searching, egui::Button::new(crate::i18n::tr("Search")));
        register(ui, "button:immichSearch", r.rect);
        if r.clicked() {
            if !d.from_date.trim().is_empty() && parse_date(&d.from_date).is_none() {
                d.error = Some(crate::i18n::tr("Enter the date as YYYY, YYYY-MM or YYYY-MM-DD, or leave it empty.").to_string());
            } else {
                search_page = Some(1);
            }
        }
    });
    // paging and the status lines
    ui.horizontal(|ui| {
        let prev = ui.add_enabled(d.page > 1 && !searching, egui::Button::new("‹"));
        register(ui, "button:immichPrev", prev.rect);
        let next = ui.add_enabled(d.maybe_more && !searching, egui::Button::new("›"));
        register(ui, "button:immichNext", next.rect);
        ui.label(egui::RichText::new(crate::i18n::tr_format!("Page {}", d.page)).color(t.text_dim));
        if searching {
            ui.label(egui::RichText::new(crate::i18n::tr("Searching…")).color(t.text_dim));
        } else if !d.assets.is_empty() {
            let sel = d.selected_ids().len();
            ui.label(egui::RichText::new(crate::i18n::tr_format!("{} on this page · {} selected", d.assets.len(), sel)).color(t.text_dim));
        }
        if prev.clicked() {
            search_page = Some(d.page.saturating_sub(1).max(1));
        }
        if next.clicked() {
            search_page = Some(d.page + 1);
        }
    });
    if let Some(page) = search_page {
        let query = d.query_for(page);
        match server_url_key(&app.session, &d.server) {
            Ok(_) => {
                if let Some(task) = app.immich_task.as_mut() {
                    start_search(task, query, ui.ctx());
                }
            }
            Err(e) => d.error = Some(e),
        }
    }
    if let Some(e) = &d.error {
        let r = ui.label(egui::RichText::new(e.as_str()).color(t.caution));
        register(ui, "label:immichError", r.rect);
    }
    if let Some(s) = &d.info {
        ui.label(egui::RichText::new(s.as_str()).color(t.text_dim));
    }
    // the asset grid
    asset_grid(app, ui, d);
    // footer: the selection and the Import button (`ui.dialog.confirm` starts the same import)
    ui.add_space(4.0);
    let n = d.selected_ids().len();
    let plural = if n == 1 { "" } else { "s" };
    let label = crate::i18n::tr_format!("Import {} Photo{}", n, plural);
    let mut clicked = false;
    let h = ui.spacing().interact_size.y.max(24.0);
    ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), h), egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let r = ui.add_enabled(n > 0 && !searching, egui::Button::new(label.as_str()));
        register(ui, "button:immichImport", r.rect);
        clicked = r.clicked();
    });
    if clicked {
        match start_import(app, d) {
            Ok(_) => d.error = None,
            Err(e) => d.error = Some(e),
        }
    }
}

/// Set a button's request flag (egui memory, so it belongs to this app — a second app in the
/// same process, like a parallel test, never sees it).
fn request_flag(ctx: &egui::Context, flag: &str) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(flag), true));
}

/// Read and clear a request flag.
fn take_flag(ctx: &egui::Context, flag: &str) -> bool {
    let id = egui::Id::unique(flag);
    let v = ctx.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    if v {
        ctx.data_mut(|d| d.insert_temp(id, false));
    }
    v
}

/// The Cancel button sets this; [`tick`] (which owns the task) takes it.
const CANCEL_FLAG: &str = "immich-cancel-requested";

/// The import phase of the dialog: a status line, the failures, and Cancel. The progress bar
/// itself lives in the activity stack (the engine holds a row for the run, docs/background-tasks.md),
/// so the dialog does not draw its own.
fn import_progress(app: &mut LightcraftApp, ui: &mut egui::Ui, error: Option<&str>) {
    let t = Tokens::get(ui.ctx());
    let Some(task) = &app.immich_task else { return };
    let head: String = if task.import_done {
        crate::i18n::tr("Done.").to_string()
    } else if task.cancelled {
        crate::i18n::tr("Stopping…").to_string()
    } else {
        crate::i18n::tr_format!("Adding photos… {} of {}", task.done, task.total)
    };
    let r = ui.label(egui::RichText::new(head).color(t.text));
    register(ui, "label:immichProgressHead", r.rect);
    let summary = crate::i18n::tr_format!("Imported {} · {} already in the library · {} failed", task.imported, task.skipped, task.failed.len());
    let r = ui.label(egui::RichText::new(summary).color(t.text_dim));
    register(ui, "label:immichSummary", r.rect);
    if let Some(error) = error.filter(|e| !e.is_empty()) {
        let r = ui.label(egui::RichText::new(error).color(t.caution));
        register(ui, "label:immichProgressError", r.rect);
    }
    if !task.failed.is_empty() {
        egui::ScrollArea::vertical().id_salt("immich-failed").max_height(90.0).show(ui, |ui| {
            for line in &task.failed {
                ui.label(egui::RichText::new(line.as_str()).color(t.caution).small());
            }
        });
    }
    if !task.import_done {
        let r = ui.add_enabled(!task.cancelled, egui::Button::new(crate::i18n::tr("Cancel")));
        register(ui, "button:immichCancel", r.rect);
        if r.clicked() {
            request_flag(ui.ctx(), CANCEL_FLAG);
        }
    }
}

/// The browsed assets as a selectable grid of thumbnails (fetched on workers, bounded in flight;
/// the grid only asks for the cells in view).
fn asset_grid(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImmichDialog) {
    let n = d.assets.len();
    if n == 0 {
        return;
    }
    let cell = 116.0;
    let avail = ui.available_width();
    let cols = ((avail + 6.0) / (cell + 6.0)).floor().max(1.0) as usize;
    let rows = n.div_ceil(cols);
    egui::ScrollArea::vertical().id_salt("immich-grid").max_height(330.0).auto_shrink([false, false]).show_viewport(ui, |ui, viewport| {
        let (area, _) = ui.allocate_exact_size(vec2(avail, rows as f32 * (cell + 22.0)), Sense::hover());
        for i in 0..n {
            let (c, r) = (i % cols, i / cols);
            let local = Rect::from_min_size(pos2(c as f32 * (cell + 6.0), r as f32 * (cell + 22.0)), vec2(cell, cell + 18.0));
            if !local.intersects(viewport.expand(cell)) {
                continue;
            }
            let rect = local.translate(area.min.to_vec2());
            asset_cell(app, ui, d, i, rect);
        }
    });
}

fn asset_cell(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImmichDialog, i: usize, rect: Rect) {
    let t = Tokens::get(ui.ctx());
    let Some(a) = d.assets.get(i).cloned() else { return };
    let img = Rect::from_min_size(rect.min, vec2(rect.width(), rect.width()));
    let resp = ui.interact(img, egui::Id::unique(("immich-cell", i)), Sense::click());
    register(ui, format!("immich:{i}"), img);
    let on = d.checked.get(i).copied().unwrap_or(false);
    // screen readers name the cell with its file and its state (the grid's own cells do the same)
    let spoken = format!("{} — {}", a.file_name, if on { crate::i18n::tr("selected for import") } else { crate::i18n::tr("not selected") });
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), on, &spoken));
    let p = ui.painter();
    p.rect_filled(img, 3.0, Color32::from_gray(30));
    // thumbnail (a worker job; the grid only asks for the cells in view)
    if let Some(task) = app.immich_task.as_mut() {
        task.request_thumb(&a.id, ui.ctx());
        if let Some(tex) = task.thumbs.get(&a.id) {
            let [tw, th] = tex.size();
            let (tw, th) = (tw as f32, th as f32);
            let s = ((img.width() - 8.0) / tw).min((img.height() - 8.0) / th);
            let fit = Rect::from_center_size(img.center(), vec2(tw * s, th * s));
            p.image(tex.id(), fit, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
    }
    if on {
        p.rect_stroke(img, 3.0, Stroke::new(2.0, t.accent), StrokeKind::Inside);
    }
    // checkbox
    let cb = Rect::from_min_size(img.min + vec2(6.0, 6.0), vec2(16.0, 16.0));
    p.rect(cb, 3.0, if on { t.accent } else { Color32::from_black_alpha(150) }, Stroke::new(1.0, Color32::from_gray(200)), StrokeKind::Inside);
    if on {
        p.line_segment([cb.left_center() + vec2(3.5, 0.5), cb.center_bottom() + vec2(-1.0, -4.0)], Stroke::new(2.0, Color32::WHITE));
        p.line_segment([cb.center_bottom() + vec2(-1.0, -4.0), cb.right_top() + vec2(-3.5, 4.0)], Stroke::new(2.0, Color32::WHITE));
    }
    if a.is_favorite {
        let g = p.layout_no_wrap("★".to_string(), t.font(12.0), Color32::from_rgb(250, 200, 60));
        p.galley(pos2(img.right() - g.size().x - 6.0, img.top() + 4.0), g, Color32::WHITE);
    }
    let name: String = a.file_name.chars().take(18).collect();
    let name = if a.file_name.chars().count() > 18 { format!("{name}…") } else { name };
    p.text(pos2(rect.left() + 2.0, img.bottom() + 8.0), Align2::LEFT_CENTER, name, t.font(10.5), t.text_label);
    let mut tip = a.file_name.clone();
    if let Some(c) = &a.created_at {
        tip.push('\n');
        tip.push_str(&c.replace('T', " "));
    }
    let resp = resp.on_hover_text(tip);
    if resp.clicked() {
        let shift = ui.input(|input| input.modifiers.shift);
        d.click(i, shift);
    }
}

// ---------------------------------------------------------------------------
// Settings ▸ Integrations
// ---------------------------------------------------------------------------

/// One Test outcome from the Integrations tab: written by the worker thread, read every frame.
#[derive(Clone, Debug)]
struct SettingsTest {
    /// The test is still running.
    pending: bool,
    /// A success (the server's version) or the failure's error line.
    ok: bool,
    message: String,
    /// A success whose `immich.verify` has not run yet — the first [`tick`] after it runs it.
    fresh: bool,
    /// The exact server configuration this result belongs to. A same-name replacement must not
    /// inherit a success (or a status line) from the URL/key that was actually tested.
    url: String,
    api_key: String,
}

/// The tab's test outcomes, in egui memory so they live as long as the app (never on disk).
fn settings_tests(ctx: &egui::Context) -> Option<Arc<Mutex<HashMap<String, SettingsTest>>>> {
    ctx.data(|d| d.get_temp::<Arc<Mutex<HashMap<String, SettingsTest>>>>(egui::Id::unique("immich-settings-tests")))
}

/// Settings ▸ Integrations: the Immich servers — add one, test it, remove it. A server that
/// passed a test unlocks File ▸ Import from Immich; a new or re-added server starts locked.
pub fn settings_tab(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    use crate::panels::settings::{heading, hint, row};

    heading(ui, t, "Immich");
    hint(
        ui,
        t,
        "Import from a self-hosted Immich server (File → Import from Immich…). Add your server and Test it — the menu item unlocks once the test passes.",
    );
    // iPhone photos are HEIC; this build may not have the optional HEIF decoder (HEVC patents
    // make it the distributor's call, so it is off by default). Say so here, where the user is
    // about to import, instead of only when a photo fails to open.
    if !lightcraft_codecs::Format::Heif.can_decode() {
        let r = ui.label(
            egui::RichText::new(crate::i18n::tr(
                "Photos from an iPhone are HEIC. This build of LightCraft doesn't include HEIF/HEIC decoding — rebuild it with the `heif` feature (cargo build --features heif) to open them.",
            ))
            .size(11.0)
            .color(t.text_dim),
        );
        register(ui, "label:immichSettingsHeifHint", r.rect);
    }

    let tests = {
        let id = egui::Id::unique("immich-settings-tests");
        let tests = ui.data(|d| d.get_temp::<Arc<Mutex<HashMap<String, SettingsTest>>>>(id)).unwrap_or_else(|| Arc::new(Mutex::new(HashMap::new())));
        ui.data_mut(|d| d.insert_temp(id, tests.clone()));
        tests
    };
    let servers: Vec<(String, String, String, bool)> =
        app.session.immich_servers.iter().map(|s| (s.name.clone(), s.url.clone(), s.api_key.clone(), s.verified)).collect();
    let snapshot: HashMap<String, SettingsTest> = tests.lock().unwrap_or_else(|e| e.into_inner()).clone();

    let mut run_test: Option<(String, String, String)> = None; // (name, url, key)
    let mut remove: Option<String> = None;
    for (name, url, key, verified) in &servers {
        let state = snapshot.get(name).filter(|s| s.url == *url && s.api_key == *key);
        let status = match state {
            Some(s) if s.pending => crate::i18n::tr("Testing…").to_string(),
            Some(s) => s.message.clone(),
            None if *verified => crate::i18n::tr("Tested — ready").to_string(),
            None => crate::i18n::tr("Not tested yet").to_string(),
        };
        let pending = state.is_some_and(|s| s.pending);
        let ok = state.map(|s| s.ok).unwrap_or(*verified);
        row(ui, t, name, |ui| {
            ui.label(egui::RichText::new(url.as_str()).color(t.text_dim));
            let r = ui.label(egui::RichText::new(status).color(if ok { t.text_dim } else { t.caution }));
            register(ui, format!("label:immichSettingsStatus-{name}"), r.rect);
            let r = ui.add_enabled(!pending, egui::Button::new(crate::i18n::tr("Test")));
            register(ui, format!("button:immichSettingsTest-{name}"), r.rect);
            if r.clicked() {
                run_test = Some((name.clone(), url.clone(), key.clone()));
            }
            let r = ui.add(egui::Button::new(crate::i18n::tr("Remove")));
            register(ui, format!("button:immichSettingsRemove-{name}"), r.rect);
            if r.clicked() {
                remove = Some(name.clone());
            }
        });
    }

    // the add form: an optional name, the address and the key the user created in Immich (never
    // shown, never saved anywhere but the engine's prefs once Add succeeds). The name is what the
    // menu and this tab show, and a reverse-proxied prefix means one host can be several servers:
    // without a name, two prefixes of the same host would collide ("a server named `host` already
    // exists").
    let (name_id, url_id, key_id) =
        (egui::Id::unique("immich-settings-name"), egui::Id::unique("immich-settings-url"), egui::Id::unique("immich-settings-key"));
    let mut add_name = ui.data(|d| d.get_temp::<String>(name_id)).unwrap_or_default();
    let mut add_url = ui.data(|d| d.get_temp::<String>(url_id)).unwrap_or_default();
    let mut add_key = ui.data(|d| d.get_temp::<String>(key_id)).unwrap_or_default();
    let mut add_clicked = false;
    heading(ui, t, "Add a server");
    hint(ui, t, "Create the key in Immich under Settings → API keys.");
    row(ui, t, "Name", |ui| {
        let r = ui.add(
            egui::TextEdit::singleline(&mut add_name).hint_text(crate::i18n::tr("Optional — the address's host by default")).desired_width(300.0),
        );
        register(ui, "field:immichSettingsName", r.rect);
    });
    row(ui, t, "Server address", |ui| {
        let r = ui.add(egui::TextEdit::singleline(&mut add_url).hint_text("https://photos.example.com:2283").desired_width(300.0));
        register(ui, "field:immichSettingsUrl", r.rect);
    });
    row(ui, t, "API key", |ui| {
        // pasted keys must not be exposed on screen shares or recordings; password mode still
        // accepts paste and keeps the text out of the painted output
        let r = ui.add(egui::TextEdit::singleline(&mut add_key).password(true).desired_width(300.0));
        register(ui, "field:immichSettingsKey", r.rect);
    });
    row(ui, t, "", |ui| {
        let ready = !add_url.trim().is_empty() && !add_key.trim().is_empty();
        let r = ui.add_enabled(ready, egui::Button::new(crate::i18n::tr("Add server")));
        register(ui, "button:immichSettingsAdd", r.rect);
        add_clicked = r.clicked();
    });

    if let Some((name, url, key)) = run_test {
        tests.lock().unwrap_or_else(|e| e.into_inner()).insert(
            name.clone(),
            SettingsTest { pending: true, ok: false, message: String::new(), fresh: false, url: url.clone(), api_key: key.clone() },
        );
        let (ctx, tests2, name2) = (ui.ctx().clone(), tests.clone(), name.clone());
        let spawned = spawn("lc-immich-settings-test", &ctx, move || {
            let r: Result<String, String> = lightcraft_engine::guard::catch("immich settings test", || {
                let c = Client::new(&url, &key, Limits::default()).map_err(|e| e.to_string())?;
                let pong = c.ping().map_err(|e| e.to_string())?;
                let v = c.version().map_err(|e| e.to_string())?;
                // ping and version are public endpoints on Immich: a passing test has to prove
                // the key works — the authenticated album list does
                c.albums().map_err(|e| e.to_string())?;
                Ok(format!("{pong} — Immich {v}"))
            })
            .flatten();
            let (ok, message) = match r {
                Ok(m) => (true, m),
                Err(e) => (false, e),
            };
            let result = SettingsTest { pending: false, ok, message, fresh: ok, url, api_key: key };
            let mut tests = tests2.lock().unwrap_or_else(|e| e.into_inner());
            // An answer for a configuration that is no longer being tested must not replace the
            // current attempt's state (or resurrect a removed server's row).
            if tests.get(&name2).is_some_and(|current| current.pending && current.url == result.url && current.api_key == result.api_key) {
                tests.insert(name2, result);
            }
        });
        if let Err(e) = spawned {
            tests.lock().unwrap_or_else(|e| e.into_inner()).remove(&name);
            settings_message(ui, false, e);
        }
    }
    if let Some(name) = remove {
        match app.run("immich.servers", json!({ "remove": { "name": name } })) {
            Ok(_) => {
                tests.lock().unwrap_or_else(|e| e.into_inner()).remove(&name);
                settings_message(ui, true, crate::i18n::tr("Removed.").to_string());
            }
            Err(e) => settings_message(ui, false, e),
        }
    }
    if add_clicked {
        let mut add = json!({ "url": add_url.trim(), "apiKey": add_key.trim() });
        if !add_name.trim().is_empty() {
            add["name"] = json!(add_name.trim());
        }
        match app.run("immich.servers", json!({ "add": add })) {
            Ok(_) => {
                add_url.clear();
                add_key.clear();
                add_name.clear();
                settings_message(ui, true, crate::i18n::tr("Added. Test it to unlock Import from Immich.").to_string());
            }
            Err(e) => settings_message(ui, false, e),
        }
    }
    ui.data_mut(|d| {
        d.insert_temp(name_id, add_name);
        d.insert_temp(url_id, add_url);
        d.insert_temp(key_id, add_key);
    });
    if let Some((ok, text)) = ui.data(|d| d.get_temp::<Option<(bool, String)>>(egui::Id::unique("immich-settings-msg"))).flatten() {
        let r = ui.label(egui::RichText::new(text).color(if ok { t.text_dim } else { t.caution }));
        register(ui, "label:immichSettingsMessage", r.rect);
    }
}

/// The tab's status line (the last action's outcome), in egui memory.
fn settings_message(ui: &mut egui::Ui, ok: bool, text: String) {
    ui.data_mut(|d| d.insert_temp(egui::Id::unique("immich-settings-msg"), Some((ok, text))));
}

/// A settings-tab Test that finished successfully gets its `immich.verify` here — every frame,
/// so the menu unlocks even if the user closed Settings while the test was running.
fn verify_fresh_settings_tests(app: &mut LightcraftApp, ctx: &egui::Context) {
    let Some(tests) = settings_tests(ctx) else { return };
    let mut to_verify: Vec<(String, String, String)> = Vec::new();
    {
        let mut map = tests.lock().unwrap_or_else(|e| e.into_inner());
        for (name, test) in map.iter_mut() {
            if test.ok && test.fresh && !test.pending {
                to_verify.push((name.clone(), test.url.clone(), test.api_key.clone()));
                test.fresh = false;
            }
        }
    }
    for (name, url, key) in to_verify {
        // The worker may have finished after the server was replaced under the same name. Only a
        // result for the configuration still on file may unlock Import.
        let current = app.session.immich_servers.iter().any(|s| s.name.eq_ignore_ascii_case(&name) && s.url == url && s.api_key == key);
        if current {
            let _ = app.run("immich.verify", json!({ "server": name }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_date_accepts_a_year_a_month_or_a_full_day() {
        assert_eq!(parse_date("2026-01-31").as_deref(), Some("2026-01-31"));
        assert_eq!(parse_date("  2026-01-31 ").as_deref(), Some("2026-01-31"));
        // partial dates mean the start of that year or month
        assert_eq!(parse_date("2026").as_deref(), Some("2026-01-01"));
        assert_eq!(parse_date("2026-06").as_deref(), Some("2026-06-01"));
        assert_eq!(parse_date("2026-6"), None, "the month is padded");
        assert_eq!(parse_date("2026-1-31"), None, "padded only");
        assert_eq!(parse_date("2026-13-01"), None, "month 13");
        assert_eq!(parse_date("2026-00-10"), None, "month 0");
        assert_eq!(parse_date("2026-04-32"), None, "day over 31");
        assert_eq!(parse_date("2026-02-31"), None, "February has no 31st");
        assert_eq!(parse_date("2026-04-31"), None, "April has 30 days");
        assert_eq!(parse_date("2026-02-29"), None, "2026 is not a leap year");
        assert_eq!(parse_date("2028-02-29").as_deref(), Some("2028-02-29"), "a leap day");
        assert_eq!(parse_date("2000-02-29").as_deref(), Some("2000-02-29"), "400 divides the year");
        assert_eq!(parse_date("2100-02-29"), None, "100 divides the year but 400 does not");
        assert_eq!(parse_date("2026-01-31T10:00"), None, "no timestamps");
        assert_eq!(parse_date(""), None);
        assert_eq!(parse_date("2026-01-3"), None);
        assert_eq!(parse_date("202"), None, "a short year");
        assert_eq!(parse_date("26"), None);
        // a full-width lookalike cannot slip past the byte checks
        assert_eq!(parse_date("2026－01-31"), None);
    }

    #[test]
    fn filters_map_to_a_search_query() {
        let mut d = ImmichDialog {
            server: "home".into(),
            album_id: "alb-1".into(),
            favorite: true,
            rating: 4,
            from_date: "2026-02-01".into(),
            ..Default::default()
        };
        let q = d.query_for(3);
        assert_eq!(q.album_ids, vec!["alb-1".to_string()]);
        assert_eq!(q.is_favorite, Some(true));
        assert_eq!(q.rating, Some(4));
        assert_eq!(q.created_after.as_deref(), Some("2026-02-01T00:00:00Z"));
        assert_eq!(q.asset_type.as_deref(), Some("IMAGE"), "movies are not photos");
        assert_eq!((q.page, q.page_size), (3, 60));
        // unchecked filters are simply not sent
        d.favorite = false;
        d.rating = 0;
        d.from_date = "keep typing".into();
        d.album_id.clear();
        let q = d.query_for(0);
        assert!(q.album_ids.is_empty());
        assert_eq!(q.is_favorite, None, "an unchecked box is no filter, not favorites-off");
        assert_eq!(q.rating, None);
        assert_eq!(q.created_after, None, "an unparseable date is not sent");
        assert_eq!(q.page, 1, "pages are 1-based");
        // a hostile page is clamped, not trusted
        assert_eq!(d.query_for(u32::MAX).page, 100_000);
    }

    #[test]
    fn from_filter_is_an_rfc3339_start_of_day() {
        for (input, want) in [("2026", "2026-01-01T00:00:00Z"), ("2026-06", "2026-06-01T00:00:00Z"), ("2026-06-15", "2026-06-15T00:00:00Z")] {
            let d = ImmichDialog { from_date: input.into(), ..Default::default() };
            assert_eq!(d.query_for(1).created_after.as_deref(), Some(want), "from {input}");
        }
    }

    #[test]
    fn click_toggles_one_and_shift_sets_a_range() {
        let mut d = ImmichDialog {
            assets: (0..6).map(|i| ImmichAsset { id: format!("a{i}"), file_name: format!("{i}.jpg"), ..Default::default() }).collect(),
            checked: vec![false; 6],
            ..Default::default()
        };
        d.click(1, false);
        assert_eq!(d.checked, [false, true, false, false, false, false]);
        d.click(1, false);
        assert_eq!(d.checked, [false, false, false, false, false, false]);
        d.click(1, false);
        d.click(4, true);
        assert_eq!(d.checked, [false, true, true, true, true, false]);
        assert_eq!(d.selected_ids(), ["a1", "a2", "a3", "a4"]);
        // backwards from the new anchor (4) un-checks 2..=4
        d.click(2, true);
        assert_eq!(d.checked, [false, true, false, false, false, false]);
        // a stale anchor (a page went by) toggles just one
        d.last_clicked = Some(99);
        d.click(5, true);
        assert_eq!(d.checked, [false, true, false, false, false, true]);
        // out of range is ignored
        d.click(99, false);
        assert_eq!(d.checked, [false, true, false, false, false, true]);
    }

    #[test]
    fn thumb_slot_releases_the_budget_exactly_once() {
        let busy = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        // two claimed slots (as request_thumb adds them), each with its guard
        busy.fetch_add(2, Ordering::Relaxed);
        let a = ThumbSlot { busy: busy.clone() };
        let b = ThumbSlot { busy: busy.clone() };
        assert_eq!(busy.load(Ordering::Relaxed), 2);
        // dropping one returns its slot; the other still holds its own
        drop(a);
        assert_eq!(busy.load(Ordering::Relaxed), 1);
        drop(b);
        assert_eq!(busy.load(Ordering::Relaxed), 0);
        // the guard is the only release: nothing else can drive the counter below zero
        busy.fetch_add(1, Ordering::Relaxed);
        let c = ThumbSlot { busy: busy.clone() };
        drop(c);
        assert_eq!(busy.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn applying_a_thumb_event_twice_does_not_drain_the_budget() {
        // The worker's guard released the slot before either event is applied. tick must only
        // apply the pixels: a duplicate or late event must not release the budget a second time.
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        let task = test_task(false);
        let busy = task.thumb_busy.clone();
        busy.fetch_add(1, Ordering::Relaxed);
        drop(ThumbSlot { busy: busy.clone() });
        assert_eq!(busy.load(Ordering::Relaxed), 0);
        let image = || lightcraft_raster::Rgba8 { width: 1, height: 1, data: vec![[7, 8, 9, 255]] };
        let ticket = || ThumbTicket { pending: task.thumb_pending.clone(), id: "a1".into() };
        task.thumb_pending.lock().unwrap().insert("a1".into());
        task.tx.send(Event::Thumb { generation: 1, id: "a1".into(), image: Some(image()), ticket: ticket() }).unwrap();
        task.tx.send(Event::Thumb { generation: 1, id: "a1".into(), image: Some(image()), ticket: ticket() }).unwrap();
        app.immich_task = Some(task);
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| tick(&mut app, ui.ctx()));
        out.textures_delta.clear();
        let task = app.immich_task.as_ref().unwrap();
        assert!(task.thumbs.contains_key("a1"), "the queued events reached tick");
        assert!(!task.thumb_failed.contains("a1"));
        assert!(!task.thumb_pending.lock().unwrap().contains("a1"), "the applied event released the pending id");
        assert_eq!(task.thumbs_in_flight(), 0, "applying the events twice released nothing");
    }

    #[test]
    fn closing_the_dialog_cancels_the_thumbnail_workers_http_client() {
        use std::io::Read;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (seen_tx, seen_rx) = std::sync::mpsc::channel();
        let (closed_tx, closed_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
            let mut head = Vec::new();
            let mut chunk = [0u8; 1024];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                head.extend_from_slice(&chunk[..n]);
            }
            seen_tx.send(()).unwrap();
            let mut one = [0u8; 1];
            let _ = closed_tx.send(matches!(stream.read(&mut one), Ok(0)));
        });
        let mut task = test_task(false);
        task.server_url = url;
        task.server_key = "k".into();
        let ctx = egui::Context::default();
        task.request_thumb("a1", &ctx);
        seen_rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        app.immich_task = Some(task);
        close(&mut app);
        assert!(closed_rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap(), "close signalled the worker's HTTP client");
        server.join().unwrap();
    }

    fn test_task(import_done: bool) -> ImmichTask {
        let (tx, rx) = std::sync::mpsc::channel();
        ImmichTask {
            generation: Arc::new(AtomicU64::new(1)),
            rx,
            tx,
            albums: Vec::new(),
            albums_busy: false,
            searching: false,
            need_albums: false,
            thumbs: HashMap::new(),
            thumb_failed: HashSet::new(),
            thumb_busy: Arc::new(AtomicUsize::new(0)),
            thumb_pending: Arc::new(Mutex::new(HashSet::new())),
            workers: WorkerCancel::default(),
            import_done,
            total: 1,
            done: 1,
            imported: 0,
            skipped: 0,
            failed: Vec::new(),
            cancelled: false,
            server_url: String::new(),
            server_key: String::new(),
        }
    }

    #[test]
    fn a_stale_settings_test_does_not_verify_a_replacement_server() {
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        let store = std::env::temp_dir().join(format!("lc-immich-stale-verify-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&store);
        app.session.immich_store = Some(store.clone());
        app.session.execute("immich.servers", &json!({"add": {"name": "Home", "url": "http://photos.lan:2283", "apiKey": "old-key"}})).unwrap();
        app.session.execute("immich.servers", &json!({"add": {"name": "Home", "url": "http://photos.lan:2283", "apiKey": "new-key"}})).unwrap();
        assert!(!app.session.immich_servers[0].verified, "the replacement starts unverified");
        let ctx = egui::Context::default();
        let tests = Arc::new(Mutex::new(HashMap::from([(
            "Home".to_string(),
            SettingsTest {
                pending: false,
                ok: true,
                message: "old server passed".into(),
                fresh: true,
                url: "http://photos.lan:2283".into(),
                api_key: "old-key".into(),
            },
        )])));
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("immich-settings-tests"), tests));
        verify_fresh_settings_tests(&mut app, &ctx);
        assert!(!app.session.immich_servers[0].verified, "a test of the old key must not verify its replacement");
        let _ = std::fs::remove_file(store);
    }

    #[test]
    fn restored_photos_count_as_imported_in_the_summary_and_toast() {
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        app.ui.dialog = Some(Dialog::Immich { opts: Box::new(ImmichDialog::default()) });
        let mut task = test_task(false);
        let ctx = egui::Context::default();
        reflect_finished(&mut app, &mut task, &ctx, json!({"report": {"imported": [], "restored": [11, 12], "duplicates": []}, "failed": []}));
        assert_eq!(task.imported, 2, "restored photos joined the library");
        assert!(app.ui.toast.as_ref().is_some_and(|t| t.0.contains("Added 2 photos from Immich.")), "{:?}", app.ui.toast);
    }

    #[test]
    fn a_finished_import_with_photos_and_an_error_keeps_the_error_visible() {
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        app.ui.dialog = Some(Dialog::Immich { opts: Box::new(ImmichDialog::default()) });
        let mut task = test_task(false);
        let ctx = egui::Context::default();
        reflect_finished(
            &mut app,
            &mut task,
            &ctx,
            json!({"report": {"imported": [11], "restored": [], "duplicates": []}, "failed": [], "error": "the album join failed"}),
        );
        assert_eq!(task.imported, 1);
        let error = match app.ui.dialog.as_ref() {
            Some(Dialog::Immich { opts }) => opts.error.clone(),
            _ => None,
        };
        assert_eq!(error.as_deref(), Some("the album join failed"), "a partial success still reports its error");
        assert!(app.ui.toast.as_ref().is_some_and(|t| t.0.contains("Added 1 photo from Immich.")), "{:?}", app.ui.toast);
    }

    #[test]
    fn a_restored_only_immich_import_leaves_auto_import_as_its_own_undo_step() {
        use lightcraft_catalog::{Op, Photo, PhotoId, Source};

        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        app.ui.dialog = Some(Dialog::Immich { opts: Box::new(ImmichDialog::default()) });
        let mut task = test_task(false);
        // The Immich run starts first; Auto Import commits while it is downloading.
        let auto = Photo::new(PhotoId(901), Source::File { path: "/auto/IMG_1.JPG".into() }, "IMG_1.JPG", "JPEG", 48, 32, "2026-01-02T03:04:05");
        app.session.commit("Add 1 Photo", Op::AddPhoto { photo: Box::new(auto) }).unwrap();
        // Then the engine's restored-only Immich commit, labelled by import_finished exactly as
        // the background import path does it.
        let commit0 = app.session.commits();
        let restored =
            Photo::new(PhotoId(902), Source::File { path: "/library/IMG_2.JPG".into() }, "IMG_2.JPG", "JPEG", 48, 32, "2026-01-02T03:04:05");
        app.session.commit("Restore 1 Photo", Op::AddPhoto { photo: Box::new(restored) }).unwrap();
        lightcraft_engine::cmd::library::import_finished(&mut app.session, commit0, json!({"imported": [], "restored": [902], "duplicates": []}))
            .unwrap();
        let ctx = egui::Context::default();
        reflect_finished(&mut app, &mut task, &ctx, json!({"report": {"imported": [], "restored": [902], "duplicates": []}, "failed": []}));
        assert!(task.imported > 0, "the restored photo counts as imported");
        let labels = app.session.undo.iter().map(|u| u.label.as_str()).collect::<Vec<_>>();
        assert_eq!(labels, ["Add 1 Photo", "Restore 1 Photo"], "the unrelated undo steps stay separate and in order");
    }

    #[test]
    fn a_finished_import_error_is_shown_in_the_progress_view() {
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        let d = ImmichDialog { error: Some("the commit failed".into()), ..Default::default() };
        app.ui.dialog = Some(Dialog::Immich { opts: Box::new(d) });
        app.immich_task = Some(test_task(true));
        let mut h = crate::headless::Headless::new(app, [900.0, 700.0], 1.0);
        h.settle(std::time::Duration::from_secs(60));
        let widgets = h.request("ui.widgets", json!({"filter": "label:immichProgressError"}), std::time::Duration::from_secs(10));
        assert_eq!(widgets["result"].as_array().map(Vec::len), Some(1), "{widgets}");
    }

    #[test]
    fn a_finished_import_does_not_keep_requesting_repaints() {
        use std::io::Write;
        // A deterministic failed download: the runner's handling of a closed localhost port is
        // not (a Windows runner can take longer than this test's polling budget to refuse it).
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let server_stop = stop.clone();
        let server = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !server_stop.load(Ordering::Relaxed) && std::time::Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.write_all(b"HTTP/1.1 500 X\r\nContent-Length: 2\r\nConnection: close\r\n\r\nno");
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    Err(_) => break,
                }
            }
        });
        let mut session = lightcraft_engine::Session::new();
        session.immich_store = Some(std::env::temp_dir().join(format!("lc-immich-finished-repaint-{}.json", std::process::id())));
        session.execute("immich.servers", &json!({"add": {"url": url, "apiKey": "k", "name": "Home"}})).unwrap();
        session.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": true})).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !session.immich_import.as_ref().is_some_and(|j| j.finished.is_some()) {
            assert!(std::time::Instant::now() < deadline, "the failed import still finishes");
            session.poll_immich_import();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        stop.store(true, Ordering::Relaxed);
        server.join().unwrap();
        let mut app = crate::LightcraftApp::new(session, crate::Services::default());
        app.immich_task = Some(test_task(true));
        let ctx = egui::Context::default();
        // let the context's own first-frame repaint requests go by (see tests/activity.rs)
        for _ in 0..4 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
            out.textures_delta.clear();
        }
        let mut repaint = false;
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            tick(&mut app, ui.ctx());
            repaint = ui.ctx().has_requested_repaint();
        });
        frame.textures_delta.clear();
        assert!(!repaint, "a finished job is no longer polled; only live workers need frames");
    }
}
