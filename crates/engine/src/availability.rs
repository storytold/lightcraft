//! Is a file there? — answered without blocking the caller.
//!
//! On a sleeping NAS, a dropped share or a USB drive spinning up, one `stat` can take as long as
//! the OS or SMB timeout. The UI asks about files every frame (grid cells, the Info panel, the
//! Missing Photos view), so in the app the answers come from a cache that a worker thread fills
//! ([`Availability::run_in_background`]): an unknown file is reported as `None` ("assume it is
//! there"; the render worker finds out if it isn't), known answers are rechecked after
//! [`RECHECK`]. Everywhere else (CLI, MCP, tests) the default is synchronous: every question is a
//! fresh check, as before.
//!
//! A second worker can check a list of files, such as every library photo's, now and then
//! ([`Availability::sweep`]), one at a time, starting no check while something is asked. That is
//! for the Missing Photos count ([`Availability::is_gone`]): one stream of checks on a share, not
//! one per thing that wants to know. The app starts the sweeps; nothing here does. The sweep has a
//! thread of its own so that a check of it that hangs (a dropped share) holds up no answer to what
//! is asked: at most that one check runs beside the one for what is asked.
//!
//! A sweep of a large library on a share takes tens of minutes, and its `stat`s compete with the
//! reads of an import or a scan on the same share. So its worker starts no check while the
//! caller says files are busy ([`Availability::sweep_yields_to`]); what is asked still gets
//! answered, and the sweep goes on where it stopped when the work ends.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Checks whether a path exists (injectable: tests use a slow one).
pub type ExistsProbe = Arc<dyn Fn(&str) -> bool + Send + Sync>;
/// Called (from the worker) when an answer changed, e.g. to repaint the UI (a sweep's first look
/// at a file that is there and that nobody visible asked about changes no answer anyone sees, so
/// it wakes nobody).
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// Whether file work that a sweep should not compete with is going on.
pub type Busy = Arc<dyn Fn() -> bool + Send + Sync>;

/// How often a sweep that is giving way looks whether the work has ended.
const YIELD_POLL: Duration = Duration::from_millis(250);

/// How long a cached answer is used before it is checked again (it is still returned meanwhile).
pub const RECHECK: Duration = Duration::from_secs(15);

/// Whether `path` can be read: `check_read` first, then whether the file is there.
///
/// A path outside the automation roots and a path that is not there both come back false, so a
/// caller cannot tell those two apart.
fn fs_exists(path: &str) -> bool {
    // the browser build has no file system: its originals are always "there"
    cfg!(target_arch = "wasm32") || (crate::file_access::check_read(path).is_ok() && std::path::Path::new(path).exists())
}

#[derive(Default)]
struct State {
    /// path → (exists, when checked)
    known: HashMap<String, (bool, std::time::Instant)>,
    queue: VecDeque<String>,
    /// A visible request for an already queued path upgrades it to wake the window.
    queued: HashMap<String, bool>,
    /// What a sweep has left to check: after the queue, whatever it holds.
    sweep: VecDeque<String>,
    /// The files found not there (and not found there since).
    gone: HashSet<String>,
    /// Whether the worker for what is asked runs: something asked waits or is being checked.
    ask_worker: bool,
    /// Whether the worker for the sweeps runs.
    sweep_worker: bool,
    /// Probes in flight and whether a write or delete made their answers obsolete.
    ask_probe: Option<InFlight>,
    sweep_probe: Option<InFlight>,
    /// The roots that were in force where each asked path was queued: the worker has none of its own.
    scopes: HashMap<String, crate::file_access::Handoff>,
    /// The roots in force where the sweep under way was started.
    sweep_scope: crate::file_access::Handoff,
    /// Whose roots the answers in `known` were found under ([`crate::file_access::Handoff::id`]).
    known_for: usize,
    /// Bumped when the sweep under way is dropped for another one ([`Availability::restart_sweeps`]).
    sweep_epoch: u64,
    /// Whether file work a sweep gives way to is going on.
    busy: Option<Busy>,
    /// Bumped whenever a file is found gone, or found back.
    gone_generation: u64,
    /// The latest files found gone or back, each with the generation that change made, oldest first
    /// ([`Availability::gone_changes_since`]).
    gone_log: VecDeque<(u64, String)>,
    /// Changes up to this generation are no longer all in `gone_log`.
    gone_log_floor: u64,
}

struct InFlight {
    path: String,
    invalidated: bool,
}

/// The most changes of the files found gone remembered; older ones are answered with "anything may have changed".
const MAX_GONE_LOG: usize = 8192;

impl State {
    fn invalidate_probes(&mut self, path: &str) {
        for probe in [&mut self.ask_probe, &mut self.sweep_probe].into_iter().flatten() {
            if probe.path == path {
                probe.invalidated = true;
            }
        }
    }

    /// Keep the answer for `path`: whether it differs from the one known before, and whether the
    /// file was found gone or back by it.
    fn record(&mut self, path: String, ok: bool) -> (bool, bool) {
        let gone_changed = if ok { self.gone.remove(&path) } else { self.gone.insert(path.clone()) };
        if gone_changed {
            self.note_gone_change(path.clone());
        }
        let prev = self.known.insert(path, (ok, std::time::Instant::now()));
        (prev.map(|p| p.0) != Some(ok), gone_changed)
    }

    /// `path` was found gone or back.
    fn note_gone_change(&mut self, path: String) {
        self.gone_generation += 1;
        self.gone_log.push_back((self.gone_generation, path));
        if self.gone_log.len() > MAX_GONE_LOG
            && let Some((g, _)) = self.gone_log.pop_front()
        {
            self.gone_log_floor = self.gone_log_floor.max(g);
        }
    }
}

impl State {
    /// Note whose roots the next answers are found under. An answer found under one set of roots is not
    /// another's, so the cache and the work waiting for it are forgotten when the asker changes.
    fn adopt(&mut self, scope: &crate::file_access::Handoff) {
        if self.known_for != scope.id() {
            self.known.clear();
            if !self.gone.is_empty() {
                self.gone.clear();
                self.gone_generation += 1;
                self.gone_log.clear();
                self.gone_log_floor = self.gone_generation;
            }
            self.queued.clear();
            self.queue.clear();
            self.sweep.clear();
            self.scopes.clear();
            self.known_for = scope.id();
        }
    }
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// File availability, synchronous or cached + background-checked. Cloning shares the cache.
#[derive(Clone)]
pub struct Availability {
    probe: ExistsProbe,
    background: Option<Waker>,
    /// This caller only needs to warm the cache. Other clones can still request immediate answers.
    prefetch: bool,
    state: Arc<Mutex<State>>,
    /// Signalled when the worker for what is asked has nothing left (the sweep's worker waits).
    asked_done: Arc<Condvar>,
}

impl Default for Availability {
    fn default() -> Self {
        Self { probe: Arc::new(fs_exists), background: None, prefetch: false, state: Arc::default(), asked_done: Arc::default() }
    }
}

impl std::fmt::Debug for Availability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Availability").field("background", &self.background.is_some()).finish()
    }
}

impl Availability {
    /// Replace the existence check (tests: a slow or counting probe). Forgets cached answers.
    pub fn set_probe(&mut self, probe: ExistsProbe) {
        self.probe = probe;
        let mut st = lock(&self.state);
        st.known.clear();
        st.gone.clear();
        st.gone_generation += 1;
        // (every file may have changed)
        st.gone_log.clear();
        st.gone_log_floor = st.gone_generation;
    }

    /// Answer from the cache and check on a worker thread from now on; `wake` runs when an
    /// answer changed. No effect in the browser build (no threads, no file system).
    pub fn run_in_background(&mut self, wake: Waker) {
        if cfg!(target_arch = "wasm32") {
            return;
        }
        self.background = Some(wake);
    }

    /// The sweep starts no check while `busy` says so (the caller's import, scan or Local read in
    /// flight); asked files are answered all the same, and the sweep resumes where it was left when
    /// `busy` turns false. `busy` should read state that a task's guard owns (the activity stack), so
    /// a task that never ends cleanly can't hold the sweep for good.
    pub fn sweep_yields_to(&self, busy: Busy) {
        lock(&self.state).busy = Some(busy);
    }

    /// The existence check itself (blocking: for worker threads, e.g. the Rename preview's).
    pub fn probe(&self) -> ExistsProbe {
        self.probe.clone()
    }

    pub fn is_background(&self) -> bool {
        self.background.is_some()
    }

    /// Forget a changed file and refuse any probe that began before the change. A queued or
    /// in-flight request is rechecked; otherwise the next caller queues it. Never performs I/O.
    pub fn invalidate(&self, path: &str) {
        let mut st = lock(&self.state);
        st.known.remove(path);
        if st.gone.remove(path) {
            st.note_gone_change(path.to_string());
        }
        st.invalidate_probes(path);
        drop(st);
        if let Some(wake) = &self.background {
            wake();
        }
    }

    /// A handle for work that has its own progress wake, sharing the same cache and worker.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn for_prefetch(&self) -> Self {
        Self { prefetch: true, ..self.clone() }
    }

    /// Does `path` exist? Synchronous mode: checked now. Background mode: the cached answer
    /// (`None` while unknown); unknown or stale answers are queued for the worker.
    pub fn exists(&self, path: &str) -> Option<bool> {
        let Some(wake) = &self.background else {
            return Some((self.probe)(path));
        };
        let scope = crate::file_access::handoff();
        let mut st = lock(&self.state);
        st.adopt(&scope);
        let now = std::time::Instant::now();
        let cached = st.known.get(path).copied();
        if cached.is_none_or(|(_, at)| now.saturating_duration_since(at) >= RECHECK) {
            if let Some(notify) = st.queued.get_mut(path) {
                *notify |= !self.prefetch;
            } else {
                st.queued.insert(path.to_string(), !self.prefetch);
                st.scopes.insert(path.to_string(), scope);
                st.queue.push_back(path.to_string());
            }
        }
        // (an earlier question may still wait, if no thread could be started for it)
        if !st.queue.is_empty() {
            self.start_asking(st, wake);
        }
        cached.map(|c| c.0)
    }

    /// `path` is there now (a file put back by this app): the cache says so at once, instead of
    /// keeping a "gone" answer until the next check. Wakes the UI when that changes an answer.
    /// No effect in synchronous mode, which checks every time.
    pub fn found(&self, path: &str) {
        let Some(wake) = &self.background else { return };
        let scope = crate::file_access::handoff();
        let changed = {
            let mut st = lock(&self.state);
            st.adopt(&scope);
            st.invalidate_probes(path);
            let was_gone = st.gone.remove(path);
            if was_gone {
                st.note_gone_change(path.to_string());
            }
            // (unknown until now is a change to whoever visible waits for it: its check, made
            // obsolete here or finding nothing new, won't wake)
            let asked = st.queued.get(path) == Some(&true);
            let before = st.known.insert(path.to_string(), (true, std::time::Instant::now()));
            was_gone || before.map_or(asked, |(there, _)| !there)
        };
        if changed {
            wake();
        }
    }

    /// Is `path` known to exist, asked where nothing may wait on a file system (a frame, a query)?
    /// Background mode: as [`Availability::exists`], the cached answer (`None` while unknown; an
    /// unknown or stale one is queued for the worker). Synchronous mode checks nothing and has no
    /// cache: `None`, except in the browser build, which has no file system to wait on and whose
    /// originals are always there.
    pub fn known(&self, path: &str) -> Option<bool> {
        if self.background.is_some() {
            return self.exists(path);
        }
        cfg!(target_arch = "wasm32").then_some(true)
    }

    /// Known to be missing (unknown counts as present).
    pub fn is_offline(&self, path: &str) -> bool {
        self.exists(path) == Some(false)
    }

    /// Changes whenever a file is found gone or found back: what [`Availability::is_offline`]
    /// says changed for some file. (A file found there at its first check changes nothing.)
    pub fn gone_generation(&self) -> u64 {
        lock(&self.state).gone_generation
    }

    /// The files found gone or back after generation `since` (a [`Availability::gone_generation`] read
    /// earlier), with the generation they bring things to: a file may be named more than once. `None`
    /// when too much changed since to say which (or the checks were replaced): any file may have.
    /// What the Missing Photos count follows file by file, instead of looking at every photo again.
    pub fn gone_changes_since(&self, since: u64) -> Option<(u64, Vec<String>)> {
        let st = lock(&self.state);
        if since < st.gone_log_floor {
            return None;
        }
        let paths = st.gone_log.iter().filter(|(g, _)| *g > since).map(|(_, p)| p.clone()).collect();
        Some((st.gone_generation, paths))
    }

    /// Paths waiting for the worker.
    pub fn pending(&self) -> usize {
        lock(&self.state).queue.len()
    }

    /// Check `paths` too, in the background and after whatever is asked meanwhile, skipping those
    /// checked less than [`RECHECK`] ago. One sweep at a time: `false` (and nothing queued) while
    /// one is under way, in synchronous mode, or when no thread could be started for it. A sweep's
    /// answers wake only when a file is found gone or back, or when they change the answer for a
    /// file someone visible is waiting for.
    pub fn sweep(&self, paths: Vec<String>) -> bool {
        self.sweep_checked(None, paths)
    }

    /// Start a sweep of `paths` under the roots in force here, unless one is under way or `epoch` is no longer current.
    fn sweep_checked(&self, epoch: Option<u64>, paths: Vec<String>) -> bool {
        let Some(wake) = &self.background else { return false };
        let mut st = lock(&self.state);
        // (a collector that is out of date changes nothing, not even whose answers the cache holds)
        if epoch.is_some_and(|e| e != st.sweep_epoch) {
            return false;
        }
        // (then, before the sweep is assigned: a change of roots drops what was queued for the old ones, and must not
        // drop this sweep with it)
        let scope = crate::file_access::handoff();
        st.adopt(&scope);
        if !st.sweep.is_empty() {
            return false;
        }
        st.sweep = paths.into();
        st.sweep_scope = scope;
        self.start_sweeping(&mut st, wake)
    }

    /// Drop what the sweep under way has left (another library was opened: its files are not the
    /// ones to check now) and say which sweeps may start from here ([`Availability::sweep_in`]): a
    /// list of files being made for the old one is then refused, and the check the old one has
    /// under way records nothing.
    pub fn restart_sweeps(&self) -> u64 {
        let mut st = lock(&self.state);
        st.sweep.clear();
        st.sweep_epoch += 1;
        st.sweep_epoch
    }

    /// [`Availability::sweep`], unless [`Availability::restart_sweeps`] was called since it
    /// returned `epoch`.
    pub fn sweep_in(&self, epoch: u64, paths: Vec<String>) -> bool {
        self.sweep_checked(Some(epoch), paths)
    }

    /// Whether the file at `path` was found gone (and not found there since): `false` for a file
    /// not checked yet.
    pub fn is_gone(&self, path: &str) -> bool {
        lock(&self.state).gone.contains(path)
    }

    /// How many files are found gone.
    pub fn gone_len(&self) -> usize {
        lock(&self.state).gone.len()
    }

    /// Ask the UI for a frame (what the worker does when an answer changed), for work made for it
    /// on another thread.
    pub fn wake(&self) {
        if let Some(w) = &self.background {
            w();
        }
    }

    /// What the sweep under way has left to check (0: none under way, though its last file may still
    /// be in flight).
    pub fn sweeping(&self) -> usize {
        lock(&self.state).sweep.len()
    }

    /// Whether every check asked for or swept is done and its answer recorded: none waiting and,
    /// unlike [`Availability::pending`] and [`Availability::sweeping`] at 0, none under way either.
    pub fn idle(&self) -> bool {
        let st = lock(&self.state);
        // (each worker records its last answer before it finds nothing left and stops)
        !st.ask_worker && !st.sweep_worker && st.queue.is_empty() && st.sweep.is_empty()
    }

    /// Start the worker for what is asked, unless it runs.
    fn start_asking(&self, mut st: MutexGuard<'_, State>, wake: &Waker) {
        if !st.ask_worker {
            st.ask_worker = true;
            drop(st);
            self.spawn_ask_worker(wake.clone());
        }
    }

    /// Start the worker for the sweeps, unless it runs. `false` when no thread could be started:
    /// what was to be swept is dropped then (a sweep nobody works on would refuse every new one).
    /// The caller holds the lock throughout, so no other sweep is taken on for a worker that never
    /// started (the new thread waits for the lock).
    fn start_sweeping(&self, st: &mut State, wake: &Waker) -> bool {
        if !st.sweep_worker {
            match self.spawn_sweep_worker(wake.clone()) {
                Ok(()) => st.sweep_worker = true,
                Err(e) => {
                    log::warn!("missing photos: no thread to check the library's files: {e}");
                    st.sweep.clear();
                }
            }
        }
        st.sweep_worker
    }

    /// Start the thread that answers queued availability questions, each under the roots of whoever asked.
    fn spawn_ask_worker(&self, wake: Waker) {
        let (state, probe, asked_done) = (self.state.clone(), self.probe.clone(), self.asked_done.clone());
        let started = std::thread::Builder::new().name("lc-availability".into()).spawn(move || {
            loop {
                let (path, scope) = {
                    let mut st = lock(&state);
                    let Some(p) = st.queue.pop_front() else {
                        st.ask_worker = false;
                        asked_done.notify_all();
                        return;
                    };
                    // a repeat of a path already taken has no scope left: it is dropped, never run unconfined
                    let Some(scope) = st.scopes.remove(&p) else {
                        continue;
                    };
                    st.ask_probe = Some(InFlight { path: p.clone(), invalidated: false });
                    (p, scope)
                };
                // the worker has no roots of its own: the one that asked decides what may be looked at
                let asker = scope.id();
                let ok = scope.run(|| probe(&path));
                let notify = {
                    let mut st = lock(&state);
                    if st.known_for != asker {
                        // asked under other roots than the cache is for now: leave the new scope's queue untouched
                        false
                    } else {
                        let invalidated = st.ask_probe.take().is_some_and(|p| p.invalidated);
                        if invalidated && !st.known.contains_key(&path) {
                            // Keep the request and its wake preference while it is retried.
                            st.scopes.insert(path.clone(), scope);
                            st.queue.push_back(path);
                            continue;
                        }
                        let notify = st.queued.remove(&path).unwrap_or_default();
                        // A restore supplied a newer answer, so no retry is needed.
                        if invalidated {
                            continue;
                        }
                        let (changed, gone_changed) = st.record(path, ok);
                        notify && (changed || gone_changed)
                    }
                };
                if notify {
                    wake();
                }
            }
        });
        if started.is_err() {
            // try again on the next question
            lock(&self.state).ask_worker = false;
            self.asked_done.notify_all();
        }
    }

    /// Start the thread that runs background availability sweeps under the sweep's roots.
    fn spawn_sweep_worker(&self, wake: Waker) -> std::io::Result<()> {
        let (state, probe, asked_done) = (self.state.clone(), self.probe.clone(), self.asked_done.clone());
        let started = std::thread::Builder::new().name("lc-availability-sweep".into()).spawn(move || {
            loop {
                // the sweep's next file, when nothing asked waits or is being checked (unless it was
                // checked a moment ago)
                let (path, epoch, began, scope) = {
                    let mut st = lock(&state);
                    while st.ask_worker {
                        st = asked_done.wait(st).unwrap_or_else(PoisonError::into_inner);
                    }
                    if let Some(busy) = st.busy.clone().filter(|_| !st.sweep.is_empty()) {
                        drop(st);
                        if busy() {
                            std::thread::sleep(YIELD_POLL);
                            continue;
                        }
                        st = lock(&state);
                        if st.ask_worker {
                            continue;
                        }
                    }
                    loop {
                        let Some(p) = st.sweep.pop_front() else {
                            st.sweep_worker = false;
                            return;
                        };
                        let fresh = st.known.get(&p).is_some_and(|(_, at)| at.elapsed() < RECHECK);
                        // (one still queued here has no thread to check it: the sweep does)
                        if !fresh {
                            st.sweep_probe = Some(InFlight { path: p.clone(), invalidated: false });
                            break (p, st.sweep_epoch, std::time::Instant::now(), st.sweep_scope.clone());
                        }
                    }
                };
                let asker = scope.id();
                let ok = scope.run(|| probe(&path));
                let notify = {
                    let mut st = lock(&state);
                    let invalidated = st.sweep_probe.take().is_some_and(|p| p.invalidated);
                    // the answer of a sweep dropped meanwhile must not pass for a check by the next
                    // one, and it is older than one recorded since this check began
                    let outdated = st.sweep_epoch != epoch || st.known_for != asker || st.known.get(&path).is_some_and(|(_, at)| *at >= began);
                    if outdated {
                        continue;
                    }
                    if invalidated {
                        if !st.ask_worker || !st.queued.contains_key(&path) {
                            st.sweep.push_front(path);
                        }
                        continue;
                    }
                    // asked for while this check ran: the ask worker's answer would then differ from
                    // nothing, so the wake for it is due here
                    let asked = st.queued.get(&path) == Some(&true);
                    let (changed, gone_changed) = st.record(path, ok);
                    gone_changed || (asked && changed)
                };
                if notify {
                    wake();
                }
            }
        });
        started.map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The worker has no roots of its own: it looks under the roots of the thread that asked, and
    /// not under those of whichever thread started it.
    #[test]
    fn the_worker_probes_under_the_roots_of_the_thread_that_asked() {
        use crate::file_access::{AutomationRoots, confine, current};
        let dir = std::env::temp_dir().join(format!("lc-avail-roots-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let roots = AutomationRoots::new(Some(&dir), Some(&dir)).unwrap().unwrap();
        let (asked, confined, done) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (a2, c2, d2) = (asked.clone(), confined.clone(), done.clone());
        let mut a = Availability::default();
        a.set_probe(Arc::new(move |_| {
            a2.fetch_add(1, Ordering::Relaxed);
            if current().is_some() {
                c2.fetch_add(1, Ordering::Relaxed);
            }
            d2.fetch_add(1, Ordering::Relaxed);
            true
        }));
        a.run_in_background(Arc::new(|| {}));
        confine(Some(&roots), || {
            a.exists("/in/the/roots.jpg");
            assert!(a.sweep(vec!["/in/the/sweep.jpg".into()]));
        });
        for _ in 0..200 {
            if done.load(Ordering::Relaxed) >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(asked.load(Ordering::Relaxed), 2, "the asked path and the sweep's");
        assert_eq!(confined.load(Ordering::Relaxed), 2, "both under the roots that were in force where they were asked");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Answers found under one set of roots are not handed to a thread that asks under others.
    #[test]
    fn an_answer_is_not_handed_to_an_asker_with_other_roots() {
        use crate::file_access::{AutomationRoots, confine};
        let dir = std::env::temp_dir().join(format!("lc-avail-scopes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let roots = AutomationRoots::new(Some(&dir), Some(&dir)).unwrap().unwrap();
        let mut a = Availability::default();
        a.set_probe(Arc::new(|_| true));
        a.run_in_background(Arc::new(|| {}));
        let mut answer = None;
        for _ in 0..200 {
            answer = confine(Some(&roots), || a.exists("/a/file.jpg"));
            if answer.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(answer, Some(true), "found under the roots");
        assert_eq!(a.exists("/a/file.jpg"), None, "not the answer of a thread that asks with no roots");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A queued path with no recorded scope is dropped, never probed with no roots at all.
    #[test]
    fn a_queued_path_without_a_scope_is_not_probed() {
        let probed = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = probed.clone();
        let mut a = Availability::default();
        a.set_probe(Arc::new(move |p| {
            seen.lock().unwrap().push(p.to_string());
            true
        }));
        a.run_in_background(Arc::new(|| {}));
        {
            let mut st = lock(&a.state);
            st.queued.insert("/orphan".into(), false);
            st.queue.push_back("/orphan".into());
        }
        let mut answer = None;
        for _ in 0..200 {
            answer = a.exists("/asked");
            if answer.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(answer, Some(true), "the path that was asked with its scope is answered");
        assert_eq!(*probed.lock().unwrap(), vec!["/asked".to_string()], "the orphan was never probed");
    }

    /// A sweep started under other roots than the cache holds is checked, not dropped with the old roots' answers.
    #[test]
    fn a_sweep_under_new_roots_is_checked_without_a_question_first() {
        use crate::file_access::{AutomationRoots, confine};
        let dir = std::env::temp_dir().join(format!("lc-avail-sweep-scope-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let roots = AutomationRoots::new(Some(&dir), Some(&dir)).unwrap().unwrap();
        let probed = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = probed.clone();
        let mut a = Availability::default();
        a.set_probe(Arc::new(move |p| {
            seen.lock().unwrap().push(p.to_string());
            true
        }));
        a.run_in_background(Arc::new(|| {}));
        assert!(confine(Some(&roots), || a.sweep(vec!["/swept/one.jpg".into(), "/swept/two.jpg".into()])), "the sweep starts");
        wait_until("the swept paths are checked", || probed.lock().unwrap().len() == 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn synchronous_by_default() {
        let mut a = Availability::default();
        let n = Arc::new(AtomicUsize::new(0));
        let c = n.clone();
        a.set_probe(Arc::new(move |p| {
            c.fetch_add(1, Ordering::SeqCst);
            p == "here"
        }));
        assert_eq!(a.exists("here"), Some(true));
        assert_eq!(a.exists("gone"), Some(false));
        assert_eq!(a.exists("gone"), Some(false));
        assert_eq!(n.load(Ordering::SeqCst), 3, "every question is a fresh check");
    }

    /// Invalidation wins over a probe already in flight, for both stale positive and negative answers.
    #[test]
    fn invalidation_rechecks_in_flight_answers_before_caching_them() {
        for previous in [false, true] {
            let mut a = Availability::default();
            let count = Arc::new(AtomicUsize::new(0));
            let (started, starts) = std::sync::mpsc::channel();
            let (release, released) = std::sync::mpsc::channel();
            let released = Mutex::new(released);
            a.set_probe(Arc::new(move |_| {
                let n = count.fetch_add(1, Ordering::SeqCst);
                started.send(n).unwrap();
                released.lock().unwrap().recv().unwrap();
                if n == 0 { previous } else { !previous }
            }));
            a.run_in_background(Arc::new(|| {}));
            assert_eq!(a.exists("changed"), None);
            assert_eq!(starts.recv_timeout(Duration::from_secs(5)).unwrap(), 0);
            a.invalidate("changed");
            release.send(()).unwrap();
            assert_eq!(starts.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
            assert_eq!(a.exists("changed"), None, "the obsolete answer was not restored");
            release.send(()).unwrap();
            wait_until("new answer", || a.exists("changed") == Some(!previous));
        }
    }

    #[test]
    fn review_invalidated_sweep_reuses_the_explicit_queued_request() {
        let mut a = Availability::default();
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let (started, starts) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        let released = Mutex::new(released);
        a.set_probe(Arc::new(move |path| {
            if path == "blocker" || calls.fetch_add(1, Ordering::SeqCst) == 0 {
                started.send(()).unwrap();
                released.lock().unwrap().recv().unwrap();
            }
            true
        }));
        a.run_in_background(Arc::new(|| {}));
        assert!(a.sweep(vec!["changed".into()]));
        starts.recv_timeout(Duration::from_secs(5)).unwrap();
        // Hold the separate request worker so the explicit check is still queued at invalidation.
        assert_eq!(a.exists("blocker"), None);
        starts.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(a.exists("changed"), None);
        a.invalidate("changed");
        release.send(()).unwrap();
        release.send(()).unwrap();
        wait_until("invalidated sweep and explicit request", || a.idle());
        assert_eq!(count.load(Ordering::SeqCst), 2, "one queued request already retries the obsolete sweep answer");
    }

    #[test]
    fn background_answers_from_the_cache_without_blocking() {
        let mut a = Availability::default();
        let caller = std::thread::current().id();
        let on_caller = Arc::new(AtomicUsize::new(0));
        let c = on_caller.clone();
        // a sleeping NAS: every probe waits until the test lets it answer
        let answered = Arc::new(AtomicUsize::new(0));
        let done = answered.clone();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = Mutex::new(released);
        a.set_probe(Arc::new(move |p| {
            if std::thread::current().id() == caller {
                c.fetch_add(1, Ordering::SeqCst);
            }
            // ends when the test drops `release` (also while a failed assertion unwinds)
            let _ = released.lock().unwrap().recv();
            done.fetch_add(1, Ordering::SeqCst);
            p == "here"
        }));
        let woke = Arc::new(AtomicUsize::new(0));
        let w = woke.clone();
        a.run_in_background(Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }));
        // (a caller that waited for the probe would never return: the probe answers only once released)
        assert_eq!(a.exists("here"), None, "unknown at first");
        assert_eq!(answered.load(Ordering::SeqCst), 0, "the caller never waits for the probe");
        assert_eq!(a.exists("gone"), None);
        assert_eq!(answered.load(Ordering::SeqCst), 0, "the caller never waits for the probe");
        drop(release);
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while (a.exists("here").is_none() || a.exists("gone").is_none()) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(a.exists("here"), Some(true));
        assert_eq!(a.exists("gone"), Some(false));
        // Cache publication precedes its wake callback. Check these two notifications before
        // querying another unknown path, whose notification must not satisfy this assertion.
        wait_until("availability wake notifications", || woke.load(Ordering::SeqCst) >= 2);
        assert!(woke.load(Ordering::SeqCst) >= 2);
        assert!(a.is_offline("gone") && !a.is_offline("here") && !a.is_offline("unknown"));
        assert_eq!(on_caller.load(Ordering::SeqCst), 0, "never probed on the calling thread");
        assert!(a.gone_generation() >= 2);
    }

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting: {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_probe_already_in_flight_cannot_mark_a_restored_file_gone() {
        for asked in [true, false] {
            let (started, start) = std::sync::mpsc::channel();
            let (release, proceed) = std::sync::mpsc::channel();
            let proceed = Mutex::new(proceed);
            let mut a = Availability::default();
            a.set_probe(Arc::new(move |_| {
                started.send(()).unwrap();
                held(&proceed).recv().unwrap();
                false
            }));
            a.run_in_background(Arc::new(|| {}));
            if asked {
                assert_eq!(a.exists("photo"), None);
            } else {
                assert!(a.sweep(vec!["photo".into()]));
            }
            start.recv_timeout(Duration::from_secs(20)).unwrap();
            a.found("photo");
            release.send(()).unwrap();
            wait_until("the probe to finish", || a.idle());
            assert_eq!(a.exists("photo"), Some(true));
            assert!(!a.is_gone("photo") && !lock(&a.state).queued.contains_key("photo"));
        }
    }

    fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A background `Availability` whose probe logs what it checks; files named `gone…` are not there.
    fn logged() -> (Availability, Arc<Mutex<Vec<String>>>, Arc<AtomicUsize>) {
        let mut a = Availability::default();
        let log = Arc::new(Mutex::new(Vec::new()));
        let l = log.clone();
        a.set_probe(Arc::new(move |p| {
            held(&l).push(p.to_string());
            !p.starts_with("gone")
        }));
        let woke = Arc::new(AtomicUsize::new(0));
        let w = woke.clone();
        a.run_in_background(Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }));
        (a, log, woke)
    }

    #[test]
    fn the_files_a_sweep_finds_gone_are_counted() {
        let (a, _, _) = logged();
        assert!(a.sweep(vec!["here".into(), "gone 1".into(), "also here".into(), "gone 2".into()]));
        wait_until("the sweep", || a.sweeping() == 0 && a.pending() == 0);
        wait_until("the answers", || a.gone_len() == 2);
        assert!(a.is_gone("gone 1") && a.is_gone("gone 2") && !a.is_gone("here") && !a.is_gone("also here"));
    }

    #[test]
    fn the_files_found_gone_or_back_are_told_since_a_generation_until_too_many_changed() {
        let (mut a, _, _) = logged();
        let g0 = a.gone_generation();
        assert!(a.sweep(vec!["gone 1".into(), "here".into(), "gone 2".into()]));
        wait_until("the answers", || a.gone_len() == 2);
        let (g1, mut paths) = a.gone_changes_since(g0).expect("remembered");
        paths.sort();
        assert_eq!((g1, paths), (a.gone_generation(), vec!["gone 1".to_string(), "gone 2".to_string()]));
        assert_eq!(a.gone_changes_since(g1), Some((g1, vec![])), "nothing since");
        // Restoring a file or dropping its cached availability also changes the count.
        a.found("gone 1");
        a.invalidate("gone 2");
        let (restored, paths) = a.gone_changes_since(g1).expect("remembered");
        assert_eq!(paths, vec!["gone 1".to_string(), "gone 2".to_string()]);
        assert_eq!(restored, a.gone_generation());
        a.set_probe(Arc::new(|_: &str| true));
        assert!(a.gone_changes_since(restored).is_none(), "replacing the checks changes any file");
        let g2 = a.gone_generation();
        assert_eq!(a.gone_changes_since(g2), Some((g2, vec![])));
        // more changes than are remembered: the oldest are answered with "anything"
        {
            let mut st = lock(&a.state);
            for i in 0..=MAX_GONE_LOG {
                st.note_gone_change(format!("p{i}"));
            }
        }
        assert!(a.gone_changes_since(g2).is_none());
        let g3 = a.gone_generation();
        assert_eq!(a.gone_changes_since(g3).map(|(_, p)| p.len()), Some(0));
    }

    #[test]
    fn files_found_there_at_first_look_change_nothing_for_missing_photos() {
        let (a, _, woke) = logged();
        let before = a.gone_generation();
        a.sweep(vec!["a".into(), "b".into(), "c".into()]);
        wait_until("the answers", || ["a", "b", "c"].iter().all(|p| lock(&a.state).known.contains_key(*p)));
        assert_eq!(a.gone_generation(), before, "nothing went missing");
        assert_eq!(woke.load(Ordering::SeqCst), 0, "a sweep finding files there wakes nobody");
        a.sweep(vec!["gone".into()]);
        wait_until("the gone file", || a.gone_generation() != before);
        wait_until("the wake", || woke.load(Ordering::SeqCst) == 1);
    }

    #[test]
    fn the_checks_are_not_idle_while_the_last_one_is_under_way() {
        let mut a = Availability::default();
        let hold = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let h = hold.clone();
        a.set_probe(Arc::new(move |_: &str| {
            while h.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            false
        }));
        a.run_in_background(Arc::new(|| {}));
        assert!(a.idle(), "nothing asked yet");
        assert!(a.sweep(vec!["gone".into()]));
        wait_until("the worker takes the file", || a.sweeping() == 0);
        assert!(a.pending() == 0 && !a.idle(), "its answer is still to come");
        hold.store(false, Ordering::SeqCst);
        wait_until("the check", || a.idle());
        assert!(a.is_gone("gone"), "recorded by the time the checks are idle");
    }

    /// A background `Availability` whose first check of "slow" hangs until the flag is cleared and
    /// then finds it gone; every other check finds the file there. Also counts the checks of "slow".
    fn first_check_hangs() -> (Availability, Arc<std::sync::atomic::AtomicBool>, Arc<AtomicUsize>) {
        let mut a = Availability::default();
        let hold = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let checks = Arc::new(AtomicUsize::new(0));
        let (h, c) = (hold.clone(), checks.clone());
        a.set_probe(Arc::new(move |p: &str| {
            if p != "slow" || c.fetch_add(1, Ordering::SeqCst) > 0 {
                return true;
            }
            while h.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            false
        }));
        a.run_in_background(Arc::new(|| {}));
        (a, hold, checks)
    }

    #[test]
    fn a_sweep_check_that_hangs_holds_up_no_answer_and_records_nothing_once_the_sweep_is_dropped() {
        let (a, hold, checks) = first_check_hangs();
        let before = a.gone_generation();
        assert!(a.sweep(vec!["slow".into()]));
        wait_until("the sweep takes the file", || checks.load(Ordering::SeqCst) == 1);
        wait_until("an answer while the sweep hangs", || a.exists("asked") == Some(true));
        // another library is opened, which has the same file
        let new = a.restart_sweeps();
        assert!(a.sweep_in(new, vec!["slow".into()]));
        hold.store(false, Ordering::SeqCst);
        wait_until("the new sweep", || a.idle());
        assert_eq!(checks.load(Ordering::SeqCst), 2, "the new sweep looked for itself");
        assert_eq!(a.gone_changes_since(before), Some((before, vec![])), "the dropped sweep's answer is not kept");
    }

    #[test]
    fn a_sweep_check_that_hangs_does_not_replace_a_newer_answer() {
        let (a, hold, checks) = first_check_hangs();
        assert!(a.sweep(vec!["slow".into()]));
        wait_until("the sweep takes the file", || checks.load(Ordering::SeqCst) == 1);
        wait_until("the newer answer", || a.exists("slow") == Some(true));
        hold.store(false, Ordering::SeqCst);
        wait_until("the sweep", || a.idle());
        assert!(a.exists("slow") == Some(true) && !a.is_gone("slow"), "the older answer came in last");
    }

    /// Whoever asked about a file while something else was checking it is woken by whichever
    /// answer comes first: its own check then finds nothing changed.
    #[test]
    fn an_answer_that_beats_the_asked_check_wakes_whoever_asked() {
        for restored in [false, true] {
            let (started, starts) = std::sync::mpsc::channel();
            let (release_first, first) = std::sync::mpsc::channel::<()>();
            let (release_second, second) = std::sync::mpsc::channel::<()>();
            let gates = Mutex::new(VecDeque::from([first, second]));
            let mut a = Availability::default();
            a.set_probe(Arc::new(move |_| {
                let gate = held(&gates).pop_front();
                started.send(()).unwrap();
                if let Some(gate) = gate {
                    gate.recv_timeout(Duration::from_secs(60)).unwrap();
                }
                true
            }));
            let woke = Arc::new(AtomicUsize::new(0));
            let w = woke.clone();
            a.run_in_background(Arc::new(move || {
                w.fetch_add(1, Ordering::SeqCst);
            }));
            if !restored {
                assert!(a.sweep(vec!["photo".into()]));
                starts.recv_timeout(Duration::from_secs(20)).unwrap();
            }
            assert_eq!(a.exists("photo"), None);
            starts.recv_timeout(Duration::from_secs(20)).unwrap();
            if restored {
                a.found("photo");
            } else {
                release_first.send(()).unwrap();
            }
            wait_until("the wake, with the asked check still under way", || woke.load(Ordering::SeqCst) == 1);
            assert_eq!(a.exists("photo"), Some(true));
            release_first.send(()).ok();
            release_second.send(()).ok();
            wait_until("the checks", || a.idle());
            assert_eq!(woke.load(Ordering::SeqCst), 1, "one change, one wake");
        }
    }

    #[test]
    fn what_is_asked_is_checked_before_the_rest_of_a_sweep_and_one_sweep_runs_at_a_time() {
        let mut a = Availability::default();
        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        // the first file of the sweep holds the worker until the test has asked about another
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let (l, g) = (log.clone(), gate.clone());
        a.set_probe(Arc::new(move |p| {
            if p == "sweep 0" {
                let (open, cv) = &*g;
                let mut open = held(open);
                while !*open {
                    open = cv.wait(open).unwrap_or_else(PoisonError::into_inner);
                }
            }
            held(&l).push(p.to_string());
            true
        }));
        a.run_in_background(Arc::new(|| {}));
        assert!(a.sweep((0..50).map(|i| format!("sweep {i}")).collect()));
        assert!(!a.sweep(vec!["another".into()]), "a sweep under way: the next one waits for its turn");
        assert_eq!(a.exists("asked"), None, "not known yet");
        *held(&gate.0) = true;
        gate.1.notify_all();
        wait_until("the log", || held(&log).len() == 51);
        let log = held(&log);
        // (at most the file the worker was already checking comes first)
        assert!(matches!(log.iter().position(|p| p == "asked"), Some(0 | 1)), "asked next, ahead of the sweep: {log:?}");
        assert!(!log.iter().any(|p| p == "another"));
    }

    #[test]
    fn a_new_sweep_replaces_the_one_under_way_and_a_list_made_for_the_old_one_is_refused() {
        let mut a = Availability::default();
        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        // the old sweep's first file holds the worker until the new one is in place
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let (l, g) = (log.clone(), gate.clone());
        a.set_probe(Arc::new(move |p| {
            if p == "old 0" {
                let (open, cv) = &*g;
                let mut open = held(open);
                while !*open {
                    open = cv.wait(open).unwrap_or_else(PoisonError::into_inner);
                }
            }
            held(&l).push(p.to_string());
            true
        }));
        a.run_in_background(Arc::new(|| {}));
        let old = a.restart_sweeps();
        assert!(a.sweep_in(old, (0..20).map(|i| format!("old {i}")).collect()));
        wait_until("the worker takes the first file", || a.sweeping() == 19);
        // another library is opened: what is left of the old sweep goes, and a list still being made for it too
        let new = a.restart_sweeps();
        assert_eq!(a.sweeping(), 0);
        assert!(!a.sweep_in(old, vec!["old late".into()]), "a list made for the old library is refused");
        assert!(a.sweep_in(new, (0..3).map(|i| format!("new {i}")).collect()));
        *held(&gate.0) = true;
        gate.1.notify_all();
        wait_until("the new sweep", || held(&log).len() == 4);
        assert_eq!(*held(&log), ["old 0", "new 0", "new 1", "new 2"]);
    }

    #[test]
    fn files_found_gone_are_told_apart_from_files_never_checked() {
        let (a, _, _) = logged();
        assert!(!a.is_gone("gone 1") && a.gone_len() == 0);
        assert!(a.sweep(vec!["gone 1".into(), "here".into()]));
        wait_until("the sweep", || a.sweeping() == 0 && a.pending() == 0 && a.gone_len() == 1);
        assert!(a.is_gone("gone 1") && !a.is_gone("here") && !a.is_gone("never asked"));
    }

    fn busy_flag(a: &Availability) -> Arc<std::sync::atomic::AtomicBool> {
        let busy = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let b = busy.clone();
        a.sweep_yields_to(Arc::new(move || b.load(Ordering::SeqCst)));
        busy
    }

    #[test]
    fn a_sweep_gives_way_to_file_work_answers_what_is_asked_and_resumes_after() {
        let (a, log, _) = logged();
        let busy = busy_flag(&a);
        assert!(a.sweep((0..20).map(|i| format!("sweep {i}")).collect()));
        std::thread::sleep(YIELD_POLL * 3);
        assert!(held(&log).is_empty(), "no sweep check while files are busy");
        assert_eq!(a.sweeping(), 20, "nothing of the sweep is lost");
        assert_eq!(a.exists("asked"), None);
        wait_until("the answer", || a.exists("asked") == Some(true));
        assert_eq!(*held(&log), ["asked"], "what is asked is answered, the sweep still waits");
        busy.store(false, Ordering::SeqCst);
        wait_until("the sweep", || a.sweeping() == 0);
        wait_until("the log", || held(&log).len() == 21);
        // it went on from its first file, not from scratch
        assert_eq!(held(&log).iter().filter(|p| *p == "sweep 0").count(), 1);
    }

    #[test]
    fn a_sweep_stopped_part_way_goes_on_from_there() {
        let mut a = Availability::default();
        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let l = log.clone();
        // the worker is held inside the fourth check until the sweep is told to give way
        let hold = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let h = hold.clone();
        a.set_probe(Arc::new(move |p| {
            while p == "sweep 3" && h.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            held(&l).push(p.to_string());
            true
        }));
        a.run_in_background(Arc::new(|| {}));
        let busy = busy_flag(&a);
        busy.store(false, Ordering::SeqCst);
        assert!(a.sweep((0..100).map(|i| format!("sweep {i}")).collect()));
        wait_until("a few checks", || held(&log).len() >= 3);
        busy.store(true, Ordering::SeqCst);
        hold.store(false, Ordering::SeqCst);
        std::thread::sleep(YIELD_POLL * 2);
        let stopped = held(&log).len();
        assert_eq!(stopped, 4, "stopped part way, after the check it was in");
        std::thread::sleep(YIELD_POLL * 2);
        assert_eq!(held(&log).len(), stopped, "paused");
        assert_eq!(a.sweeping(), 100 - stopped, "what is left is kept");
        busy.store(false, Ordering::SeqCst);
        wait_until("the sweep", || a.sweeping() == 0 && held(&log).len() == 100);
        let mut all = held(&log).clone();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 100, "every file checked once, none again from the start");
    }

    #[test]
    fn a_sweep_gives_way_while_a_task_is_in_the_activity_stack_and_goes_on_when_its_guard_drops() {
        let (a, log, _) = logged();
        let activity = crate::activity::Activity::default();
        let act = activity.clone();
        a.sweep_yields_to(Arc::new(move || act.any_of(&["scan", "import", "sync"])));
        // (a task that never ends cleanly: its guard drops as its thread unwinds)
        let guard = activity.start("scan", "Reading photos", crate::activity::Cancel::No);
        assert!(a.sweep((0..5).map(|i| format!("sweep {i}")).collect()));
        std::thread::sleep(YIELD_POLL * 3);
        assert!(held(&log).is_empty());
        let other = activity.start("export", "Exporting", crate::activity::Cancel::No);
        drop(other);
        drop(guard);
        wait_until("the sweep", || held(&log).len() == 5);
    }

    #[test]
    fn a_sweep_that_yields_to_nothing_runs_as_before() {
        let (a, log, _) = logged();
        assert!(a.sweep(vec!["a".into(), "b".into()]));
        wait_until("the sweep", || held(&log).len() == 2);
    }

    #[test]
    fn a_sweep_skips_files_checked_a_moment_ago() {
        let (a, log, _) = logged();
        assert_eq!(a.exists("a"), None);
        wait_until("the answer", || a.exists("a").is_some());
        a.sweep(vec!["a".into(), "b".into()]);
        wait_until("b", || held(&log).iter().any(|p| p == "b"));
        wait_until("the sweep", || a.sweeping() == 0);
        assert_eq!(held(&log).iter().filter(|p| *p == "a").count(), 1, "`a` was checked a moment ago");
    }
}
