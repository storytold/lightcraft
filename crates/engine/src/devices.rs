//! Cameras and memory cards: mounted volumes with a `DCIM` folder (the DCF layout every camera
//! writes). Listed by `library.devices`; the app offers them under File → Import from Device, and
//! the import review copies from them into the library.
//!
//! Menus are rebuilt every frame (even with their popups closed), so [`devices`] never touches the
//! disk: it serves the last scan and, when that is older than [`MAX_AGE`], starts one background
//! rescan (coalesced; no lock is held while it runs). A changed result calls the [`on_change`]
//! hook, which the UI uses to repaint, so hot-plugged cards still appear. [`devices_now`] scans
//! synchronously for explicit requests (`library.devices`, Add from Device without a path).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Device {
    /// The volume's name ("EOS_DIGITAL", "Untitled").
    pub name: String,
    /// Its `DCIM` folder (what gets imported).
    pub path: String,
    /// The volume's mount point.
    pub root: String,
}

/// How long a scan is served before [`devices`] starts another one.
pub const MAX_AGE: Duration = Duration::from_secs(2);

/// Folders whose children are mounted volumes on this platform. `LIGHTCRAFT_DEVICE_ROOTS`
/// (paths joined like `PATH`) replaces them (tests, unusual mounts).
fn mount_parents() -> Vec<std::path::PathBuf> {
    if let Some(v) = std::env::var_os("LIGHTCRAFT_DEVICE_ROOTS") {
        return std::env::split_paths(&v).collect();
    }
    let mut out = Vec::new();
    if cfg!(target_os = "macos") {
        out.push("/Volumes".into());
    } else if cfg!(any(target_os = "linux", target_os = "freebsd")) {
        // Linux desktops mount under /media/$USER or /run/media/$USER; FreeBSD's automounter
        // (automount/autofs, or a desktop's) under /media. Missing folders are skipped.
        if let Ok(user) = std::env::var("USER") {
            out.push(format!("/media/{user}").into());
            out.push(format!("/run/media/{user}").into());
        }
        out.push("/media".into());
        out.push("/mnt".into());
    }
    out
}

type Scanner = dyn Fn() -> Vec<Device> + Send + Sync;
type Notify = dyn Fn() + Send + Sync;

#[derive(Default)]
struct WatchState {
    list: Vec<Device>,
    /// When the served list was scanned (`None`: never). No clock (and no threads) on wasm, where
    /// there are no mounted volumes either.
    #[cfg(not(target_arch = "wasm32"))]
    scanned: Option<std::time::Instant>,
    /// A background scan is running.
    refreshing: bool,
}

/// A cached device list, refreshed off the calling thread.
pub struct DeviceWatch {
    scanner: Box<Scanner>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    max_age: Duration,
    state: Mutex<WatchState>,
    notify: Mutex<Option<Arc<Notify>>>,
}

impl DeviceWatch {
    pub fn new(scanner: impl Fn() -> Vec<Device> + Send + Sync + 'static, max_age: Duration) -> Arc<Self> {
        Arc::new(DeviceWatch { scanner: Box::new(scanner), max_age, state: Mutex::default(), notify: Mutex::new(None) })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, WatchState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Called (on the scanning thread) whenever a scan changes the list.
    pub fn on_change(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.notify.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(f));
    }

    /// The last scan, immediately; starts a background rescan when it is stale and none is running.
    pub fn get(self: &Arc<Self>) -> Vec<Device> {
        let mut s = self.state();
        #[cfg(not(target_arch = "wasm32"))]
        if !s.refreshing && s.scanned.is_none_or(|t| t.elapsed() >= self.max_age) {
            s.refreshing = true;
            let me = self.clone();
            // the scan runs without the state lock; `get` only ever waits for a list clone
            let spawned = std::thread::Builder::new().name("lightcraft-devices".into()).spawn(move || {
                let list = (me.scanner)();
                me.store(list);
            });
            if spawned.is_err() {
                s.refreshing = false;
            }
        }
        s.list.clone()
    }

    /// Like [`DeviceWatch::get`], but `None` until the first scan has landed, so an empty list
    /// means no cards rather than not looked yet.
    pub fn get_scanned(self: &Arc<Self>) -> Option<Vec<Device>> {
        let _ = self.get();
        let s = self.state();
        #[cfg(not(target_arch = "wasm32"))]
        let scanned = s.scanned.is_some();
        #[cfg(target_arch = "wasm32")]
        let scanned = false;
        scanned.then(|| s.list.clone())
    }

    /// Scan now on this thread, and serve the result to later [`DeviceWatch::get`] calls.
    pub fn scan_now(&self) -> Vec<Device> {
        let list = (self.scanner)();
        self.store(list.clone());
        list
    }

    fn store(&self, list: Vec<Device>) {
        let changed = {
            let mut s = self.state();
            s.refreshing = false;
            #[cfg(not(target_arch = "wasm32"))]
            {
                s.scanned = Some(std::time::Instant::now());
            }
            let changed = s.list != list;
            s.list = list;
            changed
        };
        if changed {
            let f = self.notify.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(f) = f {
                f();
            }
        }
    }

    /// A background scan is running.
    pub fn refreshing(&self) -> bool {
        self.state().refreshing
    }
}

fn global() -> &'static Arc<DeviceWatch> {
    static WATCH: std::sync::OnceLock<Arc<DeviceWatch>> = std::sync::OnceLock::new();
    WATCH.get_or_init(|| DeviceWatch::new(scan, MAX_AGE))
}

/// Mounted volumes that look like a camera or a memory card, without blocking: the last scan,
/// refreshed in the background when older than [`MAX_AGE`] (empty until the first scan lands).
pub fn devices() -> Vec<Device> {
    global().get()
}

/// [`devices`], but `None` until the first scan lands. The import prompt uses it so a card that was
/// already in when LightCraft started isn't taken for a new one.
pub fn devices_scanned() -> Option<Vec<Device>> {
    global().get_scanned()
}

/// Scan the mounted volumes now (blocking), for explicit requests.
pub fn devices_now() -> Vec<Device> {
    global().scan_now()
}

/// Run `f` whenever a scan changes the device list (the UI requests a repaint).
pub fn on_change(f: impl Fn() + Send + Sync + 'static) {
    global().on_change(f);
}

/// Looks at every drive from D: to Z: on Windows, so it runs with the "No Disk" dialog off
/// ([`lightcraft_sysmem::quiet_drive_errors`]): an empty card reader, or a player charging over USB, is
/// then just a drive without a `DCIM` folder, instead of a box that comes back with every rescan (#4936).
fn scan() -> Vec<Device> {
    lightcraft_sysmem::quiet_drive_errors(|| {
        let mut extra = Vec::new();
        if cfg!(windows) && std::env::var_os("LIGHTCRAFT_DEVICE_ROOTS").is_none() {
            extra.extend((b'D'..=b'Z').map(|c| std::path::PathBuf::from(format!("{}:\\", c as char))));
        }
        devices_in(&mount_parents(), extra)
    })
}

/// Devices among the children of `parents`, plus the volume roots `extra`.
pub fn devices_in(parents: &[std::path::PathBuf], extra: Vec<std::path::PathBuf>) -> Vec<Device> {
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    for parent in parents {
        if let Ok(rd) = std::fs::read_dir(parent) {
            let mut v: Vec<_> = rd.flatten().map(|e| e.path()).collect();
            v.sort();
            // the startup disk shows up in /Volumes as a symlink to /
            roots.extend(v.into_iter().filter(|p| !p.is_symlink()));
        }
    }
    roots.extend(extra);
    let mut out: Vec<Device> = Vec::new();
    for root in roots {
        let Some(dcim) = dcim_in(&root) else { continue };
        let name = root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| root.to_string_lossy().to_string());
        if !out.iter().any(|d| d.root == root.to_string_lossy()) {
            out.push(Device { name, path: dcim.to_string_lossy().to_string(), root: root.to_string_lossy().to_string() });
        }
    }
    out
}

/// The volume's `DCIM` folder: the usual spellings are checked directly, so a volume's root is
/// only listed (other spellings on a case-sensitive volume) off Windows, whose drives aren't.
pub fn dcim_in(root: &std::path::Path) -> Option<std::path::PathBuf> {
    if let Some(p) = ["DCIM", "dcim"].iter().map(|n| root.join(n)).find(|p| p.is_dir()) {
        return Some(p);
    }
    if cfg!(windows) {
        return None;
    }
    std::fs::read_dir(root).ok()?.flatten().map(|e| e.path()).find(|p| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("DCIM")) && p.is_dir())
}

/// Like [`dcim_in`], but never follows a symlink named `DCIM` (a real camera card's `DCIM` is a
/// directory, whereas a user symlink like `~/DCIM -> /mnt/stalled_nas` must not be traversed).
fn has_real_dcim(root: &std::path::Path) -> bool {
    if ["DCIM", "dcim"].iter().map(|n| root.join(n)).any(|p| std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_dir())) {
        return true;
    }
    if cfg!(windows) {
        return false;
    }
    let Ok(rd) = std::fs::read_dir(root) else { return false };
    rd.flatten().any(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case("DCIM") && e.file_type().is_ok_and(|ft| ft.is_dir()))
}

/// How long an alias or ancestor `DCIM` lookup waits for uncached/expired entries to resolve.
/// Fast local filesystem lookups finish in under a millisecond; a stalled network mount times out
/// without hanging the import review.
#[cfg(not(target_arch = "wasm32"))]
const PARENT_ALIAS_TIMEOUT: Duration = Duration::from_millis(100);

type ProbeFn<V> = dyn Fn(&std::path::Path) -> V + Send + Sync;

#[cfg(not(target_arch = "wasm32"))]
type ProbeWaiter<V> = (u64, usize, std::sync::mpsc::Sender<(usize, V)>);

struct ProbeEntry<V> {
    value: Option<V>,
    #[cfg(not(target_arch = "wasm32"))]
    checked: Option<std::time::Instant>,
    refreshing: bool,
    #[cfg(not(target_arch = "wasm32"))]
    waiters: Vec<ProbeWaiter<V>>,
}

impl<V> Default for ProbeEntry<V> {
    fn default() -> Self {
        ProbeEntry {
            value: None,
            #[cfg(not(target_arch = "wasm32"))]
            checked: None,
            refreshing: false,
            #[cfg(not(target_arch = "wasm32"))]
            waiters: Vec::new(),
        }
    }
}

/// Unregisters a caller's waiter id from all subscribed entries on exit (early match or timeout)
/// so a permanently stalled lookup never accumulates dropped senders.
#[cfg(not(target_arch = "wasm32"))]
struct WaiterGuard<'a, V> {
    entries: &'a Mutex<std::collections::HashMap<std::path::PathBuf, ProbeEntry<V>>>,
    waiter_id: u64,
    keys: Vec<std::path::PathBuf>,
}

#[cfg(not(target_arch = "wasm32"))]
impl<V> Drop for WaiterGuard<'_, V> {
    fn drop(&mut self) {
        if self.keys.is_empty() {
            return;
        }
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        for key in &self.keys {
            if let Some(entry) = map.get_mut(key) {
                entry.waiters.retain(|(id, _, _)| *id != self.waiter_id);
            }
        }
    }
}

/// Generic bounded off-thread probe cache shared by mount-parent alias resolution and ancestor
/// `DCIM` checks:
/// - Fresh cached entries return immediately without I/O.
/// - Uncached or expired entries refresh off-thread (at most one worker per key); concurrent or
///   subsequent callers attach to an in-flight lookup within their own bounded wait instead of
///   spawning a duplicate or skipping the wait.
/// - Expired cached entries are revalidated within the bounded wait rather than trusted blindly.
struct BoundedProbeCache<V: Clone + Send + 'static> {
    probe: Box<ProbeFn<V>>,
    #[cfg(not(target_arch = "wasm32"))]
    thread_name: &'static str,
    #[cfg(not(target_arch = "wasm32"))]
    max_age: Duration,
    #[cfg(not(target_arch = "wasm32"))]
    wait: Duration,
    entries: Mutex<std::collections::HashMap<std::path::PathBuf, ProbeEntry<V>>>,
}

impl<V: Clone + Send + 'static> BoundedProbeCache<V> {
    fn new(probe: impl Fn(&std::path::Path) -> V + Send + Sync + 'static, thread_name: &'static str, max_age: Duration, wait: Duration) -> Arc<Self> {
        #[cfg(target_arch = "wasm32")]
        let _ = (thread_name, max_age, wait);
        Arc::new(BoundedProbeCache {
            probe: Box::new(probe),
            #[cfg(not(target_arch = "wasm32"))]
            thread_name,
            #[cfg(not(target_arch = "wasm32"))]
            max_age,
            #[cfg(not(target_arch = "wasm32"))]
            wait,
            entries: Mutex::default(),
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn next_waiter_id() -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn spawn_refresh(self: &Arc<Self>, key: std::path::PathBuf) -> bool {
        let me = self.clone();
        let on_err = key.clone();
        let spawned = std::thread::Builder::new().name(self.thread_name.into()).spawn(move || {
            let value = (me.probe)(&key);
            let waiters = {
                let mut map = me.entries.lock().unwrap_or_else(|e| e.into_inner());
                let entry = map.entry(key).or_default();
                entry.value = Some(value.clone());
                entry.checked = Some(std::time::Instant::now());
                entry.refreshing = false;
                std::mem::take(&mut entry.waiters)
            };
            for (_, idx, tx) in waiters {
                let _ = tx.send((idx, value.clone()));
            }
        });
        if spawned.is_err() {
            let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = map.get_mut(&on_err) {
                entry.refreshing = false;
            }
            return false;
        }
        true
    }

    /// Probe `keys` and collect indices whose fresh value satisfies `pred`, returning immediately
    /// on the first match when `stop_on_first` is true.
    fn collect_matching(self: &Arc<Self>, keys: &[std::path::PathBuf], stop_on_first: bool, pred: impl Fn(&V) -> bool) -> Vec<usize> {
        #[cfg(not(target_arch = "wasm32"))]
        let wait = self.wait;
        #[cfg(target_arch = "wasm32")]
        let wait = Duration::ZERO;
        self.collect_matching_within(keys, stop_on_first, wait, pred)
    }

    fn collect_matching_within(
        self: &Arc<Self>,
        keys: &[std::path::PathBuf],
        stop_on_first: bool,
        wait: Duration,
        pred: impl Fn(&V) -> bool,
    ) -> Vec<usize> {
        #[cfg(target_arch = "wasm32")]
        let _ = wait;
        let mut matched = Vec::new();
        if keys.is_empty() {
            return matched;
        }
        #[cfg(target_arch = "wasm32")]
        {
            for (idx, key) in keys.iter().enumerate() {
                if key.as_os_str().is_empty() {
                    continue;
                }
                if pred(&(self.probe)(key)) {
                    matched.push(idx);
                    if stop_on_first {
                        break;
                    }
                }
            }
            matched
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let waiter_id = Self::next_waiter_id();
            let (tx, rx) = std::sync::mpsc::channel::<(usize, V)>();
            let mut guard = WaiterGuard { entries: &self.entries, waiter_id, keys: Vec::new() };
            let mut pending = 0usize;
            for (idx, key) in keys.iter().enumerate() {
                if key.as_os_str().is_empty() {
                    continue;
                }
                let (fresh_val, need_spawn) = {
                    let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                    let entry = map.entry(key.clone()).or_default();
                    let fresh = entry.checked.is_some_and(|t| t.elapsed() < self.max_age);
                    if fresh && let Some(v) = entry.value.clone() {
                        (Some(v), false)
                    } else {
                        entry.waiters.push((waiter_id, idx, tx.clone()));
                        guard.keys.push(key.clone());
                        let spawn = !entry.refreshing;
                        if spawn {
                            entry.refreshing = true;
                        }
                        (None, spawn)
                    }
                };
                if let Some(v) = fresh_val {
                    if pred(&v) {
                        matched.push(idx);
                        if stop_on_first {
                            return matched;
                        }
                    }
                    continue;
                }
                if need_spawn {
                    if self.spawn_refresh(key.clone()) {
                        pending += 1;
                    } else {
                        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(entry) = map.get_mut(key) {
                            entry.waiters.retain(|(id, _, _)| *id != waiter_id);
                        }
                    }
                } else {
                    // Attached to an already-running refresh for this key.
                    pending += 1;
                }
            }
            drop(tx);
            if pending == 0 {
                return matched;
            }
            let deadline = std::time::Instant::now() + wait;
            for _ in 0..pending {
                let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                    break;
                };
                match rx.recv_timeout(rem) {
                    Ok((idx, v)) => {
                        if pred(&v) {
                            matched.push(idx);
                            if stop_on_first {
                                return matched;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            matched
        }
    }
}

/// Cached, non-blocking resolver for mount-parent aliases (e.g. `/var` → `/private/var` or a
/// symlinked folder in `LIGHTCRAFT_DEVICE_ROOTS`). Each parent refreshes independently off the
/// calling thread so one stalled mount never blocks another parent or a local import review.
pub struct ParentAliasCache {
    inner: Arc<BoundedProbeCache<Option<std::path::PathBuf>>>,
}

impl ParentAliasCache {
    /// Create a cache backed by `resolver`, caching entries for `max_age` and waiting at most
    /// `wait` for uncached or expired parents to resolve.
    pub fn new(
        resolver: impl Fn(&std::path::Path) -> Option<std::path::PathBuf> + Send + Sync + 'static,
        max_age: Duration,
        wait: Duration,
    ) -> Arc<Self> {
        Arc::new(ParentAliasCache { inner: BoundedProbeCache::new(resolver, "lightcraft-device-parent", max_age, wait) })
    }

    /// Whether any parent in `parents` resolves (canonically) to one of `targets`.
    ///
    /// Fresh cached answers are checked immediately; uncached and expired parents resolve
    /// concurrently off-thread up to the configured wait budget, sharing in-flight lookups across
    /// callers without spawning duplicate threads.
    pub fn resolve_matching(self: &Arc<Self>, parents: &[std::path::PathBuf], targets: &[std::path::PathBuf]) -> bool {
        if parents.is_empty() || targets.is_empty() {
            return false;
        }
        !self.inner.collect_matching(parents, true, |v| v.as_ref().is_some_and(|c| targets.iter().any(|t| path_eq(t, c)))).is_empty()
    }
}

fn global_parent_aliases() -> &'static Arc<ParentAliasCache> {
    static ALIASES: std::sync::OnceLock<Arc<ParentAliasCache>> = std::sync::OnceLock::new();
    #[cfg(not(target_arch = "wasm32"))]
    let wait = PARENT_ALIAS_TIMEOUT;
    #[cfg(target_arch = "wasm32")]
    let wait = Duration::ZERO;
    ALIASES.get_or_init(|| ParentAliasCache::new(|p| std::fs::canonicalize(p).ok(), MAX_AGE, wait))
}

fn global_dcim_probes() -> &'static Arc<BoundedProbeCache<bool>> {
    static PROBES: std::sync::OnceLock<Arc<BoundedProbeCache<bool>>> = std::sync::OnceLock::new();
    #[cfg(not(target_arch = "wasm32"))]
    let wait = PARENT_ALIAS_TIMEOUT;
    #[cfg(target_arch = "wasm32")]
    let wait = Duration::ZERO;
    PROBES.get_or_init(|| BoundedProbeCache::new(|p| !p.is_symlink() && has_real_dcim(p), "lightcraft-device-dcim", MAX_AGE, wait))
}

/// Collapse `.` and `..` components without touching the filesystem so lexical comparisons don't
/// mistake `/media/SD/../local/a.jpg` for a file inside `/media/SD`.
fn normalize_lexical(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(c.as_os_str()),
            },
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => out.push(c.as_os_str()),
        }
    }
    out
}

/// Compare two path components, handling Windows case-insensitivity and verbatim `\\?\X:` drive
/// prefixes returned by `std::fs::canonicalize`.
fn same_component(a: std::path::Component<'_>, b: std::path::Component<'_>) -> bool {
    use std::path::{Component, Prefix};
    if cfg!(windows) {
        match (a, b) {
            (Component::Prefix(pa), Component::Prefix(pb)) => match (pa.kind(), pb.kind()) {
                (Prefix::Disk(da) | Prefix::VerbatimDisk(da), Prefix::Disk(db) | Prefix::VerbatimDisk(db)) => da.eq_ignore_ascii_case(&db),
                _ => pa.as_os_str().to_string_lossy().eq_ignore_ascii_case(&pb.as_os_str().to_string_lossy()),
            },
            _ => a.as_os_str().to_string_lossy().eq_ignore_ascii_case(&b.as_os_str().to_string_lossy()),
        }
    } else {
        a == b
    }
}

/// Whether `a` and `b` denote the same path by components.
fn path_eq(a: &std::path::Path, b: &std::path::Path) -> bool {
    if a.as_os_str().is_empty() || b.as_os_str().is_empty() {
        return false;
    }
    if cfg!(windows) {
        let mut pa = a.components();
        let mut pb = b.components();
        loop {
            match (pa.next(), pb.next()) {
                (None, None) => return true,
                (Some(ca), Some(cb)) if same_component(ca, cb) => {}
                _ => return false,
            }
        }
    } else {
        a == b
    }
}

/// Whether `path` is equal to or inside `root` by path components (case-insensitive on Windows).
fn path_within(path: &std::path::Path, root: &std::path::Path) -> bool {
    if root.as_os_str().is_empty() || path.as_os_str().is_empty() {
        return false;
    }
    if cfg!(windows) {
        let mut p = path.components();
        for rc in root.components() {
            let Some(pc) = p.next() else { return false };
            if !same_component(pc, rc) {
                return false;
            }
        }
        true
    } else {
        path.starts_with(root)
    }
}

/// Canonicalize `path`, caching canonical parent folders for regular files so large batches from
/// one folder don't repeat parent lookups. Directories (including directory symlinks with a
/// trailing separator, which Unix `symlink_metadata` follows and reports as directories) are
/// always canonicalized directly.
fn canonicalize_cached(
    path: &std::path::Path,
    parent_cache: &mut std::collections::HashMap<std::path::PathBuf, Option<std::path::PathBuf>>,
) -> Option<std::path::PathBuf> {
    match (path.parent(), path.file_name(), std::fs::symlink_metadata(path)) {
        (Some(parent), Some(name), Ok(meta)) if !parent.as_os_str().is_empty() && meta.file_type().is_file() => {
            let entry = parent_cache.entry(parent.to_path_buf()).or_insert_with(|| std::fs::canonicalize(parent).ok());
            entry.as_ref().map(|p| p.join(name))
        }
        _ => std::fs::canonicalize(path).ok(),
    }
}

/// Direct child of `parent` along `path` (the volume root `path` belongs to under `parent`), if
/// `path` lies inside `parent`.
fn child_under(path: &std::path::Path, parent: &std::path::Path) -> Option<std::path::PathBuf> {
    if parent.as_os_str().is_empty() || !path_within(path, parent) {
        return None;
    }
    let mut rest = path.components().skip(parent.components().count());
    let std::path::Component::Normal(child) = rest.next()? else { return None };
    Some(parent.join(child))
}

/// Windows drive root (`D:\`–`Z:\`) that `path` belongs to, if any.
fn windows_card_drive(path: &std::path::Path) -> Option<std::path::PathBuf> {
    let std::path::Component::Prefix(prefix) = path.components().next()? else { return None };
    let letter = match prefix.kind() {
        std::path::Prefix::Disk(d) | std::path::Prefix::VerbatimDisk(d) => d.to_ascii_uppercase(),
        _ => return None,
    };
    (b'D'..=b'Z').contains(&letter).then(|| std::path::PathBuf::from(format!("{}:\\", letter as char)))
}

/// Whether `path` lies on (or is the mount point of) any camera or memory card in `devices`.
///
/// Resolves canonical paths when both `path` and a device root exist on disk (so symlinks and
/// aliases like `/var` → `/private/var` match the real volume), falling back to lexical path
/// normalization otherwise.
pub fn path_on_device(path: &std::path::Path, devices: &[Device]) -> bool {
    any_on_device([path], devices)
}

/// Whether any path in `paths` lies on (or is the mount point of) a camera or memory card in
/// `devices`.
pub fn any_on_device<I, P>(paths: I, devices: &[Device]) -> bool
where
    I: IntoIterator<Item = P>,
    P: AsRef<std::path::Path>,
{
    let lex_roots: Vec<std::path::PathBuf> =
        devices.iter().filter(|d| !d.root.is_empty()).map(|d| normalize_lexical(std::path::Path::new(&d.root))).collect();
    if lex_roots.is_empty() {
        return false;
    }
    let canon_roots: Vec<std::path::PathBuf> =
        devices.iter().filter(|d| !d.root.is_empty()).filter_map(|d| std::fs::canonicalize(&d.root).ok()).collect();
    let mut parent_cache: std::collections::HashMap<std::path::PathBuf, Option<std::path::PathBuf>> = std::collections::HashMap::new();
    for item in paths {
        let path = item.as_ref();
        if path.as_os_str().is_empty() {
            continue;
        }
        if !canon_roots.is_empty()
            && let Some(canon) = canonicalize_cached(path, &mut parent_cache)
        {
            if canon_roots.iter().any(|r| path_within(&canon, r)) {
                return true;
            }
            continue;
        }
        let lex = normalize_lexical(path);
        if lex_roots.iter().any(|r| path_within(&lex, r)) {
            return true;
        }
    }
    false
}

fn any_path_on_mounted_device_with_probes<I, P>(
    paths: I,
    parents: &[std::path::PathBuf],
    check_windows_drives: bool,
    aliases: &Arc<ParentAliasCache>,
    dcim_probes: &Arc<BoundedProbeCache<bool>>,
) -> bool
where
    I: IntoIterator<Item = P>,
    P: AsRef<std::path::Path>,
{
    let mut paths = paths.into_iter().peekable();
    if paths.peek().is_none() {
        return false;
    }
    let lex_parents: Vec<(std::path::PathBuf, std::path::PathBuf)> =
        parents.iter().filter(|p| !p.as_os_str().is_empty()).map(|p| (p.clone(), normalize_lexical(p))).collect();
    let mut parent_cache: std::collections::HashMap<std::path::PathBuf, Option<std::path::PathBuf>> = std::collections::HashMap::new();
    let mut root_cache: std::collections::HashMap<std::path::PathBuf, bool> = std::collections::HashMap::new();
    let mut dcim_cache: std::collections::HashMap<std::path::PathBuf, bool> = std::collections::HashMap::new();
    let mut drive_cache: std::collections::HashMap<std::path::PathBuf, bool> = std::collections::HashMap::new();
    let mut deferred_targets: Vec<std::path::PathBuf> = Vec::new();
    for item in paths {
        let path = item.as_ref();
        if path.as_os_str().is_empty() {
            continue;
        }
        let lex = normalize_lexical(path);
        let resolved = canonicalize_cached(path, &mut parent_cache).unwrap_or_else(|| lex.clone());
        if check_windows_drives
            && let Some(drive) = windows_card_drive(&resolved)
            && *drive_cache.entry(drive.clone()).or_insert_with(|| dcim_in(&drive).is_some())
        {
            return true;
        }
        if lex_parents.is_empty() {
            continue;
        }
        // Direct lexical match against configured mount parents: only probes the volume root
        // itself, never ancestors outside the mount roots and never other mount parents.
        for (_, lp) in &lex_parents {
            if let Some(root) = child_under(&resolved, lp)
                && *root_cache.entry(root.clone()).or_insert_with(|| !root.is_symlink() && dcim_in(&root).is_some())
            {
                return true;
            }
        }
        // For paths that did not match lexically (ordinary local paths or cards under a symlinked
        // mount alias), probe the source path's own ancestors through `dcim_probes` (which never
        // follows `DCIM` symlinks and bounds any stalled mount point off-thread). If no ancestor
        // holds a real `DCIM` directory, no configured mount parent is ever queried.
        let start = if resolved.is_file() { resolved.parent() } else { Some(resolved.as_path()) };
        let mut candidates: Vec<std::path::PathBuf> = Vec::new();
        let mut uncached: Vec<std::path::PathBuf> = Vec::new();
        if let Some(dir) = start {
            for ancestor in dir.ancestors() {
                let Some(parent) = ancestor.parent() else { break };
                if parent.as_os_str().is_empty() {
                    break;
                }
                let buf = ancestor.to_path_buf();
                if !dcim_cache.contains_key(&buf) {
                    uncached.push(buf.clone());
                }
                candidates.push(buf);
            }
        }
        if !uncached.is_empty() {
            let found = dcim_probes.collect_matching(&uncached, false, |has| *has);
            let found_set: std::collections::HashSet<usize> = found.into_iter().collect();
            for (idx, ancestor) in uncached.into_iter().enumerate() {
                dcim_cache.insert(ancestor, found_set.contains(&idx));
            }
        }
        let mut vol_parents: Vec<std::path::PathBuf> = Vec::new();
        for ancestor in &candidates {
            if dcim_cache.get(ancestor).copied().unwrap_or(false)
                && let Some(parent) = ancestor.parent()
            {
                let parent_buf = parent.to_path_buf();
                if !vol_parents.contains(&parent_buf) {
                    vol_parents.push(parent_buf);
                }
            }
        }
        if vol_parents.is_empty() {
            continue;
        }
        // If the uncanonicalized input path already lay under a configured parent (e.g. a mount
        // alias like `/var/folders/...`), resolve only that related parent without touching others.
        let related: Vec<std::path::PathBuf> =
            lex_parents.iter().filter(|(_, lp)| child_under(&lex, lp).is_some()).map(|(raw, _)| raw.clone()).collect();
        if !related.is_empty() && aliases.resolve_matching(&related, &vol_parents) {
            return true;
        }
        for vp in vol_parents {
            if !deferred_targets.iter().any(|t| path_eq(t, &vp)) {
                deferred_targets.push(vp);
            }
        }
    }
    if deferred_targets.is_empty() {
        return false;
    }
    let raw_parents: Vec<std::path::PathBuf> = lex_parents.into_iter().map(|(raw, _)| raw).collect();
    aliases.resolve_matching(&raw_parents, &deferred_targets)
}

/// Whether any path in `paths` lies on a mounted camera or memory card (a volume with a `DCIM`
/// folder) under `parents`, or on Windows drives `D:`–`Z:` when `check_windows_drives` is set,
/// resolving mount-parent aliases through `aliases`.
///
/// Checks direct lexical matches against `parents` first, then inspects each source path's own
/// ancestors for a non-symlink `DCIM` directory through bounded off-thread probes so ordinary
/// local paths never touch configured mount parents and stalled `DCIM` mounts cannot hang review
/// completion.
pub fn any_path_on_mounted_device_with<I, P>(
    paths: I,
    parents: &[std::path::PathBuf],
    check_windows_drives: bool,
    aliases: &Arc<ParentAliasCache>,
) -> bool
where
    I: IntoIterator<Item = P>,
    P: AsRef<std::path::Path>,
{
    any_path_on_mounted_device_with_probes(paths, parents, check_windows_drives, aliases, global_dcim_probes())
}

/// Whether any path in `paths` lies on a mounted camera or memory card (a volume with a `DCIM`
/// folder) under `parents`, or on Windows drives `D:`–`Z:` when `check_windows_drives` is set.
///
/// Unlike [`devices_now`], this only probes the specific volume(s) referenced by `paths`, never
/// enumerating unrelated mounts (which may be stalled) and never updating the shared device cache.
pub fn any_path_on_mounted_device_in<I, P>(paths: I, parents: &[std::path::PathBuf], check_windows_drives: bool) -> bool
where
    I: IntoIterator<Item = P>,
    P: AsRef<std::path::Path>,
{
    #[cfg(not(target_arch = "wasm32"))]
    let wait = PARENT_ALIAS_TIMEOUT;
    #[cfg(target_arch = "wasm32")]
    let wait = Duration::ZERO;
    let aliases = ParentAliasCache::new(|p| std::fs::canonicalize(p).ok(), MAX_AGE, wait);
    any_path_on_mounted_device_with(paths, parents, check_windows_drives, &aliases)
}

/// Whether any path in `paths` lies on a mounted camera or memory card on this host, probing only
/// the volume(s) referenced by `paths`.
pub fn any_path_on_mounted_device<I, P>(paths: I) -> bool
where
    I: IntoIterator<Item = P>,
    P: AsRef<std::path::Path>,
{
    let check_windows = cfg!(windows) && std::env::var_os("LIGHTCRAFT_DEVICE_ROOTS").is_none();
    any_path_on_mounted_device_with(paths, &mount_parents(), check_windows, global_parent_aliases())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn volumes_with_a_dcim_folder_are_devices() {
        let base = std::env::temp_dir().join(format!("lc-devices-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("EOS_DIGITAL/DCIM/100CANON")).unwrap();
        std::fs::create_dir_all(base.join("Backup/Photos")).unwrap();
        std::fs::create_dir_all(base.join("SD/dcim")).unwrap();
        std::fs::create_dir_all(base.join("X/Dcim")).unwrap();
        let d = devices_in(std::slice::from_ref(&base), Vec::new());
        let names: Vec<&str> = d.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, ["EOS_DIGITAL", "SD", "X"], "{d:?}");
        // the DCIM folder itself, in a spelling that opens on that volume
        for x in &d {
            let p = std::path::Path::new(&x.path);
            assert!(p.is_dir() && p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("DCIM")), "{x:?}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    fn card(name: &str) -> Device {
        Device { name: name.into(), path: format!("/v/{name}/DCIM"), root: format!("/v/{name}") }
    }

    /// Wait (bounded) for `f`.
    fn until(f: impl Fn() -> bool) -> bool {
        let t = std::time::Instant::now();
        while t.elapsed() < Duration::from_secs(20) {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn slow_scans_never_block_and_hot_plug_still_arrives() {
        // a scanner that takes 1.5 s (a sleeping network drive) and counts its runs
        const SLOW: Duration = Duration::from_millis(1500);
        let mounted = Arc::new(Mutex::new(Vec::<Device>::new()));
        let runs = Arc::new(AtomicUsize::new(0));
        let (m, r) = (mounted.clone(), runs.clone());
        let watch = DeviceWatch::new(
            move || {
                r.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(SLOW);
                m.lock().unwrap().clone()
            },
            Duration::from_millis(20),
        );
        let changes = Arc::new(AtomicUsize::new(0));
        let c = changes.clone();
        watch.on_change(move || {
            c.fetch_add(1, Ordering::SeqCst);
        });
        // cold: served at once (empty) while one scan runs in the background
        let t = std::time::Instant::now();
        for _ in 0..50 {
            assert!(watch.get().is_empty());
        }
        assert!(t.elapsed() < SLOW / 2, "get() waited for the scan: {:?}", t.elapsed());
        assert!(watch.refreshing());
        assert!(until(|| !watch.refreshing()));
        assert_eq!(runs.load(Ordering::SeqCst), 1, "requests while scanning are coalesced");
        assert_eq!(changes.load(Ordering::SeqCst), 0, "nothing changed");
        // a card is plugged in: the next stale request starts a rescan, still without waiting
        mounted.lock().unwrap().push(card("EOS_DIGITAL"));
        std::thread::sleep(Duration::from_millis(40));
        let t = std::time::Instant::now();
        assert!(watch.get().is_empty(), "the old list is served while rescanning");
        assert!(t.elapsed() < SLOW / 2, "warm get() waited: {:?}", t.elapsed());
        assert!(until(|| changes.load(Ordering::SeqCst) == 1), "a changed scan notifies");
        assert_eq!(watch.get(), [card("EOS_DIGITAL")]);
        // explicit requests scan synchronously
        assert!(until(|| !watch.refreshing()));
        mounted.lock().unwrap().clear();
        assert!(watch.scan_now().is_empty());
        assert_eq!(changes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn get_scanned_waits_for_the_first_scan() {
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let g = gate.clone();
        let watch = DeviceWatch::new(
            move || {
                while !g.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                vec![card("NIKON Z 8")]
            },
            Duration::from_secs(60),
        );
        assert_eq!(watch.get_scanned(), None, "nothing scanned yet");
        assert_eq!(watch.get_scanned(), None);
        gate.store(true, Ordering::SeqCst);
        assert!(until(|| watch.get_scanned().is_some()));
        assert_eq!(watch.get_scanned(), Some(vec![card("NIKON Z 8")]));
    }

    #[test]
    fn paths_on_mounted_devices_are_recognized_without_false_matches() {
        let base = std::env::temp_dir().join(format!("lc-device-match-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let card_root = base.join("EOS_DIGITAL");
        let dcim_file = card_root.join("DCIM/100CANON/IMG_0001.jpg");
        let extra_file = card_root.join("PRIVATE/CLIP.jpg");
        let sibling_file = base.join("EOS_DIGITAL_BACKUP/IMG_0001.jpg");
        let local_file = base.join("local/IMG_0002.jpg");
        for f in [&dcim_file, &extra_file, &sibling_file, &local_file] {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, b"x").unwrap();
        }
        let mounted = vec![Device {
            name: "EOS_DIGITAL".into(),
            path: card_root.join("DCIM").to_string_lossy().to_string(),
            root: card_root.to_string_lossy().to_string(),
        }];

        assert!(path_on_device(&card_root, &mounted), "the card mount point itself");
        assert!(path_on_device(&dcim_file, &mounted), "a file inside DCIM");
        assert!(path_on_device(&extra_file, &mounted), "a file elsewhere on the same card");
        assert!(!path_on_device(&sibling_file, &mounted), "a sibling folder sharing the name prefix");
        assert!(!path_on_device(&local_file, &mounted), "a local file");
        assert!(!path_on_device(&dcim_file, &[]), "no mounted devices");

        // Parent-dir traversal escaping the card must not match, while staying inside does.
        assert!(!path_on_device(&card_root.join("../local/IMG_0002.jpg"), &mounted));
        assert!(path_on_device(&card_root.join("DCIM/../PRIVATE/CLIP.jpg"), &mounted));

        // Mixed paths: if any file is on a card, the batch counts as on a device.
        assert!(any_on_device([&local_file, &dcim_file], &mounted));
        assert!(!any_on_device([&local_file, &sibling_file], &mounted));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let link_to_card = base.join("shortcut_to_card");
            let link_to_local = card_root.join("link_outside");
            symlink(&dcim_file, &link_to_card).unwrap();
            symlink(&local_file, &link_to_local).unwrap();
            assert!(path_on_device(&link_to_card, &mounted), "symlink pointing onto a card");
            assert!(!path_on_device(&link_to_local, &mounted), "symlink on a card pointing off it");

            // Directory symlinks with and without a trailing separator must both resolve to their
            // real target rather than using the symlink's lexical parent.
            let link_dir_to_card = base.join("dir_to_card");
            let link_dir_to_local = card_root.join("dir_to_local");
            symlink(card_root.join("DCIM"), &link_dir_to_card).unwrap();
            symlink(base.join("local"), &link_dir_to_local).unwrap();
            let link_dir_to_card_slash = std::path::PathBuf::from(format!("{}/", link_dir_to_card.display()));
            let link_dir_to_local_slash = std::path::PathBuf::from(format!("{}/", link_dir_to_local.display()));
            assert!(path_on_device(&link_dir_to_card, &mounted), "directory symlink onto a card");
            assert!(path_on_device(&link_dir_to_card_slash, &mounted), "directory symlink onto a card with trailing /");
            assert!(!path_on_device(&link_dir_to_local, &mounted), "directory symlink off a card");
            assert!(!path_on_device(&link_dir_to_local_slash, &mounted), "directory symlink off a card with trailing /");
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn targeted_device_check_matches_only_referenced_card_volumes() {
        let base = std::env::temp_dir().join(format!("lc-device-targeted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let media = base.join("media");
        let user_media = media.join("alice");
        let card_root = user_media.join("EOS_DIGITAL");
        let card_file = card_root.join("DCIM/100CANON/IMG_0001.jpg");
        let card_extra = card_root.join("PRIVATE/CLIP.jpg");
        let backup_file = user_media.join("Backup/Photos/IMG_0002.jpg");
        let local_dir = base.join("local");
        let local_file = local_dir.join("LOCAL_0001.jpg");
        for f in [&card_file, &card_extra, &backup_file, &local_file] {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, b"x").unwrap();
        }
        // Overlapping mount parents like Linux `/media/$USER` and `/media`.
        let parents = vec![user_media.clone(), media.clone()];

        assert!(any_path_on_mounted_device_in([&card_file], &parents, false), "file in DCIM on card");
        assert!(any_path_on_mounted_device_in([&card_extra], &parents, false), "non-DCIM file on card");
        assert!(any_path_on_mounted_device_in([&card_root], &parents, false), "card mount root");
        assert!(!any_path_on_mounted_device_in([&backup_file], &parents, false), "mounted drive without DCIM");
        assert!(!any_path_on_mounted_device_in([&local_file], &parents, false), "local file outside mount parents");
        assert!(!any_path_on_mounted_device_in([&user_media], &parents, false), "mount parent itself is not a card");
        assert!(!any_path_on_mounted_device_in(std::iter::empty::<&std::path::Path>(), &parents, false));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let link_to_card = base.join("card_dir_link");
            let link_to_local = card_root.join("local_dir_link");
            symlink(card_root.join("DCIM"), &link_to_card).unwrap();
            symlink(&local_dir, &link_to_local).unwrap();
            let link_to_card_slash = std::path::PathBuf::from(format!("{}/", link_to_card.display()));
            let link_to_local_slash = std::path::PathBuf::from(format!("{}/", link_to_local.display()));
            assert!(any_path_on_mounted_device_in([&link_to_card], &parents, false));
            assert!(any_path_on_mounted_device_in([&link_to_card_slash], &parents, false));
            assert!(!any_path_on_mounted_device_in([&link_to_local], &parents, false));
            assert!(!any_path_on_mounted_device_in([&link_to_local_slash], &parents, false));

            // A symlinked volume under a mount parent (like `/Volumes/Macintosh HD -> /`) is skipped.
            let fake_local_with_dcim = base.join("disk_with_dcim");
            std::fs::create_dir_all(fake_local_with_dcim.join("DCIM")).unwrap();
            let vol_symlink = user_media.join("StartupDisk");
            symlink(&fake_local_with_dcim, &vol_symlink).unwrap();
            assert!(!any_path_on_mounted_device_in([&vol_symlink], &parents, false));
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn unrelated_stalled_parent_does_not_block_local_or_aliased_device_checks() {
        let base = std::env::temp_dir().join(format!("lc-device-stalled-parent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let real_mounts = base.join("real_mounts");
        let card_file = real_mounts.join("EOS_DIGITAL/DCIM/100CANON/IMG_0001.jpg");
        let local_file = base.join("local/LOCAL_0001.jpg");
        let local_dcim_file = base.join("local_backup/OldCard/DCIM/OLD_0001.jpg");
        let stalled_parent = base.join("stalled_nas");
        for f in [&card_file, &local_file, &local_dcim_file] {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, b"x").unwrap();
        }
        std::fs::create_dir_all(&stalled_parent).unwrap();

        #[cfg(unix)]
        let alias_parent = {
            let p = base.join("alias_mounts");
            std::os::unix::fs::symlink(&real_mounts, &p).unwrap();
            p
        };
        #[cfg(not(unix))]
        let alias_parent = real_mounts.clone();

        // A gate that keeps any lookup of `stalled_parent` blocked until released at the end.
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let stalled_calls = Arc::new(AtomicUsize::new(0));
        let stalled_target = stalled_parent.clone();
        let (g, c) = (gate.clone(), stalled_calls.clone());
        let aliases = ParentAliasCache::new(
            move |p| {
                if p == stalled_target {
                    c.fetch_add(1, Ordering::SeqCst);
                    let mut released = g.0.lock().unwrap();
                    while !*released {
                        released = g.1.wait(released).unwrap();
                    }
                    return None;
                }
                std::fs::canonicalize(p).ok()
            },
            Duration::from_secs(60),
            Duration::from_millis(50),
        );
        // Put the stalled parent FIRST to ensure it cannot block subsequent parents or local paths.
        let parents = vec![stalled_parent, alias_parent.clone()];

        // 1. Ordinary local photo: never touches any mount parent at all.
        let t = std::time::Instant::now();
        assert!(!any_path_on_mounted_device_with([&local_file], &parents, false, &aliases));
        assert_eq!(stalled_calls.load(Ordering::SeqCst), 0, "local file must not touch unrelated parents");
        assert!(t.elapsed() < Duration::from_secs(2));

        // 2. Card accessed via the alias spelling itself: resolves only the matching parent.
        let via_alias = alias_parent.join("EOS_DIGITAL/DCIM/100CANON/IMG_0001.jpg");
        assert!(any_path_on_mounted_device_with([&via_alias], &parents, false, &aliases));
        assert_eq!(stalled_calls.load(Ordering::SeqCst), 0, "alias-prefixed path must not touch stalled parent");

        // 3. Card accessed via its canonical path while the mount parent is an alias and a stalled
        //    parent precedes it: matches through the alias without waiting for the stalled parent.
        let t = std::time::Instant::now();
        assert!(any_path_on_mounted_device_with([&card_file], &parents, false, &aliases));
        assert!(t.elapsed() < Duration::from_secs(2));

        // 4. Local folder that happens to contain a DCIM subfolder: bounded wait, never hangs.
        let t = std::time::Instant::now();
        assert!(!any_path_on_mounted_device_with([&local_dcim_file], &parents, false, &aliases));
        assert!(t.elapsed() < Duration::from_secs(2));

        // Release the stalled worker so the test exits cleanly without lingering threads.
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn subsequent_callers_share_inflight_alias_lookup_without_duplicating() {
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let started = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let calls = Arc::new(AtomicUsize::new(0));
        let alias = std::path::PathBuf::from("/alias/mounts");
        let target = std::path::PathBuf::from("/real/mounts");
        let (g, s, c, t_out) = (gate.clone(), started.clone(), calls.clone(), target.clone());
        let cache = ParentAliasCache::new(
            move |_| {
                c.fetch_add(1, Ordering::SeqCst);
                {
                    let mut st = s.0.lock().unwrap();
                    *st = true;
                    s.1.notify_all();
                }
                let mut rel = g.0.lock().unwrap();
                while !*rel {
                    rel = g.1.wait(rel).unwrap();
                }
                Some(t_out.clone())
            },
            Duration::from_secs(60),
            Duration::from_secs(5),
        );

        // Caller 1 times out while the single lookup is still in flight.
        let hit1 = !cache
            .inner
            .collect_matching_within(std::slice::from_ref(&alias), true, Duration::from_millis(15), |v| {
                v.as_ref().is_some_and(|p| path_eq(p, &target))
            })
            .is_empty();
        assert!(!hit1, "caller 1 should time out before the lookup finishes");
        {
            let mut st = started.0.lock().unwrap();
            while !*st {
                st = started.1.wait(st).unwrap();
            }
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Caller 2 joins the already-running lookup (no duplicate spawn) and gets its result.
        let cache2 = cache.clone();
        let alias2 = alias.clone();
        let target2 = target.clone();
        let handle = std::thread::spawn(move || cache2.resolve_matching(&[alias2], &[target2]));
        assert!(
            until(|| {
                let map = cache.inner.entries.lock().unwrap();
                map.get(&alias).is_some_and(|e| !e.waiters.is_empty())
            }),
            "caller 2 registered on the in-flight entry"
        );
        {
            *gate.0.lock().unwrap() = true;
            gate.1.notify_all();
        }
        assert!(handle.join().unwrap(), "caller 2 must receive the matching alias once the in-flight lookup finishes");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "no duplicate lookup spawned");
    }

    #[test]
    fn expired_alias_match_is_revalidated_before_returning_true() {
        let alias = std::path::PathBuf::from("/alias/mounts");
        let target_a = std::path::PathBuf::from("/real/a");
        let target_b = std::path::PathBuf::from("/real/b");
        let current = Arc::new(Mutex::new(target_a.clone()));
        let cur = current.clone();
        let cache = ParentAliasCache::new(move |_| Some(cur.lock().unwrap().clone()), Duration::from_millis(20), Duration::from_secs(2));

        assert!(cache.resolve_matching(std::slice::from_ref(&alias), std::slice::from_ref(&target_a)));
        // Retarget the alias and let the cache entry expire.
        *current.lock().unwrap() = target_b.clone();
        std::thread::sleep(Duration::from_millis(35));

        assert!(!cache.resolve_matching(std::slice::from_ref(&alias), std::slice::from_ref(&target_a)), "expired match must be revalidated");
        assert!(cache.resolve_matching(std::slice::from_ref(&alias), std::slice::from_ref(&target_b)), "revalidated entry matches new target");
    }

    #[test]
    fn ancestor_dcim_symlink_is_not_followed_and_stalled_ancestor_probe_is_bounded() {
        let base = std::env::temp_dir().join(format!("lc-device-dcim-bound-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let home = base.join("home");
        let local_file = home.join("Pictures/a.png");
        let external_dir = base.join("external_net_target");
        let real_mounts = base.join("real_mounts");
        let card_file = real_mounts.join("EOS_DIGITAL/DCIM/100CANON/IMG_0001.jpg");
        for f in [&local_file, &card_file] {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, b"x").unwrap();
        }
        std::fs::create_dir_all(&external_dir).unwrap();

        #[cfg(unix)]
        {
            // A symlink named `DCIM` inside a local ancestor must not be treated as a card's DCIM.
            std::os::unix::fs::symlink(&external_dir, home.join("DCIM")).unwrap();
            assert!(!has_real_dcim(&home), "DCIM symlink must not be followed");
            assert!(has_real_dcim(&real_mounts.join("EOS_DIGITAL")), "real DCIM directory is recognized");
        }

        #[cfg(unix)]
        let alias_parent = {
            let p = base.join("alias_mounts");
            std::os::unix::fs::symlink(&real_mounts, &p).unwrap();
            p
        };
        #[cfg(not(unix))]
        let alias_parent = real_mounts.clone();

        // Inject a blocking ancestor DCIM probe on `home` (simulating a direct stalled mount at
        // `home/DCIM`) and verify local detection finishes within its bound while a readable card
        // under an alias still matches.
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let blocked_home = std::fs::canonicalize(&home).unwrap();
        let g = gate.clone();
        let dcim_probes = BoundedProbeCache::new(
            move |p| {
                if p == blocked_home {
                    let mut rel = g.0.lock().unwrap();
                    while !*rel {
                        rel = g.1.wait(rel).unwrap();
                    }
                    return false;
                }
                !p.is_symlink() && has_real_dcim(p)
            },
            "test-dcim-probe",
            Duration::from_secs(60),
            Duration::from_millis(40),
        );
        let aliases = ParentAliasCache::new(|p| std::fs::canonicalize(p).ok(), Duration::from_secs(60), Duration::from_millis(200));
        let parents = vec![alias_parent];

        let t = std::time::Instant::now();
        assert!(!any_path_on_mounted_device_with_probes([&local_file], &parents, false, &aliases, &dcim_probes));
        assert!(t.elapsed() < Duration::from_secs(2), "stalled ancestor DCIM probe must be bounded");
        assert!(any_path_on_mounted_device_with_probes([&card_file], &parents, false, &aliases, &dcim_probes));

        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        let _ = std::fs::remove_dir_all(&base);
    }
}
