//! Track logs on the Map view (Lightroom Classic's Map ▸ Tracklog): the loaded GPX file's tracks
//! drawn as lines, the Tracklog button and its menu (load, pick the track, its time range, the
//! camera's time zone offset, Auto-Tag the selected photos, fit, clear), and small marks where
//! the selected photos' capture times fall on the track.
//!
//! Opening the Map view on a folder (the Library panel's folder on disk, or a library folder) loads
//! the GPX files in it as the track log ([`folder_check`]), on a worker thread; a folder without one
//! changes nothing, and the same files aren't read twice. Tracklog ▸ Load Tracklogs from the Folder
//! turns it off.
//!
//! The track log lives in the session (`map.trackLog`, [`lightcraft_engine::tracklog`]): parsed,
//! projected and ranked for simplification once when loaded. Here each frame only takes the
//! points kept at the view's zoom ([`lightcraft_map::Level`], rebuilt when the whole zoom changes)
//! and clips them to the view ([`lightcraft_map::Level::screen_lines`], recomputed when the view
//! moves). Segments (logging gaps) are separate lines; a line crossing the antimeridian is cut
//! there and drawn the short way. With a track picked in the menu the others are drawn dimmed.
//!
//! The marks of the selected photos come from the same reading of capture times and the same
//! track the menu's Auto-Tag uses ([`lightcraft_engine::tracklog::positions`]), so a mark is
//! exactly where Auto-Tag would put that photo; they are recomputed when the selection, the catalog or the track changes, for
//! at most [`MAX_TICKS`] selected photos.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use egui::{Pos2, Rect, Stroke, pos2};
use lightcraft_engine::map::track::Level;
use lightcraft_engine::map::{Bounds, Viewport, fit_bounds};
use lightcraft_geom::LatLon;
use lightcraft_geom::Point;
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::state::ViewMode;
use crate::theme::Tokens;
use crate::widgets::register;

/// Selected photos marked on the track, at most.
pub const MAX_TICKS: usize = 5000;
/// Tracks listed in the menu (the rest are picked with `map.trackLog {active}`).
const MAX_LISTED: usize = 40;
/// Room drawn around the view so a line's width never shows its clipped end.
const CLIP_MARGIN: f64 = 8.0;

/// What the map draws of the track log.
#[derive(Default)]
pub struct TrackState {
    /// Each track simplified for one zoom, and what for (track generation, zoom).
    levels: Vec<Level>,
    levels_for: Option<(u64, u8)>,
    /// Each track's lines on screen (canvas coordinates), and what for (generation, zoom, view).
    lines: Vec<Vec<Vec<Point>>>,
    lines_for: Option<(u64, u8, [u64; 5])>,
    /// Fit the track again once the Map view has stored this frame's view: a track picked or fitted
    /// from the Tracklog menu moved the view that the frame's copy then replaces.
    pub fit_pending: bool,
    /// The selected photos' positions on the track, and what for (generation, catalog revision,
    /// selection).
    ticks: Vec<(u64, LatLon)>,
    ticks_for: Option<(u64, u64, u64)>,
    /// Marks drawn last frame (screen points).
    shown_ticks: Vec<(u64, Pos2)>,
    /// Points handed to the painter last frame, the time to simplify (last rebuild) and to clip
    /// (last view change), ms.
    pub drawn_points: usize,
    pub level_ms: f64,
    pub clip_ms: f64,
    /// A track log being read on a worker thread (Load Tracklog…), its file, and what stops it.
    pending: Option<(std::sync::mpsc::Receiver<Result<lightcraft_engine::tracklog::LoadedTrack, String>>, String, Arc<AtomicBool>)>,
    /// Recent Tracklogs' files found gone by the last look, the look running on a worker (a file on a
    /// slow network share must not hold up the menu), and whether the submenu was open last frame.
    recent_gone: Vec<String>,
    recent_check: Option<std::sync::mpsc::Receiver<Vec<String>>>,
    recent_open: bool,
    /// The folder (path, subfolders) the Map view last looked in for GPX files, `Some(None)` when it
    /// showed no folder; `None` outside the Map view, so coming back looks again.
    folder_seen: Option<Option<(String, bool)>>,
    /// A folder's GPX files being read on a worker thread, the folder, and what stops it.
    folder_pending: Option<(std::sync::mpsc::Receiver<FolderRead>, String, Arc<AtomicBool>)>,
}

/// What reading a folder's GPX files on a worker thread found.
enum FolderRead {
    /// No GPX file there, or the same files are loaded already: nothing changes.
    Nothing,
    Loaded(Box<lightcraft_engine::tracklog::LoadedTrack>),
    Failed(String),
}

/// Look in the folder the Library panel shows for GPX files when the Map view opens on it, or when
/// another folder is picked while it is open (unless turned off in the Tracklog menu): see
/// [`load_folder`]. Each folder is looked in once per visit of the Map view.
pub fn folder_check(app: &mut LightcraftApp) {
    if app.ui.view != ViewMode::Map {
        app.map_tracks.folder_seen = None;
        return;
    }
    if !app.ui.map.folder_tracks {
        return;
    }
    let key = lightcraft_engine::tracklog::shown_folder(&app.session);
    if app.map_tracks.folder_seen.as_ref() == Some(&key) {
        return;
    }
    app.map_tracks.folder_seen = Some(key.clone());
    match key {
        Some((dir, subfolders)) => {
            if let Err(e) = load_folder(app, dir, subfolders) {
                log::warn!("{e}");
            }
        }
        // no folder shown now: the one still being read is no longer what the map shows
        None => drop_folder_read(app),
    }
}

/// Read the GPX files in `dir` (and its subfolders when `subfolders`) off the UI thread as one track
/// log, as `map.trackLog {folder}` does; [`poll`] installs it and fits the map to it, says why when
/// none could be read, and does nothing when the folder has no GPX file or the same files are
/// loaded. The activity stack shows "Loading tracklogs" only once GPX files were found.
pub fn load_folder(app: &mut LightcraftApp, dir: String, subfolders: bool) -> Result<Value, String> {
    let loaded = app.session.map.track.as_ref().and_then(|t| t.folder.clone());
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&cancel);
    let (tx, rx) = std::sync::mpsc::channel();
    let read = {
        let dir = dir.clone();
        let activity = app.session.activity.clone();
        move || {
            let found = match lightcraft_engine::tracklog::gpx_files_in(&dir, subfolders) {
                Ok(f) => f,
                Err(e) => return FolderRead::Failed(format!("map.trackLog: can't read the folder {dir}: {e}")),
            };
            if found.is_empty() || loaded.is_some_and(|l| l.same(&dir, subfolders, &found)) || stop.load(Ordering::Relaxed) {
                return FolderRead::Nothing;
            }
            let name = std::path::Path::new(&dir).file_name().map_or_else(|| dir.clone(), |n| n.to_string_lossy().into_owned());
            let _row = activity.start(
                "import",
                &crate::i18n::tr_format!("Loading tracklogs from {name}", name = name),
                lightcraft_engine::activity::Cancel::No,
            );
            match std::panic::catch_unwind(|| lightcraft_engine::tracklog::prepare_folder(&dir, subfolders, found, &stop)) {
                Ok(Ok(t)) => FolderRead::Loaded(Box::new(t)),
                Ok(Err(e)) => FolderRead::Failed(e),
                Err(_) => FolderRead::Failed("map.trackLog: internal error reading the track logs".into()),
            }
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new()
        .name("tracklog-folder".into())
        .spawn(move || {
            let _ = tx.send(read());
        })
        .map_err(|e| format!("map.loadFolderTrackLogs: can't start a thread: {e}"))?;
    #[cfg(target_arch = "wasm32")]
    let _ = tx.send(read());
    if let Some((_, _, old)) = app.map_tracks.folder_pending.replace((rx, dir.clone(), cancel)) {
        old.store(true, Ordering::Relaxed);
    }
    Ok(json!({"loadingFolder": dir}))
}

/// Stop a track log file being read (Load Tracklog…): a log loaded since wins over it.
fn drop_file_read(app: &mut LightcraftApp) {
    if let Some((_, _, old)) = app.map_tracks.pending.take() {
        old.store(true, Ordering::Relaxed);
    }
}

/// Stop a folder's GPX files being read: a track log loaded or cleared since wins over them.
fn drop_folder_read(app: &mut LightcraftApp) {
    if let Some((_, _, old)) = app.map_tracks.folder_pending.take() {
        old.store(true, Ordering::Relaxed);
    }
}

/// A folder's track log read on a worker thread lands: installed and fitted, with a toast saying where
/// it came from (and how many files couldn't be read), or the reason none could be read is shown.
fn poll_folder(app: &mut LightcraftApp, ctx: &egui::Context) {
    let Some((rx, _, _)) = app.map_tracks.folder_pending.as_ref() else { return };
    match rx.try_recv() {
        Ok(read) => {
            app.map_tracks.folder_pending = None;
            match read {
                FolderRead::Nothing => {}
                FolderRead::Loaded(t) => {
                    // the folder's log replaces the log: a file chosen before it, still being read, mustn't overwrite it
                    drop_file_read(app);
                    let skipped = t.folder.as_ref().map_or(0, |f| f.skipped.len());
                    let files = t.folder.as_ref().map_or(0, |f| f.files.len());
                    let name = t.name.clone();
                    lightcraft_engine::tracklog::install(&mut app.session, *t);
                    fit(app);
                    // the log appears without being asked for: the toast (a live region) says where it came from
                    let said = if skipped > 0 {
                        crate::i18n::tr_format!("Loaded tracklogs from {n} GPX files; {m} could not be read", n = files, m = skipped)
                    } else if files == 1 {
                        crate::i18n::tr_format!("Showing the folder's tracklog {name}", name = name)
                    } else {
                        crate::i18n::tr_format!("Showing tracklogs from {n} GPX files in {name}", n = files, name = name)
                    };
                    app.toast(ctx, said);
                }
                FolderRead::Failed(e) => app.toast_error(ctx, e),
            }
            ctx.request_repaint();
        }
        Err(std::sync::mpsc::TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(50)),
        Err(std::sync::mpsc::TryRecvError::Disconnected) => app.map_tracks.folder_pending = None,
    }
}

/// Read and prepare the track log at `path` off the UI thread, with a row on the activity stack
/// ("Loading tracklog") for as long as it takes; [`poll`] installs it (and fits the map to it) or
/// shows why it was refused, and the loaded log stays until then. On the web, where there are no
/// threads, it is read at once.
pub fn load(app: &mut LightcraftApp, path: String) -> Result<Value, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (tx, rx) = std::sync::mpsc::channel();
        let name = std::path::Path::new(&path).file_name().map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
        let guard = app.session.activity.start(
            "import",
            &crate::i18n::tr_format!("Loading tracklog {name}", name = name),
            lightcraft_engine::activity::Cancel::No,
        );
        let file = path.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancel);
        std::thread::Builder::new()
            .name("tracklog-load".into())
            .spawn(move || {
                let _row = guard;
                let r = std::panic::catch_unwind(|| lightcraft_engine::tracklog::prepare_file(&file, &stop))
                    .unwrap_or_else(|_| Err("map.trackLog: internal error reading the track log".into()));
                let _ = tx.send(r);
            })
            .map_err(|e| format!("map.loadTrackLog: can't start a thread: {e}"))?;
        // the load this one replaces stops reading and preparing
        if let Some((_, _, old)) = app.map_tracks.pending.replace((rx, path.clone(), cancel)) {
            old.store(true, Ordering::Relaxed);
        }
        drop_folder_read(app);
        Ok(json!({"loading": path}))
    }
    #[cfg(target_arch = "wasm32")]
    {
        // not remembered: a browser file doesn't survive a reload, so Recent Tracklogs couldn't reopen it
        let t = lightcraft_engine::tracklog::prepare_file(&path, &AtomicBool::new(false))?;
        let r = lightcraft_engine::tracklog::install(&mut app.session, t);
        fit(app);
        Ok(r)
    }
}

/// A track log that loaded goes first in Recent Tracklogs (once; the oldest past the limit drops).
fn remember(app: &mut LightcraftApp, path: String) {
    let recent = &mut app.ui.map.recent_tracks;
    recent.retain(|p| *p != path);
    recent.insert(0, path);
    recent.truncate(crate::state::RECENT_TRACKS);
}

/// Look for Recent Tracklogs' files on a worker, one look at a time; until it answers every file is
/// offered (a pick of one that is gone reports it, as Load Tracklog… does).
fn check_recent(app: &mut LightcraftApp) {
    if app.map_tracks.recent_check.is_some() || cfg!(target_arch = "wasm32") {
        return;
    }
    let paths = app.ui.map.recent_tracks.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let look = move || {
        let _ = tx.send(paths.into_iter().filter(|p| !std::path::Path::new(p).is_file()).collect());
    };
    if std::thread::Builder::new().name("tracklog-recent".into()).spawn(look).is_ok() {
        app.map_tracks.recent_check = Some(rx);
    }
}

/// Recent Tracklogs ▸: the logs loaded last (a file that is gone greyed, its path on hover), then
/// Clear Recent Tracklogs.
fn recent_menu(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    if app.ui.map.recent_tracks.is_empty() {
        return;
    }
    if let Some(rx) = &app.map_tracks.recent_check {
        match rx.try_recv() {
            Ok(gone) => (app.map_tracks.recent_gone, app.map_tracks.recent_check) = (gone, None),
            Err(std::sync::mpsc::TryRecvError::Empty) => ui.ctx().request_repaint_after(std::time::Duration::from_millis(50)),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => app.map_tracks.recent_check = None,
        }
    }
    let gone = &app.map_tracks.recent_gone;
    let mut load = None;
    let mut clear = false;
    let menu = ui.menu_button(crate::i18n::tr("Recent Tracklogs"), |ui| {
        for (i, path) in app.ui.map.recent_tracks.iter().enumerate() {
            let name = std::path::Path::new(path).file_name().map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
            let there = !gone.contains(path);
            // a greyed entry still shows its path (the pinned egui shows no hover text on a disabled widget)
            let b = ui.add_enabled(there, egui::Button::new(name)).on_hover_text(path.as_str()).on_disabled_hover_text(path.as_str());
            register(ui, format!("map:tracklog:recent:{i}"), b.rect);
            if b.clicked() {
                load = Some(path.clone());
            }
        }
        ui.separator();
        let c = ui.button(crate::i18n::tr("Clear Recent Tracklogs"));
        register(ui, "map:tracklog:recentClear", c.rect);
        clear = c.clicked();
    });
    register(ui, "map:tracklog:recent", menu.response.rect);
    // looked for again each time the submenu opens
    let open = menu.inner.is_some();
    if open && !app.map_tracks.recent_open {
        check_recent(app);
    }
    app.map_tracks.recent_open = open;
    if let Some(path) = load {
        if let Err(e) = app.run("map.loadTrackLog", json!({"path": path})) {
            app.toast(ui.ctx(), e);
        }
        ui.close();
    } else if clear {
        app.ui.map.recent_tracks.clear();
        ui.close();
    }
}

/// Take a track log a worker finished reading: install it and fit the map to it, or say why it
/// was refused. Called every frame.
pub fn poll(app: &mut LightcraftApp, ctx: &egui::Context) {
    poll_folder(app, ctx);
    let Some((rx, _, _)) = app.map_tracks.pending.as_ref() else { return };
    match rx.try_recv() {
        Ok(Ok(t)) => {
            if let Some((_, path, _)) = app.map_tracks.pending.take() {
                remember(app, path);
            }
            lightcraft_engine::tracklog::install(&mut app.session, t);
            fit(app);
            ctx.request_repaint();
        }
        Ok(Err(e)) => {
            app.map_tracks.pending = None;
            app.toast_error(ctx, e);
        }
        Err(std::sync::mpsc::TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(50)),
        Err(std::sync::mpsc::TryRecvError::Disconnected) => app.map_tracks.pending = None,
    }
}

/// The zoom whose simplification the view uses: the next whole zoom (finer than needed between).
fn level_zoom(vp: &Viewport) -> u8 {
    let z = vp.zoom.ceil();
    if z.is_finite() { z.clamp(0.0, f64::from(lightcraft_engine::map::MAX_ZOOM)) as u8 } else { 0 }
}

/// Draw the track log on the map (after the tiles and saved locations, under the pins).
pub fn draw(app: &mut LightcraftApp, painter: &egui::Painter, t: &Tokens, canvas: Rect, vp: &Viewport) {
    let generation = app.session.map.track_generation;
    let Some(track) = app.session.map.track.as_ref() else {
        let s = &mut app.map_tracks;
        if s.levels_for.is_some() {
            // the drawing caches only: a log still loading keeps its receiver
            *s = TrackState { fit_pending: s.fit_pending, pending: s.pending.take(), ..Default::default() };
        }
        return;
    };
    let shapes = track.shapes.clone();
    let active = track.active;
    let z = level_zoom(vp);
    let s = &mut app.map_tracks;
    if s.levels_for != Some((generation, z)) {
        let t0 = crate::now_ms();
        s.levels = shapes.iter().map(|sh| sh.level(z)).collect();
        s.levels_for = Some((generation, z));
        s.level_ms = crate::now_ms() - t0;
        s.lines_for = None;
    }
    let key = (generation, z, [vp.center.lat.to_bits(), vp.center.lon.to_bits(), vp.zoom.to_bits(), vp.width.to_bits(), vp.height.to_bits()]);
    if s.lines_for != Some(key) {
        let t0 = crate::now_ms();
        s.lines = s.levels.iter().map(|l| l.screen_lines(vp, CLIP_MARGIN)).collect();
        s.lines_for = Some(key);
        s.clip_ms = crate::now_ms() - t0;
    }
    let at = |p: &Point| pos2(canvas.min.x + p.x as f32, canvas.min.y + p.y as f32);
    let mut drawn = 0;
    // the other tracks first (dimmed when one is picked), the active one on top
    let mut order: Vec<usize> = (0..s.lines.len()).filter(|i| Some(*i) != active).collect();
    order.extend(active.filter(|a| *a < s.lines.len()));
    for i in order {
        let on = active.is_none_or(|a| a == i);
        let (w, color) = if on { (3.0, t.map_track) } else { (2.0, t.map_track.gamma_multiply(0.45)) };
        for line in s.lines.get(i).map(Vec::as_slice).unwrap_or(&[]) {
            let pts: Vec<Pos2> = line.iter().map(at).filter(|p| p.x.is_finite() && p.y.is_finite()).collect();
            drawn += pts.len();
            match pts.as_slice() {
                [] => {}
                [one] => {
                    painter.circle(*one, w + 1.0, color, Stroke::new(1.5, t.map_track_casing));
                }
                _ => {
                    if on {
                        painter.add(egui::Shape::line(pts.clone(), Stroke::new(w + 2.5, t.map_track_casing)));
                    }
                    painter.add(egui::Shape::line(pts, Stroke::new(w, color)));
                }
            }
        }
    }
    s.drawn_points = drawn;
    // the selected photos' places on the track
    refresh_ticks(app);
    let mut shown = Vec::new();
    for (id, pos) in &app.map_tracks.ticks {
        let p = vp.to_screen(*pos);
        let q = pos2(canvas.min.x + p.x as f32, canvas.min.y + p.y as f32);
        if !canvas.expand(4.0).contains(q) {
            continue;
        }
        painter.circle(q, 4.0, t.map_edge_hover, Stroke::new(2.0, t.accent));
        shown.push((*id, q));
    }
    app.map_tracks.shown_ticks = shown;
}

/// Recompute the selected photos' positions on the track when the selection, the catalog or the
/// track changed.
fn refresh_ticks(app: &mut LightcraftApp) {
    let sel = &app.session.selection.ids;
    let hash = sel.iter().fold(sel.len() as u64, |h, id| h.rotate_left(7) ^ id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let key = (app.session.map.track_generation, app.session.catalog.revision, hash);
    if app.map_tracks.ticks_for == Some(key) {
        return;
    }
    app.map_tracks.ticks_for = Some(key);
    app.map_tracks.ticks.clear();
    if sel.is_empty() || sel.len() > MAX_TICKS || app.session.map.track.is_none() {
        return;
    }
    let ids = sel.clone();
    app.map_tracks.ticks = lightcraft_engine::tracklog::positions(&app.session, &ids)
        .into_iter()
        .filter_map(|(id, lat, lon)| Some((id, LatLon::new(lat, lon)?)))
        .collect();
}

/// The box of the active track (all tracks when none is picked).
fn track_bounds(app: &LightcraftApp) -> Option<Bounds> {
    let t = app.session.map.track.as_ref()?;
    match t.active.and_then(|i| t.shapes.get(i)) {
        Some(sh) => sh.bounds(),
        None => {
            let corners: Vec<(f64, f64)> =
                t.shapes.iter().filter_map(|sh| sh.bounds()).flat_map(|b| [(b.south, b.west), (b.north, b.east)]).collect();
            Bounds::of(corners)
        }
    }
}

/// Fit the map to the track (the canvas last drawn, or a typical one before the map was shown).
pub fn fit(app: &mut LightcraftApp) -> bool {
    let Some(b) = track_bounds(app) else { return false };
    let (w, h) = app.ui.map.last_canvas.map_or((1000.0, 700.0), |r| (f64::from(r.width()), f64::from(r.height())));
    let max_zoom = f64::from(app.session.map.effective_source().max_zoom()).min(super::FIT_MAX_ZOOM);
    let v = fit_bounds(&b, w, h, 48.0, max_zoom);
    let m = &mut app.ui.map;
    m.center_lat = v.center.lat;
    m.center_lon = v.center.lon;
    m.zoom = v.zoom.floor().max(1.0);
    m.fitted = true;
    app.map_tracks.fit_pending = false;
    super::apply_view_area(app);
    true
}

/// "2026-05-01T12:00:00" → "2026-05-01 12:00:00".
fn local(v: &Value) -> String {
    v.as_str().unwrap_or("").replacen('T', " ", 1)
}

/// "2 h 05 min", "4 min 10 s".
fn duration(secs: f64) -> String {
    let s = if secs.is_finite() { secs.max(0.0).round() as u64 } else { 0 };
    let (h, m, sec) = (s / 3600, s % 3600 / 60, s % 60);
    if h > 0 {
        format!("{h} h {m:02} min")
    } else if m > 0 {
        format!("{m} min {sec:02} s")
    } else {
        format!("{sec} s")
    }
}

/// The Tracklog button (in the map's bottom toolbar) and its menu.
pub fn button(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let loaded = app.session.map.track.is_some();
    let b = ui.selectable_label(loaded, crate::i18n::tr("Tracklog"));
    register(ui, "map:tracklog", b.rect);
    let hover = match app.session.map.track.as_ref() {
        Some(tr) => {
            let off = tr.offset_minutes.unwrap_or(0);
            let range = tr.span().map(|(a, b)| {
                let (a, b) = (lightcraft_engine::tracklog::iso(a, off), lightcraft_engine::tracklog::iso(b, off));
                format!(" · {} – {}", a.replacen('T', " ", 1), b.replacen('T', " ", 1))
            });
            format!("{}{}", tr.name, range.unwrap_or_default())
        }
        None => crate::i18n::tr("Load a GPS track log (GPX) to show it on the map and tag photos from it").to_string(),
    };
    let b = b.on_hover_text(hover);
    // the menu's contents only while it is open
    let open = egui::Popup::menu(&b)
        .show(|ui| {
            let r = report(app);
            menu(app, ui, &r);
        })
        .is_some();
    // the submenu's check runs again the next time it opens, even with the pointer still over it
    if !open {
        app.map_tracks.recent_open = false;
    }
}

fn report(app: &LightcraftApp) -> Value {
    lightcraft_engine::tracklog::report(app.session.map.track.as_ref(), app.session.map.track_generation)
}

fn item(ui: &mut egui::Ui, id: &str, enabled: bool, text: impl Into<egui::WidgetText>) -> egui::Response {
    let b = ui.add_enabled(enabled, egui::Button::new(text));
    register(ui, format!("map:tracklog:{id}"), b.rect);
    b
}

fn menu(app: &mut LightcraftApp, ui: &mut egui::Ui, r: &Value) {
    let t = Tokens::get(ui.ctx());
    ui.set_min_width(300.0);
    let run = |app: &mut LightcraftApp, ui: &mut egui::Ui, id: &str, p: Value| {
        ui.close();
        match app.run(id, p) {
            Ok(_) => true,
            Err(e) => {
                app.toast(ui.ctx(), e);
                false
            }
        }
    };
    let can_load = app.services.pick_tracklog.is_some() || app.services.picker.is_some();
    if r["loaded"] != true {
        if item(ui, "load", can_load, crate::i18n::tr("Load Tracklog…")).clicked() {
            run(app, ui, "map.loadTrackLog", json!({}));
        }
        recent_menu(app, ui);
        folder_auto(app, ui);
        return;
    }
    let dim = |s: String| egui::RichText::new(s).font(t.font(11.5)).color(t.text_label);
    let head = ui.label(egui::RichText::new(r["name"].as_str().unwrap_or("")).font(t.semibold(12.5)).color(t.text));
    register(ui, "map:tracklog:name", head.rect);
    // the tracks: all, or one (what Auto-Tag uses and the map highlights)
    let tracks = r["tracks"].as_array().cloned().unwrap_or_default();
    let active = r["active"].as_u64();
    if tracks.len() > 1 {
        let all = ui.add(egui::Button::selectable(active.is_none(), crate::i18n::tr_format!("All Tracks ({n})", n = tracks.len())));
        register(ui, "map:tracklog:track:all", all.rect);
        if all.clicked() && active.is_some() && run(app, ui, "map.trackLog", json!({"active": "all"})) {
            app.map_tracks.fit_pending = true;
        }
    }
    let off = r["offset"].as_str().map(str::to_string);
    for tr in tracks.iter().take(MAX_LISTED) {
        let i = tr["index"].as_u64().unwrap_or(0);
        let name =
            tr["name"].as_str().filter(|n| !n.is_empty()).map(str::to_string).unwrap_or_else(|| crate::i18n::tr_format!("Track {n}", n = i + 1));
        let text = format!("{name} · {} {}", tr["points"], crate::i18n::tr("points"));
        let on = active == Some(i) || (tracks.len() == 1 && active.is_none());
        let b = ui.add(egui::Button::selectable(on, text));
        register(ui, format!("map:tracklog:track:{i}"), b.rect);
        if b.clicked() && active != Some(i) && run(app, ui, "map.trackLog", json!({"active": i})) {
            app.map_tracks.fit_pending = true;
        }
    }
    if tracks.len() > MAX_LISTED {
        ui.label(dim(crate::i18n::tr_format!("{n} more tracks", n = tracks.len() - MAX_LISTED)));
    }
    ui.separator();
    // the time range, on the camera's clock (the offset tagging uses)
    let zone = match &off {
        Some(o) => crate::i18n::tr_format!("camera time, UTC{o}", o = o),
        None => crate::i18n::tr("UTC: no time zone offset set").to_string(),
    };
    let info = ui.label(dim(format!(
        "{}  {}\n{}  {}\n{}  {}  ({zone})",
        crate::i18n::tr("Start:"),
        local(&r["startLocal"]),
        crate::i18n::tr("End:"),
        local(&r["endLocal"]),
        crate::i18n::tr("Duration:"),
        duration(r["duration"].as_f64().unwrap_or(0.0)),
    )));
    register(ui, "map:tracklog:info", info.rect);
    let offset_label = match &off {
        Some(o) => crate::i18n::tr_format!("Set Time Zone Offset… (UTC{o})", o = o),
        None => crate::i18n::tr("Set Time Zone Offset…").to_string(),
    };
    if item(ui, "offset", true, offset_label).clicked() {
        run(app, ui, "map.trackLog.setOffset", json!({}));
    }
    ui.separator();
    let n = app.session.targets(&json!({})).unwrap_or_default().len();
    let on_track = app.map_tracks.ticks.len();
    let label =
        if n == 1 { crate::i18n::tr("Auto-Tag Selected Photo").to_string() } else { crate::i18n::tr_format!("Auto-Tag {n} Selected Photos", n = n) };
    let b = item(ui, "autoTag", n > 0, label);
    let b = if n > 0 && n <= MAX_TICKS {
        b.on_hover_text(crate::i18n::tr_format!("{m} of them fall within the track's time range", m = on_track))
    } else {
        b
    };
    if b.clicked() {
        run(app, ui, "map.trackLog.autoTag", json!({}));
    }
    if item(ui, "fit", true, crate::i18n::tr("Fit Map to Tracklog")).clicked() && run(app, ui, "map.trackLog.fit", json!({})) {
        app.map_tracks.fit_pending = true;
    }
    ui.separator();
    if item(ui, "load", can_load, crate::i18n::tr("Load Another Tracklog…")).clicked() {
        run(app, ui, "map.loadTrackLog", json!({}));
    }
    recent_menu(app, ui);
    if item(ui, "clear", true, crate::i18n::tr("Clear Tracklog")).clicked() {
        run(app, ui, "map.trackLog", json!({"clear": true}));
    }
    folder_auto(app, ui);
}

/// Load Tracklogs from the Folder: whether opening the Map view on a folder loads its GPX files.
fn folder_auto(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    ui.separator();
    let mut on = app.ui.map.folder_tracks;
    let b = ui
        .checkbox(&mut on, crate::i18n::tr("Load Tracklogs from the Folder"))
        .on_hover_text(crate::i18n::tr("Opening the map on a folder shows the GPX files in it"));
    register(ui, "map:tracklog:folderAuto", b.rect);
    if b.changed() {
        let _ = app.run("map.trackLog.folderAuto", json!({"on": on}));
    }
}

/// The message after tagging (`photo.autoTagTracklog`'s answer).
pub fn tagged_message(v: &Value) -> String {
    let n = v["tagged"].as_u64().unwrap_or(0);
    let sk = &v["skipped"];
    let mut msg = if n == 1 {
        crate::i18n::tr("Tagged 1 photo from the tracklog").to_string()
    } else {
        crate::i18n::tr_format!("Tagged {n} photos from the tracklog", n = n)
    };
    let outside = sk["outside"].as_u64().unwrap_or(0);
    if outside > 0 {
        msg += &crate::i18n::tr_format!("; {outside} outside its time range", outside = outside);
    }
    let kept = sk["hasGps"].as_u64().unwrap_or(0);
    if kept > 0 {
        msg += &crate::i18n::tr_format!("; {kept} already had a location", kept = kept);
    }
    msg
}

/// The map's track log UI commands (`None`: not one of them).
pub fn command(app: &mut LightcraftApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let ctx = app.tasks.repaint.clone().unwrap_or_default();
    let r = match id {
        "map.trackLog" => {
            // the session's command, then the map fits a newly loaded (or picked) track
            let r = app.session.execute(id, p).map_err(|e| e.to_string());
            // a track log loaded or cleared here replaces any still being read: that one, when it
            // arrives, must not overwrite this (a query or an offset leaves it to come; a null
            // `path` / `gpx` is not given, as the engine reads it)
            let given = |k: &str| p.get(k).is_some_and(|v| !v.is_null());
            // (a folder replaces the log only when it loaded files: one without new ones leaves it)
            let folder_loaded = given("folder") && r.as_ref().is_ok_and(|v| v["unchanged"] == false);
            let replaced = given("path") || given("gpx") || folder_loaded || p.get("clear") == Some(&Value::Bool(true));
            if r.is_ok()
                && replaced
                && let Some((_, _, old)) = app.map_tracks.pending.take()
            {
                old.store(true, Ordering::Relaxed);
            }
            if r.is_ok() && (replaced || given("folder")) {
                drop_folder_read(app);
            }
            // (a null `active` means all tracks: a pick, so it fits too)
            let moved = given("path") || given("gpx") || p.get("active").is_some() || folder_loaded;
            if r.is_ok() && moved && p.get("fit") != Some(&Value::Bool(false)) {
                fit(app);
            }
            r
        }
        "map.loadTrackLog" => {
            let path = match p.get("path").and_then(Value::as_str) {
                Some(x) => Some(x.to_string()),
                None => {
                    let req = crate::pick::PickRequest::file(crate::i18n::tr("Load Tracklog"), crate::i18n::tr("GPS Track Log"), &["gpx"]);
                    match crate::pick::ask(app, id, p, "path", req, |s| s.pick_tracklog.as_mut().map(|f| f())) {
                        crate::pick::Picked::Now(v) => v.into_iter().next(),
                        crate::pick::Picked::Later | crate::pick::Picked::Unavailable | crate::pick::Picked::Failed(_) => None,
                    }
                }
            };
            let Some(path) = path else { return Some(Ok(Value::Null)) };
            load(app, path)
        }
        // {path?, subfolders?} (default: the folder the Library panel shows) — read on a worker thread
        "map.loadFolderTrackLogs" => {
            // the folder given, or the one shown with its own subfolders setting; an explicit `subfolders` wins either way
            let folder = match p.get("path").and_then(Value::as_str) {
                Some(d) => Some((d.to_string(), false)),
                None => lightcraft_engine::tracklog::shown_folder(&app.session),
            };
            match folder {
                Some((dir, shown)) => load_folder(app, dir, p.get("subfolders").and_then(Value::as_bool).unwrap_or(shown)),
                None => Err("map.loadFolderTrackLogs: no folder is shown (pick one in the Library panel, or give `path`)".into()),
            }
        }
        // {on?}: without it, toggles
        "map.trackLog.folderAuto" => {
            let on = p.get("on").and_then(Value::as_bool).unwrap_or(!app.ui.map.folder_tracks);
            app.ui.map.folder_tracks = on;
            // turned on in the Map view: look in the folder shown now
            app.map_tracks.folder_seen = None;
            if !on {
                drop_folder_read(app);
            }
            Ok(json!({"on": on}))
        }
        "map.trackLog.fit" => {
            if fit(app) {
                Ok(super::state(app))
            } else {
                Err("map.trackLog.fit: no track log is loaded".into())
            }
        }
        "map.trackLog.setOffset" => {
            if app.session.map.track.is_none() {
                return Some(Err("map.trackLog.setOffset: no track log is loaded".into()));
            }
            match p.get("offset") {
                Some(o) => app.session.execute("map.trackLog", &json!({"offset": o})).map_err(|e| e.to_string()),
                None => {
                    let cur = app
                        .session
                        .map
                        .track
                        .as_ref()
                        .and_then(|t| t.offset_minutes)
                        .map(lightcraft_engine::tracklog::fmt_offset)
                        .unwrap_or_default();
                    crate::panels::dialogs::prompt(
                        app,
                        "Set Time Zone Offset",
                        "Camera time zone, e.g. -07:00 (empty: UTC)",
                        &cur,
                        "map.trackLog.setOffset",
                        json!({}),
                        "offset",
                    );
                    Ok(Value::Null)
                }
            }
        }
        "map.trackLog.autoTag" => {
            let Some(track) = app.session.map.track.as_ref() else {
                return Some(Err("map.trackLog.autoTag: no track log is loaded (Tracklog → Load Tracklog…)".into()));
            };
            let has_offset = track.offset_minutes.is_some();
            let mut params = p.as_object().cloned().unwrap_or_default();
            match params.remove("offset") {
                // the camera's zone, asked once for the track (kept with it, so the marks follow)
                Some(o) => {
                    if let Err(e) = app.session.execute("map.trackLog", &json!({"offset": o})) {
                        return Some(Err(e.to_string()));
                    }
                }
                None if !has_offset => {
                    crate::panels::dialogs::prompt(
                        app,
                        "Auto-Tag from Tracklog",
                        "Camera time zone, e.g. -07:00 (empty: UTC)",
                        "",
                        "map.trackLog.autoTag",
                        Value::Object(params),
                        "offset",
                    );
                    return Some(Ok(Value::Null));
                }
                None => {}
            }
            params.insert("loaded".into(), json!(true));
            let r = app.run("photo.autoTagTracklog", Value::Object(params));
            if let Ok(v) = &r {
                app.toast(&ctx, tagged_message(v));
            }
            r
        }
        _ => return None,
    };
    Some(r)
}

/// `map.state` → `trackLog`: what is loaded and drawn.
pub fn state(app: &LightcraftApp, s: &mut Value) {
    let mut r = report(app);
    r["loading"] = json!(app.map_tracks.pending.as_ref().map(|(_, p, _)| p.clone()));
    r["loadingFolder"] = json!(app.map_tracks.folder_pending.as_ref().map(|(_, d, _)| d.clone()));
    r["folderAuto"] = json!(app.ui.map.folder_tracks);
    if r["loaded"] == true {
        let tr = &app.map_tracks;
        r["drawn"] = json!({
            "lines": tr.lines.iter().map(|l| l.len()).collect::<Vec<_>>(),
            "points": tr.drawn_points,
            "levelPoints": tr.levels.iter().map(|l| l.points).collect::<Vec<_>>(),
            "zoom": tr.levels_for.map(|(_, z)| z),
            "levelMs": tr.level_ms,
            "clipMs": tr.clip_ms,
        });
        r["ticks"] = json!(tr.shown_ticks.iter().map(|(id, p)| json!({"id": id, "x": p.x, "y": p.y})).collect::<Vec<_>>());
        r["onTrack"] = json!(tr.ticks.len());
    }
    s["trackLog"] = r;
}
