use super::task::ImportTask;
use super::{ImportDialog, LightcraftApp, Ordering, ScanInput, ScanOutput, ScanProgress, Value, json, scan_or_import};
use crate::state::Dialog;
use lightcraft_engine::import::EarlyImport;

/// A folder scan running on a worker thread (a network share can take minutes to read; the
/// window must keep answering meanwhile).
pub struct ScanTask {
    progress: std::sync::Arc<ScanProgress>,
    rx: std::sync::mpsc::Receiver<ScanEnd>,
    /// Open the review with "copy into the library" checked (a camera / card).
    pub copy: bool,
    /// …and Move checked too (a camera's staged photos: each leaves the staging folder once it is
    /// in the library).
    pub move_files: bool,
    /// Open the review with this album chosen (an album's context menu ▸ Import…).
    pub album: Option<u64>,
    /// Browsing a folder (Local): the photos are read in place instead of opening the review.
    pub(super) browse: bool,
    /// Its dialog is open ([`Dialog::ImportScan`]): closing it ends the scan.
    dialog: bool,
    /// Where the dialog's Import has the worker import instead ([`import_now`]).
    early: std::sync::Arc<EarlyImport>,
    /// The library the scan was started in ([`lightcraft_engine::Session::library_generation`]).
    library: u64,
    /// What is being scanned (the review's source).
    sources: Vec<String>,
    /// The scan's row in the activity stack (its ✕ and `activity.cancel` set `progress.cancel`).
    guard: lightcraft_engine::activity::TaskGuard,
    /// Browsing: the folder as the worker resolved it, once it has. The view shows it as given until then
    /// (resolving reads the disk, which a stalled network mount can block: never on this thread).
    resolved: Option<std::sync::mpsc::Receiver<String>>,
}

/// What a scan's worker sends back. Every way it ends sends one, so the probes of earlier scans that
/// [`ScanInput::new`] took from the session always go back to it (a later import doesn't read those files again).
pub(crate) enum ScanEnd {
    /// The scan finished.
    Done(ScanOutput),
    /// Browsing stopped without a listing: the folder couldn't be listed (`failed`), or another folder was
    /// chosen. Never an empty listing, which the browse bookkeeping would take for every file gone.
    Stopped { probes: std::collections::HashMap<String, lightcraft_engine::media::ProbeInfo>, failed: bool },
}

impl ScanEnd {
    /// The probes this end hands back to the session.
    fn into_probes(self) -> std::collections::HashMap<String, lightcraft_engine::media::ProbeInfo> {
        match self {
            ScanEnd::Done(out) => out.probes,
            ScanEnd::Stopped { probes, .. } => probes,
        }
    }
}

/// Scans stopped without waiting for their workers ([`stop_scan`]), in the order they were stopped, which is
/// the order they started (one scan runs at a time), and which of their probes went back to the session.
#[derive(Default)]
pub(crate) struct StoppingScans {
    /// How many scans were stopped: each one's number.
    stopped: u64,
    /// Each stopped scan's number and channel, kept until its worker ends.
    pending: Vec<(u64, std::sync::mpsc::Receiver<ScanEnd>)>,
    /// The probes a stopped scan put back: by whom, and what they said (to tell they are still the ones there).
    from: std::collections::HashMap<String, (u64, ProbeMark)>,
}

#[cfg(test)]
impl StoppingScans {
    /// Tests: every stopped scan's worker has ended.
    pub(crate) fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

/// What tells two probes of one file apart: a file that changed but kept its size has another content hash.
type ProbeMark = (u64, Option<String>, Option<String>);

fn mark(p: &lightcraft_engine::media::ProbeInfo) -> ProbeMark {
    (p.file_size, p.content_hash.clone(), p.file_modified.clone())
}

/// Stop the running scan (if any) without waiting for its worker: the scan is closed at once, and its
/// channel is kept until the worker ends, so the probes it holds still come back ([`collect_stopped`]).
fn stop_scan(app: &mut LightcraftApp) {
    if let Some(t) = app.scan.take() {
        t.progress.cancel.store(true, Ordering::Relaxed);
        let s = &mut app.scans_stopping;
        s.stopped = s.stopped.saturating_add(1);
        s.pending.push((s.stopped, t.rx));
    }
}

/// The probes of stopped scans whose workers have ended go back to the session (called every frame). A probe
/// the session got since a scan started is newer than that scan's and stays, except one that a scan stopped
/// before it put back: a later scan read that file again, so its probe wins, whichever worker ends first
/// (an older probe of a file changed at the same size would hand the copy check a stale content hash).
fn collect_stopped(app: &mut LightcraftApp, ctx: &egui::Context) {
    let probes = &mut app.session.import_probes;
    let StoppingScans { pending, from, .. } = &mut app.scans_stopping;
    pending.retain(|(seq, rx)| match rx.try_recv() {
        Ok(end) => {
            for (k, v) in end.into_probes() {
                let replace = match probes.get(&k) {
                    None => true,
                    Some(have) => from.get(&k).is_some_and(|(by, m)| by < seq && *m == mark(have)),
                };
                if replace {
                    from.insert(k.clone(), (*seq, mark(&v)));
                    probes.insert(k, v);
                }
            }
            false
        }
        Err(std::sync::mpsc::TryRecvError::Empty) => true,
        Err(std::sync::mpsc::TryRecvError::Disconnected) => false,
    });
    if pending.is_empty() {
        // no stopped scan left to compare with
        from.clear();
    } else {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
}

/// The activity row of a scan: the review's ("Scanning folder") or the Local view's ("Reading folder").
fn scan_guard(app: &LightcraftApp, progress: &ScanProgress, browse: bool) -> lightcraft_engine::activity::TaskGuard {
    let label = if browse { "Reading folder" } else { "Scanning folder" };
    app.session.activity.start("scan", label, lightcraft_engine::activity::Cancel::Flag(progress.cancel.clone()))
}

/// An import and a Synchronize Folder never run at once: each readies its files against the
/// library as it was when it started, so both could add the same file. (A run of a library that was
/// closed adds nothing to this one.)
pub(crate) fn busy_synchronizing(app: &LightcraftApp) -> Result<(), String> {
    let library = app.session.library_generation();
    let busy = app.sync_run.as_ref().is_some_and(|run| run.is_of(library));
    if busy { Err(crate::i18n::tr("A folder is being synchronized").to_string()) } else { Ok(()) }
}

/// An ordinary import and a Photo Server import never run at once: the Photo Server's batch is committed from
/// whatever frame its worker finishes, and an import closes its undo step by length, so an overlap would fold
/// the Photo Server's "Add N Photos" step into the import's. (The Photo Server dialog refuses to start during an
/// import, and Auto Import waits for it.)
pub(crate) fn busy_photo_server(app: &LightcraftApp) -> Result<(), String> {
    #[cfg(not(target_arch = "wasm32"))]
    if app.session.immich_import.as_ref().is_some_and(|j| j.finished.is_none()) {
        return Err(crate::i18n::tr("A Photo Server import is running").to_string());
    }
    let _ = app;
    Ok(())
}

/// Whether an import or Synchronize Folder, or a Photo Server import, keeps another import from starting.
pub(crate) fn busy_importing(app: &LightcraftApp) -> Result<(), String> {
    busy_synchronizing(app)?;
    busy_photo_server(app)
}

/// Settings → Import → "Show the import review when a camera or card is connected", called with
/// each device scan while it's on. The first look only notes the cards already in (the scan list
/// reaches here only once macOS has finished adding the cameras plugged in before launch:
/// `devices_scanned`). A card that
/// shows up after that opens Import from Device once nothing else is open, and a card that is
/// taken out and put back in asks again. A camera that doesn't mount as a disk is known by its id
/// (it has no volume root) and has its new photos fetched first, as from the menu.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn cards_seen(app: &mut LightcraftApp, now: Vec<lightcraft_engine::devices::Device>) {
    let key = |d: &lightcraft_engine::devices::Device| d.camera.clone().unwrap_or_else(|| d.root.clone());
    let importing = importing(app);
    let Some(known) = app.ui.known_cards.as_mut() else {
        app.ui.known_cards = Some(now.iter().map(key).collect());
        return;
    };
    known.retain(|k| now.iter().any(|d| key(d) == *k));
    let Some(card) = now.into_iter().find(|d| !known.contains(&key(d))) else { return };
    // busy: ask when the window is free (the card isn't noted until then)
    if importing || app.scan.is_some() || app.camera.is_some() || app.sync_run.is_some() || app.lightroom.is_some() || app.ui.dialog.is_some() {
        return;
    }
    known.push(key(&card));
    if let Err(e) = app.run("file.addFromDevice", crate::camera_import::device_params(&card)) {
        log::warn!("import from {}: {e}", card.name);
    }
}

/// Scan `paths` in the background, then open the review dialog (see [`poll_scan`]).
pub fn open(app: &mut LightcraftApp, paths: Vec<String>) -> Result<Value, String> {
    if app.scan.is_some() {
        return Err("a scan is already running".into());
    }
    if app.review_pending.is_some() {
        return Err("an import review is waiting for the open dialog to close".into());
    }
    // its review opens when the camera's photos are staged (`camera_import::poll`)
    if crate::camera_import::reading(app) {
        return Err("a camera is being read".into());
    }
    let sources = paths.clone();
    let (input, paths) = ScanInput::new(&mut app.session, &paths);
    let progress = std::sync::Arc::new(ScanProgress::default());
    let (tx, rx) = std::sync::mpsc::channel();
    let early = std::sync::Arc::new(EarlyImport::default());
    let (p, e) = (progress.clone(), early.clone());
    let job = move || {
        let _ = tx.send(ScanEnd::Done(scan_or_import(input, &paths, &p, &e)));
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(job);
    #[cfg(target_arch = "wasm32")]
    job();
    let guard = scan_guard(app, &progress, false);
    let library = app.session.library_generation();
    app.scan = Some(ScanTask {
        progress,
        rx,
        copy: false,
        move_files: false,
        album: None,
        browse: false,
        dialog: false,
        early,
        library,
        sources,
        guard,
        resolved: None,
    });
    Ok(json!({"scanning": true}))
}

/// Review a camera's staged photos (`camera_import`): scanned like any files, then the review opens
/// with Copy and Move checked (and `album` chosen), its source shown as the staging folder `source`.
pub fn open_staged(app: &mut LightcraftApp, files: Vec<String>, source: String, album: Option<u64>) -> Result<Value, String> {
    let r = open(app, files)?;
    if let Some(t) = &mut app.scan {
        t.copy = true;
        t.move_files = true;
        t.sources = vec![source];
        t.album = album;
    }
    Ok(r)
}

/// [`open`] for Import from Folder…: with a dialog while the folder is scanned ([`scan_body`]). A dialog that is
/// open already stays; the scan then has only its row in the activity stack.
pub fn open_folder(app: &mut LightcraftApp, path: String) -> Result<Value, String> {
    let r = open(app, vec![path.clone()])?;
    // (a camera's staged photos can't be added in place: they wait for the review, which starts on Move)
    if app.ui.dialog.is_none()
        && !lightcraft_engine::camera_import::holds_staged(std::path::Path::new(&path))
        && let Some(t) = &mut app.scan
    {
        t.dialog = true;
        app.ui.dialog = Some(Dialog::ImportScan { path });
    }
    Ok(r)
}

/// The body of the dialog shown while a folder is scanned: how far the scan is, and what Import does meanwhile.
pub fn scan_body(app: &LightcraftApp, ui: &mut egui::Ui, path: &str) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let dim = crate::theme::Tokens::get(ui.ctx()).text_dim;
    ui.set_min_width(420.0);
    ui.label(egui::RichText::new(path).strong());
    ui.horizontal(|ui| {
        crate::progress::spinner(ui, 14.0);
        let Some(p) = app.scan.as_ref().map(|t| &t.progress) else { return };
        let (done, total) = (p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed));
        let line = if total == 0 {
            crate::sync::listing_text(p.folders_listed.load(Ordering::Relaxed), p.files_listed.load(Ordering::Relaxed))
        } else {
            format!("{} {done} / {total}", crate::i18n::tr("Scanning…"))
        };
        // (one live node whichever line it shows: a screen reader hears it change while the focus stays)
        let status = ui.push_id("importScanStatus", |ui| ui.label(line)).inner;
        if !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) {
            crate::widgets::announce_live(&status);
        }
    });
    ui.add_space(gap.stack);
    if let Some(album) = app.scan.as_ref().and_then(|t| offered_album(app, t.album)).and_then(|id| app.session.catalog.album(id)) {
        ui.label(crate::i18n::tr_format!("The photos are added to the album “{name}”.", name = album.name));
    }
    ui.label(crate::i18n::tr("Import adds every new photo in this folder where it is, without a review, while the rest of the folder is read."));
    ui.label(crate::i18n::tr("Photos in Recently Deleted are restored."));
    ui.label(
        egui::RichText::new(crate::i18n::tr("To choose the photos and options first, wait: the review opens when the scan is done.")).color(dim),
    );
}

/// `album` when an import can add to it: it may have been deleted while the scan ran.
fn offered_album(app: &LightcraftApp, album: Option<u64>) -> Option<lightcraft_catalog::AlbumId> {
    album.map(lightcraft_catalog::AlbumId).filter(|id| app.session.catalog.album(*id).is_some_and(|a| !a.folder && !a.is_smart()))
}

/// Import in the dialog shown while a folder is scanned: what the review would import if it were confirmed as it
/// opens (photos in Recently Deleted restored), without waiting for it. The scan's worker goes on as the import's,
/// so nothing is read twice.
pub fn import_now(app: &mut LightcraftApp) -> Result<Value, String> {
    let Some(scan) = app.scan.as_ref().filter(|t| t.dialog && !t.guard.is_cancelled()) else {
        return Err("the folder is not being scanned any more".into());
    };
    if scan.library != app.session.library_generation() {
        return Err("another library was opened since the scan began: nothing was imported".into());
    }
    busy_importing(app)?;
    if app.lightroom.is_some() {
        return Err(crate::i18n::tr("Finish Lightroom catalog import before adding photos").to_string());
    }
    if importing(app) {
        return Err(crate::i18n::tr("An import is running").to_string());
    }
    let mut params = json!({"mode": "add", "onDeleted": "restore"});
    if let Some(album) = offered_album(app, scan.album) {
        params["album"] = json!(album.0);
    }
    let req = lightcraft_engine::cmd::library::import_params(&app.session, &params).map_err(|e| e.to_string())?;
    let job = lightcraft_engine::import::ImportJob::new(&mut app.session, req.opts).map_err(|e| e.to_string())?;
    let Some(scan) = app.scan.take() else { return Ok(Value::Null) };
    let undo0 = app.session.undo.len();
    let task = match ImportTask::from_scan(app, job, params.clone(), undo0, &scan.early, scan.progress) {
        Ok(task) => task.ending_with(scan.rx),
        Err(job) => {
            // the scan ended just now (its output is on its way): an ordinary import of the files it found
            let Ok(ScanEnd::Done(out)) = scan.rx.recv() else { return Err(crate::i18n::tr("Scan failed").to_string()) };
            app.session.import_probes.extend(job.into_probes());
            let note = left_out(&out);
            app.session.import_probes.extend(out.probes);
            ImportTask::new(out.candidates.into_iter().map(|c| c.path).collect(), params, undo0, false).listed_by(out.listed, note)
        }
    };
    app.import = Some(task);
    app.renderer.forget_imports();
    Ok(json!({"importing": true}))
}

/// What a scan left out, in a line ([`super::scan_note`]).
pub(super) fn left_out(out: &ScanOutput) -> Option<String> {
    super::body::scan_summary(out.truncated, out.unreadable, out.inaccessible, out.unsupported)
}

/// Show a folder's photos in the Local view (`library.browse` from the UI): the view switches at
/// once, the folder is listed and read on a worker thread (a network share can take minutes),
/// and the photos then join the view in small batches under a progress window. A browse already
/// running is replaced; the import review's scan is not.
pub fn browse(app: &mut LightcraftApp, path: &str, subfolders: Option<bool>) -> Result<Value, String> {
    // one spelling for the view, the listing and the catalog's records: `a/lib/../outside` is `a/outside`. Taken out
    // by name here, without reading the disk (a link on a stalled network mount would freeze the window): the worker
    // resolves the folder, checks it is one, and the view takes its spelling when it says (see `poll_scan`)
    let dir = lightcraft_engine::import::browse_spelling(std::path::Path::new(path)).map_err(|e| e.to_string())?;
    let held = app.quit_given_up.holds_import();
    if held || app.scan.as_ref().is_some_and(|t| !t.browse) || app.import.as_ref().is_some_and(|t| !t.browse) {
        return Err("an import is running".into());
    }
    // the camera's review needs the scan slot when its photos are staged (`camera_import::poll`)
    if crate::camera_import::reading(app) {
        return Err("a camera is being read".into());
    }
    let dir_s = dir.to_string_lossy().trim_end_matches(['/', '\\']).to_string();
    let subfolders = subfolders.unwrap_or_else(|| app.session.browse.as_ref().is_some_and(|b| b.subfolders));
    let running = app.scan.as_ref().is_some_and(|t| t.browse) || app.import.as_ref().is_some_and(|t| t.browse);
    // (a path through `..` can name another folder than its spelling, past a link: only the worker can tell, so it
    // browses again; CodeRabbit on #3583)
    let through_dotdot = std::path::Path::new(path).components().any(|c| c == std::path::Component::ParentDir);
    if running && !through_dotdot && app.session.browse.as_ref().is_some_and(|b| b.path == dir_s && b.subfolders == subfolders) {
        // already reading this folder: clicking it again must not restart the progress
        app.session.source = lightcraft_engine::LibrarySource::Folder;
        app.session.keep_active_in_view();
        return Ok(json!({"path": dir_s, "subfolders": subfolders, "scanning": true}));
    }
    stop_scan(app);
    app.import = None;
    app.session.browse = Some(lightcraft_engine::Browse { path: dir_s.clone(), subfolders });
    app.session.source = lightcraft_engine::LibrarySource::Folder;
    // the photos the library already knows from this folder show at once: keep or pick the active one
    app.session.keep_active_in_view();
    let (mut input, _) = ScanInput::new(&mut app.session, std::slice::from_ref(&dir_s));
    let progress = std::sync::Arc::new(ScanProgress::default());
    let (tx, rx) = std::sync::mpsc::channel();
    let p = progress.clone();
    // the worker resolves the path as given: on Unix `link/..` is the folder above where the link points, which the
    // spelling (`..` taken out by name) can't tell
    let given = path.to_owned();
    let sort = app.session.sort;
    let (resolved_tx, resolved) = std::sync::mpsc::channel();
    let job = move || {
        let root = match resolve_browse_root(&given) {
            Ok(root) => root,
            Err(e) => {
                log::warn!("browse: can't read {given}: {e}");
                let _ = tx.send(ScanEnd::Stopped { probes: input.take_probes(), failed: true });
                return;
            }
        };
        let _ = resolved_tx.send(root.clone());
        // (never the library's data folders, whose thumbnails the import would otherwise read as photos)
        let listing = match lightcraft_engine::import::browse_report(&input, &root, subfolders) {
            Ok(listing) => listing,
            Err(e) => {
                // no listing is sent: the scan ends as failed, and no record is taken for a file gone
                log::warn!("browse: can't list {root}: {e}");
                let _ = tx.send(ScanEnd::Stopped { probes: input.take_probes(), failed: true });
                return;
            }
        };
        let files = listing.files;
        // Nothing is read here: the import that follows reads the files and adds them batch by
        // batch, first screen first, so the view fills while the rest is read (PERF-CULL-1).
        // Another folder chosen meanwhile (`p.cancel`) stops the ordering, and no listing is sent.
        let Some(queue) = lightcraft_engine::import::browse_queue_until(&input, files.clone(), &sort, &p.cancel) else {
            let _ = tx.send(ScanEnd::Stopped { probes: input.take_probes(), failed: false });
            return;
        };
        p.total.store(queue.len(), Ordering::Relaxed);
        p.done.store(queue.len(), Ordering::Relaxed);
        // the files the library knows come too, marked as such: the folder bookkeeping (browse
        // times, records of files gone) needs the whole listing; only the queue is imported
        let queued: std::collections::HashSet<&String> = queue.iter().collect();
        let known: Vec<String> = files.iter().filter(|f| !queued.contains(f)).cloned().collect();
        let known =
            known.into_iter().map(|path| lightcraft_engine::import::ImportCandidate { path, duplicate: Some("path".into()), ..Default::default() });
        let candidates =
            queue.iter().cloned().map(|path| lightcraft_engine::import::ImportCandidate { path, ..Default::default() }).chain(known).collect();
        // the probes of earlier scans go back to the session with the result, for the import that follows
        // (a browse imports nothing from a review, so no folder listing goes with it)
        let listed = lightcraft_engine::import::ListedFolders::default();
        let _ = tx.send(ScanEnd::Done(lightcraft_engine::import::ScanOutput {
            candidates,
            probes: input.take_probes(),
            truncated: listing.truncated,
            unreadable: listing.unreadable,
            inaccessible: listing.inaccessible,
            unsupported: 0,
            listed,
            imported: false,
        }));
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(job);
    // the job takes the probes back out of `input`, so it is an FnMut where it runs in place
    #[cfg(target_arch = "wasm32")]
    {
        let mut job = job;
        job();
    }
    let guard = scan_guard(app, &progress, true);
    app.scan = Some(ScanTask {
        progress,
        rx,
        copy: false,
        move_files: false,
        album: None,
        browse: true,
        dialog: false,
        early: Default::default(),
        library: app.session.library_generation(),
        sources: Vec::new(),
        guard,
        resolved: Some(resolved),
    });
    app.renderer.forget_imports();
    Ok(json!({"path": dir_s, "subfolders": subfolders, "scanning": true}))
}

/// The browsed folder `given` (the path as `browse` received it, not its [`lightcraft_engine::import::browse_spelling`])
/// as [`lightcraft_engine::import::browse_path`] resolves it, checked to be a folder: on the browse worker, as it reads the disk.
fn resolve_browse_root(given: &str) -> Result<String, String> {
    #[cfg(test)]
    held_resolve(given);
    let dir = lightcraft_engine::import::browse_path(std::path::Path::new(given)).map_err(|e| e.to_string())?;
    if !dir.is_dir() {
        return Err(format!("{given}: not a folder"));
    }
    Ok(dir.to_string_lossy().trim_end_matches(['/', '\\']).to_string())
}

/// Tests: browsed folders whose resolution waits (as on a stalled network mount) while they are listed here.
#[cfg(test)]
pub(crate) static HELD_RESOLVES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn held_resolve(given: &str) {
    let held = || HELD_RESOLVES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().any(|p| p == given);
    let start = std::time::Instant::now();
    while held() && start.elapsed() < std::time::Duration::from_secs(30) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Collect a finished scan and open the review (called every frame).
pub fn poll_scan(app: &mut LightcraftApp, ctx: &egui::Context) {
    follow_scan_dialog(app);
    show_pending_review(app, ctx);
    collect_stopped(app, ctx);
    let Some(task) = app.scan.as_ref() else { return };
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
    // the worker resolved the browsed folder: the view takes its spelling (before its listing, sent after it)
    if let Some(root) = task.resolved.as_ref().and_then(|r| r.try_recv().ok())
        && let Some(b) = app.session.browse.as_mut().filter(|b| b.path != root)
    {
        b.path = root;
        app.session.keep_active_in_view();
    }
    let Some(task) = app.scan.as_ref() else { return };
    let end = match task.rx.try_recv() {
        Ok(o) => o,
        Err(std::sync::mpsc::TryRecvError::Empty) => {
            if task.guard.is_cancelled() {
                // ✕: the worker stops at its next file; don't wait for it (a NAS read can take a while)
                close_scan_dialog(app);
                stop_scan(app);
                return;
            }
            let (total, done) = (task.progress.total.load(Ordering::Relaxed), task.progress.done.load(Ordering::Relaxed));
            task.guard.progress(done as u64, total as u64);
            // while the folders are listed the total isn't known: say what is happening instead
            task.guard.detail(if total == 0 { crate::i18n::tr("Looking for photos…") } else { "" });
            return;
        }
        Err(_) => {
            // a cancelled scan whose worker ended without a result was not a failure
            let cancelled = task.guard.is_cancelled() || task.progress.cancel.load(Ordering::Relaxed);
            close_scan_dialog(app);
            app.scan = None;
            if !cancelled {
                app.toast(ctx, crate::i18n::tr("Scan failed"));
            }
            return;
        }
    };
    // (the review takes the place of the scan's dialog)
    close_scan_dialog(app);
    let Some(task) = app.scan.take() else { return };
    let cancelled = task.progress.cancel.load(Ordering::Relaxed);
    let out = match end {
        ScanEnd::Done(out) => out,
        ScanEnd::Stopped { probes, failed } => {
            app.session.import_probes.extend(probes);
            if failed && !cancelled {
                app.toast(ctx, crate::i18n::tr("Scan failed"));
            }
            return;
        }
    };
    // the probes go back to the session however the scan ended (the ones of a scan stopped earlier may be there)
    app.session.import_probes.extend(out.probes);
    if cancelled {
        return;
    }
    if task.browse {
        // the folder and the ones its photos are in count as browsed now, as `library.browse` records them, so
        // their untouched Local photos aren't forgotten while the folder is in use
        let incomplete = out.truncated || out.unreadable > 0 || out.inaccessible > 0;
        if let Some(b) = app.session.browse.clone() {
            let listed: Vec<String> = out.candidates.iter().map(|c| c.path.clone()).collect();
            app.session.note_browsed(&b.path, &listed);
            crate::recheck::browsed(app, &listed);
            if !incomplete {
                app.session.forget_gone_from(&b.path, b.subfolders, &listed);
            }
        }
        if let Some(note) = super::body::scan_summary(out.truncated, out.unreadable, out.inaccessible, 0) {
            app.toast(ctx, note);
        }
        // what the library doesn't know yet joins the Local view
        let queue: Vec<String> = out
            .candidates
            .iter()
            .filter(|c| c.duplicate != Some("path".into()) && !c.local && c.error.is_none() && c.restore_refused.is_none())
            .map(|c| c.path.clone())
            .collect();
        if !queue.is_empty() {
            let undo0 = app.session.undo.len();
            let total = queue.len();
            let _ = total;
            app.import = Some(ImportTask::new(queue, json!({"mode": "add", "local": true}), undo0, true));
        }
        return;
    }
    let mut d = ImportDialog::new(out.candidates);
    d.scan_limited = out.truncated;
    d.unreadable = out.unreadable;
    d.inaccessible = out.inaccessible;
    d.unsupported = out.unsupported;
    if d.candidates.is_empty() {
        let text = match super::scan_note(&d) {
            Some(note) => format!("{} · {note}", crate::i18n::tr("No photos found")),
            None => crate::i18n::tr("No photos found").to_string(),
        };
        app.toast(ctx, text);
        return;
    }
    app.renderer.forget_imports();
    let trashed = d
        .candidates
        .iter()
        .map(|c| {
            (c.duplicate.is_some() || c.restore_refused.is_some())
                && c.existing.is_some_and(|id| app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).is_some_and(|p| p.deleted))
        })
        .collect();
    d.set_trashed(trashed);
    d.staged = task.sources.iter().any(|s| lightcraft_engine::camera_import::holds_staged(std::path::Path::new(s)));
    // staged files can't be added in place: a review opened on them by hand starts on Move
    d.set_transfer(task.copy || d.staged, task.move_files || (d.staged && !task.copy));
    // only an album the review offers (it may have been deleted while the scan ran)
    d.album = offered_album(app, task.album).map(|id| id.0);
    d.sources = task.sources;
    d.library = Some(app.session.library_generation());
    app.review_pending_listed = Some(out.listed);
    app.review_pending = Some(crate::state::Dialog::Import { opts: Box::new(d) });
    show_pending_review(app, ctx);
}

/// The scan's dialog and the scan end together: closing the dialog (Cancel, Esc) stops the scan. A dialog that took
/// its place leaves the scan to its row, and the review waits for that dialog. Looked at every frame, and after each
/// control request: two of them in one frame (one that replaces the dialog, one that closes its replacement) would
/// otherwise look like Cancel.
pub(crate) fn follow_scan_dialog(app: &mut LightcraftApp) {
    let open = matches!(app.ui.dialog, Some(Dialog::ImportScan { .. }));
    match app.scan.as_mut() {
        Some(t) if t.dialog && app.ui.dialog.is_none() => stop_scan(app),
        Some(t) if t.dialog => t.dialog = open,
        _ if open => app.ui.dialog = None,
        _ => {}
    }
}

fn close_scan_dialog(app: &mut LightcraftApp) {
    if matches!(app.ui.dialog, Some(Dialog::ImportScan { .. })) {
        app.ui.dialog = None;
    }
}

/// Open the review of a finished scan once no other dialog is open (a face model's licence, Settings…
/// opened while the scan ran stays), checked again shortly while it waits. A review whose library was
/// closed meanwhile (Settings can open another) is dropped.
fn show_pending_review(app: &mut LightcraftApp, ctx: &egui::Context) {
    if app.review_pending.is_none() {
        return;
    }
    if let Some(crate::state::Dialog::Import { opts }) = &app.review_pending
        && !opts.in_library(app)
    {
        app.review_pending = None;
        app.review_pending_listed = None;
        return;
    }
    if app.ui.dialog.is_none() {
        app.ui.dialog = app.review_pending.take();
        app.review_listed = app.review_pending_listed.take();
    } else {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
}

/// Tests: a review scan that never ends while the returned value lives, so a drop meets it running.
#[cfg(test)]
pub(crate) fn stall_scan(app: &mut LightcraftApp) -> Box<dyn std::any::Any> {
    stall_scan_of(app, false)
}

/// Tests: the same, for a Local folder browse scan (`browse`) instead of the review's scan.
#[cfg(test)]
pub(crate) fn stall_scan_of(app: &mut LightcraftApp, browse: bool) -> Box<dyn std::any::Any> {
    Box::new(scan_by_hand(app, browse))
}

/// Tests: a scan whose worker is the test: what it sends through the returned channel is the scan's end.
#[cfg(test)]
pub(crate) fn scan_by_hand(app: &mut LightcraftApp, browse: bool) -> std::sync::mpsc::Sender<ScanEnd> {
    let progress = std::sync::Arc::new(ScanProgress::default());
    let (tx, rx) = std::sync::mpsc::channel::<ScanEnd>();
    let guard = scan_guard(app, &progress, false);
    app.scan = Some(ScanTask {
        progress,
        rx,
        copy: false,
        move_files: false,
        album: None,
        browse,
        dialog: false,
        early: Default::default(),
        library: app.session.library_generation(),
        sources: Vec::new(),
        guard,
        resolved: None,
    });
    tx
}

/// Tests: the scan's worker is over, so what it found waits to be collected.
#[cfg(test)]
pub(crate) fn worker_ended(app: &LightcraftApp) -> bool {
    app.scan.as_ref().is_some_and(|t| std::sync::Arc::strong_count(&t.early) == 1)
}

/// Whether an import runs or is about to, also one that a quit put aside and that comes back if the quit is cancelled.
pub(crate) fn importing(app: &LightcraftApp) -> bool {
    app.import.is_some() || app.quit_given_up.holds_import()
}

/// Whether an import or any scan (the review's, or a Local folder browse) is running, or an import that a quit put
/// aside comes back if the quit is cancelled, or a finished scan's
/// review waits for a dialog to close, which a drop of photos must not replace: `open` refuses while a scan
/// runs, and a browse that finishes replaces `app.import`.
pub fn running(app: &LightcraftApp) -> bool {
    importing(app) || app.scan.is_some() || app.review_pending.is_some()
}

impl ScanTask {
    /// `{done, total}` for `ui.inspect` (total is 0 while the folders are still being listed).
    pub fn status(&self) -> Value {
        json!({"done": self.progress.done.load(Ordering::Relaxed), "total": self.progress.total.load(Ordering::Relaxed)})
    }
}
