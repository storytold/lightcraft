//! A time limit on creating a GPU device (issue #3068).
//!
//! Creating the wgpu instance, adapter and device, and compiling the kernels after it, are calls
//! into the graphics driver, and on Linux the driver may talk to the display server first. With an
//! unresponsive one (a crash-looping WSLg compositor, a socket that accepts and never answers)
//! those calls never return, and wgpu's native calls are synchronous (`pollster::block_on` gets an
//! already-finished future), so there is nothing to time out from the calling thread.
//!
//! So every device (rendering, denoise, faces, SAM 3) is made by [`try_create`] on a thread of its own, and
//! the caller waits at most [`limit`] (`LIGHTCRAFT_GPU_INIT_TIMEOUT`). Past it the caller gets an
//! `Err` that it caches like any other creation failure — the GPU is unavailable for the process —
//! and the blocked thread is left behind. That thread keeps what has to last as long as the driver
//! work does: its share of the GPU work in flight (`exit.rs`) and the crash sentinel (`backend.rs`).
//! If the process exits while that work is still in flight, the marker stays and the next launch
//! starts on the CPU. While an abandoned creation is still working, requests for other devices
//! fail immediately with the same reason. The block lasts until all admitted creation threads
//! have left the driver, including cleanup of late results on their own workers. Callers must not
//! cache the refusal ([`once`]): only the device whose own creation passed the limit stays unavailable.
//!
//! The limit covers removing the sentinel too, which is file I/O: a creation that returned in time
//! but whose sentinel removal passes the limit is given up on like any other, and its result is
//! dropped with the sentinel written again.
//!
//! The error scopes popped after creation (`scope.pop()`) need no limit: on native wgpu they
//! resolve at once, and they are thread-local, so they could not move to another thread anyway.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::time::Duration;

use crate::backend::InitMarker;
use crate::exit::Gate;

/// The environment variable that changes [`DEFAULT_LIMIT`] (whole seconds).
pub(crate) const LIMIT_ENV: &str = "LIGHTCRAFT_GPU_INIT_TIMEOUT";
/// How long device creation may take by default. Normally well under a second (about 0.35 s in a
/// test, #3057), and about 2.5 s on a GTX 1070 with DX12 including the kernel compiles, but a first
/// run that compiles every kernel with a slow driver compiler (DX12's FXC, Dozen on an AMD iGPU)
/// can take far longer, and a limit that passes leaves the GPU unused for the whole run. The app
/// creates the device off the UI thread (`warm_up`, the window device's adoption thread), so a
/// longer limit holds up renders, not the window: generous.
pub(crate) const DEFAULT_LIMIT: Duration = Duration::from_secs(120);
/// The longest limit [`LIMIT_ENV`] can ask for (an hour).
const MAX_LIMIT_SECS: u64 = 3600;

/// How long a device creation may take: [`LIMIT_ENV`], else [`DEFAULT_LIMIT`]. Read once.
pub(crate) fn limit() -> Duration {
    static LIMIT: OnceLock<Duration> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        let v = std::env::var(LIMIT_ENV).ok();
        parse_limit(v.as_deref()).unwrap_or_else(|| {
            log::warn!(
                "gpu: {LIMIT_ENV}={:?} is not a whole number of seconds from 1 to {MAX_LIMIT_SECS}; using {} s",
                v.unwrap_or_default(),
                DEFAULT_LIMIT.as_secs()
            );
            DEFAULT_LIMIT
        })
    })
}

/// The limit `v` (whole seconds, at most [`MAX_LIMIT_SECS`]) asks for; unset or blank is the
/// default; `None` when it is not a number of seconds ≥ 1.
fn parse_limit(v: Option<&str>) -> Option<Duration> {
    let Some(v) = v.map(str::trim).filter(|v| !v.is_empty()) else { return Some(DEFAULT_LIMIT) };
    match v.parse::<u64>() {
        Ok(secs) if secs >= 1 => Some(Duration::from_secs(secs.min(MAX_LIMIT_SECS))),
        // a number too big for u64 is still "wait as long as allowed"
        Err(e) if *e.kind() == std::num::IntErrorKind::PosOverflow => Some(Duration::from_secs(MAX_LIMIT_SECS)),
        _ => None,
    }
}

/// `d` for a message: "30 s", or "250 ms" under a second.
fn show(d: Duration) -> String {
    if d >= Duration::from_secs(1) { format!("{} s", d.as_secs()) } else { format!("{} ms", d.as_millis()) }
}

/// Device creations admitted and not yet out of the driver, and the reason given when the first
/// of them was given up on.
pub(crate) struct Stuck(Mutex<StuckState>);

struct StuckState {
    /// Creations admitted whose work has not ended: waited for, or given up on and left behind.
    inside: usize,
    /// Set when a creation is given up on; cleared once `inside` is back to 0.
    reason: Option<String>,
}

impl Stuck {
    pub(crate) const fn new() -> Stuck {
        Stuck(Mutex::new(StuckState { inside: 0, reason: None }))
    }

    fn lock(&self) -> MutexGuard<'_, StuckState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Why device creation is not tried now (one given up on is still in the driver), or `None`.
    #[cfg(test)]
    fn reason(&self) -> Option<String> {
        self.lock().reason.clone()
    }

    /// Count a creation in, unless one given up on is still in the driver (then why not).
    fn admit(&self) -> Result<(), String> {
        let mut s = self.lock();
        if let Some(why) = &s.reason {
            return Err(why.clone());
        }
        s.inside = s.inside.saturating_add(1);
        Ok(())
    }
}

impl StuckState {
    /// An admitted creation is out of the driver (or never went in); the last one out lets
    /// creations be tried again.
    fn leave(&mut self) {
        self.inside = self.inside.saturating_sub(1);
        if self.inside == 0 {
            self.reason = None;
        }
    }
}

/// Keeps the worker counted through driver work and cleanup, including if cleanup panics.
struct Admission(&'static Stuck);

impl Drop for Admission {
    fn drop(&mut self) {
        self.0.lock().leave();
    }
}

/// The process's stuck device creations (every kind of device: they share the driver).
static STUCK: Stuck = Stuck::new();

/// Why a device creation would be refused now without being tried (another creation, given up on,
/// is still in the driver), or `None`. That refusal is temporary: it ends with that creation, and a
/// device kept in a `OnceLock` must not remember it (see [`once`]). A creation given up on fails its
/// own caller with the same reason; that failure is that device's own and is cached.
pub(crate) fn refused() -> Option<String> {
    STUCK.lock().reason.clone()
}

/// `cell`'s value, made by `make` the first time (one caller at a time, under `lock`, as with
/// `OnceLock::get_or_init`). `make` returns `Err(why)` when its creation was refused ([`try_create`]):
/// that is passed on and nothing is stored, so the next request tries again once the creation that
/// was given up on has left the driver. Any other outcome, a failure too, is stored.
pub(crate) fn once<'a, T>(
    cell: &'a OnceLock<Result<T, String>>,
    lock: &Mutex<()>,
    make: impl FnOnce() -> Result<Result<T, String>, String>,
) -> Result<&'a Result<T, String>, String> {
    if let Some(v) = cell.get() {
        return Ok(v);
    }
    let _turn = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(v) = cell.get() {
        return Ok(v);
    }
    let made = make()?;
    Ok(cell.get_or_init(|| made))
}

/// An attempt's state, changed only under the [`Stuck`] lock.
const WAITING: u8 = 0;
/// The device creation and its marker scope finished in time; its result is reserved for the caller.
const DONE: u8 = 1;
/// The caller gave up waiting; the worker drops its result under the driver-work guards.
const ABANDONED: u8 = 2;

/// How the reason of a creation that passed its limit begins (the limit follows).
const TIMED_OUT: &str = "GPU device creation did not finish in ";

/// Is `why`, the `Err` of a creation ([`try_create`]), that creation's own time-out? Such a failure
/// is that device's: the caller keeps it and does not try another device for it, because the
/// creation given up on is still in the driver and would only refuse it. Any other failure (no
/// adapter, a panic, a missing feature) says nothing about the driver being stuck.
pub(crate) fn timed_out(why: &str) -> bool {
    why.starts_with(TIMED_OUT)
}

/// Why no device is created once the process is ending ([`crate::begin_shutdown`]).
const CLOSING: &str = "LightCraft is closing";

/// What a creation thread carries besides the work: the stuck-state it reports to, the shutdown
/// gate it counts as GPU work on, and the crash sentinel it runs under.
struct Scope {
    stuck: &'static Stuck,
    gate: &'static Gate,
    marker: InitMarker,
}

/// Create a device on `backends` with `make` on a thread of its own and wait at most [`limit`] for
/// it. A panic in it, or a deadline that passes, is an inner `Err` saying so. The outer `Err` is a
/// refusal: another creation that was given up on is still in the driver, so nothing was tried (and
/// the caller must not remember it, [`once`]).
///
/// The thread, not the caller, holds what must last as long as the driver work does: it counts as
/// GPU work in flight ([`crate::wait_idle`] is not idle until it ends, issue #620) and runs under
/// the crash sentinel ([`crate::backend::set_init_marker`]). Both stay active while the driver
/// work continues. If the process exits first, the marker makes the next launch start on the CPU.
pub(crate) fn try_create<T: Send + 'static>(
    backends: wgpu::Backends,
    make: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<Result<T, String>, String> {
    let scope = Scope { stuck: &STUCK, gate: crate::exit::gate(), marker: InitMarker::current() };
    attempt_on(scope, limit(), backends, make)
}

/// [`try_create`] with an explicit limit and scope (the tests use their own, so that a test's stuck
/// creation cannot stop the real devices, or hold up the shutdown, of other tests in the process).
fn attempt_on<T: Send + 'static>(
    scope: Scope,
    limit: Duration,
    backends: wgpu::Backends,
    make: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<Result<T, String>, String> {
    // counted from here until the thread's driver work ends, so that a creation given up on meanwhile
    // keeps new ones out until this one is out too
    scope.stuck.admit()?;
    Ok(run_admitted(scope, limit, backends, make))
}

/// The creation of [`attempt_on`] once it is counted in [`Stuck`].
fn run_admitted<T: Send + 'static>(
    scope: Scope,
    limit: Duration,
    backends: wgpu::Backends,
    make: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    const WHAT: &str = "device creation";
    let Scope { stuck, gate, marker } = scope;
    // the thread's own share of "GPU work in flight", released when the driver work really ends
    let Some(work) = gate.enter() else {
        stuck.lock().leave();
        return Err(CLOSING.into());
    };
    let phase = Arc::new(AtomicU8::new(WAITING));
    let (tx, rx) = mpsc::sync_channel(1);
    let worker_phase = Arc::clone(&phase);
    let spawned = std::thread::Builder::new().name("lc-gpu-device".into()).spawn(move || {
        let result = {
            let _admission = Admission(stuck);
            // Dropping a late result can enter the driver again, so call this under the marker, and
            // with the lock free so a new request can see the refusal while the worker cleans up.
            let drop_late = |result: Result<T, String>| {
                log::warn!("gpu: a device creation that was given up on has finished after all");
                drop(result);
            };
            let in_time = marker.run(backends, || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(make)).unwrap_or_else(|_| Err(format!("{WHAT} panicked")));
                let s = stuck.lock();
                if worker_phase.load(Ordering::Relaxed) == ABANDONED {
                    drop(s);
                    drop_late(result);
                    return None;
                }
                Some(result)
            });
            // Removing the marker can stall, so the caller may have given up meanwhile: DONE, after
            // which it waits without a limit, is published only now.
            in_time.and_then(|result| {
                let s = stuck.lock();
                if worker_phase.load(Ordering::Relaxed) == ABANDONED {
                    drop(s);
                    marker.run(backends, || drop_late(result));
                    return None;
                }
                worker_phase.store(DONE, Ordering::Relaxed);
                Some(result)
            })
        };
        // Release this worker's in-flight count before sending the result (#7612).
        drop(work);
        if let Some(result) = result {
            let _ = tx.send(result);
        }
    });
    if let Err(e) = spawned {
        stuck.lock().leave();
        return Err(format!("{WHAT}: could not start its thread ({e})"));
    }
    match rx.recv_timeout(limit) {
        Ok(r) => r,
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(format!("{WHAT} panicked")),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let mut s = stuck.lock();
            if phase.load(Ordering::Relaxed) == DONE {
                // it finished just now: the result is on its way
                drop(s);
                return rx.recv().unwrap_or_else(|_| Err(format!("{WHAT} panicked")));
            }
            phase.store(ABANDONED, Ordering::Relaxed);
            let why = format!("{TIMED_OUT}{} ({LIMIT_ENV}): the graphics driver or display server may not be responding", show(limit));
            log::warn!("gpu: {why}; the GPU is not used");
            Err(s.reason.get_or_insert(why).clone())
        }
    }
}

/// What the [`crate::warm_up`] thread does after one try at the device.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WarmUpNext {
    /// The device exists, or none will be created now (the process is ending, the GPU is off).
    Done,
    /// The try was refused because another device's creation, given up on, is still in the driver:
    /// stop and leave the next try to a render, instead of trying again at once.
    GiveWay,
    /// Nothing was created: look at the flags again.
    Again,
}

pub(crate) fn warm_up_next(created: bool, closing: bool, env_off: bool, refused: bool) -> WarmUpNext {
    if created || closing || env_off {
        WarmUpNext::Done
    } else if refused {
        WarmUpNext::GiveWay
    } else {
        WarmUpNext::Again
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

    const B: wgpu::Backends = wgpu::Backends::VULKAN;

    #[test]
    fn window_device_loss_is_reconciled_across_adoption() {
        for lose_first in [true, false] {
            let loss = crate::WindowDeviceLoss::default();
            let other_device = crate::WindowDeviceLoss::default();
            let retired = std::sync::atomic::AtomicUsize::new(0);
            let retire = |reason: &str| {
                assert_eq!(reason, "reset");
                retired.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            };
            std::thread::scope(|scope| {
                let run_callback = || loss.record_with("reset".into(), retire);
                if lose_first {
                    scope.spawn(run_callback).join().unwrap();
                    other_device.adopt_with(|_| panic!("another device's loss was applied"));
                    loss.adopt_with(retire);
                } else {
                    loss.adopt_with(|_| panic!("the device is still healthy"));
                    scope.spawn(run_callback).join().unwrap();
                }
            });
            loss.record_with("duplicate".into(), |_| panic!("the same device was retired twice"));
            assert_eq!(retired.load(std::sync::atomic::Ordering::Relaxed), 1);
        }
    }

    /// [`attempt_on`] with a refusal as the `Err` too: most tests only ask what the caller gets.
    fn create_on<T: Send + 'static>(
        scope: Scope,
        limit: Duration,
        backends: wgpu::Backends,
        make: impl FnOnce() -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        attempt_on(scope, limit, backends, make).unwrap_or_else(Err)
    }

    /// A test's own stuck-state, gate and marker (a file in a fresh folder of its own).
    struct Local {
        stuck: &'static Stuck,
        gate: &'static Gate,
        active: &'static Mutex<u32>,
        dir: PathBuf,
    }

    impl Local {
        fn new(name: &str, stuck: &'static Stuck, gate: &'static Gate, active: &'static Mutex<u32>) -> Local {
            let dir = std::env::temp_dir().join(format!("lc-gpu-init-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Local { stuck, gate, active, dir }
        }

        fn marker(&self) -> PathBuf {
            self.dir.join("gpu-init.marker")
        }

        fn scope(&self) -> Scope {
            Scope { stuck: self.stuck, gate: self.gate, marker: InitMarker::at(self.marker(), self.active) }
        }
    }

    impl Drop for Local {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Runs `f` on a thread and fails the test if it has not returned after 20 s (instead of
    /// hanging the test binary, which is what a creation without a limit did).
    fn within_20_s<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(Duration::from_secs(20)).expect("device creation still blocked after 20 s: it has no time limit")
    }

    /// Waits up to 20 s for `done`.
    fn eventually(what: &str, done: impl Fn() -> bool) {
        let t0 = Instant::now();
        while !done() {
            assert!(t0.elapsed() < Duration::from_secs(20), "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    // Given a driver call that never returns (an unresponsive display server), device creation
    // fails after the limit with a reason; a second creation then fails at once without starting
    // another blocked thread; once the driver comes back, creation works again
    #[test]
    fn a_device_creation_that_never_returns_fails_after_the_limit() {
        static STUCK: Stuck = Stuck::new();
        static GATE: Gate = Gate::new();
        static ACTIVE: Mutex<u32> = Mutex::new(0);
        let local = Local::new("limit", &STUCK, &GATE, &ACTIVE);
        let (release, blocked) = mpsc::channel::<()>();
        let t0 = Instant::now();
        let scope = local.scope();
        let r = within_20_s(move || {
            create_on(scope, Duration::from_millis(200), B, move || -> Result<u32, String> {
                let _ = blocked.recv(); // "inside the driver" until the test lets go
                Ok(1)
            })
        });
        let took = t0.elapsed();
        let why = r.expect_err("a creation past its limit is an error");
        assert!(why.contains("did not finish in 200 ms"), "{why}");
        assert!(why.contains(LIMIT_ENV), "the message names the setting: {why}");
        assert!(took >= Duration::from_millis(200), "waited the limit: {took:?}");

        // another creation does not start a second blocked thread
        let started = Arc::new(AtomicBool::new(false));
        let s2 = Arc::clone(&started);
        let t1 = Instant::now();
        let scope = local.scope();
        let again = within_20_s(move || {
            create_on(scope, Duration::from_secs(30), B, move || {
                s2.store(true, Ordering::Relaxed);
                Ok(2)
            })
        });
        assert_eq!(again, Err(why.clone()), "the same reason, at once");
        assert!(t1.elapsed() < Duration::from_secs(10));
        assert!(!started.load(Ordering::Relaxed), "nothing new went into the driver");

        // the driver answers after all: the late result is let go and creation is tried again
        drop(release);
        eventually("the released thread never finished", || STUCK.reason().is_none());
        let scope = local.scope();
        assert_eq!(within_20_s(move || create_on(scope, Duration::from_secs(30), B, || Ok(3))), Ok(3));
    }

    // Given a device kept in a cell, a creation refused because another one is stuck in the driver
    // leaves the cell empty, so the device is created on a later request once the stuck one has
    // left; a failure of its own creation is kept like a device
    #[test]
    fn a_refused_device_is_created_once_the_stuck_creation_has_left() {
        static STUCK: Stuck = Stuck::new();
        static GATE: Gate = Gate::new();
        static ACTIVE: Mutex<u32> = Mutex::new(0);
        static CELL: OnceLock<Result<u32, String>> = OnceLock::new();
        static OTHER: OnceLock<Result<u32, String>> = OnceLock::new();
        static TURN: Mutex<()> = Mutex::new(());
        let local = Local::new("refused-kind", &STUCK, &GATE, &ACTIVE);
        // another kind of device is given up on and stays in the driver
        let (release, blocked) = mpsc::channel::<()>();
        let scope = local.scope();
        let why = within_20_s(move || {
            create_on(scope, Duration::from_millis(100), B, move || -> Result<u32, String> {
                let _ = blocked.recv();
                Ok(1)
            })
        })
        .expect_err("given up on");

        // this kind is refused, nothing is tried, and nothing is kept
        let tried = Arc::new(AtomicBool::new(false));
        let t = Arc::clone(&tried);
        let scope = local.scope();
        let r = once(&CELL, &TURN, move || {
            attempt_on(scope, Duration::from_secs(30), B, move || {
                t.store(true, Ordering::Relaxed);
                Ok(2)
            })
        });
        assert_eq!(r.err(), Some(why), "refused with the other creation's reason");
        assert!(CELL.get().is_none(), "the refusal is not remembered");
        assert!(!tried.load(Ordering::Relaxed), "nothing went into the driver");

        // the stuck creation leaves: the same request now creates the device, and it is kept
        drop(release);
        eventually("the released thread never finished", || STUCK.reason().is_none());
        let scope = local.scope();
        let made = once(&CELL, &TURN, move || attempt_on(scope, Duration::from_secs(30), B, || Ok(3)));
        assert_eq!(made.ok(), Some(&Ok(3)));
        let scope = local.scope();
        let again = once(&CELL, &TURN, move || attempt_on(scope, Duration::from_secs(30), B, || Ok(4)));
        assert_eq!(again.ok(), Some(&Ok(3)), "created once");

        // a creation that fails by itself is kept too
        let scope = local.scope();
        let failed = once(&OTHER, &TURN, move || attempt_on(scope, Duration::from_secs(30), B, || Err::<u32, _>("no GPU adapter".into())));
        assert_eq!(failed.ok(), Some(&Err("no GPU adapter".to_string())));
        assert!(OTHER.get().is_some());
    }

    // Given the window's device adopted and then a device of its own as the fallback (one cell, as in
    // `adopt_window_device`): when the adoption itself passed its limit the time-out is kept in the
    // cell and nothing else is tried; when it failed by itself the fallback is created
    #[test]
    fn a_time_out_in_the_first_creation_is_kept_and_an_ordinary_failure_falls_back() {
        static STUCK: Stuck = Stuck::new();
        static GATE: Gate = Gate::new();
        static ACTIVE: Mutex<u32> = Mutex::new(0);
        static CELL: OnceLock<Result<u32, String>> = OnceLock::new();
        static OTHER: OnceLock<Result<u32, String>> = OnceLock::new();
        static TURN: Mutex<()> = Mutex::new(());
        let local = Local::new("adoption-time-out", &STUCK, &GATE, &ACTIVE);
        let fallback_tried = Arc::new(AtomicBool::new(false));

        // the first creation is given up on; its worker stays in the driver, so a fallback would be refused
        let (release, blocked) = mpsc::channel::<()>();
        let (first, second) = (local.scope(), local.scope());
        let t = Arc::clone(&fallback_tried);
        let kept = once(&CELL, &TURN, move || {
            match attempt_on(first, Duration::from_millis(100), B, move || -> Result<u32, String> {
                let _ = blocked.recv();
                Ok(1)
            })? {
                Err(e) if timed_out(&e) => Ok(Err(e)),
                _ => attempt_on(second, Duration::from_secs(30), B, move || {
                    t.store(true, Ordering::Relaxed);
                    Ok(2)
                }),
            }
        });
        let why = kept.ok().and_then(|r| r.as_ref().err()).cloned().expect("the time-out is the cell's outcome");
        assert!(timed_out(&why), "{why}");
        assert!(CELL.get().is_some(), "kept in the cell, not dropped as a refusal");
        assert!(!fallback_tried.load(Ordering::Relaxed), "no second creation was tried");
        assert_eq!(STUCK.reason(), Some(why), "the stuck creation is still the driver's");
        drop(release);
        eventually("the released thread never finished", || STUCK.reason().is_none());

        // an ordinary failure of the first creation is no time-out: the fallback is created
        let (first, second) = (local.scope(), local.scope());
        let made =
            once(&OTHER, &TURN, move || match attempt_on(first, Duration::from_secs(30), B, || Err::<u32, _>("too few storage buffers".into()))? {
                Err(e) if timed_out(&e) => Ok(Err(e)),
                _ => attempt_on(second, Duration::from_secs(30), B, || Ok(3)),
            });
        assert_eq!(made.ok(), Some(&Ok(3)));
        assert!(!timed_out("device creation panicked") && !timed_out("no GPU adapter"));
    }

    /// Stands in for a device: says when its destructor starts, and stays in it until let go.
    #[derive(Debug)]
    struct Late {
        dropping: mpsc::Sender<()>,
        finish_drop: mpsc::Receiver<()>,
        panic_on_drop: bool,
    }

    impl Drop for Late {
        fn drop(&mut self) {
            let _ = self.dropping.send(());
            let _ = self.finish_drop.recv();
            assert!(!self.panic_on_drop, "driver cleanup panicked (expected in this test)");
        }
    }

    #[test]
    fn a_late_device_is_dropped_while_new_creations_are_refused() {
        static STUCK: Stuck = Stuck::new();
        static GATE: Gate = Gate::new();
        static ACTIVE: Mutex<u32> = Mutex::new(0);
        let local = Local::new("late-cleanup", &STUCK, &GATE, &ACTIVE);
        let marker = local.marker();
        for panic_on_drop in [false, true] {
            let (finish_creation, creating) = mpsc::channel::<()>();
            let (dropping, drop_started) = mpsc::channel();
            let (release_drop, finish_drop) = mpsc::channel();
            let scope = local.scope();
            let r = within_20_s(move || {
                create_on(scope, Duration::from_millis(100), B, move || {
                    let _ = creating.recv();
                    Ok(Late { dropping, finish_drop, panic_on_drop })
                })
            });
            let why = r.expect_err("the caller timed out before creation finished");
            assert!(timed_out(&why), "{why}");

            drop(finish_creation);
            drop_started.recv_timeout(Duration::from_secs(20)).expect("the worker never dropped the late device");
            assert!(marker.exists(), "the sentinel covers the destructor");
            assert!(!GATE.wait_idle(Duration::ZERO), "cleanup still counts as GPU work");
            let scope = local.scope();
            let refused = within_20_s(move || attempt_on(scope, Duration::from_secs(30), B, || Ok(2)));
            assert_eq!(refused, Err(why), "new creations are refused while the destructor is blocked");

            drop(release_drop);
            assert!(GATE.wait_idle(Duration::from_secs(20)), "cleanup released the shutdown gate");
            assert!(!marker.exists(), "cleanup released the sentinel");
            assert!(STUCK.reason().is_none(), "cleanup lifted the refusal");
            assert_eq!(create_on(local.scope(), Duration::from_secs(30), B, || Ok(3)), Ok(3));
        }
    }

    // Given a creation that returns in time but whose marker removal stalls past the limit, the
    // caller still times out, and the worker then drops the result under the marker again
    #[test]
    fn a_stalled_marker_removal_does_not_outlast_the_limit() {
        static STUCK: Stuck = Stuck::new();
        static GATE: Gate = Gate::new();
        static ACTIVE: Mutex<u32> = Mutex::new(0);
        let local = Local::new("stalled-removal", &STUCK, &GATE, &ACTIVE);
        let marker = local.marker();
        let (entered_tx, entered) = mpsc::channel::<()>();
        let (finish_creation, creating) = mpsc::channel::<()>();
        let (dropping, drop_started) = mpsc::channel();
        let (release_drop, finish_drop) = mpsc::channel();
        let (answer, answered) = mpsc::channel();
        let scope = local.scope();
        std::thread::spawn(move || {
            let _ = answer.send(create_on(scope, Duration::from_secs(2), B, move || {
                let _ = entered_tx.send(());
                let _ = creating.recv();
                Ok(Late { dropping, finish_drop, panic_on_drop: false })
            }));
        });
        entered.recv_timeout(Duration::from_secs(20)).expect("the creation never reached the driver");
        // the marker is written by now: holding its scope counter stalls only the removal
        let removal = ACTIVE.lock().unwrap_or_else(PoisonError::into_inner);
        drop(finish_creation);
        let r = answered.recv_timeout(Duration::from_secs(20)).expect("the caller waited past its limit for the marker's removal");
        let why = r.expect_err("the marker's removal passed the limit");
        assert!(timed_out(&why), "{why}");
        assert!(drop_started.try_recv().is_err(), "the creation had returned and was removing its marker");

        drop(removal);
        drop_started.recv_timeout(Duration::from_secs(20)).expect("the worker never dropped the late device");
        assert!(marker.exists(), "the sentinel is back for the destructor");
        assert!(!GATE.wait_idle(Duration::ZERO), "cleanup still counts as GPU work");
        let scope = local.scope();
        let refused = within_20_s(move || attempt_on(scope, Duration::from_secs(30), B, || Ok(2)));
        assert_eq!(refused, Err(why), "new creations are refused while the destructor is blocked");

        drop(release_drop);
        assert!(GATE.wait_idle(Duration::from_secs(20)), "cleanup released the shutdown gate");
        assert!(!marker.exists(), "cleanup released the sentinel");
        assert!(STUCK.reason().is_none(), "cleanup lifted the refusal");
    }

    // Given a creation left behind past its limit, the process is not idle for a quit (issue #620:
    // no driver teardown under it) and the crash sentinel stays, until the driver work really
    // ends; the quit's own wait stays bounded meanwhile
    #[test]
    fn a_creation_left_behind_keeps_the_gpu_busy_and_the_marker_until_it_ends() {
        static STUCK: Stuck = Stuck::new();
        static GATE: Gate = Gate::new();
        static ACTIVE: Mutex<u32> = Mutex::new(0);
        let local = Local::new("busy", &STUCK, &GATE, &ACTIVE);
        let (release, blocked) = mpsc::channel::<()>();
        let (entered_tx, entered) = mpsc::channel::<()>();
        let scope = local.scope();
        let r = within_20_s(move || {
            create_on(scope, Duration::from_millis(100), B, move || -> Result<u32, String> {
                let _ = entered_tx.send(());
                let _ = blocked.recv();
                Ok(1)
            })
        });
        assert!(r.is_err(), "given up on");
        // (the worker writes the marker when it starts, which on a busy machine may be after the limit)
        entered.recv_timeout(Duration::from_secs(20)).expect("the creation never reached the driver");
        let marker = local.marker();
        assert!(marker.exists(), "the sentinel stays while the driver work runs");
        let text = std::fs::read_to_string(&marker).unwrap_or_default();
        assert!(text.contains("device and kernel creation (backends") && text.contains("VULKAN"), "{text}");

        // a quit now: nothing new starts, and the wait for what is in flight ends at its deadline
        GATE.close();
        let t0 = Instant::now();
        assert!(!GATE.wait_idle(Duration::from_millis(100)), "the creation left behind is still in flight");
        assert!(t0.elapsed() < Duration::from_secs(10), "the quit's wait stays bounded");
        assert!(marker.exists(), "a quit now leaves the marker for the next launch");

        // and a creation asked for once the gate is closed does not start
        let scope = local.scope();
        assert_eq!(create_on::<u32>(scope, Duration::from_secs(30), B, || Ok(2)), Err(STUCK.reason().unwrap_or_default()));

        drop(release);
        assert!(GATE.wait_idle(Duration::from_secs(20)), "idle once the driver work ended");
        eventually("the marker is removed once the driver work ended", || !marker.exists());
    }

    // Given a quit while a creation is still within its limit (a slow driver, not a stuck one), the
    // quit's wait stays bounded and nothing marks the creation as given up on: the marker is there
    // only because the driver work is, and the waiting caller still gets its device
    #[test]
    fn a_quit_during_a_creation_within_its_limit_does_not_give_it_up() {
        static STUCK: Stuck = Stuck::new();
        static GATE: Gate = Gate::new();
        static ACTIVE: Mutex<u32> = Mutex::new(0);
        let local = Local::new("quit-in-time", &STUCK, &GATE, &ACTIVE);
        let (release, blocked) = mpsc::channel::<()>();
        let (entered_tx, entered) = mpsc::channel::<()>();
        let scope = local.scope();
        let caller = std::thread::spawn(move || {
            create_on(scope, Duration::from_secs(30), B, move || -> Result<u32, String> {
                let _ = entered_tx.send(());
                let _ = blocked.recv();
                Ok(1)
            })
        });
        entered.recv_timeout(Duration::from_secs(20)).expect("the creation never reached the driver");
        let marker = local.marker();
        assert!(marker.exists(), "the sentinel is written while the driver works");

        // a quit now: bounded, and the creation is not given up on (no reason recorded)
        GATE.close();
        let t0 = Instant::now();
        assert!(!GATE.wait_idle(Duration::from_millis(100)), "the creation is still in flight");
        assert!(t0.elapsed() < Duration::from_secs(10), "the quit's wait stays bounded");
        assert_eq!(STUCK.reason(), None, "within its limit: not given up on");

        drop(release);
        assert_eq!(caller.join().ok(), Some(Ok(1)), "the waiting caller gets its device");
        assert!(GATE.wait_idle(Duration::from_secs(20)));
        assert!(!marker.exists(), "removed once the driver work ended");
    }

    // Given a creation that succeeds, the caller that has the device also finds the gate able to
    // report idle: the in-flight count is released before the result is sent, not at the thread's
    // end (#7612 — it was a scheduling window, so this hammers the ordering instead of trusting
    // one pass of it)
    #[test]
    fn a_caller_with_the_device_finds_the_gate_able_to_report_idle() {
        static STUCK: Stuck = Stuck::new();
        static GATE: Gate = Gate::new();
        static ACTIVE: Mutex<u32> = Mutex::new(0);
        let local = Local::new("idle-on-result", &STUCK, &GATE, &ACTIVE);
        for i in 0..200 {
            let scope = local.scope();
            // the gate is read on the creation's own caller, as soon as it has the device: the handoff
            // out of `within_20_s` would give the worker time to release its count and hide the window
            let (r, idle) = within_20_s(move || {
                let r = create_on(scope, Duration::from_secs(30), B, move || Ok::<u32, String>(i));
                (r, GATE.wait_idle(Duration::ZERO))
            });
            assert_eq!(r, Ok(i));
            assert!(idle, "the creation is not in flight once the caller has the device");
        }
    }

    // Given two creations in the driver at once (B started before A's limit passed) and A given
    // up on, A coming back does not let new creations in while B is still inside: they keep
    // failing at once until B is out too
    #[test]
    fn a_creation_still_inside_keeps_new_ones_out_after_one_given_up_on_returns() {
        static STUCK: Stuck = Stuck::new();
        static GATE: Gate = Gate::new();
        static ACTIVE: Mutex<u32> = Mutex::new(0);
        let local = Local::new("two-inside", &STUCK, &GATE, &ACTIVE);
        // B: waited for (long limit), inside the driver until released
        let (release_b, blocked_b) = mpsc::channel::<()>();
        let (b_in, b_entered) = mpsc::channel::<()>();
        let scope = local.scope();
        let b = std::thread::spawn(move || {
            create_on(scope, Duration::from_secs(30), B, move || -> Result<u32, String> {
                let _ = b_in.send(());
                let _ = blocked_b.recv();
                Ok(2)
            })
        });
        b_entered.recv_timeout(Duration::from_secs(20)).expect("B never reached the driver");
        // A: given up on after 100 ms
        let (release_a, blocked_a) = mpsc::channel::<()>();
        let scope = local.scope();
        let why = within_20_s(move || {
            create_on(scope, Duration::from_millis(100), B, move || -> Result<u32, String> {
                let _ = blocked_a.recv();
                Ok(1)
            })
        })
        .expect_err("A is given up on");

        // A comes back; B is still inside
        drop(release_a);
        eventually("A never came out of the driver", || STUCK.lock().inside == 1);
        assert_eq!(STUCK.reason(), Some(why.clone()), "the reason stays while B is inside");
        let started = Arc::new(AtomicBool::new(false));
        let s3 = Arc::clone(&started);
        let scope = local.scope();
        let c = within_20_s(move || {
            create_on(scope, Duration::from_secs(30), B, move || {
                s3.store(true, Ordering::Relaxed);
                Ok(3)
            })
        });
        assert_eq!(c, Err(why), "C fails at once");
        assert!(!started.load(Ordering::Relaxed), "nothing new went into the driver");

        // B comes out: its caller gets the device, and creations are tried again
        drop(release_b);
        assert_eq!(b.join().ok(), Some(Ok(2)));
        assert!(STUCK.reason().is_none());
        assert_eq!(
            within_20_s({
                let scope = local.scope();
                move || create_on(scope, Duration::from_secs(30), B, || Ok(4))
            }),
            Ok(4)
        );
    }

    // Given a creation that returns in time, its result (device or reason) comes back unchanged,
    // and neither the work in flight nor the marker is left
    #[test]
    fn a_creation_in_time_returns_its_result() {
        static STUCK: Stuck = Stuck::new();
        static GATE: Gate = Gate::new();
        static ACTIVE: Mutex<u32> = Mutex::new(0);
        let local = Local::new("in-time", &STUCK, &GATE, &ACTIVE);
        let marker = local.marker();
        let m = marker.clone();
        assert_eq!(create_on(local.scope(), Duration::from_secs(30), B, move || Ok(m.exists())), Ok(true), "under the marker");
        assert!(!marker.exists());
        let no = create_on::<u32>(local.scope(), Duration::from_secs(30), B, || Err("no GPU adapter".into()));
        assert_eq!(no, Err("no GPU adapter".to_string()));
        assert!(STUCK.reason().is_none());
        assert!(GATE.wait_idle(Duration::from_secs(20)));
        assert!(!marker.exists());
        // once the process is ending, nothing is created
        GATE.close();
        assert_eq!(create_on::<u32>(local.scope(), Duration::from_secs(30), B, || Ok(1)), Err(CLOSING.to_string()));
    }

    // Given a creation that panics (inside the driver or ours), the caller gets an error, not the
    // panic, and the marker is removed (the process survived)
    #[test]
    fn a_creation_that_panics_is_an_error() {
        static STUCK: Stuck = Stuck::new();
        static GATE: Gate = Gate::new();
        static ACTIVE: Mutex<u32> = Mutex::new(0);
        let local = Local::new("panic", &STUCK, &GATE, &ACTIVE);
        let r = create_on::<u32>(local.scope(), Duration::from_secs(30), B, || panic!("driver bug (expected in this test)"));
        assert_eq!(r, Err("device creation panicked".to_string()));
        assert!(STUCK.reason().is_none());
        assert!(GATE.wait_idle(Duration::from_secs(20)));
        assert!(!local.marker().exists());
    }

    // Given LIGHTCRAFT_GPU_INIT_TIMEOUT, whole seconds from 1 up to an hour are used; anything
    // else is refused (and the default used)
    #[test]
    fn the_limit_comes_from_whole_seconds() {
        assert_eq!(parse_limit(None), Some(DEFAULT_LIMIT));
        assert_eq!(parse_limit(Some("  ")), Some(DEFAULT_LIMIT));
        assert_eq!(parse_limit(Some("5")), Some(Duration::from_secs(5)));
        // (not the default's own value, so a parse that fell back to the default would fail)
        assert_eq!(parse_limit(Some(" 45 ")), Some(Duration::from_secs(45)));
        assert_eq!(parse_limit(Some("999999")), Some(Duration::from_secs(MAX_LIMIT_SECS)));
        assert_eq!(parse_limit(Some("99999999999999999999999")), Some(Duration::from_secs(MAX_LIMIT_SECS)));
        for bad in ["0", "-3", "1.5", "abc", "NaN", "inf", "30s"] {
            assert_eq!(parse_limit(Some(bad)), None, "{bad}");
        }
        assert_eq!(show(Duration::from_secs(30)), "30 s");
        assert_eq!(show(Duration::from_millis(250)), "250 ms");
    }

    // Given a try at the device that was refused (another device's creation, given up on, is still
    // in the driver), the warm-up thread stops instead of trying again at once, which spun one core
    // for as long as that creation stayed in the driver; any other outcome ends it or goes on as before
    #[test]
    fn the_warm_up_thread_gives_way_while_a_creation_is_refused() {
        assert_eq!(warm_up_next(false, false, false, true), WarmUpNext::GiveWay);
        assert_eq!(warm_up_next(false, false, false, false), WarmUpNext::Again);
        // a device that exists, a closing process or the environment's switch end it whatever the refusal
        assert_eq!(warm_up_next(true, false, false, true), WarmUpNext::Done);
        assert_eq!(warm_up_next(false, true, false, true), WarmUpNext::Done);
        assert_eq!(warm_up_next(false, false, true, true), WarmUpNext::Done);
    }
}
