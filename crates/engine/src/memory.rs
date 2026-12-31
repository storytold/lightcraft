//! Memory accounting: what each cache holds, and what the catalog's records take beside them
//! (`library.memory`, and `ui.inspect` → `memory` with the frontend's own caches added).
//!
//! The numbers are the caches' own bookkeeping (pixels held), not the process's resident size: the
//! allocator keeps freed pages for reuse and the GPU driver maps device buffers, so `ps`/`time -l`
//! report more. A binary built with a heap profiler installs [`set_heap_stats`] (e.g.
//! `lightcraft-cli` with `--features dhat-heap`) to add live/peak heap bytes.

pub mod pressure;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use serde::Serialize;

/// The memory budget: one number from which every cache's share is derived.
///
/// - half for the engine's caches (decoded sources and rendered previews), evicted least recently
///   used *across* them ([`crate::media::MediaCache`]);
/// - a quarter for the working memory of decodes in flight ([`work_gate`]);
/// - an eighth for the GPU renderer's pool of recycled buffers (trimmed when the app is idle).
///
/// The rest is headroom for what isn't cached (renders in progress, the UI's other memory). The
/// UI's own caches take shares of the budget on top of those, which may add up to more than the
/// budget: a quarter for the idle per-view stage caches and a quarter for the grid's thumbnail
/// textures (`ui.inspect` → `memory` reports both). The catalog is no cache: the budget doesn't
/// limit it, and [`MemoryReport::catalog`] reports it beside them. An export batch may, in
/// addition, hold up to twice the budget in photos rendering side by side ([`export_gate`]):
/// transient memory, given back when the batch ends. Default: a quarter of the machine's RAM
/// ([`total_ram`]: a container's, cgroup's or Windows job's memory limit when smaller), at most
/// 1.5 GiB (`LIGHTCRAFT_MEMORY_MB` overrides it).
pub fn default_budget() -> usize {
    if let Some(mb) = std::env::var("LIGHTCRAFT_MEMORY_MB").ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|m| *m >= 64) {
        return mb << 20;
    }
    budget_for(total_ram())
}

/// The automatic budget for `total` bytes the process may use: a quarter of it, at most 1.5 GiB
/// (1.5 GiB when unknown). No floor: under a small cgroup limit (128 MiB) a floor above the quarter
/// would let the caches alone outgrow the limit, and the kernel kills the process. The quarter is
/// taken before the size is held to a `usize`: a 32-bit build on a computer with 8 GiB gets the cap.
fn budget_for(total: Option<u64>) -> usize {
    let cap = 3u64 << 29; // 1.5 GiB
    // at least a byte: 0 means "not computed yet" to [`budget`]
    let bytes = total.map_or(cap, |ram| (ram / 4).clamp(1, cap));
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

/// Memory the process may use (bytes), when the platform tells us: physical RAM, held on Linux to
/// the memory limit of the process's cgroup (a container, a Flatpak, a systemd scope with
/// `MemoryMax`, a CI runner) and on Windows to the memory limit of its job object (a Windows
/// container, a CI runner, a launcher that starts it in a job) when that is smaller
/// (`lightcraft_sysmem::effective_total`, which makes the Windows calls).
pub(crate) fn total_ram() -> Option<u64> {
    #[cfg(any(target_os = "linux", windows))]
    {
        lightcraft_sysmem::effective_total()
    }
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/usr/sbin/sysctl").args(["-n", "hw.memsize"]).output().ok()?;
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    }
    #[cfg(target_os = "freebsd")]
    {
        let out = std::process::Command::new("/sbin/sysctl").args(["-n", "hw.physmem"]).output().ok()?;
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos", target_os = "freebsd")))]
    {
        None
    }
}

/// [`total_ram`], held to what this build can address: a 32-bit one can't use more than 4 GiB,
/// whatever the computer has, so work sized to fit in memory goes by this.
pub(crate) fn addressable_ram() -> Option<usize> {
    total_ram().map(|b| usize::try_from(b).unwrap_or(usize::MAX))
}

/// Memory the system can give now without swapping (bytes), when the platform tells us: free and reclaimable memory
/// on Linux, held to the room left under the process's cgroup limit when that is smaller; elsewhere the installed
/// memory ([`total_ram`]; macOS compresses and purges memory, so "free" says little there). `None` when it is not
/// known, as on Windows, where only the total is read: the caller then applies its own fallback bound.
pub(crate) fn available_ram() -> Option<u64> {
    #[cfg(any(target_os = "linux", windows))]
    {
        lightcraft_sysmem::available()
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        total_ram()
    }
}

/// A demand-driven sample for loupe look-ahead. Procfs and cgroup reads run off the UI thread.
#[derive(Debug, Default)]
pub struct NeighbourMemory {
    #[cfg(target_os = "linux")]
    next: Option<web_time::Instant>,
    #[cfg(target_os = "linux")]
    sample: Option<std::sync::mpsc::Receiver<Option<u64>>>,
    available: Option<u64>,
}

impl NeighbourMemory {
    /// At most one read every two seconds. The caller can wake for a pending sample or while
    /// speculative work is limited by pressure, even if the open photo hasn't changed.
    pub fn poll(&mut self) -> bool {
        #[cfg(target_os = "linux")]
        {
            if let Some(rx) = &self.sample {
                match rx.try_recv() {
                    Ok(available) => self.available = available,
                    Err(std::sync::mpsc::TryRecvError::Empty) => return true,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
                }
                self.sample = None;
            }
            let now = web_time::Instant::now();
            if self.next.is_none_or(|next| now >= next) {
                self.next = Some(now + std::time::Duration::from_secs(2));
                let (tx, rx) = std::sync::mpsc::channel();
                if std::thread::Builder::new()
                    .name("look-ahead-memory".into())
                    .spawn(move || {
                        let _ = tx.send(lightcraft_sysmem::available());
                    })
                    .is_ok()
                {
                    self.sample = Some(rx);
                }
            }
            self.sample.is_some()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    pub fn available(&self) -> Option<u64> {
        self.available
    }
}

/// The most the neighbours' preparation can hold when headroom is known to be ample: three
/// eighths of the budget, 576 MiB at the default 1.5 GiB, enough for one decode of a 45 MP raw.
pub fn neighbour_share(budget: u64) -> u64 {
    budget / 8 * 3
}

/// The speculative share leaves the foreground its own decode allowance. When live headroom
/// is known, reserve at least a quarter of the budget (or the foreground's own, if more) first and
/// leave half the remainder to other activity, up to [`neighbour_share`]. Where no live sample
/// exists (every platform but Linux) it is three sixteenths of the budget: below the share that
/// known headroom allows, yet at the default 1.5 GiB budget (288 MiB) enough for one decode of a
/// 24 MP raw.
pub fn neighbour_room(budget: u64, available: Option<u64>, foreground: u64) -> u64 {
    match available {
        Some(bytes) => neighbour_share(budget).min(bytes.saturating_sub((budget / 4).max(foreground)) / 2),
        None => budget / 16 * 3,
    }
}

static BUDGET: AtomicUsize = AtomicUsize::new(0);

/// The current budget (bytes).
pub fn budget() -> usize {
    match BUDGET.load(Ordering::Relaxed) {
        0 => {
            let b = default_budget();
            BUDGET.store(b, Ordering::Relaxed);
            apply(b);
            b
        }
        b => b,
    }
}

/// Back to the automatic budget ([`default_budget`], which may be under the 64 MiB an explicit
/// budget needs: a quarter of a small cgroup limit). Returns it.
pub fn reset_budget() -> usize {
    BUDGET.store(0, Ordering::Relaxed);
    budget()
}

/// Change the budget (bytes, at least 64 MiB) for the process: the decode gate and the GPU pool
/// follow at once; sessions apply their cache share with [`crate::Session::set_memory_budget`].
pub fn set_budget(bytes: usize) -> usize {
    let b = bytes.max(64 << 20);
    BUDGET.store(b, Ordering::Relaxed);
    apply(b);
    b
}

fn apply(b: usize) {
    if let Some(g) = GATE.get() {
        g.set_limit(b / 4);
    }
    if let Some(g) = EXPORT_GATE.get() {
        g.set_limit(export_share(b));
    }
    lightcraft_gpu::set_pool_limit((b / 8) as u64);
}

/// Share of the budget for the engine's caches.
pub fn cache_share(budget: usize) -> usize {
    budget / 2
}

/// A weighted semaphore over bytes of working memory: [`WorkGate::acquire`] waits while other
/// holders already use the limit (one holder may always proceed, whatever its size).
pub struct WorkGate {
    /// Bytes held and the limit. Held is a `u128`: callers weigh work with saturating maths, so a
    /// permit may hold `usize::MAX`, and the exact total of several such permits still fits, so
    /// releasing one in any order leaves the others counted (issue #2576).
    state: Mutex<(u128, usize)>,
    cv: Condvar,
}

/// Bytes held from a [`WorkGate`] until dropped.
pub struct Permit<'a> {
    gate: &'a WorkGate,
    bytes: usize,
}

impl WorkGate {
    pub fn new(limit: usize) -> WorkGate {
        WorkGate { state: Mutex::new((0, limit)), cv: Condvar::new() }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (u128, usize)> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_limit(&self, limit: usize) {
        self.lock().1 = limit;
        self.cv.notify_all();
    }

    /// Bytes held now (at most `usize::MAX`) and the limit.
    pub fn usage(&self) -> (usize, usize) {
        let g = self.lock();
        (usize::try_from(g.0).unwrap_or(usize::MAX), g.1)
    }

    /// Hold `bytes`, waiting until they fit (or nothing else is held). Even `usize::MAX` bytes on
    /// a gate whose limit is `usize::MAX` make the next holder wait.
    pub fn acquire(&self, bytes: usize) -> Permit<'_> {
        let mut g = self.lock();
        while g.0 > 0 && g.0.saturating_add(bytes as u128) > g.1 as u128 {
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        g.0 = g.0.saturating_add(bytes as u128);
        Permit { gate: self, bytes }
    }

    /// [`WorkGate::acquire`] that gives up, returning `None`, once `cancel` is set while waiting.
    pub fn acquire_unless(&self, bytes: usize, cancel: &std::sync::atomic::AtomicBool) -> Option<Permit<'_>> {
        self.acquire_until(bytes, || cancel.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// [`WorkGate::acquire`] that gives up, returning `None`, once `give_up` says so: it is asked
    /// before each wait (at least every 50 ms, so a change of what it looks at is seen while
    /// waiting) and once more before the bytes are taken.
    pub fn acquire_until(&self, bytes: usize, give_up: impl Fn() -> bool) -> Option<Permit<'_>> {
        let mut g = self.lock();
        while g.0 > 0 && g.0.saturating_add(bytes as u128) > g.1 as u128 {
            if give_up() {
                return None;
            }
            g = self.cv.wait_timeout(g, std::time::Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
        }
        if give_up() {
            return None;
        }
        g.0 = g.0.saturating_add(bytes as u128);
        Some(Permit { gate: self, bytes })
    }

    /// Hold `bytes` for a decode on this thread: background work ([`in_background`]) waits as in [`Self::acquire`], but
    /// only until it becomes urgent ([`in_background_until`]); any other work never waits.
    pub fn acquire_for_decode(&self, bytes: usize) -> Permit<'_> {
        BACKGROUND
            .with_borrow(Option::clone)
            .and_then(|urgent| self.acquire_until(bytes, || urgent.load(Ordering::Relaxed)))
            .unwrap_or_else(|| self.acquire_urgent(bytes))
    }

    /// Hold `bytes` without waiting (interactive work): counted, so background work waits for it.
    pub fn acquire_urgent(&self, bytes: usize) -> Permit<'_> {
        let mut g = self.lock();
        g.0 = g.0.saturating_add(bytes as u128);
        Permit { gate: self, bytes }
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut g = self.gate.lock();
        g.0 = g.0.saturating_sub(self.bytes as u128);
        drop(g);
        self.gate.cv.notify_all();
    }
}

thread_local! {
    /// Set while the thread runs background work: whether that became urgent since.
    static BACKGROUND: std::cell::RefCell<Option<Arc<AtomicBool>>> = const { std::cell::RefCell::new(None) };
}

/// Run `f` as background work (grid thumbnails, neighbour prefetch): its decodes wait at the
/// [`work_gate`] while interactive work holds the memory.
pub fn in_background<R>(f: impl FnOnce() -> R) -> R {
    in_background_until(&Arc::default(), f)
}

/// [`in_background`] until another thread sets `urgent`, because the result is waited for by now: a decode that waits
/// for memory then goes ahead.
pub fn in_background_until<R>(urgent: &Arc<AtomicBool>, f: impl FnOnce() -> R) -> R {
    let was = BACKGROUND.replace(Some(urgent.clone()));
    let r = f();
    BACKGROUND.set(was);
    r
}

/// Is this thread running background work ([`in_background`]) that is not urgent by now?
pub fn is_background() -> bool {
    BACKGROUND.with_borrow(|b| b.as_ref().is_some_and(|urgent| !urgent.load(Ordering::Relaxed)))
}

/// The process-wide gate for decodes and import probes (limit: a quarter of the budget).
pub fn work_gate() -> &'static WorkGate {
    GATE.get_or_init(|| WorkGate::new(budget() / 4))
}

static GATE: OnceLock<WorkGate> = OnceLock::new();

/// The process-wide gate for the photos of an export batch rendering side by side
/// ([`crate::export::run_batch`]; limit: twice the budget). Separate from [`work_gate`], which the
/// decodes inside each export take: one gate held across the other's acquire could deadlock.
pub fn export_gate() -> &'static WorkGate {
    EXPORT_GATE.get_or_init(|| WorkGate::new(export_share(budget())))
}

fn export_share(budget: usize) -> usize {
    budget.saturating_mul(2)
}

static EXPORT_GATE: OnceLock<WorkGate> = OnceLock::new();

/// Entries and bytes held by one cache.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub count: usize,
    pub bytes: usize,
}

impl Usage {
    pub fn new(count: usize, bytes: usize) -> Usage {
        Usage { count, bytes }
    }
}

/// Heap bytes as counted by an instrumented allocator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeapUsage {
    /// Live heap bytes now.
    pub current: u64,
    /// Highest live heap bytes so far.
    pub peak: u64,
}

/// Device buffers of the GPU renderer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuUsage {
    /// Every device buffer that exists.
    pub allocated: u64,
    /// Of which recycled buffers waiting in the free pool.
    pub pooled: u64,
    /// Of which buffers released since their thread's last submit.
    pub retired: u64,
}

/// What the engine's caches hold, and what the catalog's records take beside them.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryReport {
    /// Decoded thumbnail-level sources (≤ 512 px, linear float).
    pub thumb_sources: Usage,
    /// Decoded preview-level sources (≤ 2560 px, linear float) of the current and prefetched photos.
    pub preview_sources: Usage,
    /// The last full-resolution original (exports, 1:1).
    pub full_source: Usage,
    /// Rendered thumbnails and view renders (8-bit) in memory.
    pub rendered: Usage,
    /// Sum of the above.
    pub engine_bytes: usize,
    pub gpu: GpuUsage,
    /// The memory budget (see [`budget`]) and the engine caches' share of it.
    pub budget: usize,
    pub cache_budget: usize,
    /// Working memory of decodes / probes in flight and its limit ([`work_gate`]).
    pub work_bytes: usize,
    pub work_limit: usize,
    /// The photos the catalog holds, and the least their records take, beside the caches: not in
    /// `engine_bytes`, and no share of the budget limits it. The strings and lists a record owns
    /// come on top of the fixed part counted here ([`catalog_usage`]).
    pub catalog: Usage,
    /// Live/peak heap when the binary counts allocations.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heap: Option<HeapUsage>,
}

static HEAP: OnceLock<fn() -> HeapUsage> = OnceLock::new();
static RELEASE: OnceLock<fn()> = OnceLock::new();

/// Install a hook that hands memory the allocator keeps after frees back to the system (first
/// call wins). The macOS allocator keeps freed large blocks resident (reusable, but counted in
/// the resident size) until the system runs short; the apps install
/// `malloc_zone_pressure_relief` so the resident size follows what is actually held.
pub fn set_release_hook(f: fn()) {
    let _ = RELEASE.set(f);
}

/// Return freed memory to the system now (after large temporaries were dropped: a decode, an
/// import). No-op without a hook.
pub fn release() {
    if let Some(f) = RELEASE.get() {
        f();
    }
}

/// Install the heap counter of an instrumented binary (first call wins).
pub fn set_heap_stats(f: fn() -> HeapUsage) {
    let _ = HEAP.set(f);
}

/// Live/peak heap bytes, when the binary installed a counter.
pub fn heap_stats() -> Option<HeapUsage> {
    HEAP.get().map(|f| f())
}

/// The GPU renderer's device buffers.
pub fn gpu_usage() -> GpuUsage {
    let g = lightcraft_gpu::memory();
    GpuUsage { allocated: g.allocated, pooled: g.pooled, retired: g.retired }
}

/// What the catalog's `photos` records take at least: each one's fixed part, the [`lightcraft_catalog::Photo`]
/// and the counts of the `Arc` it lives in. Counting the strings and lists they own would walk the
/// whole catalog, which takes seconds in a library of a million photos.
pub fn catalog_usage(photos: usize) -> Usage {
    const RECORD: usize = std::mem::size_of::<lightcraft_catalog::Photo>() + 2 * std::mem::size_of::<usize>();
    Usage::new(photos, photos.saturating_mul(RECORD))
}

impl crate::Session {
    /// What the engine's caches hold now.
    pub fn memory_report(&self) -> MemoryReport {
        let (thumb_sources, preview_sources, full_source) = self.media.usage();
        let (n, b) = self.media.rendered.mem_usage();
        let rendered = Usage::new(n, b);
        MemoryReport {
            thumb_sources,
            preview_sources,
            full_source,
            rendered,
            engine_bytes: thumb_sources.bytes + preview_sources.bytes + full_source.bytes + rendered.bytes,
            gpu: gpu_usage(),
            budget: budget(),
            cache_budget: self.media.budget(),
            work_bytes: work_gate().usage().0,
            work_limit: work_gate().usage().1,
            catalog: catalog_usage(self.catalog.len()),
            heap: heap_stats(),
        }
    }

    /// Set the memory budget (bytes; process-wide) and apply this session's cache share.
    pub fn set_memory_budget(&mut self, bytes: usize) -> usize {
        let b = set_budget(bytes);
        self.media.set_budget(cache_share(b));
        b
    }

    /// [`reset_budget`] for the process, and this session's cache share with it.
    pub fn reset_memory_budget(&mut self) -> usize {
        let b = reset_budget();
        self.media.set_budget(cache_share(b));
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbour_room_respects_the_budget_and_reserves_foreground_headroom() {
        let budget = 512 << 20;
        let fallback = neighbour_room(budget, None, 0);
        let recovered = neighbour_room(budget, Some(budget * 4), 0);
        assert!(fallback < recovered && recovered < budget);
        assert_eq!(neighbour_room(budget, Some(budget / 8), 0), 0);
        assert!(neighbour_room(budget, Some(budget), budget - fallback) < neighbour_room(budget, Some(budget), 0));
        assert!(neighbour_room(budget / 2, Some(budget * 4), 0) < recovered);
    }

    #[test]
    fn without_a_live_sample_the_room_holds_a_decode_of_a_common_raw() {
        let room = neighbour_room(1536 << 20, None, 0);
        // a 24 MP raw's float plane: 12 bytes a pixel
        assert!(room >= 24_000_000 * 12, "{room} bytes of room");
    }

    #[test]
    fn with_ample_headroom_the_room_holds_a_decode_of_a_45_mp_raw() {
        let budget = 1536 << 20;
        assert!(neighbour_room(budget, Some(budget * 4), 0) >= 45_000_000 * 12);
        assert!(neighbour_room(budget, Some(budget * 4), 0) <= neighbour_share(budget));
        // the foreground's own allowance is still reserved first
        assert_eq!(neighbour_room(budget, Some(budget / 4 + budget / 8), 0), budget / 16);
    }

    /// Inside a container or a systemd scope with `MemoryMax`, the budget is sized from the limit,
    /// not the machine's RAM (#3072).
    #[test]
    #[cfg(target_os = "linux")]
    fn total_ram_honours_the_cgroup_limit() {
        let ram = total_ram().unwrap();
        let info = std::fs::read_to_string("/proc/meminfo").unwrap();
        let physical = lightcraft_sysmem::limits::meminfo_bytes(&info, "MemTotal").unwrap();
        assert!(ram <= physical);
        let Some(limit) = lightcraft_sysmem::limits::cgroup_memory().limit else {
            lightcraft_testkit::skip!(System, "no cgroup memory limit on this process (run it under `systemd-run --user --scope -p MemoryMax=2G`)");
            return;
        };
        assert!(ram <= limit, "total_ram {ram} above the cgroup limit {limit}");
    }

    /// Windows knows the RAM (the budget used to be the 1.5 GiB cap whatever the machine had), held
    /// to the job object's memory limit when there is one (#3652).
    #[test]
    #[cfg(windows)]
    fn total_ram_is_known_on_windows_and_honours_the_job_limit() {
        let ram = total_ram().unwrap();
        // the effective total: a job limit can rightly hold it below any floor (128 MiB → 32 MiB budget)
        assert!(ram > 0);
        assert_eq!(Some(ram), lightcraft_sysmem::effective_total(), "total_ram is sysmem's RAM-or-job-limit total");
        assert_eq!(budget_for(Some(ram)) as u64, (ram / 4).min(3 << 29));
        let Some(limit) = lightcraft_sysmem::job_limit() else {
            lightcraft_testkit::skip!(System, "this process's job object (if any) sets no memory limit");
            return;
        };
        assert!(ram <= limit, "total_ram {ram} above the job memory limit {limit}");
    }

    /// The Windows total is not passed off as free memory: the face cache would load up to all of it.
    #[test]
    #[cfg(windows)]
    fn available_ram_is_not_the_total_on_windows() {
        assert_eq!(available_ram(), None);
    }

    /// The budget stays a quarter of a small limit, not raised to a floor above it (#3072).
    #[test]
    fn the_budget_is_a_quarter_of_the_total_at_most_1_5_gib() {
        const MIB: usize = 1 << 20;
        let budget_for_mib = |mib: u64| budget_for(Some(mib << 20));
        assert_eq!(budget_for_mib(128), 32 * MIB, "a 128 MiB cgroup limit");
        assert_eq!(budget_for_mib(512), 128 * MIB);
        // 4 GiB and up don't fit a 32-bit usize, but their quarter does
        assert_eq!(budget_for_mib(4096), 1024 * MIB);
        assert_eq!(budget_for_mib(5120), 1280 * MIB, "a quarter of the whole 5 GiB, not of the 4 GiB a 32-bit build can address");
        assert_eq!(budget_for_mib(64 * 1024), 1536 * MIB, "capped");
        assert_eq!(budget_for(None), 1536 * MIB, "unknown");
        assert_eq!(budget_for(Some(0)), 1, "never the 0 that means not computed");
    }

    /// Automatic (`app.memoryBudget {mb: 0}`) goes back to the default budget, which under a cgroup
    /// limit below 256 MiB is less than the 64 MB an explicit budget needs (#3072).
    #[test]
    fn mb_0_goes_back_to_the_automatic_budget() {
        let mut s = crate::Session::new();
        let r = s.execute("app.memoryBudget", &serde_json::json!({"mb": 0}));
        assert!(r.is_ok(), "{r:?}");
        assert_eq!(budget(), default_budget());
        assert!(s.execute("app.memoryBudget", &serde_json::json!({"mb": 32})).is_err(), "an explicit budget is still at least 64 MB");
    }
}
