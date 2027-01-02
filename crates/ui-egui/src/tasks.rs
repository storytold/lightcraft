//! Background tasks for commands whose file-system work can take long on a slow or offline drive
//! (Find Missing Photos walking a folder, listing the auto-import folder…): the work runs on a
//! worker thread and its result is applied on the UI thread between frames, so the window keeps
//! answering. Imports, scans, exports and preview builds have their own tasks with progress. A task the user started
//! (Find Missing Photos) shows in the activity stack while it runs; quiet ones (the auto-import listing) don't.

use std::sync::mpsc::{Receiver, TryRecvError, channel};

use crate::LightcraftApp;

/// Applies a task's result to the app (on the UI thread).
type Finish = Box<dyn FnOnce(&mut LightcraftApp, &egui::Context) + Send>;

/// Writes how far a task is into its row; told the library open now ([`lightcraft_engine::Session::library_generation`]).
type Follow = Box<dyn Fn(&lightcraft_engine::activity::TaskGuard, u64) + Send>;

struct Task {
    label: String,
    kind: Option<&'static str>,
    rx: Receiver<Finish>,
    /// Its row in the activity stack (none for quiet tasks); goes with the task.
    guard: Option<lightcraft_engine::activity::TaskGuard>,
    /// Brings the row up to date ([`follow`]).
    follow: Option<Follow>,
    /// The library it works for, when it was said ([`follow`]).
    library: Option<u64>,
    /// Its ✕'s flag, and what ends the task once that is set, whether or not the worker ever does ([`spawn_stoppable`]).
    stop: Option<(std::sync::Arc<std::sync::atomic::AtomicBool>, Finish)>,
}

/// The background tasks in flight.
#[derive(Default)]
pub struct Tasks {
    running: Vec<Task>,
    /// Repaints the window when a task finishes (set every frame).
    pub(crate) repaint: Option<egui::Context>,
    /// The Smart Preview status queries in flight, as (library generation, photo id).
    pub(crate) smart_status: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<(u64, lightcraft_catalog::PhotoId)>>>,
    /// The control request whose command is being run, for a command that finishes in a task (a Redo of Convert to
    /// DNG that reads the DNG again first, Export with Previous checking its folder, Open Original checking its
    /// files): the task takes it and answers it when it ends.
    pub(crate) reply_later: Option<std::sync::mpsc::Sender<serde_json::Value>>,
}

impl Tasks {
    pub fn is_empty(&self) -> bool {
        self.running.is_empty()
    }

    /// How many tasks called `label` are running.
    pub(crate) fn count(&self, label: &str) -> usize {
        self.running.iter().filter(|t| t.label == label).count()
    }

    /// What is running (`ui.inspect` → `tasks`).
    pub fn labels(&self) -> Vec<String> {
        self.running.iter().map(|t| t.label.clone()).collect()
    }

    pub fn is_running(&self, label: &str) -> bool {
        self.running.iter().any(|t| t.label == label)
    }

    /// Whether a task called `label` that works for the library `library` is running ([`follow`]).
    pub(crate) fn is_running_for(&self, label: &str, library: u64) -> bool {
        self.running.iter().any(|t| t.label == label && t.library == Some(library))
    }
}

/// Run `work` on a worker thread, then `done(app, ctx, result)` on the UI thread (in the browser
/// build, which has no threads, `work` runs at once and `done` on the next frame). With `kind`, the
/// activity stack shows `label` meanwhile, without a count and without ✕ (the work can't be stopped).
pub fn spawn<T: Send + 'static>(
    app: &mut LightcraftApp,
    label: &str,
    kind: Option<&'static str>,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut LightcraftApp, &egui::Context, T) + Send + 'static,
) -> Result<(), String> {
    let guard = kind.map(|k| app.session.activity.start(k, label, lightcraft_engine::activity::Cancel::No));
    start(app, label, kind, guard, work, done)
}

/// [`spawn`] for a task with progress that can stop: its row (`kind`, `label`) adopts `cancel`,
/// the flag `work` checks, so the row's ✕ and `activity.cancel` stop it; `work` reports progress
/// through the handle it is given.
pub fn spawn_tracked<T: Send + 'static>(
    app: &mut LightcraftApp,
    label: &str,
    kind: &'static str,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    work: impl FnOnce(lightcraft_engine::activity::TaskHandle) -> T + Send + 'static,
    done: impl FnOnce(&mut LightcraftApp, &egui::Context, T) + Send + 'static,
) -> Result<(), String> {
    let guard = app.session.activity.start(kind, label, lightcraft_engine::activity::Cancel::Flag(cancel));
    let handle = guard.handle();
    start(app, label, Some(kind), Some(guard), move || work(handle), done)
}

/// [`spawn`] for work that may never end, as on a network share that doesn't answer: its row's ✕ (and `activity.cancel`)
/// ends the task on the next frame, `done` getting `stopped`, and what the worker still brings after that is dropped.
/// `work` gets the ✕'s flag, to leave the disk alone as soon as it can.
pub(crate) fn spawn_stoppable<T: Send + 'static>(
    app: &mut LightcraftApp,
    label: &str,
    kind: &'static str,
    work: impl FnOnce(&std::sync::atomic::AtomicBool) -> T + Send + 'static,
    stopped: T,
    done: impl FnOnce(&mut LightcraftApp, &egui::Context, T) + Send + 'static,
) -> Result<(), String> {
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let guard = app.session.activity.start(kind, label, lightcraft_engine::activity::Cancel::Flag(cancel.clone()));
    // (for whichever comes first, the worker's end or the ✕)
    let done = std::sync::Arc::new(std::sync::Mutex::new(Some(done)));
    let end = move |app: &mut LightcraftApp, ctx: &egui::Context, t: T| {
        let done = done.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(done) = done {
            done(app, ctx, t);
        }
    };
    let (flag, ended) = (cancel.clone(), end.clone());
    start(app, label, Some(kind), Some(guard), move || work(&flag), ended)?;
    if let Some(task) = app.tasks.running.last_mut() {
        task.stop = Some((cancel, Box::new(move |app: &mut LightcraftApp, ctx: &egui::Context| end(app, ctx, stopped))));
    }
    Ok(())
}

/// Every frame until the task just started is done, `each` brings its row up to date: for work that counts what it did
/// itself, rather than through the handle [`spawn_tracked`] gives it. The task works for the library `library`
/// ([`Tasks::is_running_for`]); `each` is told the library open now, for work to stop once its own is closed.
pub(crate) fn follow(app: &mut LightcraftApp, library: u64, each: impl Fn(&lightcraft_engine::activity::TaskGuard, u64) + Send + 'static) {
    if let Some(task) = app.tasks.running.last_mut() {
        task.library = Some(library);
        task.follow = Some(Box::new(each));
    }
}

/// Run `work` on a worker thread and list it in `app.tasks` with its activity row (if any).
fn start<T: Send + 'static>(
    app: &mut LightcraftApp,
    label: &str,
    kind: Option<&'static str>,
    guard: Option<lightcraft_engine::activity::TaskGuard>,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut LightcraftApp, &egui::Context, T) + Send + 'static,
) -> Result<(), String> {
    let (tx, rx) = channel::<Finish>();
    let repaint = app.tasks.repaint.clone();
    let job = move || {
        let t = work();
        let _ = tx.send(Box::new(move |app: &mut LightcraftApp, ctx: &egui::Context| done(app, ctx, t)));
        if let Some(c) = repaint {
            c.request_repaint_of(egui::ViewportId::ROOT);
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new().name(format!("lc-task-{label}")).spawn(job).map_err(|e| format!("{label}: could not start: {e}"))?;
    #[cfg(target_arch = "wasm32")]
    job();
    app.tasks.running.push(Task { label: label.to_string(), kind, rx, guard, follow: None, library: None, stop: None });
    Ok(())
}

/// Start `job` on a worker thread called `name` (`lc-…`: a thread dump tells it from the others);
/// in the browser build, which has no threads, run it at once. `Err` when the thread can't start
/// (the system is out of threads or memory): `job` is dropped unrun, so a caller starts its
/// worker before it changes any state the worker's result would go with.
pub(crate) fn worker(name: &str, job: impl FnOnce() + Send + 'static) -> Result<(), String> {
    #[cfg(test)]
    if refused::take() {
        return Err("could not start: refused by the test".into());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::thread::Builder::new().name(name.into()).spawn(job).map(drop).map_err(|e| format!("could not start: {e}"))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = name;
        job();
        Ok(())
    }
}

/// What [`worker_with`] gives back: `Ok` once the thread runs; otherwise why it couldn't start, and
/// the job's input, which it never got.
pub(crate) type WorkerStart<T> = Result<(), (String, Option<T>)>;

/// [`worker`] for a job that works on `input`, which it gets once its thread runs. When the thread
/// can't start, `input` comes back with the error (`None` only if the job somehow ran), so what it
/// took from the session (a scan's probe cache) can go back.
pub(crate) fn worker_with<T: Send + 'static>(name: &str, input: T, job: impl FnOnce(T) + Send + 'static) -> WorkerStart<T> {
    use std::sync::{Arc, Mutex, PoisonError};
    let slot = Arc::new(Mutex::new(Some(input)));
    let theirs = Arc::clone(&slot);
    let started = worker(name, move || {
        let input = theirs.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(input) = input {
            job(input);
        }
    });
    // (a job that didn't start was dropped unrun: `input` is still in the slot)
    started.map_err(|e| (e, slot.lock().unwrap_or_else(PoisonError::into_inner).take()))
}

/// Block until the worker of task `label` has finished, leaving its result for the next [`poll`].
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn wait_until_ready(app: &mut LightcraftApp, label: &str) {
    for t in app.tasks.running.iter_mut().filter(|t| t.label == label) {
        if let Ok(finish) = t.rx.recv() {
            let (tx, rx) = channel::<Finish>();
            let _ = tx.send(finish);
            t.rx = rx;
        }
    }
}

/// Apply finished tasks (called every frame).
pub fn poll(app: &mut LightcraftApp, ctx: &egui::Context) {
    app.tasks.repaint = Some(ctx.clone());
    poll_matching(app, ctx, None);
    if !app.tasks.is_empty() {
        ctx.request_repaint_after(crate::progress::BACKGROUND_REFRESH);
    }
}

/// Settle only work of the given kind when the host can no longer run a frame.
pub(crate) fn poll_kind(app: &mut LightcraftApp, ctx: &egui::Context, kind: &'static str) {
    poll_matching(app, ctx, Some(kind));
}

fn poll_matching(app: &mut LightcraftApp, ctx: &egui::Context, kind: Option<&'static str>) {
    let mut i = 0;
    while i < app.tasks.running.len() {
        if kind.is_some() && app.tasks.running[i].kind != kind {
            i += 1;
            continue;
        }
        // (before a result is looked for: one that a stopped search still brought isn't used)
        if app.tasks.running[i].stop.as_ref().is_some_and(|(cancel, _)| cancel.load(std::sync::atomic::Ordering::Relaxed)) {
            if let Some((_, stop)) = app.tasks.running.remove(i).stop {
                stop(app, ctx);
            }
            continue;
        }
        match app.tasks.running[i].rx.try_recv() {
            Ok(finish) => {
                app.tasks.running.remove(i);
                finish(app, ctx);
            }
            Err(TryRecvError::Empty) => {
                let task = &app.tasks.running[i];
                if let (Some(follow), Some(guard)) = (&task.follow, &task.guard) {
                    follow(guard, app.session.library_generation());
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                }
                i += 1;
            }
            Err(TryRecvError::Disconnected) => {
                // the worker died (a panic, already logged)
                let t = app.tasks.running.remove(i);
                app.toast(ctx, crate::i18n::tr_format!("{} failed", t.label));
            }
        }
    }
}

/// Wait for every task and apply it (tests, and commands asked to `wait`). `false` on timeout.
pub fn wait(app: &mut LightcraftApp, ctx: &egui::Context, timeout: std::time::Duration) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let t0 = std::time::Instant::now();
        loop {
            poll(app, ctx);
            if app.tasks.is_empty() {
                return true;
            }
            if t0.elapsed() > timeout {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        // tasks ran inline: their results are already waiting
        let _ = timeout;
        poll(app, ctx);
        app.tasks.is_empty()
    }
}

/// Wait for a specific task by label and apply finished tasks. Returns `true` once the labeled
/// task finishes (or is removed), or `false` on timeout. Other background tasks may continue running.
pub fn wait_for(app: &mut LightcraftApp, ctx: &egui::Context, label: &str, timeout: std::time::Duration) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let t0 = std::time::Instant::now();
        loop {
            poll(app, ctx);
            if !app.tasks.is_running(label) {
                return true;
            }
            if t0.elapsed() > timeout {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = timeout;
        poll(app, ctx);
        !app.tasks.is_running(label)
    }
}

/// Tests make [`worker`] fail as when the system can't start a thread.
#[cfg(test)]
pub(crate) mod refused {
    use std::cell::Cell;

    thread_local! {
        static NEXT: Cell<usize> = const { Cell::new(0) };
    }

    /// The next `n` workers started from this thread fail to start.
    pub(crate) fn next(n: usize) {
        NEXT.with(|c| c.set(n));
    }

    pub(super) fn take() -> bool {
        NEXT.with(|c| {
            let n = c.get();
            c.set(n.saturating_sub(1));
            n > 0
        })
    }
}
