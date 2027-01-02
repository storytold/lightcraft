//! A prioritized job pool with per-slot de-duplication.
//!
//! Each job targets a *slot* (a grid cell, the loupe…). Submitting for a slot replaces a job for
//! that slot that hasn't started yet, so scrolling or dragging never builds a backlog. Workers
//! take the highest priority first (newest first among equals). Frontends re-prioritize or drop
//! queued jobs when the view changes (e.g. thumbnails scrolled out of view).
//!
//! Native: a fixed set of worker threads, started on first use. wasm32 (no threads): the host
//! calls [`JobPool::run_inline`] once per frame.
//!
//! A host that sleeps between frames installs a wake with [`JobPool::set_wake`]: a worker calls it
//! after each finished job's result can be received, so the host looks at the pool only then.
//!
//! No worker outlives its pool by more than a deadline (issue #620: a render still inside the GPU
//! driver while the process exits crashes there): [`JobPool::shutdown`] and dropping the pool
//! discard the queued jobs and wait, bounded, for the running ones.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hash;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Called on a worker thread when a job's result can be received (see [`JobPool::set_wake`]).
pub type Wake = Arc<dyn Fn() + Send + Sync>;

pub type Job<R> = Box<dyn FnOnce() -> R + Send>;

struct Entry<S, R> {
    slot: S,
    key: u64,
    priority: u32,
    seq: u64,
    job: Job<R>,
}

impl<S, R> Entry<S, R> {
    fn order(&self) -> (u32, u64) {
        (self.priority, self.seq)
    }
}

struct Queue<S, R> {
    pending: HashMap<S, Entry<S, R>>,
    // Busy slots can have a pending replacement, but only runnable jobs are indexed here.
    ready: BTreeMap<(u32, u64), S>,
    busy: HashSet<S>,
    /// No job starts for now ([`JobPool::hold`]).
    held: bool,
}

impl<S, R> Default for Queue<S, R> {
    fn default() -> Self {
        Self { pending: HashMap::new(), ready: BTreeMap::new(), busy: HashSet::new(), held: false }
    }
}

struct Shared<S, R> {
    queue: Mutex<Queue<S, R>>,
    cv: Condvar,
    shutdown: AtomicBool,
    /// The worker threads that have not ended yet, and the signal that one did.
    #[cfg(not(target_arch = "wasm32"))]
    live: Mutex<Vec<std::thread::ThreadId>>,
    #[cfg(not(target_arch = "wasm32"))]
    ended: Condvar,
    #[cfg(not(target_arch = "wasm32"))]
    wake: Mutex<Option<Wake>>,
}

/// How long dropping a pool waits for the jobs still running (see [`JobPool::shutdown`]).
const DROP_WAIT: Duration = Duration::from_secs(2);

/// A finished job.
pub struct Done<S, R> {
    pub slot: S,
    /// The key the job was submitted with (to drop stale results).
    pub key: u64,
    pub result: R,
    /// Run time in milliseconds (0 on wasm).
    pub ms: f64,
}

pub struct JobPool<S, R> {
    shared: Arc<Shared<S, R>>,
    tx: Sender<Done<S, R>>,
    rx: Receiver<Done<S, R>>,
    /// A finished job [`Self::wait`] took off the channel, handed out first by [`Self::try_recv`].
    early: Option<Done<S, R>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    threads: usize,
    started: bool,
    seq: u64,
    #[cfg(not(target_arch = "wasm32"))]
    workers: Vec<std::thread::JoinHandle<()>>,
    /// [`JobPool::shutdown`] ran: dropping the pool doesn't wait a second time.
    stopped: bool,
}

impl<S: Copy + Eq + Hash + Send + 'static, R: Send + 'static> JobPool<S, R> {
    /// A pool with `threads` workers (none on wasm; `0` = jobs only run via [`JobPool::run_inline`]).
    pub fn new(threads: usize) -> Self {
        let (tx, rx) = channel();
        JobPool {
            shared: Arc::new(Shared {
                queue: Mutex::new(Queue::default()),
                cv: Condvar::new(),
                shutdown: AtomicBool::new(false),
                #[cfg(not(target_arch = "wasm32"))]
                live: Mutex::new(Vec::new()),
                #[cfg(not(target_arch = "wasm32"))]
                ended: Condvar::new(),
                #[cfg(not(target_arch = "wasm32"))]
                wake: Mutex::new(None),
            }),
            tx,
            rx,
            early: None,
            threads,
            started: false,
            seq: 0,
            #[cfg(not(target_arch = "wasm32"))]
            workers: Vec::new(),
            stopped: false,
        }
    }

    /// The workers it runs with.
    pub fn threads(&self) -> usize {
        self.threads
    }

    /// Workers for this machine: cores − 1, between 2 and 8.
    pub fn default_threads() -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        {
            std::thread::available_parallelism().map(|n| n.get().saturating_sub(1)).unwrap_or(4).clamp(2, 8)
        }
        #[cfg(target_arch = "wasm32")]
        {
            1
        }
    }

    fn start(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        #[cfg(not(target_arch = "wasm32"))]
        {
            // held while spawning: a worker that ends at once still finds its id listed
            let mut live = self.shared.live.lock().unwrap_or_else(|e| e.into_inner());
            for i in 0..self.threads {
                let shared = self.shared.clone();
                let tx = self.tx.clone();
                let spawned = std::thread::Builder::new().name(format!("lc-job-{i}")).spawn(move || {
                    let _ended = Ended(&shared);
                    while let Some(e) = take(&shared, true) {
                        let t0 = std::time::Instant::now();
                        // the slot is free again when the job ends, also if it panics
                        let _free = Free(&shared, e.slot);
                        let result = (e.job)();
                        let done = Done { slot: e.slot, key: e.key, result, ms: t0.elapsed().as_secs_f64() * 1000.0 };
                        if tx.send(done).is_err() {
                            break;
                        }
                        // free the slot now, so a job queued for it doesn't wait for the host's wake
                        drop(_free);
                        // after the send, so the result is there when the host wakes; the lock is
                        // released before the call
                        let wake = shared.wake.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        if let Some(wake) = wake {
                            wake();
                        }
                    }
                });
                match spawned {
                    Ok(h) => {
                        live.push(h.thread().id());
                        self.workers.push(h);
                    }
                    Err(e) => log::error!("job pool: worker {i} could not start: {e}"),
                }
            }
        }
    }

    /// Call `wake` on a worker thread after each finished job's result can be received (the next
    /// [`Self::try_recv`] returns it). It must be cheap and must not block. It replaces an earlier
    /// one, also for jobs already running; [`Self::run_inline`] never calls it. Does nothing on wasm.
    pub fn set_wake(&self, wake: Wake) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            *self.shared.wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(wake);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = wake;
    }

    /// Stop the pool: queued jobs are dropped, no new one starts, and the call waits up to
    /// `timeout` for the jobs that are running. Returns whether every worker has ended; one that
    /// hasn't is left to finish on its own. For owners that are about to end the process, where
    /// dropping the pool may come too late or never (`std::process::exit`).
    pub fn shutdown(&mut self, timeout: Duration) -> bool {
        self.stopped = true;
        #[cfg(not(target_arch = "wasm32"))]
        {
            stop(&self.shared, &mut self.workers, timeout)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = timeout;
            close(&self.shared);
            true
        }
    }

    /// Worker threads that have not ended (0 before the first job, and on wasm).
    pub fn live_workers(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.shared.live.lock().map(|l| l.len()).unwrap_or(0)
        }
        #[cfg(target_arch = "wasm32")]
        {
            0
        }
    }

    /// Queue `job` for `slot`, replacing a queued (not yet running) job for the same slot. Returns
    /// whether it replaced one: a job for the slot that is not replaced has started (or ended).
    pub fn submit(&mut self, slot: S, key: u64, priority: u32, job: Job<R>) -> bool {
        if self.stopped {
            return false; // nothing runs it any more
        }
        self.start();
        self.seq += 1;
        let (lock, cv) = (&self.shared.queue, &self.shared.cv);
        let (replaced, ready) = {
            let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
            let entry = Entry { slot, key, priority, seq: self.seq, job };
            let order = entry.order();
            let replaced = queue.pending.insert(slot, entry);
            let ready = !queue.busy.contains(&slot);
            if ready {
                if let Some(old) = &replaced {
                    queue.ready.remove(&old.order());
                }
                queue.ready.insert(order, slot);
            }
            (replaced, ready)
        };
        if ready {
            cv.notify_one();
        }
        let did = replaced.is_some();
        drop(replaced);
        did
    }

    /// Change queued jobs' priorities: `f(slot, priority)` returns the new priority, or `None` to
    /// drop the job. Returns the dropped slots.
    pub fn reprioritize(&self, mut f: impl FnMut(&S, u32) -> Option<u32>) -> Vec<S> {
        let mut dropped = Vec::new();
        let mut queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        let Queue { pending, ready, busy, .. } = &mut *queue;
        if pending.is_empty() {
            return dropped;
        }
        // Frame sweeps after a scroll burst should pay for the jobs still waiting.
        let capacity = pending.len().saturating_mul(2).max(32);
        if pending.capacity() > capacity.saturating_mul(2) {
            pending.shrink_to(capacity);
        }
        pending.retain(|slot, entry| {
            let Some(priority) = f(slot, entry.priority) else {
                ready.remove(&entry.order());
                dropped.push(*slot);
                return false;
            };
            if priority != entry.priority {
                let old_order = entry.order();
                entry.priority = priority;
                if !busy.contains(slot) {
                    ready.remove(&old_order);
                    ready.insert(entry.order(), *slot);
                }
            }
            true
        });
        dropped
    }

    /// Take the queued jobs of these slots in this order: each gets its priority here, and goes before the other
    /// jobs of that priority queued so far. Slots without a queued job are passed over.
    pub fn arrange(&mut self, order: impl DoubleEndedIterator<Item = (S, u32)>) {
        let mut queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        let Queue { pending, ready, busy, .. } = &mut *queue;
        if pending.is_empty() {
            return;
        }
        // (the newest goes first among equals, so the first in order is made the newest)
        for (slot, priority) in order.rev() {
            let Some(entry) = pending.get_mut(&slot) else { continue };
            let old_order = entry.order();
            self.seq += 1;
            (entry.priority, entry.seq) = (priority, self.seq);
            if !busy.contains(&slot) {
                ready.remove(&old_order);
                ready.insert(entry.order(), slot);
            }
        }
    }

    /// Start no job until [`Self::release`]; those running go on. For jobs that are submitted one by one and only then
    /// put in order ([`Self::arrange`]): a worker free in between would take the newest of them. Release it soon, on
    /// the same thread: every other job waits too.
    pub fn hold(&self) {
        self.shared.queue.lock().unwrap_or_else(|e| e.into_inner()).held = true;
    }

    /// Let the jobs start again after [`Self::hold`].
    pub fn release(&self) {
        self.shared.queue.lock().unwrap_or_else(|e| e.into_inner()).held = false;
        self.shared.cv.notify_all();
    }

    /// Queued (not started) jobs.
    pub fn queued(&self) -> usize {
        self.shared.queue.lock().map(|q| q.pending.len()).unwrap_or(0)
    }

    /// Is a job for `slot` queued?
    pub fn is_queued(&self, slot: S) -> bool {
        self.shared.queue.lock().map(|q| q.pending.contains_key(&slot)).unwrap_or(false)
    }

    /// A finished job, if any.
    pub fn try_recv(&mut self) -> Option<Done<S, R>> {
        self.early.take().or_else(|| self.rx.try_recv().ok())
    }

    /// Wait up to `timeout` for a job to finish; whether one has (it is the next [`Self::try_recv`]).
    pub fn wait(&mut self, timeout: Duration) -> bool {
        if self.early.is_none() {
            self.early = self.rx.recv_timeout(timeout).ok();
        }
        self.early.is_some()
    }

    /// Run up to `n` jobs on the calling thread (wasm, tests). Returns how many ran.
    pub fn run_inline(&mut self, n: usize) -> usize {
        let mut ran = 0;
        while ran < n {
            let Some(e) = take(&self.shared, false) else { break };
            let _free = Free(&self.shared, e.slot);
            let result = (e.job)();
            let _ = self.tx.send(Done { slot: e.slot, key: e.key, result, ms: 0.0 });
            ran += 1;
        }
        ran
    }
}

/// Pop the best job (highest priority, newest first). Blocks when `wait` until one is queued or
/// the pool shuts down.
fn take<S: Copy + Eq + Hash, R>(shared: &Shared<S, R>, wait: bool) -> Option<Entry<S, R>> {
    let mut q = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if shared.shutdown.load(Ordering::Relaxed) {
            return None;
        }
        if !q.held
            && let Some((_, slot)) = q.ready.pop_last()
            && let Some(entry) = q.pending.remove(&slot)
        {
            q.busy.insert(slot);
            return Some(entry);
        }
        if !wait {
            return None;
        }
        q = shared.cv.wait(q).unwrap_or_else(|e| e.into_inner());
    }
}

/// The job for `slot` ended: a job queued for it may start.
fn finished<S: Copy + Eq + Hash, R>(shared: &Shared<S, R>, slot: S) {
    let mut queue = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
    queue.busy.remove(&slot);
    if let Some(order) = queue.pending.get(&slot).map(Entry::order) {
        queue.ready.insert(order, slot);
        drop(queue);
        shared.cv.notify_one();
    }
}

/// Frees a job's slot when the job ends (see [`finished`]).
struct Free<'a, S: Copy + Eq + Hash, R>(&'a Shared<S, R>, S);

impl<S: Copy + Eq + Hash, R> Drop for Free<'_, S, R> {
    fn drop(&mut self) {
        finished(self.0, self.1);
    }
}

/// Takes a worker off the live list when its thread ends (also when a job panicked).
#[cfg(not(target_arch = "wasm32"))]
struct Ended<'a, S, R>(&'a Shared<S, R>);

#[cfg(not(target_arch = "wasm32"))]
impl<S, R> Drop for Ended<'_, S, R> {
    fn drop(&mut self) {
        let me = std::thread::current().id();
        self.0.live.lock().unwrap_or_else(|e| e.into_inner()).retain(|id| *id != me);
        self.0.ended.notify_all();
    }
}

/// Tell the workers to stop and take the queued jobs away from them.
fn close<S, R>(shared: &Shared<S, R>) {
    // the flag changes under the queue lock: a worker is either before its check or waiting
    let queued = {
        let mut q = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        shared.shutdown.store(true, Ordering::Relaxed);
        std::mem::take(&mut *q)
    };
    shared.cv.notify_all();
    drop(queued); // outside the lock: a job may own a lot
}

#[cfg(all(test, not(target_arch = "wasm32")))]
thread_local! {
    /// How many times [`stop`] waited for a worker to end on this thread (tests count them).
    pub(crate) static WAITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Run by [`stop`] on this thread just before it sleeps waiting for a worker, with the worker
    /// list locked: a test ends its job here to know the sleep really began (and ended on the job).
    pub(crate) static BEFORE_SLEEP: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

/// [`JobPool::shutdown`]: wait up to `timeout` for the workers to end, without holding the queue
/// lock, and never for the calling thread (a pool dropped by one of its own jobs).
#[cfg(not(target_arch = "wasm32"))]
fn stop<S, R>(shared: &Shared<S, R>, workers: &mut Vec<std::thread::JoinHandle<()>>, timeout: Duration) -> bool {
    close(shared);
    let me = std::thread::current().id();
    let t0 = std::time::Instant::now();
    let mut live = shared.live.lock().unwrap_or_else(|e| e.into_inner());
    while live.iter().any(|id| *id != me) {
        // counted before the deadline check: a caller starved past its budget still came to wait
        #[cfg(test)]
        WAITS.with(|n| n.set(n.get() + 1));
        let Some(left) = timeout.checked_sub(t0.elapsed()).filter(|d| !d.is_zero()) else { break };
        #[cfg(test)]
        if let Some(f) = BEFORE_SLEEP.with(|h| h.borrow_mut().take()) {
            f();
        }
        live = shared.ended.wait_timeout(live, left).unwrap_or_else(|e| e.into_inner()).0;
    }
    let running: Vec<std::thread::ThreadId> = live.iter().copied().filter(|id| *id != me).collect();
    drop(live);
    for h in workers.drain(..) {
        let id = h.thread().id();
        // a worker off the list is past its last job: joining it only waits for the thread to unwind
        if id != me && !running.contains(&id) {
            let _ = h.join();
        }
    }
    if !running.is_empty() {
        log::warn!("job pool: {} job(s) still running after {timeout:?}; not waiting for them", running.len());
    }
    running.is_empty()
}

impl<S, R> Drop for JobPool<S, R> {
    fn drop(&mut self) {
        if self.stopped {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        stop(&self.shared, &mut self.workers, DROP_WAIT);
        #[cfg(target_arch = "wasm32")]
        close(&self.shared);
    }
}
