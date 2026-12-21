//! Move Files to Trash at work in the background (see `lightcraft_engine::trash_job`): once the
//! question is answered it closes at once, and the files move on worker threads under a row in
//! the activity stack, whose ✕ stops the work after the file in hand.
//!
//! First each folder's disk is asked whether it has a Trash. When some say they have none (macOS
//! can tell), the Erase question comes up before any file moves, and the answer goes with the rest
//! as one undo step; Cancel there keeps those photos (and does not ask again). A disk found to
//! have no Trash only as its files are tried (Linux) is asked about after the run
//! (`trash_files::report`). The library takes the photos out between frames, on this thread, when
//! the files have moved.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use lightcraft_catalog::{PhotoId, Source};
use lightcraft_engine::EngineError;
use lightcraft_engine::activity::{Cancel, TaskGuard};
use lightcraft_engine::trash_job::{FileMarks, HistoryDone, HistoryFiles, Survey, TrashPlan, TrashWork};
use serde_json::Value;

use crate::LightcraftApp;
use crate::i18n::{tr, tr_format};
use crate::panels::trash_files::TrashAsk;
use crate::state::Dialog;

const COMMAND: &str = "photo.trashFiles";
/// What a panic on a worker thread is reported as.
const WHAT: &str = "move files to the Trash";

/// A Move Files to Trash at work.
pub struct TrashRun {
    stage: Stage,
    rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    /// Its row in the activity stack (its ✕ sets `cancel`).
    guard: TaskGuard,
    /// The library it was started in (`Session::library_generation`).
    library: u64,
    /// Number of selected library photos, including demo photos.
    planned: usize,
    /// Some: a run the Erase question asked for after another run (these ids may be erased).
    erase: Option<Vec<u64>>,
    /// The photos asked about before anything moved: not asked about again afterwards.
    asked: HashSet<u64>,
    /// Another library was opened: whatever the worker hands over is dropped or put back.
    stopping: bool,
}

enum Stage {
    /// The disks are asked whether they have a Trash.
    Surveying,
    /// Some have none: the Erase question is up (or waits for the window to be free).
    Asking { plan: Box<TrashPlan>, survey: Survey, ids: Vec<u64>, shown: bool, answer: Option<bool> },
    /// The files are moving.
    Working { retain_on_disconnect: Arc<AtomicBool> },
}

enum Msg {
    /// None when the entries changed after the initial question was shown.
    Surveyed(Option<(TrashPlan, Survey)>),
    Worked(TrashWork),
    /// A panic on the worker thread, before any file moved.
    Crashed(String),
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
                    Source::File { path } => Some((id, Path::new(path))),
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

pub(crate) enum Approval {
    Trash(Arc<FileMarks>),
    Erase(Arc<FileMarks>),
}

impl TrashRun {
    /// The Erase question is up: nothing runs until it is answered.
    pub fn waiting_for_answer(&self) -> bool {
        matches!(self.stage, Stage::Asking { .. })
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

/// Survey the approved files before moving or erasing them. Refused when there is
/// nothing to move or another run is at work.
pub(crate) fn start(app: &mut LightcraftApp, ids: &[u64], approval: Approval) -> Result<(), String> {
    if app.trash_run.is_some() {
        return Err(tr("Files are already being moved to the Trash").to_string());
    }
    let photos: Vec<PhotoId> = ids.iter().map(|i| PhotoId(*i)).collect();
    let plan = TrashPlan::new(&app.session, &photos, COMMAND).map_err(|e| e.to_string())?;
    let planned = plan.len();
    let erase = matches!(approval, Approval::Erase(_)).then(|| ids.to_vec());
    let cancel = Arc::new(AtomicBool::new(false));
    let guard = app.session.activity.start("trash", "Moving files to the Trash", Cancel::Flag(cancel.clone()));
    guard.detail(tr("Checking disks"));
    let (tx, rx) = std::sync::mpsc::channel();
    let (handle, stop) = (guard.handle(), cancel.clone());
    let job = move || {
        let msg = match lightcraft_engine::guard::catch(WHAT, || {
            let mut survey = plan.survey(&stop, Some(&handle));
            match approval {
                Approval::Trash(marks) if !survey.approve_originals(&marks) => return None,
                Approval::Trash(_) => {}
                Approval::Erase(marks) => survey.use_originals(Arc::unwrap_or_clone(marks)),
            }
            Some((plan, survey))
        }) {
            Ok(surveyed) => Msg::Surveyed(surveyed),
            // (the plan went with the panic, and its lease with it)
            Err(why) => Msg::Crashed(why),
        };
        let _ = tx.send(msg);
    };
    if spawn("lc-trash-survey", job).is_err() {
        return Err(tr("Could not start moving files to the Trash").to_string());
    }
    let library = app.session.library_generation();
    app.trash_run = Some(TrashRun { stage: Stage::Surveying, rx, cancel, guard, library, planned, erase, asked: HashSet::new(), stopping: false });
    Ok(())
}

/// The files move now: `erase` may be erased where their disk has no Trash.
fn start_work(app: &mut LightcraftApp, ctx: &egui::Context, plan: TrashPlan, survey: Survey, erase: &[u64]) {
    let Some(run) = app.trash_run.as_mut() else { return };
    let retain_on_disconnect = Arc::new(AtomicBool::new(false));
    run.stage = Stage::Working { retain_on_disconnect: retain_on_disconnect.clone() };
    run.guard.detail("");
    // On native, an undelivered result stays on the worker. Even a disconnect racing a
    // completed move leaves the worker in charge of retaining or putting back the files.
    // The browser runs inline and needs a slot for its result.
    let (tx, rx) = std::sync::mpsc::sync_channel(usize::from(cfg!(target_arch = "wasm32")));
    run.rx = rx;
    let (handle, stop) = (run.guard.handle(), run.cancel.clone());
    if !erase.is_empty() {
        plan.protect_erase();
    }
    let erase: HashSet<PhotoId> = erase.iter().map(|i| PhotoId(*i)).collect();
    let job = move || {
        let msg = match lightcraft_engine::guard::catch(WHAT, || plan.work_real(survey, &erase, &stop, Some(&handle))) {
            Ok(work) => Msg::Worked(work),
            Err(why) => Msg::Crashed(why),
        };
        if let Err(std::sync::mpsc::SendError(Msg::Worked(work))) = tx.send(msg) {
            if retain_on_disconnect.load(Ordering::Acquire) {
                work.retain_completed();
            } else if let Some(note) = work.put_back() {
                log::error!("Trash worker rollback: {note}");
            }
        }
    };
    if spawn("lc-trash-work", job).is_err() {
        app.trash_run = None;
        app.toast_for(ctx, tr("Could not start moving files to the Trash"), 12.0);
    }
}

/// The Erase question's OK, for a run that asked it: those files may be erased. `false`: the
/// question is not this run's (a run asks it after its work instead).
pub fn answer_erase(app: &mut LightcraftApp, ids: &[u64]) -> bool {
    let Some(TrashRun { stage: Stage::Asking { ids: asked, shown: true, answer, .. }, .. }) = app.trash_run.as_mut() else { return false };
    if asked.as_slice() != ids {
        return false;
    }
    *answer = Some(true);
    true
}

/// Whether the dialog up is an Erase question.
fn erase_question_up(app: &LightcraftApp) -> bool {
    matches!(app.ui.dialog, Some(Dialog::TrashFiles(TrashAsk::Erase { .. })))
}

fn say_stopped(app: &mut LightcraftApp, ctx: &egui::Context, n: usize) {
    app.toast_for(ctx, tr_format!("Stopped: photos not reached stay in the library: {n}", n = n), 12.0);
}

/// Ask the Erase question a finished run left (`trash_erase_later`) once no other dialog is up
/// and no other run is at work (its OK starts a run of its own); dropped when another library was
/// opened meanwhile (those ids are other photos there).
pub fn ask_erase_later(app: &mut LightcraftApp) {
    if app.ui.dialog.is_some() || app.trash_run.is_some() || app.quit_waiting_for_trash.is_some() {
        return;
    }
    let Some((mut ids, library, marks)) = app.trash_erase_later.take() else { return };
    // (a run since may have taken some of them out)
    ids.retain(|id| app.session.catalog.photo(PhotoId(*id)).is_some());
    if library == app.session.library_generation() && !ids.is_empty() {
        let since = app.tick_now();
        app.ui.dialog = Some(Dialog::TrashFiles(TrashAsk::Erase { ids, since, library, originals: Arc::new(marks) }));
    }
}

/// Follow the run (called every frame): hand what the workers did to the library, ask the
/// Erase question, and say how it went.
pub fn poll(app: &mut LightcraftApp, ctx: &egui::Context) {
    ask_erase_later(app);
    let generation = app.session.library_generation();
    // a question left open across a library switch (no run behind it): its ids name other photos
    // here, and it would list their files
    if let Some(Dialog::TrashFiles(TrashAsk::Trash { library, .. } | TrashAsk::Erase { library, .. })) = &app.ui.dialog
        && *library != generation
        && app.trash_run.is_none()
    {
        app.ui.dialog = None;
        app.toast_for(ctx, tr("Another library was opened since the question came up: nothing was moved to the Trash or erased"), 12.0);
    }
    let Some(run) = app.trash_run.as_mut() else { return };
    ctx.request_repaint_after(Duration::from_millis(100));
    // another library was opened: these ids are other photos there
    if run.library != generation && !run.stopping {
        run.cancel.store(true, Ordering::Relaxed);
        if let Stage::Asking { shown, .. } = run.stage {
            app.trash_run = None;
            if shown && erase_question_up(app) {
                app.ui.dialog = None;
            }
            app.toast_for(ctx, tr("Another library was opened since the question came up: nothing was moved to the Trash or erased"), 12.0);
            return;
        }
        // (the worker hands over what it has after the file in hand)
        run.stopping = true;
    }
    // the row's ✕ while the question is up: nothing moved
    if matches!(run.stage, Stage::Asking { .. }) && run.cancel.load(Ordering::Relaxed) {
        let (planned, shown) = (run.planned, matches!(run.stage, Stage::Asking { shown: true, .. }));
        app.trash_run = None;
        if shown && erase_question_up(app) {
            app.ui.dialog = None;
        }
        say_stopped(app, ctx, planned);
        return;
    }
    if !matches!(run.stage, Stage::Asking { .. }) {
        let msg = match run.rx.try_recv() {
            Ok(msg) => msg,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Msg::Crashed(format!("{WHAT} failed unexpectedly")),
        };
        received(app, ctx, msg);
        return;
    }
    let now = app.tick_now();
    let up = erase_question_up(app);
    let free = app.ui.dialog.is_none();
    let Some(run) = app.trash_run.as_mut() else { return };
    let library = run.library;
    let Stage::Asking { ids, shown, answer, .. } = &mut run.stage else { return };
    if !*shown {
        if free {
            app.ui.dialog = Some(Dialog::TrashFiles(TrashAsk::Erase { ids: ids.clone(), since: now, library, originals: Arc::default() }));
            *shown = true;
        }
        return;
    }
    let erase = match answer {
        Some(true) => ids.clone(),
        // Cancel, Escape, or another dialog took its place: those photos stay
        _ if !up => Vec::new(),
        _ => return,
    };
    let Stage::Asking { plan, survey, .. } = std::mem::replace(&mut run.stage, Stage::Surveying) else { return };
    start_work(app, ctx, *plan, survey, &erase);
}

fn received(app: &mut LightcraftApp, ctx: &egui::Context, msg: Msg) {
    let Some(run) = app.trash_run.as_mut() else { return };
    match msg {
        Msg::Surveyed(surveyed) => {
            if run.stopping {
                app.trash_run = None;
                app.toast_for(ctx, tr("Another library was opened since the question came up: nothing was moved to the Trash or erased"), 12.0);
                return;
            }
            if run.cancel.load(Ordering::Relaxed) {
                let planned = run.planned;
                app.trash_run = None;
                say_stopped(app, ctx, planned);
                return;
            }
            let Some((mut plan, survey)) = surveyed else {
                app.trash_run = None;
                app.toast_for(ctx, tr("The original files changed. Review Move Files to Trash again. No files were moved."), 12.0);
                return;
            };
            if let Err(e) = plan.resolve(&app.session, &survey) {
                app.trash_run = None;
                app.toast_for(ctx, e.to_string(), 12.0);
                return;
            }
            if let Some(erase) = run.erase.clone() {
                start_work(app, ctx, plan, survey, &erase);
                return;
            }
            let ids = survey.no_trash_ids(&plan);
            if ids.is_empty() {
                start_work(app, ctx, plan, survey, &[]);
                return;
            }
            run.asked.extend(ids.iter().copied());
            run.guard.detail(tr("Waiting for an answer"));
            run.stage = Stage::Asking { plan: Box::new(plan), survey, ids, shown: false, answer: None };
        }
        Msg::Worked(mut work) => {
            let Some(run) = app.trash_run.take() else { return };
            if run.stopping {
                let text = match work.put_back() {
                    Some(note) => tr_format!("Another library was opened while files were moving to the Trash: {note}", note = note),
                    None => tr("Another library was opened while files were moving to the Trash: they were put back").to_string(),
                };
                app.toast_for(ctx, text, 12.0);
                return;
            }
            let pending = run.erase.is_none().then(|| work.take_pending());
            let mut applied = None;
            let result = app.session.execute_fn(COMMAND, |s| {
                applied = Some(work.finish(s, COMMAND)?);
                Ok(Value::Null)
            });
            let save_error = match result {
                Ok(_) => None,
                Err(e @ EngineError::NotSaved(_)) if applied.is_some() => {
                    // The finish report below already announces the save failure.
                    app.ui.unsaved_seen = app.session.unsaved().is_some();
                    Some(e.to_string())
                }
                Err(e) => {
                    app.toast_for(ctx, e.to_string(), 12.0);
                    return;
                }
            };
            if let Some(r) = applied {
                crate::panels::trash_files::report(app, ctx, &r, &run.asked, run.library, pending, save_error);
            }
        }
        Msg::Crashed(why) => {
            app.trash_run = None;
            app.toast_for(ctx, why, 12.0);
        }
    }
}

/// The file work of an Undo (`undo`) or Redo of a Move Files to Trash step, off the window's
/// thread, under a row in the activity stack (the row has no ✕: the work can't stop half-way).
/// The step's history entry waits for it; the library records what reverses it when it reports back.
pub(crate) fn start_history(app: &mut LightcraftApp, files: HistoryFiles, undo: bool) {
    let label = if undo { "Putting files back from the Trash" } else { "Moving files to the Trash" };
    // (kept here until the worker takes it, so that a thread that can't start doesn't leave the entry waiting)
    let slot = Arc::new(Mutex::new(Some(files)));
    let worker = slot.clone();
    let work = move || worker.lock().ok().and_then(|mut files| files.take()).map(HistoryFiles::run);
    let spawned = crate::tasks::spawn(app, label, Some("trashHistory"), work, |app, _, done| {
        if let Some(done) = done {
            finish_history(app, done);
        }
    });
    if spawned.is_err()
        && let Some(files) = slot.lock().ok().and_then(|mut files| files.take())
    {
        finish_history(app, files.run());
    }
}

/// Record what the file work of an Undo or Redo did, and say what could not be done.
fn finish_history(app: &mut LightcraftApp, done: HistoryDone) {
    if let Some(note) = done.finish(&mut app.session) {
        let until = app.tick_now() + 12.0;
        app.ui.toast = Some((tr(&note).to_string(), until, None));
    }
}

/// Delay a normal quit until frame polling can settle the cancelled run (or the file work of an
/// Undo or Redo, which is short and does not stop).
pub(crate) fn defer_quit(app: &mut LightcraftApp) -> bool {
    if app.quit_force_trash {
        return false;
    }
    let Some(run) = &app.trash_run else {
        if !app.session.trash_busy() {
            return false;
        }
        app.quit_waiting_for_trash = Some(app.tick_now());
        return true;
    };
    run.cancel.store(true, Ordering::Relaxed);
    app.quit_waiting_for_trash = Some(app.tick_now());
    true
}

/// When frames have already stopped, give cancelled file work a short chance to report back.
/// A same-library worker detached at this point keeps its completed moves in the Trash.
pub(crate) fn settle_at_exit(app: &mut LightcraftApp) {
    let Some(run) = app.trash_run.take() else { return };
    run.cancel.store(true, Ordering::Relaxed);
    if matches!(run.stage, Stage::Asking { shown: true, .. }) && erase_question_up(app) {
        app.ui.dialog = None;
    }
    let Stage::Working { retain_on_disconnect } = &run.stage else { return };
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
            if let Err(e) = app.session.execute_fn(COMMAND, |s| work.finish(s, COMMAND)) {
                log::error!("quit: finishing Move Files to Trash: {e}");
            }
        }
        Ok(Msg::Crashed(why)) => log::error!("quit: {why}"),
        Ok(Msg::Surveyed(..)) => log::error!("quit: the Trash worker stopped without reporting its result"),
        Err(e) => {
            retain_on_disconnect.store(true, Ordering::Release);
            log::warn!(
                "quit: could not collect the Trash worker's result ({e}); completed file moves stay in the Trash and may still be listed in the library"
            );
        }
    }
}
