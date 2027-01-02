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

use std::collections::{HashMap, HashSet, VecDeque};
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
use crate::text_field::TextField;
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
/// Decoded thumbnail pixels kept for the grid and the headless screenshot renderer. A page is
/// protected during eviction; older pages go first.
const THUMB_CACHE_BYTES: usize = 64 * 1024 * 1024;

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
    /// "From" date, typed as `YYYY-MM-DD` (sent as the search's `takenAfter`).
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
    // PickedDate also reads a time after a day; the dialog's field is date-only.
    if !matches!(t.len(), 4 | 7 | 10) {
        return None;
    }
    let picked = crate::widgets::date_picker::PickedDate::parse(t)?;
    if !(1900..=2999).contains(&picked.year) {
        return None;
    }
    let (year, month, day) = picked.first_day();
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

/// One status line that keeps its AccessKit node while its text changes, so assistive technology
/// announces the change without moving focus. `id` names the logical status, not its current text.
fn live_label(ui: &mut egui::Ui, id: impl std::hash::Hash + std::fmt::Debug, text: String, color: egui::Color32) -> egui::Response {
    let r = ui.push_id(id, |ui| ui.label(egui::RichText::new(text).color(color))).inner;
    crate::widgets::announce_live(&r);
    r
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
            // Immich validates takenAfter as an ISO datetime, not a date-only value.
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

fn color_bytes(size: [usize; 2]) -> usize {
    size[0].saturating_mul(size[1]).saturating_mul(4)
}

/// What a worker brought back for the UI thread to apply.
enum Event {
    Albums {
        generation: u64,
        result: Result<Vec<AlbumRow>, String>,
    },
    Search {
        generation: u64,
        page: u32,
        /// The exact filters that produced this page. Paging continues this query, not whatever
        /// the user has typed into the filter row since.
        query: SearchQuery,
        /// The exact `(url, api key)` this page was requested from. A result is only shown
        /// while the dialog's server still has that configuration.
        server: (String, String),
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
    /// The thumbnails that arrived, by asset id (main window context).
    pub thumbs: HashMap<String, egui::TextureHandle>,
    /// The same pixels for the headless screenshot's separate texture store.
    thumb_pixels: HashMap<String, Arc<egui::ColorImage>>,
    /// Private `User` texture ids for the headless screenshot's separate texture store.
    shadow_thumbs: HashMap<String, egui::TextureId>,
    /// Insertion order, so eviction is deterministic and oldest pages go first.
    thumb_lru: VecDeque<String>,
    thumb_bytes: usize,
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
    /// The engine job this dialog started through `immich.import`, once that call returned its
    /// id. `None` for an import started by automation or by another dialog.
    import_job: Option<u64>,
    /// The exact `(url, api key)` that produced the assets on screen. A result set is only
    /// importable while the selected server still resolves to this same configuration.
    results_server: Option<(String, String)>,
    /// The filters behind the page on screen. Next/Previous reuse this, never a newer draft.
    results_query: Option<SearchQuery>,
    /// `(url, api key)` the dialog's current server — the workers' target and the thumbs'.
    server_url: String,
    server_key: String,
}

impl std::fmt::Debug for ImmichTask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImmichTask").field("searching", &self.searching).finish()
    }
}

impl ImmichTask {
    /// Whether the engine's current import is the one this dialog started. An automation run
    /// has no dialog owner and is deliberately not this task's to show or stop.
    fn owns_import_id(&self, id: u64) -> bool {
        self.import_job == Some(id)
    }

    /// Whether this dialog's own import is still the session's current, unfinished job.
    pub(crate) fn owns_running_import(&self, session: &lightcraft_engine::Session) -> bool {
        session.immich_import.as_ref().is_some_and(|j| j.finished.is_none() && self.owns_import_id(j.id))
    }

    /// Whether the session still holds this dialog's job (running or finished).
    fn owns_current_import(&self, session: &lightcraft_engine::Session) -> bool {
        self.import_job.is_some() && session.immich_import.as_ref().is_some_and(|j| self.owns_import_id(j.id))
    }

    /// Whether the session's finished job is the one this dialog started. The engine keeps a
    /// finished job (and its id) until its owner lets it go, so a missing job is not evidence of
    /// ownership.
    fn shows_finished_import(&self, session: &lightcraft_engine::Session) -> bool {
        self.import_done && self.owns_current_import(session)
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
    /// `{phase, total, done, failed}` for `ui.inspect`. Kept for callers that already know
    /// whether the current job belongs to this dialog.
    pub fn status(&self, importing: bool) -> Value {
        self.status_parts(importing, self.import_done)
    }

    /// The status only when the session's current job is this dialog's own. An automation
    /// import has no such owner, so it is never reported as this dialog's progress.
    pub(crate) fn status_for(&self, session: &lightcraft_engine::Session) -> Value {
        self.status_parts(self.owns_running_import(session), self.shows_finished_import(session))
    }

    fn status_parts(&self, importing: bool, finished: bool) -> Value {
        let phase = if importing {
            "importing"
        } else if finished {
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
    fn request_thumb(&mut self, id: &str, ctx: &egui::Context) -> Result<(), String> {
        if self.server_url.is_empty() || self.thumbs.contains_key(id) || self.thumb_failed.contains(id) {
            return Ok(());
        }
        {
            let mut pending = self.thumb_pending.lock().unwrap_or_else(|e| e.into_inner());
            if pending.contains(id) {
                return Ok(());
            }
            // claim a slot (check and add are one step, so the bound holds between frames)
            if self.thumb_busy.fetch_add(1, Ordering::Relaxed) >= THUMB_IN_FLIGHT {
                self.thumb_busy.fetch_sub(1, Ordering::Relaxed);
                return Ok(());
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
        let started = spawn("lc-immich-thumb", ctx, move || {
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
        // A failed spawn drops the closure (and both guards) right here — the slot and the
        // pending id are released either way, exactly once. The caller shows the error.
        started
    }

    /// Store one decoded thumbnail and keep the cache bounded. `keep` is the page on screen:
    /// older, off-page entries are evicted first, and the same pixels stay available to the
    /// headless screenshot renderer.
    fn cache_thumb(&mut self, id: String, color: Arc<egui::ColorImage>, ctx: &egui::Context, keep: &HashSet<String>) {
        if let Some(old) = self.thumb_pixels.remove(&id) {
            self.thumb_bytes = self.thumb_bytes.saturating_sub(color_bytes(old.size));
        }
        self.thumbs.remove(&id);
        self.shadow_thumbs.remove(&id);
        self.thumb_lru.retain(|old| old != &id);
        self.thumb_bytes = self.thumb_bytes.saturating_add(color_bytes(color.size));
        let tex = ctx.load_texture(format!("immich-thumb-{id}"), color.as_ref().clone(), egui::TextureOptions::LINEAR);
        self.thumbs.insert(id.clone(), tex);
        self.thumb_pixels.insert(id.clone(), color);
        self.thumb_lru.push_back(id);
        self.evict_thumbs(keep, THUMB_CACHE_BYTES);
    }

    /// The offscreen thumbnail's private texture id. The shadow context and the renderer allocate
    /// ids independently, so keep Immich's ids in the `User` namespace and out of the renderer's
    /// ids (`reserved`). The pixels are supplied to the screenshot painter from `thumb_pixels`;
    /// no texture is uploaded to the shadow context.
    fn shadow_thumb(&mut self, id: &str, reserved: &HashSet<egui::TextureId>) -> Option<(egui::TextureId, [usize; 2])> {
        let size = self.thumb_pixels.get(id)?.size;
        if let Some(tex) = self.shadow_thumbs.get(id).copied() {
            if !reserved.contains(&tex) {
                return Some((tex, size));
            }
            // The renderer can acquire an id after this thumbnail did; move the thumbnail.
            self.shadow_thumbs.remove(id);
        }
        let mut n = self.shadow_thumbs.len() as u64;
        let tex = loop {
            let candidate = egui::TextureId::User(n);
            if !reserved.contains(&candidate) && !self.shadow_thumbs.values().any(|used| used == &candidate) {
                break candidate;
            }
            n = n.checked_add(1)?;
        };
        self.shadow_thumbs.insert(id.to_string(), tex);
        Some((tex, size))
    }

    /// Add the offscreen thumbnails' pixels under the private ids their meshes use. A renderer
    /// texture already in `textures` keeps its id; visible thumbnails are moved off those ids first.
    pub(crate) fn add_shadow_textures(&self, textures: &mut HashMap<egui::TextureId, crate::softpaint::CpuTexture>) {
        for (id, tex) in &self.shadow_thumbs {
            if !textures.contains_key(tex)
                && let Some(pixels) = self.thumb_pixels.get(id)
            {
                textures.insert(*tex, crate::softpaint::CpuTexture::linear(pixels.clone()));
            }
        }
    }

    fn remove_thumb(&mut self, id: &str) {
        if let Some(old) = self.thumb_pixels.remove(id) {
            self.thumb_bytes = self.thumb_bytes.saturating_sub(color_bytes(old.size));
        }
        self.thumbs.remove(id);
        self.shadow_thumbs.remove(id);
        self.thumb_lru.retain(|old| old != id);
    }

    fn evict_thumbs(&mut self, keep: &HashSet<String>, limit: usize) {
        while self.thumb_bytes > limit {
            // Oldest first; the page being browsed is protected until there is nothing else.
            let victim = self
                .thumb_lru
                .iter()
                .find(|id| !keep.contains(*id) && self.thumb_pixels.contains_key(*id))
                .or_else(|| self.thumb_lru.iter().find(|id| self.thumb_pixels.contains_key(*id)))
                .cloned();
            match victim {
                Some(id) => self.remove_thumb(&id),
                None => break,
            }
        }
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
    if sel.is_empty() {
        let s = list.first().ok_or_else(|| {
            format!("unknown Immich server `{sel}` (configured: {})", list.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", "))
        })?;
        return Ok((s.url.clone(), s.api_key.clone()));
    }
    let mut matches = list.iter().filter(|s| s.name.eq_ignore_ascii_case(sel) || s.url.trim_end_matches('/') == sel.trim_end_matches('/'));
    let s = matches.next().ok_or_else(|| {
        format!("unknown Immich server `{sel}` (configured: {})", list.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", "))
    })?;
    if matches.next().is_some() {
        return Err(format!("Immich server `{sel}` is ambiguous — use a unique name or URL"));
    }
    Ok((s.url.clone(), s.api_key.clone()))
}

/// A browser-eligible server: one whose exact configuration has passed Test. The engine command
/// keeps its own automation contract; the browser only opens and offers verified entries.
fn verified_server(session: &lightcraft_engine::Session, sel: &str) -> Result<(String, String, String), String> {
    let list = &session.immich_servers;
    if list.is_empty() {
        return Err("no Immich server is configured yet — add and test one in Settings → Integrations".into());
    }
    let sel = sel.trim();
    if sel.is_empty() {
        return list
            .iter()
            .find(|s| s.verified)
            .map(|s| (s.name.clone(), s.url.clone(), s.api_key.clone()))
            .ok_or_else(|| "no tested Immich server is available — Test one in Settings → Integrations".into());
    }
    let mut matches = list.iter().filter(|s| s.name.eq_ignore_ascii_case(sel) || s.url.trim_end_matches('/') == sel.trim_end_matches('/'));
    let Some(s) = matches.next() else {
        return Err(format!("unknown Immich server `{sel}` (configured: {})", list.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ")));
    };
    if matches.next().is_some() {
        return Err(format!("Immich server `{sel}` is ambiguous — use a unique name or URL"));
    }
    if !s.verified {
        return Err(format!("Immich server `{sel}` has not passed Test yet — Test it in Settings → Integrations"));
    }
    Ok((s.name.clone(), s.url.clone(), s.api_key.clone()))
}

#[cfg(test)]
thread_local! {
    static FAIL_NEXT_SPAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Fail the next worker spawn on this thread, so the dialog's worker-start error paths can be
/// exercised without exhausting the OS's thread limits.
#[cfg(test)]
fn fail_next_worker_spawn() {
    FAIL_NEXT_SPAWN.with(|fail| fail.set(true));
}

/// Spawn `f` on its own thread; it repaints once it is done. A spawn failure is an error the
/// caller shows (no thread silently missing).
fn spawn(name: &str, ctx: &egui::Context, f: impl FnOnce() + Send + 'static) -> Result<(), String> {
    #[cfg(test)]
    if FAIL_NEXT_SPAWN.with(|fail| fail.replace(false)) {
        return Err("could not start: test worker-spawn failure".into());
    }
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
fn start_albums(task: &mut ImmichTask, ctx: &egui::Context) -> Result<(), String> {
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
        return Err(e);
    }
    Ok(())
}

/// Ask for one search page on a worker ([`tick`] applies [`Event::Search`]).
fn start_search(task: &mut ImmichTask, query: SearchQuery, ctx: &egui::Context) -> Result<(), String> {
    let (generation, tx) = (task.generation.load(Ordering::Relaxed), task.tx.clone());
    let requested_from = (task.server_url.clone(), task.server_key.clone());
    let (url, key) = requested_from.clone();
    let page = query.page;
    let event_query = query.clone();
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
                .filter(|a| a.is_image())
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
        let _ = tx.send(Event::Search { generation, page, query: event_query, server: requested_from, result: r.flatten() });
    }) {
        task.searching = false;
        return Err(e);
    }
    Ok(())
}

/// Open the dialog (File ▸ Import from Immich…). A running import is left running — the browser
/// must not silently cancel a transfer a user is watching — so opening it while one is in flight
/// is refused (cancel from the activity stack, or wait); otherwise the dialog opens fresh.
pub fn open(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    if app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none()) {
        return Err(crate::i18n::tr("An Immich import is running — wait for it to finish, or cancel it.").to_string());
    }
    let wanted = p.get("server").and_then(Value::as_str).unwrap_or("").trim().to_string();
    // Resolve first: a bad automation request must not destroy the browser that is already open.
    let (server, url, key) = if wanted.is_empty() {
        match app.session.immich_servers.iter().find(|s| s.verified) {
            Some(s) => (s.name.clone(), s.url.clone(), s.api_key.clone()),
            None => (String::new(), String::new(), String::new()),
        }
    } else {
        verified_server(&app.session, &wanted)?
    };
    close(app);
    let (tx, rx) = std::sync::mpsc::channel();
    app.immich_task = Some(ImmichTask {
        generation: Arc::new(AtomicU64::new(1)),
        rx,
        tx,
        albums: Vec::new(),
        albums_busy: false,
        searching: false,
        need_albums: !server.is_empty(),
        thumbs: HashMap::new(),
        thumb_pixels: HashMap::new(),
        shadow_thumbs: HashMap::new(),
        thumb_lru: VecDeque::new(),
        thumb_bytes: 0,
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
        import_job: None,
        results_server: None,
        results_query: None,
        server_url: url,
        server_key: key,
    });
    app.ui.dialog = Some(Dialog::Immich { opts: Box::new(ImmichDialog { server, page: 1, ..Default::default() }) });
    Ok(json!({"dialog": "immich"}))
}

/// Stop `task`'s own running import, and mark it as stopping. Returns whether one was signalled.
fn cancel_owned(task: &mut ImmichTask, session: &mut lightcraft_engine::Session) -> bool {
    if !task.owns_running_import(session) {
        return false;
    }
    task.cancelled = true;
    session.cancel_immich_import();
    true
}

/// Stop a running import only when this dialog started it. Returns whether one was signalled.
/// An automation client's import has no dialog owner: closing the browser leaves it alone.
pub(crate) fn cancel_owned_import(app: &mut LightcraftApp) -> bool {
    let Some(task) = app.immich_task.as_mut() else {
        return false;
    };
    cancel_owned(task, &mut app.session)
}

/// Clear the browsed page, its selection, and the album it was filtered by.
fn clear_browsed(d: &mut ImmichDialog) {
    d.assets.clear();
    d.checked.clear();
    d.last_clicked = None;
    d.page = 1;
    d.maybe_more = false;
    d.album_id.clear();
    d.album_name.clear();
    d.error = None;
    d.info = None;
}

/// Point the dialog's workers at a new exact server configuration. Results from the old one are
/// no longer importable, and stale worker events are rejected by generation.
fn rebind_server(task: &mut ImmichTask, d: &mut ImmichDialog, url: String, key: String) {
    task.generation.fetch_add(1, Ordering::Relaxed);
    task.workers.cancel();
    task.workers = WorkerCancel::default();
    task.server_url = url;
    task.server_key = key;
    task.results_server = None;
    task.results_query = None;
    task.albums.clear();
    task.albums_busy = false;
    task.need_albums = !task.server_url.is_empty();
    task.searching = false;
    task.thumb_pending = Arc::new(Mutex::new(HashSet::new()));
    task.thumbs.clear();
    task.thumb_pixels.clear();
    task.shadow_thumbs.clear();
    task.thumb_lru.clear();
    task.thumb_bytes = 0;
    task.thumb_failed.clear();
    clear_browsed(d);
}

/// Follow `immich.servers` edits made outside the dialog (the same name and URL can hold a new
/// key). Nothing is re-searched automatically: the user asks for a page again.
fn sync_server_configuration(session: &lightcraft_engine::Session, task: &mut ImmichTask, d: &mut ImmichDialog) {
    if d.server.trim().is_empty() {
        return;
    }
    match server_url_key(session, &d.server) {
        Ok((url, key)) => {
            if url != task.server_url || key != task.server_key {
                rebind_server(task, d, url, key);
            }
        }
        Err(e) => {
            if !task.server_url.is_empty() || !task.server_key.is_empty() || task.results_server.is_some() {
                rebind_server(task, d, String::new(), String::new());
                d.error = Some(e);
            }
        }
    }
}

/// Close the dialog: stop its workers and let go of its task. Only the import this dialog
/// started is ended with it (its uncommitted downloads are dropped); completed photos stay
/// imported. An import started by automation is left running in the session.
pub fn close(app: &mut LightcraftApp) {
    let owned_job = app.immich_task.as_ref().and_then(|t| t.import_job);
    if let Some(mut job) = app.session.immich_import.take() {
        if owned_job == Some(job.id) {
            if job.finished.is_none() {
                job.abandon(&mut app.session);
            }
        } else {
            app.session.immich_import = Some(job);
        }
    }
    if let Some(task) = app.immich_task.take() {
        task.workers.cancel();
    }
}

/// Start importing the selected assets (the dialog's Import button / `ui.dialog.confirm`); the
/// dialog stays open and shows the progress. The work goes through the engine's `immich.import`
/// in background mode — the same command the CLI and MCP run — so there is one import path.
/// The dialog's error line is the caller's to clear or set on the dialog it holds: the live dialog
/// is left alone, as the body's copy of it replaces it at the end of the frame.
pub fn start_import(app: &mut LightcraftApp, d: &ImmichDialog) -> Result<Value, String> {
    if crate::import::running(app) {
        return Err("another import or library scan is still running — wait for it to finish".into());
    }
    // a Synchronize Folder readies its files against the library as it is now, as this import does
    crate::import::busy_synchronizing(app)?;
    if app.immich_task.as_ref().is_some_and(|t| t.searching) {
        return Err("a search is still running — wait for its page before importing".into());
    }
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
    // The selected rows came from one exact server configuration. A same-name replacement (a
    // new key, or a new URL) must not turn them into a different server's import.
    let current = server_url_key(&app.session, &d.server)?;
    let task = app.immich_task.as_ref().ok_or("the Immich dialog is not open")?;
    let Some(results_server) = task.results_server.clone() else {
        return Err("Search again before importing — these results are no longer current".into());
    };
    if results_server != current {
        return Err("the Immich server settings changed — Search again before importing".into());
    }
    let total = ids.len();
    let result = app.run("immich.import", json!({ "server": d.server, "ids": ids, "background": true }))?;
    // Only a successful start has an owner. Automation imports never enter this path, and a
    // failed start leaves the previous state and ownership untouched.
    let job_id = result.get("jobId").and_then(Value::as_u64).ok_or_else(|| "immich.import did not return its job id".to_string())?;
    if let Some(task) = app.immich_task.as_mut() {
        task.import_done = false;
        task.total = total;
        task.done = 0;
        task.imported = 0;
        task.skipped = 0;
        task.failed.clear();
        task.cancelled = false;
        task.import_job = Some(job_id);
    }
    Ok(result)
}

/// A Photo Server command asked over the control channel that waits for the network: the window
/// goes on drawing meanwhile, and `reply` is answered when the work ends. `None` for any other
/// command. `immich.test`, `immich.albums` and `immich.browse` wait for the server on a worker
/// thread, with a copy of the server's address and key. `immich.import` that is not asked to run
/// `background` starts the same background run the dialog does and is answered when that run
/// ends, with its `{report, failed}` (a run that failed, with the reason).
pub(crate) fn ask(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, params: &Value, reply: Sender<Value>) -> Option<crate::control::Outcome> {
    use crate::control::{Outcome, failure, success};
    if let Some(planned) = lightcraft_engine::cmd::immich::RemoteCall::plan(&app.session, id, params) {
        let call = match planned {
            Ok(call) => call,
            Err(e) => return Some(Outcome::Done(failure(e))),
        };
        let work = move || {
            let answer =
                lightcraft_engine::guard::catch("immich request", || call.run()).unwrap_or_else(|e| Err(lightcraft_engine::EngineError::Other(e)));
            (call, answer)
        };
        let done = move |app: &mut LightcraftApp,
                         _: &egui::Context,
                         (call, answer): (lightcraft_engine::cmd::immich::RemoteCall, lightcraft_engine::Result<Value>)| {
            let answer = answer.and_then(|v| call.finish(&mut app.session, v));
            // (a caller that gave up has no one to send to)
            let _ = reply.send(match answer {
                Ok(v) => success(v),
                Err(e) => failure(e),
            });
        };
        return Some(match crate::tasks::spawn(app, "Photo Server", None, work, done) {
            Ok(()) => Outcome::Later,
            Err(e) => Outcome::Done(failure(e)),
        });
    }
    if id != "immich.import" || params.get("background").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    // (a value that is not an object cannot carry `background`; the command's own answer is an error)
    let Some(fields) = params.as_object() else {
        return Some(Outcome::Done(failure("immich.import: params must be an object")));
    };
    let mut fields = fields.clone();
    fields.insert("background".to_string(), json!(true));
    let params = Value::Object(fields);
    let started = app
        .run("immich.import", params)
        .and_then(|r| r.get("jobId").and_then(Value::as_u64).ok_or_else(|| "immich.import did not return its job id".to_string()));
    ctx.request_repaint();
    Some(match started {
        Ok(job) => {
            app.immich_replies.push((job, reply));
            Outcome::Later
        }
        Err(e) => Outcome::Done(failure(e)),
    })
}

/// Answer the control-channel imports whose run has ended ([`ask`]): with the run's own result, or
/// with a failure when the run is gone (a finished run is kept until the next one starts).
fn answer_waiting(app: &mut LightcraftApp) {
    use crate::control::{failure, success};
    if app.immich_replies.is_empty() {
        return;
    }
    let (id, finished) = match app.session.immich_import.as_ref() {
        Some(job) => (Some(job.id), job.finished.clone()),
        None => (None, None),
    };
    for (job, reply) in std::mem::take(&mut app.immich_replies) {
        let answer = match (&finished, id) {
            (Some(done), Some(now)) if now == job => Some(match done.get("error").and_then(Value::as_str) {
                Some(why) => failure(format!("immich.import: {why}")),
                None => success(done.clone()),
            }),
            (_, Some(now)) if now == job => None,
            _ => Some(failure("immich.import: the import was dropped before it finished")),
        };
        match answer {
            // (a caller that gave up has no one to send to)
            Some(answer) => {
                let _ = reply.send(answer);
            }
            None => app.immich_replies.push((job, reply)),
        }
    }
}

/// Advance the Immich dialog (called every frame): start the jobs the dialog asked for, apply
/// what its workers brought back, and take in the import run the engine drives.
pub fn tick(app: &mut LightcraftApp, ctx: &egui::Context) {
    // a settings-tab Test that finished while nobody was looking gets its verify here
    verify_fresh_settings_tests(app, ctx);
    // the import runs in the engine (its worker downloads, the session commits): take in what it
    // brought back whether or not the dialog is open
    app.session.poll_immich_import();
    if let Some(due) = app.session.import_cleanup_due() {
        ctx.request_repaint_after(due);
    }
    answer_waiting(app);
    let Some(mut task) = app.immich_task.take() else {
        // no dialog may own an automation run; a flag left by a closed dialog is consumed here
        let _ = take_flag(ctx, CANCEL_FLAG);
        // a background import has no dialog task to keep the frames coming
        if app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none()) {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }
        return;
    };
    // a settings edit can replace the server under the open dialog; drop results from the old
    // exact configuration before applying worker events
    if let Some(Dialog::Immich { opts }) = app.ui.dialog.as_mut() {
        sync_server_configuration(&app.session, &mut task, opts);
    }
    // the Cancel button asks for this; the work happens here, not in the paint pass. A stale
    // flag is always consumed, but it can only stop the job this dialog started.
    if take_flag(ctx, CANCEL_FLAG) {
        cancel_owned(&mut task, &mut app.session);
    }
    // (re)load the albums when the dialog opened or the server changed
    if task.need_albums && !task.albums_busy && !task.server_url.is_empty() {
        task.need_albums = false;
        if let Err(e) = start_albums(&mut task, ctx) {
            // The request never started; leave the reload armed so a later frame can retry.
            task.need_albums = true;
            set_dialog_lines(app, Some(e), None);
        }
    }
    // reflect only this dialog's own engine job. An automation run stays out of the dialog.
    if task.owns_current_import(&app.session) {
        if let Some(job) = app.session.immich_import.as_ref() {
            task.done = job.done;
            task.cancelled = job.cancelled;
        }
        let finished = app.session.immich_import.as_ref().and_then(|j| j.finished.clone());
        if let Some(finished) = finished {
            reflect_finished(app, &mut task, ctx, finished);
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
            Event::Search { generation, page, query, server, result } => {
                if generation != task.generation.load(Ordering::Relaxed) {
                    continue;
                }
                // Generation is the first guard; the exact producing configuration is the
                // second, so a same-generation result can never be shown under a new key.
                if server != (task.server_url.clone(), task.server_key.clone()) {
                    continue;
                }
                task.searching = false;
                match result {
                    Ok((assets, more)) => {
                        // a thumbnail that failed (a timeout, a 5xx) is asked for again when a page arrives
                        task.thumb_failed.clear();
                        if let Some(Dialog::Immich { opts }) = app.ui.dialog.as_mut() {
                            opts.assets = assets;
                            opts.checked = vec![false; opts.assets.len()];
                            opts.last_clicked = None;
                            opts.page = page;
                            opts.maybe_more = more;
                            opts.error = None;
                            task.results_server = Some(server);
                            task.results_query = Some(query);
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
                        let color = Arc::new(egui::ColorImage::from_rgba_unmultiplied([img.width, img.height], &img.as_bytes()));
                        let keep = match app.ui.dialog.as_ref() {
                            Some(Dialog::Immich { opts }) => opts.assets.iter().map(|a| a.id.clone()).collect(),
                            _ => HashSet::new(),
                        };
                        task.cache_thumb(id, color, ctx, &keep);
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
    // The same exact configuration is still valid; a replacement key (even under the same name
    // and URL) invalidates the page and selection before it can be imported.
    if let Some(task) = app.immich_task.as_mut() {
        sync_server_configuration(&app.session, task, d);
    }
    let importing = app.immich_task.as_ref().is_some_and(|t| t.owns_running_import(&app.session));
    let finished = app.immich_task.as_ref().is_some_and(|t| t.shows_finished_import(&app.session));
    if importing || finished {
        let error = if finished { d.error.as_deref() } else { None };
        import_progress(app, ui, error);
        return;
    }

    let configured = app.session.immich_servers.len();
    // Only a verified server is a browser choice. A current server whose verified flag was reset
    // by re-adding the same URL/key stays visible and usable; it just is not a new choice.
    let servers: Vec<String> = app.session.immich_servers.iter().filter(|s| s.verified).map(|s| s.name.clone()).collect();
    let albums: Vec<AlbumRow> = app.immich_task.as_ref().map(|x| x.albums.clone()).unwrap_or_default();
    let searching = app.immich_task.as_ref().is_some_and(|x| x.searching);
    let import_blocked = searching || crate::import::running(app);

    if configured == 0 {
        ui.label(egui::RichText::new(crate::i18n::tr("No Immich server is configured yet.")).color(t.text_label));
        ui.label(
            egui::RichText::new(crate::i18n::tr(
                "Add your server in Settings → Integrations, then Test it — File → Import from Photo Server unlocks once it answers.",
            ))
            .color(t.text_dim)
            .small(),
        );
        return;
    }
    if d.server.trim().is_empty() && servers.is_empty() {
        ui.label(egui::RichText::new(crate::i18n::tr("No tested Photo Server is available yet.")).color(t.text_label));
        ui.label(
            egui::RichText::new(crate::i18n::tr("Test one in Settings → Integrations, then return here to browse and import."))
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
        match verified_server(&app.session, &d.server) {
            Ok((_, url, key)) => {
                if let Some(task) = app.immich_task.as_mut() {
                    rebind_server(task, d, url, key);
                } else {
                    clear_browsed(d);
                }
            }
            Err(e) => {
                if let Some(task) = app.immich_task.as_mut() {
                    rebind_server(task, d, String::new(), String::new());
                } else {
                    clear_browsed(d);
                }
                d.error = Some(e);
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
    let mut new_search = false;
    let mut page_request: Option<u32> = None;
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
        TextField::singleline("field:immichFrom", &mut d.from_date).hint(crate::i18n::tr("From (YYYY, YYYY-MM or YYYY-MM-DD)")).width(170.0).show(ui);
        let r = crate::button::Button::new("Search").small().widget("button:immichSearch").enabled(!searching).show(ui);
        if r.clicked() {
            if !d.from_date.trim().is_empty() && parse_date(&d.from_date).is_none() {
                d.error = Some(crate::i18n::tr("Enter the date as YYYY, YYYY-MM or YYYY-MM-DD, or leave it empty.").to_string());
            } else {
                new_search = true;
            }
        }
    });
    // paging and the status lines
    ui.horizontal(|ui| {
        // (one glyph is narrower than the button is high: each is at least a square, the 24 pt target of 2.5.8)
        let square = crate::button::Size::Small.height();
        let prev = crate::button::Button::new("‹").small().min_width(square).widget("button:immichPrev").enabled(d.page > 1 && !searching).show(ui);
        let next = crate::button::Button::new("›").small().min_width(square).widget("button:immichNext").enabled(d.maybe_more && !searching).show(ui);
        ui.label(egui::RichText::new(crate::i18n::tr_format!("Page {}", d.page)).color(t.text_dim));
        let status = if searching {
            Some(crate::i18n::tr("Searching…").to_string())
        } else if !d.assets.is_empty() {
            let sel = d.selected_ids().len();
            Some(crate::i18n::tr_format!("{} on this page · {} selected", d.assets.len(), sel))
        } else {
            None
        };
        if let Some(status) = status {
            live_label(ui, "immich-search-status", status, t.text_dim);
        }
        if prev.clicked() {
            page_request = Some(d.page.saturating_sub(1).max(1));
        }
        if next.clicked() {
            page_request = Some(d.page + 1);
        }
    });
    // Search starts a new query from the controls; paging continues the exact query that produced
    // the page on screen. Editing a filter must not make Next skip page 1 of that new filter.
    let query = if new_search {
        Some(d.query_for(1))
    } else if let Some(page) = page_request {
        match app.immich_task.as_ref().and_then(|t| t.results_query.clone()) {
            Some(mut q) => {
                q.page = page;
                Some(q)
            }
            None => {
                d.error = Some(crate::i18n::tr("Search again before changing pages.").to_string());
                None
            }
        }
    } else {
        None
    };
    if let Some(query) = query {
        match server_url_key(&app.session, &d.server) {
            Ok(_) => {
                if let Some(task) = app.immich_task.as_mut()
                    && let Err(e) = start_search(task, query, ui.ctx())
                {
                    d.error = Some(e);
                }
            }
            Err(e) => d.error = Some(e),
        }
    }
    if let Some(e) = &d.error {
        let r = live_label(ui, "immich-error", e.clone(), t.caution);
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
        let r = crate::button::Button::new(label.as_str()).small().widget("button:immichImport").enabled(n > 0 && !import_blocked).show(ui);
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
    let r = live_label(ui, "immich-progress-head", head, t.text);
    register(ui, "label:immichProgressHead", r.rect);
    let summary = crate::i18n::tr_format!("Imported {} · {} already in the library · {} failed", task.imported, task.skipped, task.failed.len());
    let r = live_label(ui, "immich-summary", summary, t.text_dim);
    register(ui, "label:immichSummary", r.rect);
    if let Some(error) = error.filter(|e| !e.is_empty()) {
        let r = live_label(ui, "immich-progress-error", error.to_string(), t.caution);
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
        let r = crate::button::Button::new("Cancel").small().widget("button:immichCancel").enabled(!task.cancelled).show(ui);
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
    // The renderer's textures and the shadow context allocate ids independently, so a renderer
    // id can equal a shadow thumbnail's. Reserve both sides' ids before assigning private ones.
    let reserved: HashSet<egui::TextureId> = if app.drawing_offscreen {
        let mut reserved: HashSet<_> =
            app.renderer.textures.values().map(|t| t.id()).chain(app.merge.preview.as_ref().map(|(t, ..)| t.id())).collect();
        let manager = ui.ctx().tex_manager();
        reserved.extend(manager.read().allocated().map(|(id, _)| *id));
        reserved
    } else {
        HashSet::new()
    };
    egui::ScrollArea::vertical().id_salt("immich-grid").max_height(330.0).auto_shrink([false, false]).show_viewport(ui, |ui, viewport| {
        let (area, _) = ui.allocate_exact_size(vec2(avail, rows as f32 * (cell + 22.0)), Sense::hover());
        for i in 0..n {
            let (c, r) = (i % cols, i / cols);
            let local = Rect::from_min_size(pos2(c as f32 * (cell + 6.0), r as f32 * (cell + 22.0)), vec2(cell, cell + 18.0));
            if !local.intersects(viewport.expand(cell)) {
                continue;
            }
            let rect = local.translate(area.min.to_vec2());
            asset_cell(app, ui, d, i, rect, &reserved);
        }
    });
}

fn paint_thumbnail(p: &egui::Painter, tex: egui::TextureId, size: [usize; 2], img: Rect) {
    let (tw, th) = (size[0] as f32, size[1] as f32);
    let s = ((img.width() - 8.0) / tw).min((img.height() - 8.0) / th);
    let fit = Rect::from_center_size(img.center(), vec2(tw * s, th * s));
    p.image(tex, fit, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
}

fn asset_cell(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImmichDialog, i: usize, rect: Rect, reserved: &HashSet<egui::TextureId>) {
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
    p.rect_filled(img, 3.0, t.skeleton);
    // thumbnail (a worker job; the grid only asks for the cells in view). Textures belong to the
    // context that uploaded them: the headless screenshot draws on its own shadow context, so it
    // paints shadow copies made from the bounded CPU pixels, never the window's texture ids.
    if let Some(task) = app.immich_task.as_mut() {
        let requested = task.request_thumb(&a.id, ui.ctx());
        let tex = if app.drawing_offscreen { task.shadow_thumb(&a.id, reserved) } else { task.thumbs.get(&a.id).map(|tex| (tex.id(), tex.size())) };
        if let Some((tex, size)) = tex {
            paint_thumbnail(p, tex, size, img);
        }
        if let Err(e) = requested {
            d.error = Some(e);
        }
    }
    if on {
        p.rect_stroke(img.shrink(3.0), 3.0, Stroke::new(2.0, t.ring_selected), StrokeKind::Inside);
    }
    if resp.has_focus() {
        p.rect_stroke(img, 3.0, Stroke::new(2.0, t.ring_active), StrokeKind::Inside);
    }
    // checkbox
    let cb = Rect::from_min_size(img.min + vec2(6.0, 6.0), vec2(16.0, 16.0));
    p.rect(cb, 3.0, if on { t.accent } else { Color32::from_black_alpha(150) }, Stroke::new(1.0, t.ring_selected), StrokeKind::Inside);
    if on {
        p.line_segment([cb.left_center() + vec2(3.5, 0.5), cb.center_bottom() + vec2(-1.0, -4.0)], Stroke::new(2.0, Color32::WHITE));
        p.line_segment([cb.center_bottom() + vec2(-1.0, -4.0), cb.right_top() + vec2(-3.5, 4.0)], Stroke::new(2.0, Color32::WHITE));
    }
    if a.is_favorite {
        let g = p.layout_no_wrap("★".to_string(), t.font(12.0), t.star);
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

    heading(ui, t, "Photo Server");
    hint(
        ui,
        t,
        "Import from a self-hosted Immich server (File → Import from Photo Server…). Add your server and Test it — the menu item unlocks once the test passes.",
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
            let r = live_label(ui, ("immich-settings-status", name), status, if ok { t.text_dim } else { t.caution });
            register(ui, format!("label:immichSettingsStatus-{name}"), r.rect);
            let r = crate::button::Button::new("Test").small().widget(format!("button:immichSettingsTest-{name}")).enabled(!pending).show(ui);
            if r.clicked() {
                run_test = Some((name.clone(), url.clone(), key.clone()));
            }
            let r = crate::button::Button::new("Remove").small().widget(format!("button:immichSettingsRemove-{name}")).show(ui);
            if r.clicked() {
                remove = Some(name.clone());
            }
        });
        if lightcraft_immich::sends_key_unencrypted(url) {
            let r = ui.label(unencrypted_note(ui, t));
            register(ui, format!("label:immichSettingsUnencrypted-{name}"), r.rect);
        }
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
        TextField::singleline("field:immichSettingsName", &mut add_name)
            .label(crate::i18n::tr("Name"))
            .hint(crate::i18n::tr("Optional — the address's host by default"))
            .width(300.0)
            .show(ui);
    });
    row(ui, t, "Server address", |ui| {
        TextField::singleline("field:immichSettingsUrl", &mut add_url)
            .label(crate::i18n::tr("Server address"))
            .hint("https://photos.example.com:2283")
            .width(300.0)
            .show(ui);
    });
    // (a colon whose port isn't typed yet makes the address unusable for a moment: the note stays)
    if lightcraft_immich::sends_key_unencrypted(add_url.trim().trim_end_matches(':')) {
        let r = ui.label(unencrypted_note(ui, t));
        crate::widgets::announce_live(&r);
        register(ui, "label:immichSettingsUnencrypted", r.rect);
    }
    row(ui, t, "API key", |ui| {
        // Pasted keys must not be exposed on screen shares, recordings or to assistive technology.
        TextField::singleline("field:immichSettingsKey", &mut add_key).label(crate::i18n::tr("API key")).masked(true).width(300.0).show(ui);
    });
    row(ui, t, "", |ui| {
        let ready = !add_url.trim().is_empty() && !add_key.trim().is_empty();
        let r = crate::button::Button::new("Add server").small().widget("button:immichSettingsAdd").enabled(ready).show(ui);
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
                // a replaced entry is untested again: a Test result cached for its name or address is not its own
                let address = add_url.trim().trim_end_matches('/');
                let added = app.session.immich_servers.iter().find(|s| s.url.trim().trim_end_matches('/') == address).map(|s| s.name.clone());
                let mut cached = tests.lock().unwrap_or_else(|e| e.into_inner());
                forget_settings_tests(&mut cached, address, added.as_deref().or(Some(add_name.trim()).filter(|n| !n.is_empty())));
                drop(cached);
                add_url.clear();
                add_key.clear();
                add_name.clear();
                settings_message(ui, true, crate::i18n::tr("Added. Test it to unlock Import from Photo Server.").to_string());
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
        let r = live_label(ui, "immich-settings-message", text, if ok { t.text_dim } else { t.caution });
        register(ui, "label:immichSettingsMessage", r.rect);
    }
}

/// What is said about a server whose address sends the API key as plain text (issue #7216).
fn unencrypted_note(ui: &egui::Ui, t: &Tokens) -> egui::RichText {
    let text = crate::i18n::tr("This http:// address sends the API key unencrypted: others on the network can read it.");
    egui::RichText::new(text).font(Tokens::role(ui, craft::theme::TypeRole::Caption)).color(t.caution)
}

/// Drop the Test results kept for a server that was just added again: the entry with its name, and any
/// other for its address, so the row reads "Not tested yet" like the server it now is.
fn forget_settings_tests(tests: &mut HashMap<String, SettingsTest>, address: &str, name: Option<&str>) {
    tests.retain(|key, test| {
        let same_name = name.is_some_and(|n| key.eq_ignore_ascii_case(n));
        !same_name && test.url.trim().trim_end_matches('/') != address
    });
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
        if current && let Err(e) = app.run("immich.verify", json!({ "server": name })) {
            // The connection test passed, but its verified flag did not reach the settings
            // file. Show that failure in the row; Test stays available for another attempt.
            let mut map = tests.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(test) = map.get_mut(&name)
                && test.url == url
                && test.api_key == key
            {
                test.ok = false;
                test.pending = false;
                test.fresh = false;
                test.message = e;
            }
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
        assert_eq!(parse_date("1899"), None, "before the dialog's year range");
        assert_eq!(parse_date("3000"), None, "after the dialog's year range");
        assert_eq!(parse_date(""), None);
        assert_eq!(parse_date("2026-01-3"), None);
        assert_eq!(parse_date("202"), None, "a short year");
        assert_eq!(parse_date("26"), None);
        // a full-width lookalike cannot slip past the byte checks
        assert_eq!(parse_date("2026－01-31"), None);
    }

    fn live_node(h: &crate::headless::Headless, wanted: impl Fn(&str) -> bool) -> (egui::accesskit::NodeId, String, Option<egui::accesskit::Live>) {
        let tree = h.view.accesskit.as_ref().expect("AccessKit is on");
        let (id, node) =
            tree.nodes.iter().find(|(_, n)| n.value().is_some_and(&wanted)).unwrap_or_else(|| {
                panic!("no live-region node matching: {:?}", tree.nodes.iter().filter_map(|(_, n)| n.value()).collect::<Vec<_>>())
            });
        (*id, node.value().unwrap_or_default().to_string(), node.live())
    }

    #[test]
    fn the_search_status_is_one_stable_polite_live_region() {
        use egui::accesskit::Live;
        let app = app_with_importable_results();
        let mut h = crate::headless::Headless::new(app, [900.0, 700.0], 1.0);
        h.view.ctx.enable_accesskit();
        h.settle(std::time::Duration::from_secs(2));
        let (id, text, live) = live_node(&h, |v| v.contains("on this page"));
        assert_eq!(live, Some(Live::Polite), "the result count is announced: {text}");

        h.app.immich_task.as_mut().unwrap().searching = true;
        h.settle(std::time::Duration::from_secs(2));
        let (searching_id, searching, live) = live_node(&h, |v| v.contains("Searching"));
        assert_eq!(live, Some(Live::Polite));
        assert_ne!(searching, text, "the live text says the search started");
        assert_eq!(searching_id, id, "the same node changes text, so focus does not move");
    }

    #[test]
    fn the_error_line_is_a_stable_polite_live_region() {
        use egui::accesskit::Live;
        let mut app = app_with_importable_results();
        if let Some(Dialog::Immich { opts }) = app.ui.dialog.as_mut() {
            opts.error = Some("first error".into());
        }
        let mut h = crate::headless::Headless::new(app, [900.0, 700.0], 1.0);
        h.view.ctx.enable_accesskit();
        h.settle(std::time::Duration::from_secs(2));
        let (id, _, live) = live_node(&h, |v| v == "first error");
        assert_eq!(live, Some(Live::Polite), "the error is announced");

        if let Some(Dialog::Immich { opts }) = h.app.ui.dialog.as_mut() {
            opts.error = Some("second error".into());
        }
        h.settle(std::time::Duration::from_secs(2));
        let (next_id, _, live) = live_node(&h, |v| v == "second error");
        assert_eq!(live, Some(Live::Polite));
        assert_eq!(next_id, id, "a changed error reuses the live node");
    }

    #[test]
    fn the_finished_progress_lines_are_stable_polite_live_regions() {
        use egui::accesskit::Live;
        let session = session_with_finished_failed_import("finished-live");
        let job_id = session.immich_import.as_ref().map(|j| j.id).expect("the finished job keeps its id");
        let mut app = crate::LightcraftApp::new(session, crate::Services::default());
        let d = ImmichDialog { error: Some("the commit failed".into()), ..Default::default() };
        app.ui.dialog = Some(Dialog::Immich { opts: Box::new(d) });
        let mut task = test_task(true);
        task.import_job = Some(job_id);
        app.immich_task = Some(task);
        let mut h = crate::headless::Headless::new(app, [900.0, 700.0], 1.0);
        h.view.ctx.enable_accesskit();
        h.settle(std::time::Duration::from_secs(2));

        let (head_id, _, head_live) = live_node(&h, |v| v == "Done.");
        let (summary_id, summary, summary_live) = live_node(&h, |v| v.starts_with("Imported "));
        let (_, _, error_live) = live_node(&h, |v| v == "the commit failed");
        assert_eq!(head_live, Some(Live::Polite), "completion is announced");
        assert_eq!(summary_live, Some(Live::Polite), "the summary is announced");
        assert_eq!(error_live, Some(Live::Polite), "the failure is announced");

        // The summary stays the same node while its counts change.
        let task = h.app.immich_task.as_mut().unwrap();
        task.imported = 2;
        task.skipped = 1;
        h.settle(std::time::Duration::from_secs(2));
        let (next_summary_id, next_summary, _) = live_node(&h, |v| v.starts_with("Imported "));
        assert_eq!(next_summary_id, summary_id);
        assert_ne!(next_summary, summary);

        // Running → finished changes the head's text in place.
        h.app.session.immich_import.as_mut().unwrap().finished = None;
        h.app.immich_task.as_mut().unwrap().import_done = false;
        h.settle(std::time::Duration::from_secs(2));
        let (running_id, _, running_live) = live_node(&h, |v| v.starts_with("Adding photos"));
        assert_eq!(running_live, Some(Live::Polite), "progress is announced");
        h.app.session.immich_import.as_mut().unwrap().finished = Some(json!({}));
        h.app.immich_task.as_mut().unwrap().import_done = true;
        h.settle(std::time::Duration::from_secs(2));
        let (done_id, _, _) = live_node(&h, |v| v == "Done.");
        assert_eq!(done_id, running_id, "the completion replaces the progress in the same node");
        assert_eq!(done_id, head_id);
    }

    #[test]
    fn the_settings_status_and_action_message_are_stable_polite_live_regions() {
        use egui::accesskit::Live;
        let mut app = app_with_importable_results();
        let server = app.session.immich_servers[0].clone();
        app.ui.dialog = Some(Dialog::Settings { tab: "integrations".into() });
        let mut h = crate::headless::Headless::new(app, [1000.0, 800.0], 1.0);
        h.view.ctx.enable_accesskit();
        h.settle(std::time::Duration::from_secs(2));
        let (status_id, _, live) = live_node(&h, |v| v == "Tested — ready");
        assert_eq!(live, Some(Live::Polite), "the server state is announced");

        let tests = settings_tests(&h.view.ctx).expect("the tab made its test store");
        tests.lock().unwrap_or_else(|e| e.into_inner()).insert(
            server.name.clone(),
            SettingsTest { pending: true, ok: false, message: String::new(), fresh: false, url: server.url.clone(), api_key: server.api_key.clone() },
        );
        h.settle(std::time::Duration::from_secs(2));
        let (testing_id, _, live) = live_node(&h, |v| v == "Testing…");
        assert_eq!(live, Some(Live::Polite));
        assert_eq!(testing_id, status_id, "the test state changes in place");

        let msg_id = egui::Id::unique("immich-settings-msg");
        h.view.ctx.data_mut(|d| d.insert_temp(msg_id, Some((true, "Added. Test it to unlock Import from Photo Server.".to_string()))));
        h.settle(std::time::Duration::from_secs(2));
        let (message_id, _, live) = live_node(&h, |v| v == "Added. Test it to unlock Import from Photo Server.");
        assert_eq!(live, Some(Live::Polite), "the action result is announced");
        h.view.ctx.data_mut(|d| d.insert_temp(msg_id, Some((true, "Removed.".to_string()))));
        h.settle(std::time::Duration::from_secs(2));
        let (next_message_id, _, _) = live_node(&h, |v| v == "Removed.");
        assert_eq!(next_message_id, message_id, "the action message changes in place");
    }

    /// Settings says it of each such server that is set up, and of an address while it is typed.
    #[test]
    fn an_http_server_is_said_to_get_its_key_unencrypted() {
        let mut app = app_with_importable_results(); // (its server is http://photos.lan)
        for (name, url) in [("Safe", "https://photos.example"), ("Here", "http://localhost:2283")] {
            app.session.execute("immich.servers", &json!({"add": {"name": name, "url": url, "apiKey": "k"}})).unwrap();
        }
        app.ui.dialog = Some(Dialog::Settings { tab: "integrations".into() });
        let mut h = crate::headless::Headless::new(app, [1000.0, 1000.0], 1.0);
        let wait = std::time::Duration::from_secs(10);
        let notes = |h: &mut crate::headless::Headless| {
            h.settle(wait);
            h.app.widgets.iter().filter_map(|(id, _)| id.strip_prefix("label:immichSettingsUnencrypted")).map(str::to_string).collect::<Vec<_>>()
        };
        assert_eq!(notes(&mut h), ["-Home"]);
        assert_eq!(h.request("ui.clickWidget", json!({"id": "field:immichSettingsUrl"}), wait)["ok"], true);
        for typed in ["http://10.0.0.5", ":", "2283"] {
            assert_eq!(h.request("ui.text", json!({"text": typed}), wait)["ok"], true);
            assert_eq!(notes(&mut h), ["-Home", ""], "the server's note and the typed address's, after {typed:?}");
        }
        // only the typed address's note is announced; the servers' notes are not live regions
        h.view.ctx.enable_accesskit();
        h.settle(wait);
        let said = "This http:// address sends the API key unencrypted: others on the network can read it.";
        let tree = h.view.accesskit.as_ref().expect("AccessKit is on");
        let live_of = |widget: &str| {
            let rect = h.app.widgets.iter().find(|(id, _)| id == widget).unwrap_or_else(|| panic!("{widget} is shown")).1;
            let at = rect.center();
            let found: Vec<_> = tree
                .nodes
                .iter()
                .filter(|(_, n)| {
                    n.value() == Some(said)
                        && n.bounds().is_some_and(|b| b.x0 <= at.x as f64 && at.x as f64 <= b.x1 && b.y0 <= at.y as f64 && at.y as f64 <= b.y1)
                })
                .map(|(_, n)| n.live())
                .collect();
            assert_eq!(found.len(), 1, "one accessibility node for {widget}: {found:?}");
            found[0]
        };
        assert_eq!(live_of("label:immichSettingsUnencrypted-Home"), None, "the configured server's note is not a live region");
        assert_eq!(live_of("label:immichSettingsUnencrypted"), Some(egui::accesskit::Live::Polite), "the typed address's note is announced politely");
    }

    #[test]
    fn a_server_selector_matching_two_configurations_is_rejected() {
        let mut session = lightcraft_engine::Session::new();
        // `cmd::immich` is crate-private, so build the configured entries through the public
        // vector's inferred element type.
        session.immich_servers = vec![Default::default(), Default::default()];
        session.immich_servers[0].name = "http://photos.lan:2283".into();
        session.immich_servers[0].url = "http://home.lan:2283".into();
        session.immich_servers[0].api_key = "home-key".into();
        session.immich_servers[1].name = "Away".into();
        session.immich_servers[1].url = "http://photos.lan:2283".into();
        session.immich_servers[1].api_key = "away-key".into();
        session.immich_servers[1].verified = true;

        let err = server_url_key(&session, "http://photos.lan:2283").unwrap_err();
        assert!(err.contains("ambiguous"), "{err}");
        let err = verified_server(&session, "http://photos.lan:2283").unwrap_err();
        assert!(err.contains("ambiguous"), "{err}");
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

    fn importable_dialog() -> ImmichDialog {
        ImmichDialog {
            server: "Home".into(),
            assets: vec![ImmichAsset { id: "a1".into(), file_name: "IMG_1.JPG".into(), ..Default::default() }],
            checked: vec![true],
            ..Default::default()
        }
    }

    fn app_with_importable_results() -> crate::LightcraftApp {
        static NEXT_STORE: AtomicU64 = AtomicU64::new(0);
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        let store = std::env::temp_dir().join(format!("lc-immich-guard-{}-{}.json", std::process::id(), NEXT_STORE.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_file(&store);
        app.session.immich_store = Some(store);
        app.session.execute("immich.servers", &json!({"add": {"name": "Home", "url": "http://photos.lan:2283", "apiKey": "k"}})).unwrap();
        app.session.immich_servers[0].verified = true;
        let mut task = test_task(false);
        task.server_url = "http://photos.lan:2283".into();
        task.server_key = "k".into();
        task.results_server = Some((task.server_url.clone(), task.server_key.clone()));
        app.immich_task = Some(task);
        app.ui.dialog = Some(Dialog::Immich { opts: Box::new(importable_dialog()) });
        app
    }

    #[test]
    fn start_import_refuses_while_another_import_or_scan_is_running() {
        let mut app = app_with_importable_results();
        let _scan = crate::dialogs::import::scan_by_hand(&mut app, false);
        assert!(crate::import::running(&app));
        let err = start_import(&mut app, &importable_dialog()).unwrap_err();
        assert!(err.contains("another import"), "{err}");
        assert!(app.session.immich_import.is_none());
    }

    #[test]
    fn an_ordinary_import_is_refused_while_a_photo_server_import_runs() {
        let lib = std::env::temp_dir().join(format!("lightcraft-immich-overlap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&lib);
        std::fs::create_dir_all(&lib).unwrap();
        let mut session = lightcraft_engine::Session::new().with_fs();
        session.immich_store = Some(lib.join("immich.json"));
        session.open_library(&lib, false).unwrap();
        session.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:1", "apiKey": "k", "name": "Home"}})).unwrap();
        session.execute("immich.import", &json!({"server": "Home", "ids": ["a1"], "background": true})).unwrap();
        let mut app = crate::LightcraftApp::new(session, crate::Services::default());
        assert!(app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none()));
        let err = crate::import::start_paths(&mut app, vec!["/nowhere/a.jpg".into()]).unwrap_err();
        assert!(err.contains("Photo Server"), "{err}");
        assert!(app.import.is_none());
        let _ = std::fs::remove_dir_all(&lib);
    }

    #[test]
    fn re_adding_a_server_forgets_its_cached_test_results() {
        let result =
            |url: &str| SettingsTest { pending: false, ok: true, message: "pong".into(), fresh: false, url: url.into(), api_key: "k".into() };
        let mut tests = HashMap::new();
        tests.insert("Home".to_string(), result("http://photos.lan:2283"));
        tests.insert("Old name".to_string(), result("http://photos.lan:2283/"));
        tests.insert("Other".to_string(), result("http://other.lan:2283"));
        forget_settings_tests(&mut tests, "http://photos.lan:2283", Some("home"));
        assert_eq!(tests.keys().cloned().collect::<Vec<_>>(), ["Other"], "the same name and the same address are forgotten");
    }

    #[test]
    fn a_failed_start_keeps_the_previous_finished_import_state() {
        let mut app = app_with_importable_results();
        {
            let task = app.immich_task.as_mut().unwrap();
            task.import_done = true;
            task.total = 7;
            task.done = 3;
            task.imported = 2;
            task.skipped = 1;
            task.failed.push("nope".to_string());
            task.import_job = Some(42);
        }
        let err = start_import(&mut app, &importable_dialog()).unwrap_err();
        assert!(err.contains("destination") || err.contains("open library"), "{err}");
        let task = app.immich_task.as_ref().unwrap();
        assert!(task.import_done);
        assert_eq!((task.total, task.done, task.imported, task.skipped), (7, 3, 2, 1));
        assert_eq!(task.failed.len(), 1);
        assert_eq!(task.import_job, Some(42));
        assert!(app.session.immich_import.is_none());
    }

    #[test]
    fn start_import_refuses_while_a_search_is_in_flight() {
        let mut app = app_with_importable_results();
        app.immich_task.as_mut().unwrap().searching = true;
        let err = start_import(&mut app, &importable_dialog()).unwrap_err();
        assert!(err.contains("search"), "{err}");
        assert!(app.session.immich_import.is_none());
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
        let _ = task.request_thumb("a1", &ctx);
        seen_rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        app.immich_task = Some(task);
        close(&mut app);
        assert!(closed_rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap(), "close signalled the worker's HTTP client");
        server.join().unwrap();
    }

    fn add_verified_server(app: &mut crate::LightcraftApp) {
        app.session.immich_servers.push(Default::default());
        let server = &mut app.session.immich_servers[0];
        server.name = "Home".into();
        server.url = "http://photos.lan:2283".into();
        server.api_key = "k".into();
        server.verified = true;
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
            thumb_pixels: HashMap::new(),
            shadow_thumbs: HashMap::new(),
            thumb_lru: VecDeque::new(),
            thumb_bytes: 0,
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
            import_job: None,
            results_server: None,
            results_query: None,
            server_url: String::new(),
            server_key: String::new(),
        }
    }

    #[test]
    fn a_failed_thumbnail_spawn_is_visible_and_releases_its_claims() {
        let ctx = egui::Context::default();
        let mut task = test_task(false);
        task.server_url = "http://photos.lan:2283".into();
        task.server_key = "k".into();
        fail_next_worker_spawn();
        let err = task.request_thumb("a1", &ctx).expect_err("the injected spawn failure is returned");
        assert!(err.contains("test worker-spawn failure"), "{err}");
        assert_eq!(task.thumbs_in_flight(), 0, "the dropped worker closure releases its budget slot");
        assert!(task.thumb_pending.lock().unwrap().is_empty(), "the dropped ticket releases the pending id");
        assert!(!task.thumb_failed.contains("a1"), "a later frame may retry the thumbnail");

        let mut app = app_with_importable_results();
        if let Some(Dialog::Immich { opts }) = app.ui.dialog.as_mut() {
            opts.assets.clear();
            opts.checked.clear();
        }
        let mut h = crate::headless::Headless::new(app, [900.0, 700.0], 1.0);
        h.step(); // install fonts without giving the first frame an asset to fetch
        h.app.ui.dialog = Some(Dialog::Immich { opts: Box::new(importable_dialog()) });
        fail_next_worker_spawn();
        h.step();

        let d = match h.app.ui.dialog.as_ref() {
            Some(Dialog::Immich { opts }) => opts,
            _ => panic!("the Immich dialog is open"),
        };
        assert!(d.error.as_deref().is_some_and(|e| e.contains("test worker-spawn failure")), "{:?}", d.error);
    }

    #[test]
    fn a_failed_search_spawn_shows_the_error_and_keeps_the_page_retryable() {
        let mut app = app_with_importable_results();
        app.immich_task.as_mut().unwrap().thumb_failed.insert("a1".into());
        let mut h = crate::headless::Headless::new(app, [900.0, 700.0], 1.0);
        h.settle(std::time::Duration::from_secs(5));

        fail_next_worker_spawn();
        let r = h.request("ui.clickWidget", json!({"id": "button:immichSearch"}), std::time::Duration::from_secs(10));

        assert_eq!(r["ok"], true, "{r}");
        let task = h.app.immich_task.as_ref().unwrap();
        assert!(!task.searching, "the failed spawn leaves no busy search behind");
        assert!(task.results_query.is_none(), "the failed search did not replace the applied page");
        let d = match h.app.ui.dialog.as_ref() {
            Some(Dialog::Immich { opts }) => opts,
            _ => panic!("the Immich dialog is open"),
        };
        assert_eq!(d.assets.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["a1"], "the old page stays visible");
        assert!(d.error.as_deref().is_some_and(|e| e.contains("test worker-spawn failure")), "{:?}", d.error);
    }

    #[test]
    fn a_failed_album_spawn_shows_the_error_and_leaves_the_reload_armed() {
        let mut app = app_with_importable_results();
        app.immich_task.as_mut().unwrap().need_albums = true;
        let ctx = egui::Context::default();

        fail_next_worker_spawn();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| tick(&mut app, ui.ctx()));
        out.textures_delta.clear();

        let task = app.immich_task.as_ref().unwrap();
        assert!(!task.albums_busy, "the failed spawn is not left busy");
        assert!(task.need_albums, "the album load can retry");
        let d = match app.ui.dialog.as_ref() {
            Some(Dialog::Immich { opts }) => opts,
            _ => panic!("the Immich dialog is open"),
        };
        assert!(d.error.as_deref().is_some_and(|e| e.contains("test worker-spawn failure")), "{:?}", d.error);
    }

    #[test]
    fn thumbnail_eviction_prefers_old_off_page_entries_and_keeps_the_page() {
        let mut task = test_task(false);
        let ctx = egui::Context::default();
        let color = Arc::new(egui::ColorImage::new([4, 4], vec![egui::Color32::RED; 16]));
        let bytes = color_bytes(color.size);
        let keep = HashSet::from(["keep".to_string()]);
        for id in ["old", "keep", "new"] {
            task.cache_thumb(id.into(), color.clone(), &ctx, &HashSet::new());
        }

        task.evict_thumbs(&keep, bytes * 2);
        assert!(!task.thumb_pixels.contains_key("old"), "the oldest off-page entry goes first");
        assert!(task.thumb_pixels.contains_key("keep"));
        assert!(task.thumb_pixels.contains_key("new"));
        assert!(!task.thumbs.contains_key("old"), "its window texture is released too");

        task.evict_thumbs(&keep, bytes);
        assert_eq!(task.thumb_pixels.keys().map(String::as_str).collect::<Vec<_>>(), ["keep"], "the visible page is protected");
        assert_eq!(task.thumb_bytes, bytes, "the accounting matches the retained pixels");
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
    fn a_failed_verification_save_shows_the_error_and_keeps_test_available() {
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        let dir = std::env::temp_dir().join(format!("lc-immich-verify-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        app.session.immich_store = Some(dir.join("immich.json"));
        app.session.execute("immich.servers", &json!({"add": {"name": "Home", "url": "http://photos.lan:2283", "apiKey": "k"}})).unwrap();
        let (url, api_key) = {
            let server = &app.session.immich_servers[0];
            (server.url.clone(), server.api_key.clone())
        };
        // A regular file where the settings folder must be: the save fails before replacing the
        // session's server list, exactly as a read-only settings folder would.
        let blocked = dir.join("blocked");
        std::fs::write(&blocked, b"x").unwrap();
        app.session.immich_store = Some(blocked.join("immich.json"));
        let ctx = egui::Context::default();
        let tests = Arc::new(Mutex::new(HashMap::from([(
            "Home".to_string(),
            SettingsTest { pending: false, ok: true, message: "pong — Immich 1.0".into(), fresh: true, url, api_key },
        )])));
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("immich-settings-tests"), tests.clone()));

        verify_fresh_settings_tests(&mut app, &ctx);

        assert!(!app.session.immich_servers[0].verified, "a failed save must not unlock the server");
        let map = tests.lock().unwrap_or_else(|e| e.into_inner());
        let state = map.get("Home").expect("the test result stays in the row");
        assert!(!state.ok, "the row shows the save failure");
        assert!(!state.fresh, "the failed save is not retried every frame");
        assert!(!state.pending, "Test stays available for a retry");
        assert!(state.message.contains("settings"), "the save error is shown: {}", state.message);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_asset_cell_reports_its_selection_state_to_accesskit() {
        use egui::accesskit::{Role, Toggled};

        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        add_verified_server(&mut app);
        let d = ImmichDialog {
            assets: vec![ImmichAsset { id: "a1".into(), file_name: "IMG_1.JPG".into(), ..Default::default() }],
            checked: vec![false],
            ..Default::default()
        };
        app.ui.dialog = Some(Dialog::Immich { opts: Box::new(d) });
        app.immich_task = Some(test_task(false));
        let mut h = crate::headless::Headless::new(app, [900.0, 700.0], 1.0);
        h.view.ctx.enable_accesskit();
        assert!(h.settle(std::time::Duration::from_secs(5)), "the Immich dialog settles");
        let toggled = |h: &crate::headless::Headless| {
            let tree = h.view.accesskit.as_ref().expect("AccessKit is on");
            let (_, node) = tree
                .nodes
                .iter()
                .find(|(_, n)| n.role() == Role::Button && n.label().is_some_and(|label| label.starts_with("IMG_1.JPG")))
                .expect("the photo cell has an accessible button node");
            node.toggled()
        };
        assert_eq!(toggled(&h), Some(Toggled::False), "the cell starts unselected");

        let r = h.request("ui.clickWidget", json!({"id": "immich:0"}), std::time::Duration::from_secs(10));
        assert_eq!(r["ok"], true, "{r}");
        assert!(h.settle(std::time::Duration::from_secs(5)), "the selection settles");

        assert_eq!(toggled(&h), Some(Toggled::True), "the same cell exposes its selected state");
    }

    #[test]
    fn an_unselected_asset_cell_shows_keyboard_focus() {
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        // The dialog shows its empty state until a server is configured; the grid needs one.
        add_verified_server(&mut app);
        let d = ImmichDialog {
            assets: vec![ImmichAsset { id: "a1".into(), file_name: "IMG_1.JPG".into(), ..Default::default() }],
            checked: vec![false],
            ..Default::default()
        };
        app.ui.dialog = Some(Dialog::Immich { opts: Box::new(d) });
        app.immich_task = Some(test_task(false));
        let mut h = crate::headless::Headless::new(app, [900.0, 700.0], 1.0);
        h.settle(std::time::Duration::from_secs(5));
        let cell = crate::control::widget_rect(&h.app, "immich:0").expect("the cell is on screen");

        h.view.ctx.memory_mut(|m| m.request_focus(egui::Id::unique(("immich-cell", 0usize))));
        h.step();
        h.step();

        let t = Tokens::get(&h.view.ctx);
        let focus = h.view.painted_shapes().into_iter().any(|shape| {
            matches!(shape, egui::epaint::Shape::Rect(r)
                if r.rect == cell && r.stroke.width > 0.0 && r.stroke.color == t.ring_active)
        });
        assert!(focus, "an unselected cell paints a theme-based focus ring distinct from the selection accent");
        assert_ne!(t.ring_active, t.accent, "the focus ring is not the selection colour");
    }

    #[test]
    fn a_headless_screenshot_contains_the_cached_immich_thumbnail() {
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        app.ui.settings.gpu = false;
        // The dialog shows its empty state until a server is configured; the grid needs one.
        add_verified_server(&mut app);
        let d = ImmichDialog {
            assets: vec![ImmichAsset { id: "a1".into(), file_name: "IMG_1.JPG".into(), ..Default::default() }],
            checked: vec![false],
            ..Default::default()
        };
        app.ui.dialog = Some(Dialog::Immich { opts: Box::new(d) });
        let color = Arc::new(egui::ColorImage::new([8, 8], vec![egui::Color32::RED; 64]));
        let mut task = test_task(false);
        task.thumb_pixels.insert("a1".into(), color.clone());
        app.immich_task = Some(task);
        let mut h = crate::headless::Headless::new(app, [900.0, 700.0], 1.0);
        h.settle(std::time::Duration::from_secs(5));
        let tex = h.view.ctx.load_texture("immich-thumb-a1", color.as_ref().clone(), egui::TextureOptions::LINEAR);
        h.app.immich_task.as_mut().unwrap().thumbs.insert("a1".into(), tex);
        h.settle(std::time::Duration::from_secs(5));
        let cell = crate::control::widget_rect(&h.app, "immich:0").expect("the cell is on screen");

        let main = h.view.ctx.clone();
        let shot = h.app.headless_screenshot(&main, true).expect("the capture renders");
        let (x, y) = (cell.center().x.round() as usize, cell.center().y.round() as usize);
        assert!(x < shot.width() && y < shot.height(), "the cell is inside the capture");
        let pixel = shot.pixels[y * shot.width() + x];
        let task = h.app.immich_task.as_ref().expect("the browser task stays open");
        assert!(task.thumb_pixels.contains_key("a1"), "the decoded pixels stay in the bounded CPU cache");
        assert!(task.shadow_thumbs.contains_key("a1"), "the offscreen draw assigned the cached pixels a private texture id");
        assert!(
            pixel.r() > pixel.g().saturating_add(48) && pixel.r() > pixel.b().saturating_add(48),
            "the cell center shows the red thumbnail, not the grid background: {pixel:?}"
        );
    }

    #[test]
    fn a_renderer_texture_id_collision_cannot_replace_a_shadow_thumbnail() {
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        app.ui.settings.gpu = false;
        add_verified_server(&mut app);
        let d = ImmichDialog {
            assets: vec![ImmichAsset { id: "a1".into(), file_name: "IMG_1.JPG".into(), ..Default::default() }],
            checked: vec![false],
            ..Default::default()
        };
        app.ui.dialog = Some(Dialog::Immich { opts: Box::new(d) });
        let red = Arc::new(egui::ColorImage::new([8, 8], vec![egui::Color32::RED; 64]));
        let mut task = test_task(false);
        task.thumb_pixels.insert("a1".into(), red);
        // A cached thumbnail already has a private id when the renderer takes the same one.
        task.shadow_thumbs.insert("a1".into(), egui::TextureId::User(0));
        app.immich_task = Some(task);
        let mut h = crate::headless::Headless::new(app, [900.0, 700.0], 1.0);
        h.settle(std::time::Duration::from_secs(5));
        // Renderer GPU textures use User ids too. Occupy the ids the cached thumbnail could keep
        // or move to: before the fix, the renderer's pixels won the Layered lookup.
        for n in 0..128u64 {
            let blue = egui::ColorImage::new([1, 1], vec![egui::Color32::BLUE]);
            let tex = h.view.ctx.load_texture(format!("renderer-collision-{n}"), blue.clone(), egui::TextureOptions::LINEAR);
            h.app.renderer.textures.insert(
                crate::render::Slot::Import(u32::MAX - n as u32),
                crate::render::Tex {
                    look: None,
                    key: 0,
                    photo: lightcraft_catalog::PhotoId(0),
                    tex,
                    size: [1, 1],
                    histogram: None,
                    ms: 0.0,
                    quick: None,
                    full_res: false,
                    first_pixel: None,
                    pixels: Some(crate::render::RetainedPixels::Shared(Arc::new(blue))),
                    native: Some(egui::TextureId::User(n)),
                    slide_photo: None,
                },
            );
        }
        let main = h.view.ctx.clone();
        let shot = h.app.headless_screenshot(&main, true).expect("the capture renders");
        let cell = crate::control::widget_rect(&h.app, "immich:0").expect("the cell is on screen");
        let (x, y) = (cell.center().x.round() as usize, cell.center().y.round() as usize);
        let pixel = shot.pixels[y * shot.width() + x];
        let renderer_ids: HashSet<_> = h.app.renderer.textures.values().map(|t| t.id()).collect();
        let task = h.app.immich_task.as_ref().expect("the browser task stays open");
        let shadow = *task.shadow_thumbs.get("a1").expect("the offscreen draw kept the thumbnail");
        assert!(!renderer_ids.contains(&shadow), "the cached thumbnail moved off the renderer's ids");
        assert!(
            pixel.r() > pixel.g().saturating_add(48) && pixel.r() > pixel.b().saturating_add(48),
            "the cell center shows the red thumbnail, not the renderer's colliding blue texture: {pixel:?}"
        );
    }

    #[test]
    fn shadow_thumbnail_pixels_do_not_overwrite_renderer_textures() {
        let red = Arc::new(egui::ColorImage::new([1, 1], vec![egui::Color32::RED]));
        let blue = Arc::new(egui::ColorImage::new([1, 1], vec![egui::Color32::BLUE]));
        let mut task = test_task(false);
        task.thumb_pixels.insert("a1".into(), red);
        task.shadow_thumbs.insert("a1".into(), egui::TextureId::User(0));
        let mut textures = HashMap::new();
        textures.insert(egui::TextureId::User(0), crate::softpaint::CpuTexture::linear(blue));

        task.add_shadow_textures(&mut textures);

        assert_eq!(textures[&egui::TextureId::User(0)].image.pixels[0], egui::Color32::BLUE);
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

    /// A real background import whose only download fails, polled to its retained finished job.
    /// The runner's handling of a closed localhost port is not deterministic, so answer with 500.
    fn session_with_finished_failed_import(tag: &str) -> lightcraft_engine::Session {
        use std::io::Write;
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
        let lib = std::env::temp_dir().join(format!("lc-immich-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&lib);
        let mut session = lightcraft_engine::Session::new().with_fs();
        session.open_library(&lib, false).unwrap();
        session.immich_store = Some(lib.join("immich.json"));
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
        session
    }

    #[test]
    fn a_finished_import_error_is_shown_in_the_progress_view() {
        let session = session_with_finished_failed_import("finished-progress");
        let job_id = session.immich_import.as_ref().map(|j| j.id).expect("the finished job keeps its id");
        let mut app = crate::LightcraftApp::new(session, crate::Services::default());
        let d = ImmichDialog { error: Some("the commit failed".into()), ..Default::default() };
        app.ui.dialog = Some(Dialog::Immich { opts: Box::new(d) });
        let mut task = test_task(true);
        // an owned, finished job: its summary (including the error) stays visible
        task.import_job = Some(job_id);
        app.immich_task = Some(task);
        let mut h = crate::headless::Headless::new(app, [900.0, 700.0], 1.0);
        h.settle(std::time::Duration::from_secs(60));
        let widgets = h.request("ui.widgets", json!({"filter": "label:immichProgressError"}), std::time::Duration::from_secs(10));
        assert_eq!(widgets["result"].as_array().map(Vec::len), Some(1), "{widgets}");
    }

    #[test]
    fn a_finished_import_does_not_keep_requesting_repaints() {
        let session = session_with_finished_failed_import("finished-repaint");
        let job_id = session.immich_import.as_ref().map(|j| j.id).expect("the finished job keeps its id");
        let mut app = crate::LightcraftApp::new(session, crate::Services::default());
        let mut task = test_task(true);
        task.import_job = Some(job_id);
        app.immich_task = Some(task);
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

    #[test]
    fn confirm_cannot_start_an_import_from_a_selection_while_a_new_search_is_running() {
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        let store = std::env::temp_dir().join(format!("lc-immich-search-import-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&store);
        app.session.immich_store = Some(store.clone());
        app.session.execute("immich.servers", &json!({"add": {"name": "Home", "url": "http://photos.lan:2283", "apiKey": "k"}})).unwrap();
        let server = app.session.immich_servers[0].clone();
        let mut task = test_task(false);
        task.server_url = server.url.clone();
        task.server_key = server.api_key.clone();
        task.results_server = Some((server.url, server.api_key));
        task.searching = true;
        app.immich_task = Some(task);
        let d = ImmichDialog {
            server: "Home".into(),
            assets: vec![ImmichAsset { id: "old".into(), file_name: "OLD.JPG".into(), ..Default::default() }],
            checked: vec![true],
            ..Default::default()
        };
        app.ui.dialog = Some(Dialog::Immich { opts: Box::new(d.clone()) });

        let err = start_import(&mut app, &d).expect_err("the old selection is not importable during a new search");
        assert!(err.contains("search"), "{err}");
        assert!(app.session.immich_import.is_none(), "confirm did not start an engine job");
        assert_eq!(d.selected_ids(), ["old"], "the old selection is preserved for when the search finishes");
        let _ = std::fs::remove_file(store);
    }
}
