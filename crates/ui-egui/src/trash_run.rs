//! Move Files to Trash at work in the background (see `lightcraft_engine::trash_job`): once the
//! question is answered it closes at once, and the files move on worker threads under a row in
//! the activity stack, whose ✕ stops the work after the file in hand.
//!
//! First each folder's disk is asked whether it has a Trash, then the files move. Nothing is
//! erased here: files on a disk without a Trash stay with their photos, and the Erase question
//! comes up for them when the run is over ([`ask_erase_later`]). The library takes the photos out
//! between frames, on this thread, when the files have moved.
//!
//! Undo and Redo of such a step move their files here too ([`start_history`]).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use lightcraft_catalog::{PhotoId, Source};
use lightcraft_engine::activity::{Cancel, TaskGuard};
use lightcraft_engine::trash_job::{FileMarks, HistoryDone, HistoryFiles, ResolvedTrashPlan, Survey, TrashPlan, TrashWork};
use serde_json::Value;

use crate::LightcraftApp;
use crate::i18n::{tr, tr_format};
use crate::panels::trash_files::TrashAsk;
use crate::state::Dialog;

const COMMAND: &str = "photo.trashFiles";
const HISTORY_KIND: &str = "trashHistory";
/// What a panic on a worker thread is reported as.
const WHAT: &str = "move files to the Trash";
const OTHER_LIBRARY: &str = "Another library was opened since the question came up: nothing was moved to the Trash or erased";

/// A Move Files to Trash at work.
pub struct TrashRun {
    rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    /// Its row in the activity stack (its ✕ sets `cancel`).
    guard: TaskGuard,
    /// The library it was started in (`Session::library_generation`).
    library: u64,
    local_folder: bool,
    /// Number of photos asked for.
    planned: usize,
    /// The files as they were while the question was up: one changed since stays with its photo.
    marks: FileMarks,
    /// Another library was opened: whatever the worker hands over is dropped or put back.
    stopping: bool,
}

enum Msg {
    /// The disks said whether they have a Trash; nothing has moved yet.
    Surveyed(Box<(TrashPlan, Survey)>),
    /// Dropped without being finished, the work puts its files back.
    Worked(Box<TrashWork>),
    /// A panic on a worker thread.
    Crashed(String),
}

/// An Erase question a finished run or erase left to ask.
pub(crate) struct EraseAsk {
    pub ids: Vec<u64>,
    /// The `retryOf` of the report that listed them.
    pub report: String,
    /// The library they are photos of (`Session::library_generation`).
    pub library: u64,
    pub local_folder: bool,
}

/// The original entries read while the first question is open. The worker stops between
/// entries when the question is dismissed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OriginalCheck(Arc<OnceLock<Result<Arc<FileMarks>, String>>>);

impl OriginalCheck {
    pub(crate) fn start(ids: Vec<u64>, sources: Vec<Source>) -> std::io::Result<Self> {
        let check = Self::default();
        let result = Arc::downgrade(&check.0);
        let job = move || {
            let marks = lightcraft_engine::guard::catch("check original files", || {
                let files = ids.into_iter().zip(&sources).filter_map(|(id, source)| match source {
                    Source::File { path } => Some((PhotoId(id), Path::new(path))),
                    Source::Demo { .. } => None,
                });
                Arc::new(FileMarks::read(files, || result.strong_count() == 0))
            });
            if let Some(result) = result.upgrade() {
                let _ = result.set(marks);
            }
        };
        spawn("lc-trash-originals", job)?;
        Ok(check)
    }

    pub(crate) fn result(&self) -> Option<&Result<Arc<FileMarks>, String>> {
        self.0.get()
    }
}

impl Drop for TrashRun {
    /// A dropped run stops its worker after the file in hand.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Run `job` on a worker thread named `name` (inline in the browser, which has none).
fn spawn(name: &str, job: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::thread::Builder::new().name(name.into()).spawn(job).map(|_| ())
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = name;
        job();
        Ok(())
    }
}

/// Show `text` as the notice for `secs` seconds.
pub(crate) fn say(app: &mut LightcraftApp, text: impl Into<String>, secs: f64) {
    let until = app.tick_now() + secs;
    app.ui.toast = Some((text.into(), until, None));
}

/// Survey the folders of the approved files, then move them. Refused when there is nothing to
/// move or another run is at work.
pub(crate) fn start(app: &mut LightcraftApp, ids: &[u64], marks: FileMarks, local_folder: bool) -> Result<(), String> {
    if app.trash_run.is_some() {
        return Err(tr("Files are already being moved to the Trash").to_string());
    }
    let photos: Vec<PhotoId> = ids.iter().map(|i| PhotoId(*i)).collect();
    let plan = if local_folder { TrashPlan::including_local(&app.session, &photos, COMMAND) } else { TrashPlan::new(&app.session, &photos, COMMAND) }
        .map_err(|e| e.to_string())?;
    let cancel = Arc::new(AtomicBool::new(false));
    let guard = app.session.activity.start("trash", "Moving files to the Trash", Cancel::Flag(cancel.clone()));
    guard.detail(tr("Checking disks"));
    let (tx, rx) = std::sync::mpsc::channel();
    let (handle, stop) = (guard.handle(), cancel.clone());
    let job = move || {
        let msg = match lightcraft_engine::guard::catch(WHAT, || {
            let survey = plan.survey(&stop, Some(&handle));
            (plan, survey)
        }) {
            Ok(surveyed) => Msg::Surveyed(Box::new(surveyed)),
            // (the plan went with the panic, and its lease with it)
            Err(why) => Msg::Crashed(why),
        };
        let _ = tx.send(msg);
    };
    if spawn("lc-trash-survey", job).is_err() {
        return Err(tr("Could not start moving files to the Trash").to_string());
    }
    let library = app.session.library_generation();
    app.trash_run = Some(TrashRun { rx, cancel, guard, library, local_folder, planned: ids.len(), marks, stopping: false });
    Ok(())
}

/// The files move now.
fn start_work(app: &mut LightcraftApp, plan: ResolvedTrashPlan) {
    let Some(run) = app.trash_run.as_mut() else { return };
    // On native, the channel holds nothing: a result nobody takes stays on the worker, where
    // dropping it puts the files back. The browser runs inline and needs a slot for its result.
    let (tx, rx) = std::sync::mpsc::sync_channel(usize::from(cfg!(target_arch = "wasm32")));
    run.rx = rx;
    run.guard.detail("");
    let (handle, stop) = (run.guard.handle(), run.cancel.clone());
    let job = move || {
        let msg = match lightcraft_engine::guard::catch(WHAT, || plan.work_real(&stop, Some(&handle))) {
            Ok(work) => Msg::Worked(Box::new(work)),
            Err(why) => Msg::Crashed(why),
        };
        let _ = tx.send(msg);
    };
    if spawn("lc-trash-work", job).is_err() {
        app.trash_run = None;
        say(app, tr("Could not start moving files to the Trash"), 12.0);
    }
}

/// Ask the next Erase question (`trash_erase_later`) once no other dialog is up, nothing is
/// moving files and no quit is waiting. Photos gone meanwhile are dropped, and so are the
/// questions of a library that is not open any more (those ids are other photos there).
pub(crate) fn ask_erase_later(app: &mut LightcraftApp) {
    if app.ui.dialog.is_some() || app.trash_run.is_some() || app.session.trash_busy() || app.quit_waiting_for_trash.is_some() {
        return;
    }
    while let Some(EraseAsk { mut ids, report, library, local_folder }) = app.trash_erase_later.pop_front() {
        ids.retain(|id| app.session.catalog.photo(PhotoId(*id)).is_some());
        if library != app.session.library_generation() || ids.is_empty() {
            continue;
        }
        let since = app.tick_now();
        app.ui.dialog = Some(Dialog::TrashFiles(TrashAsk::Erase { ids, since, library, local_folder, report }));
        return;
    }
}

/// Follow the run (called every frame): hand what the workers did to the library, and say how it
/// went; then ask what is left to ask.
pub fn poll(app: &mut LightcraftApp, ctx: &egui::Context) {
    // a question left open across a library switch: its ids name other photos here, and it would
    // list their files
    if let Some(Dialog::TrashFiles(TrashAsk::Trash { library, .. } | TrashAsk::Erase { library, .. })) = &app.ui.dialog
        && *library != app.session.library_generation()
    {
        app.ui.dialog = None;
        say(app, tr(OTHER_LIBRARY), 12.0);
    }
    follow(app, ctx);
    ask_erase_later(app);
}

fn follow(app: &mut LightcraftApp, ctx: &egui::Context) {
    let generation = app.session.library_generation();
    let Some(run) = app.trash_run.as_mut() else { return };
    ctx.request_repaint_after(Duration::from_millis(100));
    // another library was opened: these ids are other photos there
    if run.library != generation && !run.stopping {
        run.cancel.store(true, Ordering::Relaxed);
        // (the worker hands over what it has after the file in hand)
        run.stopping = true;
    }
    let msg = match run.rx.try_recv() {
        Ok(msg) => msg,
        Err(TryRecvError::Empty) => return,
        Err(TryRecvError::Disconnected) => Msg::Crashed(format!("{WHAT} failed unexpectedly")),
    };
    received(app, msg);
}

fn received(app: &mut LightcraftApp, msg: Msg) {
    let Some(run) = app.trash_run.as_mut() else { return };
    match msg {
        Msg::Surveyed(surveyed) => {
            if run.stopping {
                app.trash_run = None;
                say(app, tr(OTHER_LIBRARY), 12.0);
                return;
            }
            // the row's ✕ before anything moved
            if run.cancel.load(Ordering::Relaxed) {
                let (n, local_folder) = (run.planned, run.local_folder);
                app.trash_run = None;
                let text = if local_folder {
                    tr_format!("Stopped: files left in the folder: {n}", n = n)
                } else {
                    tr_format!("Stopped: photos not reached stay in the library: {n}", n = n)
                };
                say(app, text, 12.0);
                return;
            }
            let (plan, survey) = *surveyed;
            let marks = std::mem::take(&mut run.marks);
            match plan.resolve(&app.session, survey) {
                Ok(plan) => start_work(app, plan.only_as_marked(marks)),
                Err(e) => {
                    app.trash_run = None;
                    say(app, e.to_string(), 12.0);
                }
            }
        }
        Msg::Worked(work) => {
            let Some(run) = app.trash_run.take() else { return };
            if run.stopping {
                let text = match work.put_back(&mut app.session) {
                    Some(note) => tr_format!("Another library was opened while files were moving to the Trash: {note}", note = note),
                    None => tr("Another library was opened while files were moving to the Trash: they were put back").to_string(),
                };
                say(app, text, 12.0);
                return;
            }
            match app.session.finish_trash(*work, COMMAND) {
                Ok(r) => crate::panels::trash_files::report(app, &r, run.library, run.local_folder),
                Err(e) => say(app, e.to_string(), 12.0),
            }
        }
        Msg::Crashed(why) => {
            app.trash_run = None;
            say(app, why, 12.0);
        }
    }
}

/// Who hears how the file work of an Undo or Redo went.
#[derive(Clone)]
struct Told {
    /// An Undo, not a Redo.
    undo: bool,
    /// The command's result.
    answer: Option<Value>,
    /// A control request waiting for it.
    reply: Option<Sender<Value>>,
}

/// The file work of an Undo (`undo`) or Redo of a Move Files to Trash step, off the window's
/// thread, under a row in the activity stack (the row has no ✕: the work can't stop half-way).
/// The library records what reverses it when the work reports back; `reply`, a control request,
/// is then answered with `answer`, the command's result.
pub(crate) fn start_history(app: &mut LightcraftApp, files: HistoryFiles, undo: bool, answer: Option<Value>, reply: Option<Sender<Value>>) {
    let label = if undo { "Putting files back from the Trash" } else { "Moving files to the Trash" };
    let told = Told { undo, answer, reply };
    let later = told.clone();
    // (kept here until the worker takes it, so that a thread that can't start doesn't lose it)
    let slot = Arc::new(Mutex::new(Some(files)));
    let worker = slot.clone();
    let work = move || worker.lock().ok().and_then(|mut files| files.take()).map(run_history);
    let spawned = crate::tasks::spawn(app, label, Some(HISTORY_KIND), work, move |app, _, done| {
        if let Some(done) = done {
            finish_history(app, done, later);
        }
    });
    if spawned.is_err()
        && let Some(files) = slot.lock().ok().and_then(|mut files| files.take())
    {
        finish_history(app, run_history(files), told);
    }
}

fn run_history(files: HistoryFiles) -> Result<HistoryDone, String> {
    lightcraft_engine::guard::catch(WHAT, || files.run())
}

/// Record what the file work of an Undo or Redo did, and say what could not be done: to the
/// waiting control request, or in a notice.
fn finish_history(app: &mut LightcraftApp, done: Result<HistoryDone, String>, told: Told) {
    let Told { undo, answer, reply } = told;
    match done {
        Ok(done) => {
            let note = done.finish(&mut app.session);
            let mut answer = answer.unwrap_or_else(|| Value::Object(Default::default()));
            if let Some(note) = &note
                && let Value::Object(answer) = &mut answer
            {
                answer.insert(if undo { "undone" } else { "redone" }.into(), Value::String(note.clone()));
            }
            let heard = reply.is_some_and(|reply| reply.send(crate::control::success(answer)).is_ok());
            if !heard && let Some(note) = note {
                let text = tr(&note).to_string();
                say(app, text, 12.0);
            }
        }
        Err(why) => {
            if !reply.is_some_and(|reply| reply.send(crate::control::failure(&why)).is_ok()) {
                say(app, why, 12.0);
            }
        }
    }
}

/// Whether file work holds a quit back: a Move Files to Trash run, or the file work of an Undo or
/// Redo of one (the Trash lease). The one question every way out asks ([`defer_quit`],
/// [`settle_at_exit`], `notices::poll_trash_quit`).
pub(crate) fn file_work_running(app: &LightcraftApp) -> bool {
    app.trash_run.is_some() || app.session.trash_busy()
}

/// Delay a normal quit until frame polling can settle the cancelled run (or the file work of an
/// Undo or Redo, which is short and does not stop).
pub(crate) fn defer_quit(app: &mut LightcraftApp) -> bool {
    if app.quit_force_trash || !file_work_running(app) {
        return false;
    }
    if let Some(run) = &app.trash_run {
        run.cancel.store(true, Ordering::Relaxed);
    }
    app.quit_waiting_for_trash = Some(app.tick_now());
    true
}

/// When frames have already stopped, settle file work by the rule of an ordinary close
/// ([`defer_quit`], `notices::poll_trash_quit`) before the library closes: unless the person
/// forced the quit, a Move Files to Trash run is stopped after the file in hand, and the exit
/// takes only the results of the run and of an Undo's or Redo's file work, until nobody holds the
/// Trash lease ([`file_work_running`]). At the deadline, a Move Files to Trash worker is detached
/// so it can put back the files it moved. `Some`: work was still under way when
/// [`LightcraftApp::exit_file_work_wait`] ran out; what to tell the person.
pub(crate) fn settle_at_exit(app: &mut LightcraftApp) -> Option<String> {
    if app.quit_force_trash {
        // (the person chose not to wait: a run gets a short chance to report back)
        if let Some(run) = app.trash_run.take() {
            detach_run_at_exit(app, run);
        }
        return None;
    }
    if !file_work_running(app) {
        return None;
    }
    if let Some(run) = &app.trash_run {
        run.cancel.store(true, Ordering::Relaxed);
    }
    let limit = app.exit_file_work_wait;
    let ctx = app.tasks.repaint.clone().unwrap_or_default();
    #[cfg(not(target_arch = "wasm32"))]
    let started = std::time::Instant::now();
    loop {
        // a run's result is recorded (or, for another library, put back) by `received`; an Undo's
        // or Redo's by `finish_history`, which lets the lease go. The results come through
        // channels, not through a frame, so this works with the window gone
        follow(app, &ctx);
        crate::tasks::poll_kind(app, &ctx, HISTORY_KIND);
        if !file_work_running(app) {
            return None;
        }
        // (in the browser the work ran at once, so its result was there to take)
        #[cfg(not(target_arch = "wasm32"))]
        let over = started.elapsed() >= limit;
        #[cfg(target_arch = "wasm32")]
        let over = {
            let _ = limit;
            true
        };
        if over {
            // Disconnect the run's receiver. Any uncollected move result goes back to the
            // worker for rollback, and Drop cannot start a second wait or commit it late.
            app.trash_run = None;
            log::error!("quit: Trash file work did not finish in {limit:?}");
            return Some(
                tr("LightCraft closed while files were still being put back from the Trash or moved to it. Some photos may show as missing: look for their files in the Trash or in their folders.")
                    .to_string(),
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A forced quit: the cancelled run gets 100 ms to report back; a worker detached here puts back
/// what it can of the files it moved.
fn detach_run_at_exit(app: &mut LightcraftApp, run: TrashRun) {
    run.cancel.store(true, Ordering::Relaxed);
    if run.stopping || run.library != app.session.library_generation() {
        // The disconnected worker puts the files back on its own thread.
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    let result = run.rx.recv_timeout(Duration::from_millis(100));
    #[cfg(target_arch = "wasm32")]
    let result = run.rx.try_recv();
    match result {
        Ok(Msg::Worked(work)) => {
            if let Err(e) = app.session.finish_trash(*work, COMMAND) {
                log::error!("quit: finishing Move Files to Trash: {e}");
            }
        }
        Ok(Msg::Crashed(why)) => log::error!("quit: {why}"),
        // nothing had moved yet
        Ok(Msg::Surveyed(_)) => {}
        Err(e) => log::warn!("quit: could not collect the Trash worker's result ({e}); it puts back the files it moved"),
    }
}
