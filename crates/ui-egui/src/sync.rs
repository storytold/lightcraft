//! Synchronize Folder in the app: the folder is scanned on a worker thread (a network share can
//! take minutes; no frame waits for it) while its dialog is open, and the dialog then says what
//! changed and what to do about it. Synchronize runs `folder.synchronize`, which acts on exactly
//! the scan the dialog showed (see `lightcraft_engine::sync`). Pressed while the scan still runs, the scan's worker
//! goes on as the synchronize ([`confirm_early`]): new photos join while the folder is listed. Both the scan and the
//! run show a row in the activity stack (issue #345); its ✕ stops them like the dialog's Cancel. The same two commands from the control channel
//! work that way too ([`ask`]) and are answered when they are done. Opening another library stops each of them.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;

use lightcraft_engine::EngineError;
use lightcraft_engine::activity::{Cancel, TaskGuard};
use lightcraft_engine::cmd::sync as commands;
use lightcraft_engine::sync::{
    EarlySync, FolderChanges, PhotosAsked, SyncBasis, SyncChoice, SyncCommit, SyncInput, SyncJob, SyncMode, SyncProgress, SyncReport, SyncStep,
    scan_or_synchronize, scan_with_mode,
};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::control::{Outcome, failure, success};
use crate::state::{Dialog, SyncCounts};
use crate::theme::Tokens;

type HeldSteps = Arc<std::sync::Mutex<Option<std::sync::mpsc::Sender<SyncStep>>>>;

/// What a scan's row is called.
const LOOKING: &str = "Looking for changes";

/// A running scan of the dialog's folder.
pub struct SyncTask {
    /// The library it scans for ([`lightcraft_engine::Session::library_generation`]).
    library: u64,
    path: String,
    /// What the dialog calls the folder (its row's detail).
    name: String,
    mode: SyncMode,
    progress: Arc<SyncProgress>,
    rx: std::sync::mpsc::Receiver<FolderChanges>,
    /// Where Synchronize has the worker go on as the synchronize, and what the scan's answer rests on.
    early: Arc<EarlySync>,
    basis: SyncBasis,
    /// The worker ended in a panic (logged).
    crashed: Arc<std::sync::atomic::AtomicBool>,
    /// A sender of the run's steps that the worker holds until it has said how it ended ([`confirm_early`]).
    held: HeldSteps,
    /// Its row in the activity stack; ✕ cancels the scan and closes the dialog.
    guard: TaskGuard,
}

/// What a scan's row shows: (done, of how many, detail). While the folder is listed, which comes
/// first and on a network share can take minutes, a bar that moves on its own and how many
/// folders and files were listed (a count stuck at "0 of 64085" looks like a scan that stopped);
/// then the files and photos checked.
pub(crate) fn scan_row(progress: &SyncProgress, name: &str) -> (u64, u64, String) {
    match progress.listing() {
        Some((folders, files)) => (0, 0, format!("{} · {name}", listing_text(folders, files))),
        None => {
            let (done, total) = progress.counts();
            (done as u64, total as u64, name.to_string())
        }
    }
}

fn listing_text(folders: usize, files: usize) -> String {
    crate::i18n::tr_format!("Listing folders — folders: {folders}, files: {files}", folders = folders, files = files)
}

/// Changing modes discards the old results and any choices made against them.
pub(crate) fn set_mode(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    let mode: SyncMode = serde_json::from_value(p["mode"].clone()).map_err(|_| "mode must be fast or full")?;
    if mode != app.ui.settings.sync_mode {
        let old = std::mem::replace(&mut app.ui.settings.sync_mode, mode);
        if let Some(Dialog::SynchronizeFolder { path, name, disk, .. }) = app.ui.dialog.clone()
            && let Err(e) = open(app, &path, &name, disk)
        {
            app.ui.settings.sync_mode = old;
            return Err(e);
        }
    }
    Ok(json!({"mode":mode}))
}

/// Open the dialog for folder `path` (called `name` in it) and start scanning.
pub fn open(app: &mut LightcraftApp, path: &str, name: &str, disk: bool) -> Result<(), String> {
    let input = SyncInput::new(&mut app.session, path, disk).map_err(|e| e.to_string())?;
    cancel(app);
    let mode = app.ui.settings.sync_mode;
    let progress = Arc::new(SyncProgress::default());
    let (tx, rx) = std::sync::mpsc::channel();
    let (basis, early, crashed) = (input.basis(), Arc::new(EarlySync::default()), Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let (p, e, c) = (progress.clone(), early.clone(), crashed.clone());
    let held = HeldSteps::default();
    let h = held.clone();
    let job = move || {
        // (dropped last: a panic drops the order's sender while unwinding, and the run must not look finished before
        // `crashed` says how it ended)
        let _held = h;
        match lightcraft_engine::guard::catch("synchronize", || scan_or_synchronize(input, &p, mode, &e)) {
            Ok(Some(changes)) => {
                let _ = tx.send(changes);
            }
            // (it went on as the synchronize)
            Ok(None) => {}
            Err(_) => {
                c.store(true, Ordering::Relaxed);
                // (an order nobody works on any more ends too)
                e.abandon();
            }
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(job);
    #[cfg(target_arch = "wasm32")]
    job();
    let guard = app.session.activity.start("sync", LOOKING, Cancel::Flag(progress.files.cancel.clone()));
    guard.detail(name);
    let library = app.session.library_generation();
    app.sync = Some(SyncTask { library, path: path.to_string(), name: name.to_string(), mode, progress, rx, early, basis, crashed, held, guard });
    let d = SyncChoice::default();
    app.ui.dialog = Some(Dialog::SynchronizeFolder {
        path: path.to_string(),
        name: name.to_string(),
        disk,
        counts: None,
        import_new: d.import_new,
        relink_moved: d.relink_moved,
        remove_missing: d.remove_missing,
        read_metadata: d.read_metadata,
    });
    Ok(())
}

/// Stop the dialog's running scan and let go of its finished one.
fn cancel(app: &mut LightcraftApp) {
    if let Some(t) = app.sync.take() {
        t.progress.files.cancel.store(true, Ordering::Relaxed);
    }
    app.sync_changes = None;
}

/// Collect a finished scan into the dialog (called every frame). A scan whose dialog was closed
/// is cancelled.
pub fn poll(app: &mut LightcraftApp, ctx: &egui::Context) {
    let open_for = match &app.ui.dialog {
        Some(Dialog::SynchronizeFolder { path, .. }) => Some(path.clone()),
        _ => None,
    };
    let Some(open_for) = open_for else {
        if app.sync.is_some() || app.sync_changes.is_some() {
            cancel(app);
        }
        return;
    };
    let Some(task) = app.sync.as_ref() else { return };
    if task.path != open_for {
        cancel(app);
        return;
    }
    if task.guard.is_cancelled() || task.library != app.session.library_generation() {
        // ✕ on its row: a scan stopped part-way has nothing to show, nor has one of a library that was closed
        cancel(app);
        app.ui.dialog = None;
        return;
    }
    let (done, total, detail) = scan_row(&task.progress, &task.name);
    task.guard.progress(done, total);
    task.guard.detail(&detail);
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
    let changes = match task.rx.try_recv() {
        Ok(c) => c,
        Err(std::sync::mpsc::TryRecvError::Empty) => return,
        Err(_) => {
            app.sync = None;
            app.ui.dialog = None;
            app.toast(ctx, crate::i18n::tr("Scan failed"));
            return;
        }
    };
    app.sync = None;
    if let Some(id) = ctx.memory(|m| m.focused()) {
        let at = ctx.cumulative_pass_nr();
        ctx.data_mut(|d| d.insert_temp(refocus_id(), (id, at)));
    }
    let c = show_changes(app, changes);
    if let Some(Dialog::SynchronizeFolder { counts, .. }) = &mut app.ui.dialog {
        *counts = Some(c);
    }
}

/// The control that had the keyboard's focus when the scan ended, and the pass it ended in ([`keep_focus`]).
fn refocus_id() -> egui::Id {
    egui::Id::unique("sync.refocus")
}

/// The dialog takes the size of the scan's counts with a sizing pass or two, in which every control is disabled and
/// so loses the focus: give it back to the one that had it, unless something else has it by now.
fn keep_focus(ui: &egui::Ui) {
    let Some((id, at)) = ui.data(|d| d.get_temp::<(egui::Id, u64)>(refocus_id())) else { return };
    if ui.ctx().cumulative_pass_nr().saturating_sub(at) > REFOCUS_PASSES {
        ui.data_mut(|d| d.remove::<(egui::Id, u64)>(refocus_id()));
    } else if !ui.is_sizing_pass() && ui.memory(|m| m.focused()).is_none() {
        ui.memory_mut(|m| m.request_focus(id));
        ui.ctx().request_repaint();
    }
}

/// How long [`keep_focus`] looks out for the focus being dropped.
const REFOCUS_PASSES: u64 = 6;

/// Keep what a scan found for the synchronize; what the dialog says of it.
fn show_changes(app: &mut LightcraftApp, changes: FolderChanges) -> SyncCounts {
    let c = SyncCounts {
        mode: changes.mode,
        sidecars: changes.sidecars,
        offline: changes.offline,
        new: changes.new.len(),
        duplicates: changes.duplicates,
        unreadable: changes.unreadable.len(),
        missing: changes.missing.len(),
        changed: changes.changed.len(),
        changed_paths: changes.changed.iter().map(|p| p.path.clone()).collect(),
        metadata: changes.metadata.len(),
        moved: changes.moved.len(),
    };
    app.sync_changes = Some((app.session.library_generation(), changes));
    c
}

/// How far the scan is: the folders and files listed while it lists the folder, else the files
/// and photos checked (done, of how many).
enum ScanStage {
    Listing(usize, usize),
    Checking(usize, usize),
}

fn progress(app: &LightcraftApp) -> Option<ScanStage> {
    app.sync.as_ref().map(|t| match t.progress.listing() {
        Some((folders, files)) => ScanStage::Listing(folders, files),
        None => {
            let (done, total) = t.progress.counts();
            ScanStage::Checking(done, total)
        }
    })
}

/// The dialog's body.
pub fn body(app: &mut LightcraftApp, ui: &mut egui::Ui, dlg: &mut Dialog) {
    let Dialog::SynchronizeFolder { path, name, counts, import_new, relink_moved, remove_missing, read_metadata, .. } = dlg else { return };
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let t = Tokens::get(ui.ctx());
    ui.set_min_width(420.0);
    ui.label(crate::i18n::tr("Bring the library up to date with this folder and the folders inside it:"));
    ui.label(egui::RichText::new(name.as_str()).strong());
    ui.label(egui::RichText::new(path.as_str()).color(t.text_dim));
    ui.add_space(gap.stack);
    let mode = app.ui.settings.sync_mode;
    let modes = [
        craft::ui::contract::Entry::new(SyncMode::Full, crate::i18n::tr("Full").to_string()),
        craft::ui::contract::Entry::new(SyncMode::Fast, crate::i18n::tr("Fast").to_string()),
    ];
    let label = crate::i18n::tr("Scan mode");
    let selected = ui
        .horizontal(|ui| {
            ui.label(label);
            crate::widgets::select(ui, "combo:syncMode", label, mode, &modes, None, None)
        })
        .inner;
    if let Some(next) = selected
        && next != mode
    {
        if let Err(e) = app.run("view.syncMode", json!({"mode":next})) {
            app.toast_error(ui.ctx(), e);
        }
        return;
    }
    if mode == SyncMode::Fast {
        ui.label(crate::i18n::tr("Fast compares names for known photos. Choose Full to check sizes and read sidecar updates."));
    }
    // (a choice is the same widget before and after the scan ends, so it keeps the keyboard's focus)
    let choice = |ui: &mut egui::Ui, on: &mut bool, enabled: bool, text: String, widget: &str| {
        let id = ui.scope_id().with(widget);
        ui.scope_builder(egui::UiBuilder::new().scope_id(id), |ui| {
            let r = ui.add_enabled(enabled, egui::Checkbox::new(on, text));
            crate::widgets::register(ui, widget, r.rect);
        });
    };
    let dim = |ui: &mut egui::Ui, s: &str| ui.label(egui::RichText::new(s).color(t.text_dim));
    let Some(c) = counts.as_ref() else {
        ui.horizontal(|ui| {
            crate::progress::spinner(ui, 14.0);
            match progress(app) {
                Some(ScanStage::Listing(folders, files)) => ui.label(listing_text(folders, files)),
                Some(ScanStage::Checking(done, total)) if total > 0 => ui.label(format!("{} {done} / {total}", crate::i18n::tr("Scanning…"))),
                _ => ui.label(crate::i18n::tr("Scanning…")),
            }
        });
        // (the choices don't wait for the scan: Synchronize takes them as they are, [`confirm_early`])
        for (on, text, widget) in [
            (import_new, "Import new photos", "syncImportNew"),
            (relink_moved, "Relink photos whose file was renamed or moved", "syncRelinkMoved"),
            (remove_missing, "Remove missing photos from the library", "syncRemoveMissing"),
        ] {
            choice(ui, on, true, crate::i18n::tr(text).to_string(), widget);
        }
        if mode == SyncMode::Full {
            choice(ui, read_metadata, true, crate::i18n::tr("Read metadata updates from XMP sidecars").to_string(), "syncReadMetadata");
        }
        ui.add_space(gap.stack);
        dim(
            ui,
            crate::i18n::tr("Synchronize starts at once: new photos are added while the rest of the folder is read. Wait to see what changed first."),
        );
        dim(ui, crate::i18n::tr("Missing photos move to Recently Deleted and can be restored; no file on disk is touched."));
        if mode == SyncMode::Full {
            dim(ui, crate::i18n::tr("Reading a sidecar replaces the photo's rating, labels, metadata and edits with what it says."));
        }
        return;
    };
    keep_focus(ui);
    if c.offline {
        ui.label(crate::i18n::tr("This folder isn't there: it was moved or renamed, or its disk isn't connected."));
        return;
    }
    let count = |text: &str, n: usize| format!("{} ({n})", crate::i18n::tr(text));
    let skipped = |ui: &mut egui::Ui| {
        if c.duplicates > 0 {
            dim(ui, &count("Skipped: files already in the library elsewhere", c.duplicates));
        }
        if c.unreadable > 0 {
            dim(ui, &count("Skipped: files that can't be read", c.unreadable));
        }
    };
    if c.changed > 0 {
        dim(ui, &count("Original files changed on disk: use Reload from Disk to update these photos", c.changed));
        let row = ui.text_style_height(&egui::TextStyle::Body);
        egui::ScrollArea::both().max_height(4.0 * row).show_rows(ui, row, c.changed_paths.len(), |ui, rows| {
            for path in &c.changed_paths[rows] {
                // A literal line break is valid in a Unix filename. Keep the row a single
                // line and expose the original spelling in the tooltip.
                ui.add(egui::Label::new(path.replace(['\r', '\n'], "⏎")).extend()).on_hover_text(path);
            }
        });
    }
    if c.mode == SyncMode::Fast {
        dim(ui, &count("Photos with a listed XMP sidecar", c.sidecars));
    }
    if c.up_to_date() {
        // nothing to choose: the answer takes the choices' place, and the one button closes
        // (`only_shows`)
        if c.mode == SyncMode::Fast {
            ui.label(crate::i18n::tr("No photos to import, relink or remove."));
        } else if c.changed == 0 {
            ui.label(crate::i18n::tr("The library is up to date with this folder."));
        }
        skipped(ui);
        return;
    }
    choice(ui, import_new, c.new > 0, count("Import new photos", c.new), "syncImportNew");
    choice(ui, relink_moved, c.moved > 0, count("Relink photos whose file was renamed or moved", c.moved), "syncRelinkMoved");
    choice(ui, remove_missing, c.missing > 0, count("Remove missing photos from the library", c.missing), "syncRemoveMissing");
    if c.mode == SyncMode::Full {
        choice(ui, read_metadata, c.metadata > 0, count("Read metadata updates from XMP sidecars", c.metadata), "syncReadMetadata");
    }
    ui.add_space(gap.stack);
    if c.missing > 0 {
        dim(ui, crate::i18n::tr("Missing photos move to Recently Deleted and can be restored; no file on disk is touched."));
    }
    if c.metadata > 0 {
        dim(ui, crate::i18n::tr("Reading a sidecar replaces the photo's rating, labels, metadata and edits with what it says."));
    }
    skipped(ui);
}

/// Synchronize with the dialog's choices: the scan the dialog showed is handed to a worker
/// thread at once ([`SyncRun`]); nothing is read from disk on the UI thread. A scan that went
/// stale (the folder's photos changed meanwhile) is refused and made again, keeping the choices.
/// A folder that is up to date has nothing to hand over: confirming it only closes the dialog.
pub fn confirm(app: &mut LightcraftApp, dlg: &Dialog) -> Result<Value, String> {
    let Dialog::SynchronizeFolder { path, name, disk, counts, import_new, relink_moved, remove_missing, read_metadata, .. } = dlg else {
        return Err("no folder to synchronize".into());
    };
    let choice = SyncChoice { import_new: *import_new, relink_moved: *relink_moved, remove_missing: *remove_missing, read_metadata: *read_metadata };
    let found;
    let counts = match counts {
        Some(counts) => counts,
        None => match confirm_early(app, path, name, *disk, choice)? {
            Early::Started => return Ok(json!({"started": true})),
            Early::Scanned(counts) => {
                found = counts;
                &found
            }
        },
    };
    // (before the busy checks: nothing is imported or written, so a running import or
    // synchronize can't clash with it, and the dialog closes either way. Like every result the
    // dialog shows, it is the scan's: a file added since is found by the next Synchronize)
    if counts.up_to_date() {
        if counts.mode == SyncMode::Fast {
            return Ok(json!({"mode":"fast","namesUnchanged":true,"sidecars":counts.sidecars}));
        }
        return Ok(json!({"upToDate": true}));
    }
    can_run(app)?;
    let library = app.session.library_generation();
    let shown = app.sync_changes.take().filter(|(of, _)| *of == library);
    let started = match shown.and_then(|(_, changes)| still_current(app, path, changes)) {
        Some(changes) => start_run(app, name, changes, choice),
        None => Err(format!("{path} changed since it was scanned: scan again")),
    };
    if let Err(e) = started {
        scan_again(app, path, name, *disk, choice);
        return Err(e);
    }
    Ok(json!({"started": true}))
}

/// Look again, in the background, keeping what was ticked.
fn scan_again(app: &mut LightcraftApp, path: &str, name: &str, disk: bool, choice: SyncChoice) {
    if open(app, path, name, disk).is_ok()
        && let Some(Dialog::SynchronizeFolder { import_new, relink_moved, remove_missing, read_metadata, .. }) = &mut app.ui.dialog
    {
        (*import_new, *relink_moved, *remove_missing, *read_metadata) =
            (choice.import_new, choice.relink_moved, choice.remove_missing, choice.read_metadata);
    }
}

/// What became of Synchronize pressed while the folder is scanned.
enum Early {
    Started,
    /// The scan had just ended, with this.
    Scanned(SyncCounts),
}

/// Synchronize while the scan still runs: its worker goes on as the synchronize, so nothing is listed or read twice.
fn confirm_early(app: &mut LightcraftApp, path: &str, name: &str, disk: bool, choice: SyncChoice) -> Result<Early, String> {
    let library = app.session.library_generation();
    let scan = app.sync.as_ref().filter(|t| t.path == path && t.library == library && !t.guard.is_cancelled());
    let Some((basis, mode)) = scan.map(|t| (t.basis.clone(), t.mode)) else {
        return Err("the folder is not being scanned any more".into());
    };
    can_run(app)?;
    let (work, commit) = match SyncJob::start_early(&mut app.session, path, basis, mode, choice) {
        Ok(halves) => halves,
        Err(e) => {
            scan_again(app, path, name, disk, choice);
            return Err(e.to_string());
        }
    };
    let Some(SyncTask { progress, rx, early, crashed, held, .. }) = app.sync.take() else {
        return Err("the folder is not being scanned any more".into());
    };
    let (tx, steps) = std::sync::mpsc::channel();
    *held.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tx.clone());
    drop(held);
    if !early.order(work, Box::new(move |step| tx.send(step).is_ok())) {
        let Ok(changes) = rx.recv() else {
            // (the worker failed since the last frame: look again, as the dialog stays open with the choices)
            scan_again(app, path, name, disk, choice);
            return Err(crate::i18n::tr("Scan failed").to_string());
        };
        return Ok(Early::Scanned(show_changes(app, changes)));
    }
    let guard = app.session.activity.start("sync", "Synchronizing folder", Cancel::Flag(progress.files.cancel.clone()));
    guard.detail(name);
    app.sync_run = Some(SyncRun {
        library,
        name: name.to_string(),
        progress,
        crashed,
        rx: steps,
        commit: Some(commit),
        stopping: false,
        listed_here: true,
        not_saved: Vec::new(),
        failed: Vec::new(),
        guard,
        asked: None,
    });
    Ok(Early::Started)
}

/// `changes` if they are of folder `path` and still current ([`lightcraft_engine::Session::take_folder_changes`]). The
/// scan an agent was shown stays as it is.
fn still_current(app: &mut LightcraftApp, path: &str, changes: FolderChanges) -> Option<FolderChanges> {
    let agents = app.session.folder_changes.replace(changes);
    let current = app.session.take_folder_changes(path);
    app.session.folder_changes = agents;
    current
}

/// Whether a synchronize can start now; else why not.
fn can_run(app: &LightcraftApp) -> Result<(), String> {
    if app.sync_run.is_some() {
        return Err(crate::i18n::tr("A folder is already being synchronized").to_string());
    }
    // (an import readies its files against the library as it was: both could add the same file)
    if crate::import::importing(app) || crate::lightroom_import::is_importing(app) {
        return Err(crate::i18n::tr("Wait for the import to finish").to_string());
    }
    // (a Photo Server import readies and commits its files the same way)
    crate::import::busy_photo_server(app)?;
    Ok(())
}

/// Hand `changes` to a worker thread, whose steps [`poll_run`] commits.
fn start_run(app: &mut LightcraftApp, name: &str, changes: FolderChanges, choice: SyncChoice) -> Result<(), String> {
    let (work, commit) = SyncJob::start(&mut app.session, changes, choice).map_err(|e| e.to_string())?;
    let progress = Arc::new(SyncProgress::default());
    let crashed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    let (p, c) = (progress.clone(), crashed.clone());
    let job = move || {
        // (a panic in the work ends it; what was handed over is still committed, and the end
        // says it failed)
        if lightcraft_engine::guard::catch("synchronize", || work.run(&p, |step| tx.send(step).is_ok())).is_err() {
            c.store(true, Ordering::Relaxed);
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(job);
    #[cfg(target_arch = "wasm32")]
    job();
    let guard = app.session.activity.start("sync", "Synchronizing folder", Cancel::Flag(progress.files.cancel.clone()));
    guard.detail(name);
    app.sync_run = Some(SyncRun {
        library: app.session.library_generation(),
        name: name.to_string(),
        progress,
        crashed,
        rx,
        commit: Some(commit),
        stopping: false,
        listed_here: false,
        not_saved: Vec::new(),
        failed: Vec::new(),
        guard,
        asked: None,
    });
    Ok(())
}

/// `folder.scanChanges` or `folder.synchronize` (`id`) from the control channel: the folder is scanned, and what a
/// synchronize brings in is read, on worker threads, while the window goes on (issue #6688). `reply` gets the
/// command's answer when it is done.
pub(crate) fn ask(app: &mut LightcraftApp, id: &'static str, p: &Value, reply: Sender<Value>) -> Outcome {
    let started = match app.session.check_interaction_param(id, p) {
        Err(e) => Err(e.to_string()),
        Ok(()) if id == "folder.synchronize" => ask_synchronize(app, id, p, reply),
        Ok(()) => ask_scan(app, id, p, reply),
    };
    match started {
        Ok(()) => Outcome::Later,
        Err(e) => Outcome::Done(failure(e)),
    }
}

fn ask_scan(app: &mut LightcraftApp, id: &'static str, p: &Value, reply: Sender<Value>) -> Result<(), String> {
    let (input, mode) = commands::plan_scan(&mut app.session, p).map_err(|e| e.to_string())?;
    scan_for(app, input, mode, move |app, scanned| {
        let kept = scanned.map_err(|e| format!("{id}: {e}")).and_then(|c| commands::keep(&mut app.session, c).map_err(|e| e.to_string()));
        // (a caller that gave up has no one to send to; the scan is kept for its next request)
        let _ = reply.send(kept.map_or_else(failure, success));
    })
}

fn ask_synchronize(app: &mut LightcraftApp, id: &'static str, p: &Value, reply: Sender<Value>) -> Result<(), String> {
    can_run(app).map_err(|e| format!("{id}: {e}"))?;
    let mut params = p.clone();
    if let Some(o) = params.as_object_mut() {
        // (checked; a replay of the journal would find it ended)
        o.remove("interaction");
    }
    let (changes, choice) = commands::plan(&mut app.session, &params).map_err(|e| e.to_string())?;
    let asked = Asked { params, reply };
    match changes {
        commands::Changes::Known(changes) => {
            let name = changes.path.clone();
            start_run(app, &name, changes, choice).map_err(|e| format!("{id}: {e}"))?;
            answer_when_done(app, asked);
            Ok(())
        }
        commands::Changes::Scan(input, mode) => scan_and_run(app, id, asked, (input, mode), choice, None),
    }
}

/// Do what was `asked` once the folder is scanned. The window goes on until then: if a photo of the folder changes
/// meanwhile, what the scan found is out of date, and the folder is scanned once more. `before`: its photos when the
/// first scan began, for the second one.
fn scan_and_run(
    app: &mut LightcraftApp,
    id: &'static str,
    asked: Asked,
    (input, mode): (SyncInput, SyncMode),
    choice: SyncChoice,
    before: Option<PhotosAsked>,
) -> Result<(), String> {
    scan_for(app, input, mode, move |app, scanned| {
        let reply = asked.reply.clone();
        let named = |e: String| format!("{id}: {e}");
        let started = scanned.and_then(|changes| changes.there().map_err(|e| e.to_string())).map_err(named).and_then(|changes| {
            let path = changes.path.clone();
            can_run(app).map_err(named)?;
            let again = before.is_none();
            let photos = before.unwrap_or_else(|| changes.photos());
            // (nobody was shown this scan: the last one someone was shown stays)
            match still_current(app, &path, changes) {
                Some(changes) => {
                    start_run(app, &path, changes.asked_with(photos), choice).map_err(named)?;
                    answer_when_done(app, asked);
                    Ok(())
                }
                None if again => {
                    let own = commands::plan_own_scan(&mut app.session, &asked.params).map_err(|e| e.to_string())?;
                    scan_and_run(app, id, asked, own, choice, Some(photos))
                }
                None => Err(named(format!("{path} changed each time it was scanned: try again"))),
            }
        });
        if let Err(e) = started {
            let _ = reply.send(failure(e));
        }
    })
}

/// A `folder.synchronize` from the control channel.
pub(crate) struct Asked {
    /// What it was called with, for the command journal.
    pub params: Value,
    /// Gets its answer.
    pub reply: Sender<Value>,
}

/// The run just started answers `asked` when it is over.
pub(crate) fn answer_when_done(app: &mut LightcraftApp, asked: Asked) {
    if let Some(run) = app.sync_run.as_mut() {
        run.asked = Some(asked);
    }
}

/// How many scans the control channel's requests can have at work at once. A caller stops waiting after a minute, but
/// its scan goes on: without a limit, asking again and again would pile up scans of a slow disk.
const MAX_SCANS: usize = 4;

/// Whether a scan of the open library for a control channel's request is at work. Auto Import waits for it, as for the
/// dialog's: an import started meanwhile would have the synchronize refused once the folder is scanned. (One of a
/// library that was closed is only waiting to end, which on a dead share can take long.)
pub(crate) fn scanning_for_request(app: &LightcraftApp) -> bool {
    app.tasks.is_running_for(LOOKING, app.session.library_generation())
}

/// Scan on a worker thread under a row in the activity stack; `end` gets the changes, or why there are none. Opening
/// another library stops it.
fn scan_for(
    app: &mut LightcraftApp,
    input: SyncInput,
    mode: SyncMode,
    end: impl FnOnce(&mut LightcraftApp, Result<FolderChanges, String>) + Send + 'static,
) -> Result<(), String> {
    if app.tasks.count(LOOKING) >= MAX_SCANS {
        return Err(format!("{MAX_SCANS} folders are being scanned already: wait for one to end"));
    }
    let library = app.session.library_generation();
    let progress = Arc::new(SyncProgress::default());
    let cancel = progress.files.cancel.clone();
    let (stopped, closed) = (cancel.clone(), cancel.clone());
    let (counted, name) = (progress.clone(), input.folder().to_string());
    let work = move |_| lightcraft_engine::guard::catch("sync", || scan_with_mode(input, &progress, mode));
    let done = move |app: &mut LightcraftApp, _: &egui::Context, scanned: Result<FolderChanges, String>| {
        let scanned = if app.session.library_generation() != library {
            Err("another library was opened before the scan ended".to_string())
        } else if stopped.load(Ordering::Relaxed) {
            Err("the scan was stopped".to_string())
        } else {
            scanned
        };
        end(app, scanned);
    };
    crate::tasks::spawn_tracked(app, LOOKING, "sync", cancel, work, done)?;
    crate::tasks::follow(app, library, move |row, open| {
        if open != library {
            // (the answer still says why: the library is looked at before the flag)
            closed.store(true, Ordering::Relaxed);
        }
        let (done, total, detail) = scan_row(&counted, &name);
        row.progress(done, total);
        row.detail(&detail);
    });
    Ok(())
}

/// A synchronize at work: the file-system half on a worker thread, its steps committed here
/// between frames ([`poll_run`]).
pub struct SyncRun {
    /// The library it synchronizes ([`lightcraft_engine::Session::library_generation`]).
    library: u64,
    name: String,
    progress: Arc<SyncProgress>,
    /// The work ended in a panic (logged).
    crashed: Arc<std::sync::atomic::AtomicBool>,
    rx: std::sync::mpsc::Receiver<SyncStep>,
    /// Steps that went into the catalog but could not be saved (a full disk…), and why. A later save makes up for them.
    not_saved: Vec<String>,
    /// Steps that ended in an error of their own (a caught panic), which no later save puts right.
    failed: Vec<String>,
    commit: Option<SyncCommit>,
    /// Cancel was pressed: nothing new is started; what was readied is still committed. Whether
    /// that left work undone is decided when the worker ends (a Cancel after the last piece was
    /// handed over stops nothing).
    stopping: bool,
    /// The folder was still being listed when it began: its row says how far that is.
    listed_here: bool,
    /// Its row in the activity stack (its ✕ is Cancel).
    guard: TaskGuard,
    /// The control channel's request it answers at the end, in place of the toast that says it went well.
    asked: Option<Asked>,
}

impl SyncRun {
    /// (done, of how many) — for a progress row.
    pub fn counts(&self) -> (usize, usize) {
        self.progress.counts()
    }
    /// Whether it synchronizes the library `library`; one that was closed gets nothing more from it.
    pub(crate) fn is_of(&self, library: u64) -> bool {
        self.library == library
    }
    /// Stop after the piece in progress.
    pub fn cancel(&mut self) {
        self.stopping = true;
        self.progress.files.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for SyncRun {
    /// A dropped run (the app closing) stops its worker at the next piece.
    fn drop(&mut self) {
        self.progress.files.cancel.store(true, Ordering::Relaxed);
    }
}

/// Tests: whether the dialog's scan worker is over, with or without a frame having looked at what it did.
#[cfg(test)]
pub(crate) fn scan_worker_ended(app: &LightcraftApp) -> bool {
    app.sync.as_ref().is_some_and(|t| Arc::strong_count(&t.held) == 1)
}

/// Tests: a synchronize that stays running while the returned sender lives, so a drop that is
/// released when another barrier goes meets a running Synchronize Folder deterministically
/// (without waiting for a real folder's walk). The caller clears `sync_run` when done.
#[cfg(test)]
pub(crate) fn stall_run(app: &mut LightcraftApp, name: &str) -> Box<dyn std::any::Any> {
    let progress = Arc::new(SyncProgress::default());
    let (tx, rx) = std::sync::mpsc::channel();
    let guard = app.session.activity.start("sync", "Synchronizing folder", Cancel::Flag(progress.files.cancel.clone()));
    guard.detail(name);
    app.sync_run = Some(SyncRun {
        library: app.session.library_generation(),
        name: name.to_string(),
        progress,
        crashed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        rx,
        commit: None,
        stopping: false,
        listed_here: false,
        not_saved: Vec::new(),
        failed: Vec::new(),
        guard,
        asked: None,
    });
    Box::new(tx)
}

/// Tests: a synchronize whose worker is over once the returned sender is dropped, having done
/// `done` of `total` pieces of work (what [`SyncRun::counts`] says): the end of a run, without a
/// real folder to race against. It has nothing to commit; the caller cancels it (or not) before
/// the drop.
#[cfg(test)]
pub(crate) fn ending_run(app: &mut LightcraftApp, name: &str, (done, total): (usize, usize)) -> std::sync::mpsc::Sender<SyncStep> {
    let progress = Arc::new(SyncProgress::default());
    progress.to_check.store(total, Ordering::Relaxed);
    progress.checked.store(done, Ordering::Relaxed);
    let (tx, rx) = std::sync::mpsc::channel();
    let guard = app.session.activity.start("sync", "Synchronizing folder", Cancel::Flag(progress.files.cancel.clone()));
    guard.detail(name);
    let (_, commit) = SyncJob::start(&mut app.session, FolderChanges::default(), SyncChoice::default()).expect("nothing to ready");
    app.sync_run = Some(SyncRun {
        library: app.session.library_generation(),
        name: name.to_string(),
        progress,
        crashed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        rx,
        commit: Some(commit),
        stopping: false,
        listed_here: false,
        not_saved: Vec::new(),
        failed: Vec::new(),
        guard,
        asked: None,
    });
    tx
}

/// Tests: a step of the run at work ended in `e`, as when its commit panicked.
#[cfg(test)]
pub(crate) fn step_ended_in(app: &mut LightcraftApp, e: &EngineError) {
    let run = app.sync_run.as_mut().expect("a run is at work");
    note_error(e, &mut run.failed, &mut run.not_saved);
}

/// What the control channel's request is told of a run that is over: `r`, as an error unless all of it was done.
fn run_answer(r: &SyncReport, crashed: bool, stopped: bool, failed: &[String], not_saved: &[String]) -> Value {
    let mut done = commands::answer(r);
    if r.kept_own_profile > 0 {
        done["keptOwnProfile"] = json!(r.kept_own_profile);
    }
    let ended = [
        (crashed, "stopped by an error (see the log)"),
        (r.library_changed, "another library was opened before the end"),
        (r.offline, "the folder is not there any more"),
        (stopped, "stopped"),
    ];
    let mut why: Vec<String> = ended.into_iter().find(|(so, _)| *so).map(|(_, why)| why.to_string()).into_iter().collect();
    why.extend(failed.first().map(|e| format!("failed: {e}")));
    why.extend(not_saved.first().map(|e| format!("not saved: {e}")));
    if why.is_empty() {
        return success(done);
    }
    failure(format!("folder.synchronize: {}; done until then: {done}", why.join("; ")))
}

/// Keep a step's error with those a later save makes up for, or with those it doesn't.
fn note_error(e: &EngineError, failed: &mut Vec<String>, not_saved: &mut Vec<String>) {
    let list = if matches!(e, EngineError::NotSaved(_)) { not_saved } else { failed };
    list.push(e.to_string());
}

/// Commit what the worker readied (called every frame); when it is done, one undo step and a
/// word on what happened.
pub fn poll_run(app: &mut LightcraftApp, ctx: &egui::Context) {
    // While Move Files to Trash is at work, what the worker readied waits and goes in afterwards: a
    // step may restore a photo whose file is leaving.
    let trashing = app.trash_run.is_some();
    let Some(run) = app.sync_run.as_mut() else { return };
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
    if run.guard.is_cancelled() {
        run.stopping = true;
    }
    // another library was opened: nothing more of the old one's folder is read (what is handed over is dropped), and
    // the run is over now, not when a read in progress returns (on a dead share, long after)
    let closed = !run.is_of(app.session.library_generation());
    if closed {
        run.cancel();
    }
    // (one ordered during the scan says what was listed, as the scan did, until the listing is over)
    if run.listed_here {
        let (done, total, detail) = scan_row(&run.progress, &run.name);
        run.guard.progress(done, total);
        run.guard.detail(&detail);
    } else {
        let (done, total) = run.counts();
        run.guard.progress(done as u64, total as u64);
    }
    if trashing && !closed {
        return;
    }
    let mut steps = Vec::new();
    let finished = loop {
        match run.rx.try_recv() {
            Ok(step) => steps.push(step),
            Err(std::sync::mpsc::TryRecvError::Empty) => break false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => break true,
        }
    };
    let Some(mut commit) = run.commit.take() else { return };
    let committed = !steps.is_empty();
    let (mut failed, mut not_saved) = (Vec::new(), Vec::new());
    for step in steps {
        // (a step that went in but couldn't be saved — a full disk — is said at the end)
        if let Err(e) = app.session.execute_fn("folder.synchronize", |s| {
            commit.apply(s, step);
            Ok(Value::Null)
        }) {
            note_error(&e, &mut failed, &mut not_saved);
        }
    }
    // a sidecar can take a mask away, whose id the next new mask gets: whether O hid its overlay goes with it, as
    // after every command (`LightcraftApp::after_command`)
    if committed && !app.ui.mask_overlay_hidden.is_empty() {
        crate::panels::masking::forget_missing_overlays(app);
    }
    let Some(run) = app.sync_run.as_mut() else { return };
    run.failed.extend(failed);
    run.not_saved.extend(not_saved);
    if !finished && !closed {
        run.commit = Some(commit);
        return;
    }
    // The worker is over, so its counts are final. A Cancel that came after the last piece was
    // handed over left nothing undone: that run finished.
    let counts = run.counts();
    let undone = counts.0 < counts.1;
    let (name, stopped, crashed) = (run.name.clone(), run.stopping && undone, run.crashed.load(Ordering::Relaxed));
    let (mut failed, mut not_saved) = (std::mem::take(&mut run.failed), std::mem::take(&mut run.not_saved));
    let asked = run.asked.take();
    app.sync_run = None;
    let mut report = None;
    if let Err(e) = app.session.execute_fn("folder.synchronize", |s| {
        report = Some(commit.finish(s));
        Ok(Value::Null)
    }) {
        note_error(&e, &mut failed, &mut not_saved);
    }
    let r = report.unwrap_or_default();
    for (path, e) in &r.failed {
        log::warn!("synchronize {name}: {path}: {e}");
    }
    for e in &failed {
        log::warn!("synchronize {name}: failed: {e}");
    }
    for e in &not_saved {
        log::warn!("synchronize {name}: not saved: {e}");
    }
    crate::import::log_warnings(&r.warnings);
    // (an answer is given once, and the log's own thread may still be writing what is saved again: it keeps the failure)
    let answered = asked.is_some();
    if let Some(asked) = asked {
        let answer = run_answer(&r, crashed, stopped, &failed, &not_saved);
        if answer["ok"] == true || r.imported + r.relinked + r.removed + r.read > 0 {
            app.session.record_call("folder.synchronize", asked.params);
        }
        let _ = asked.reply.send(answer);
    }
    // What failed to save on the way is saved by now when nothing is left unsaved (the drive came back while the run
    // went on): said at the end, it would tell of a library that is not as it is. A save that fails still is said here
    // too: this message takes the place of the window's own notice of it. Only the catalog's unsaved changes count for
    // that: a settings file (prefs.json, presets.json, locations.json) that can't be written is told once by the window's
    // notice, and the run saved its photos all the same. (Another library opened since answers for nothing of the
    // old one's.)
    if !closed && !r.library_changed {
        match (app.session.unsaved(), app.session.unsaved_catalog()) {
            (None, _) => not_saved.clear(),
            (Some(_), Some((_, e))) if not_saved.is_empty() && !answered => not_saved.push(EngineError::NotSaved(e.to_string()).to_string()),
            _ => {}
        }
    }
    // (the person at the window is told of an agent's run too when something went wrong)
    if answered && !crashed && failed.is_empty() && not_saved.is_empty() {
        return;
    }
    let mut parts: Vec<String> =
        [("Imported", r.imported), ("Relinked", r.relinked), ("Removed", r.removed), ("Metadata read", r.read), ("Failed", r.failed.len())]
            .into_iter()
            .filter(|(_, n)| *n > 0)
            .map(|(what, n)| format!("{} {n}", crate::i18n::tr(what)))
            .collect();
    // how it ended comes first: never "up to date" for a run that was stopped or failed
    if crashed {
        parts.insert(0, crate::i18n::tr("Stopped by an error (see the log)").to_string());
    } else if stopped || r.library_changed {
        parts.insert(0, crate::i18n::tr("Stopped").to_string());
    }
    if r.offline {
        parts.push(crate::i18n::tr("This folder isn't there: it was moved or renamed, or its disk isn't connected.").to_string());
    }
    // (said after a save that works again too: no save puts it right)
    if let Some(e) = failed.first() {
        parts.push(format!("{}: {e}", crate::i18n::tr("Failed")));
    }
    // what the notice says without the failed save, which the window's own notice of it tells too
    let told = parts.clone();
    if let Some(e) = not_saved.first() {
        parts.push(format!("{}: {e}", crate::i18n::tr("Not saved")));
    }
    let say = |parts: &[String]| {
        let mut text = if parts.is_empty() { crate::i18n::tr("The library is up to date with this folder.").to_string() } else { parts.join(" · ") };
        // what the sidecars held that the photos didn't get, as after an import
        if !r.warnings.is_empty() {
            text.push_str("\n\n");
            text.push_str(&crate::import::xmp_warnings_text(&r.warnings));
        }
        format!("{name}: {text}")
    };
    let shown = say(&parts);
    if failed.is_empty() && not_saved.is_empty() && !crashed && r.warnings.is_empty() {
        app.toast(ctx, shown.clone());
    } else {
        app.toast_for(ctx, shown.clone(), 12.0);
    }
    // Told with the rest here: the app's own notice of the failing save (`LightcraftApp::save_status`, later in this
    // frame) would replace this one, with the warnings, and so would its "Library saved" when the save is retried.
    // (A batch of an earlier frame may have failed already, the save working again since: that notice was seen, and
    // its recovery then puts the message without "Not saved" in its place.)
    if !not_saved.is_empty() {
        app.ui.unsaved_seen |= app.session.unsaved().is_some();
    }
    // (kept also when all is saved so far: the log's own thread may say only on a later frame that it couldn't write, and
    // that notice then goes with this message, not in its place)
    app.ui.toast_once_saved = (!told.is_empty() || !r.warnings.is_empty()).then(|| (shown, say(&told)));
}
