use super::ExportOptions;
use super::place::{Disk, Placer};
use super::prepare::{Destination, PreparedExport};
use super::{OriginalCheck, OriginalCopier, Ran};

/// Run prepared exports in order: pick each one's path, and hand the bytes (and sidecars) to
/// `write`. `disk` tells whether a path is taken, and whether two paths are one file. The conflict
/// policy applies to a file and its sidecars as one: with Unique both get the same free name, with
/// Skip the photo is skipped when either is taken. Two photos of the batch with the same name both
/// get written, the later one numbered, whatever the policy: Overwrite and Skip are for files that
/// were already there. So are two names that differ only in letter case or Unicode form where
/// `disk` says they are one file (`Sunset.jpg` and `sunset.jpg` on a disk that doesn't tell case
/// apart, a composed and a decomposed `Café.jpg` on APFS). A
/// path that is a catalogued original (or its sidecar) is refused whatever the policy.
/// `progress(done, next file)` is called before each photo; returning false cancels the rest.
/// Returns one JSON object per photo: `{path, width, height, bytes, sidecars}`,
/// `{skipped: path}` or (unless `stop_on_error`) `{photo, file, error}`.
///
/// Several photos render side by side ([`export_parallelism`], within the memory of
/// [`crate::memory::export_gate`]), so one photo's decode, encode or GPU wait overlaps another's
/// render (issue #496). Paths, writes, results and `progress` still follow the batch order, and the
/// files are the same as one at a time.
pub fn run_batch(
    items: Vec<PreparedExport>,
    o: &ExportOptions,
    to: &Destination,
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    disk: Disk<'_>,
    stop_on_error: bool,
    progress: &mut dyn FnMut(usize, &str) -> bool,
) -> Result<Vec<serde_json::Value>, String> {
    run_batch_with_copy(items, o, to, write, disk, stop_on_error, progress, None)
}

/// [`run_batch`] with a host capable of copying Original videos without buffering their bytes.
#[allow(clippy::too_many_arguments)]
pub fn run_batch_with_copy<'a>(
    items: Vec<PreparedExport>,
    o: &'a ExportOptions,
    to: &'a Destination,
    write: &'a mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    disk: Disk<'a>,
    stop_on_error: bool,
    progress: &mut dyn FnMut(usize, &str) -> bool,
    copy: Option<&'a mut OriginalCopier<'a>>,
) -> Result<Vec<serde_json::Value>, String> {
    run_batch_with_copy_and_check(items, o, to, write, disk, stop_on_error, progress, copy, None)
}

/// [`run_batch_with_copy`] with a host preflight run before an Original's sidecars are written:
/// the browser uses it to refuse a clip that is not loaded (or has a location) before it starts a
/// download.
#[allow(clippy::too_many_arguments)]
pub fn run_batch_with_copy_and_check<'a>(
    items: Vec<PreparedExport>,
    o: &'a ExportOptions,
    to: &'a Destination,
    write: &'a mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    disk: Disk<'a>,
    stop_on_error: bool,
    progress: &mut dyn FnMut(usize, &str) -> bool,
    copy: Option<&'a mut OriginalCopier<'a>>,
    check: Option<&'a OriginalCheck<'a>>,
) -> Result<Vec<serde_json::Value>, String> {
    let lanes = export_parallelism(items.len());
    let mut placer = Placer::new(o, to, write, disk, stop_on_error);
    placer.copy = copy;
    placer.check = check;
    run_batch_with(items, &mut placer, progress, lanes)
}

/// How many photos of a batch of `n` render side by side. Each render already spreads its rows
/// over every core; the others fill the cores while it decodes, encodes or waits for the GPU.
/// One on wasm32 (no threads).
pub fn export_parallelism(n: usize) -> usize {
    if cfg!(target_arch = "wasm32") {
        return 1;
    }
    let cores = std::thread::available_parallelism().map_or(1, |c| c.get());
    (cores / 4).clamp(1, 4).min(n.max(1))
}

/// [`run_batch`] with `lanes` photos in flight (the calling thread is one of them).
pub(super) fn run_batch_with(
    items: Vec<PreparedExport>,
    placer: &mut Placer<'_>,
    progress: &mut dyn FnMut(usize, &str) -> bool,
    lanes: usize,
) -> Result<Vec<serde_json::Value>, String> {
    placer.single = items.len() == 1;
    if lanes <= 1 || items.len() <= 1 {
        for (i, item) in items.into_iter().enumerate() {
            if !progress(i, &item.file_name) {
                break;
            }
            let (photo, name, guard, source_dir, subfolder) =
                (item.photo, item.file_name.clone(), item.guard.clone(), item.source_dir.clone(), item.subfolder.clone());
            placer.place(photo, name, source_dir.as_deref(), Some(&subfolder), &guard, run_gated(item, placer.copy.is_some()))?;
        }
        return Ok(std::mem::take(&mut placer.out));
    }
    let heads: Vec<_> = items.iter().map(|i| (i.photo, i.file_name.clone(), i.guard.clone(), i.source_dir.clone(), i.subfolder.clone())).collect();
    let queue = Queue {
        lane: std::sync::Mutex::new(Lane { items: items.into_iter().map(Some).collect(), next: 0, placed: 0, stop: false, done: Default::default() }),
        cv: std::sync::Condvar::new(),
        streaming: placer.copy.is_some(),
        ahead: lanes,
    };
    std::thread::scope(|sc| {
        // stops the lanes however this thread leaves the scope: a panic in `progress` or the placer
        // would otherwise leave them waiting and the scope's join would never return
        let _stop = StopOnDrop(&queue);
        for k in 1..lanes {
            let q = &queue;
            // a lane that can't start leaves its photos to the others (and to this thread)
            if std::thread::Builder::new().name(format!("export-{k}")).spawn_scoped(sc, move || q.work()).is_err() {
                break;
            }
        }
        let placed = || {
            for (i, (photo, name, guard, source_dir, subfolder)) in heads.into_iter().enumerate() {
                if !progress(i, &name) {
                    break;
                }
                let e = queue.result(i);
                placer.place(photo, name, source_dir.as_deref(), Some(&subfolder), &guard, e)?;
            }
            Ok::<_, String>(())
        };
        placed()
    })?;
    Ok(std::mem::take(&mut placer.out))
}

/// Stops a [`Queue`] when dropped, also while unwinding from a panic.
struct StopOnDrop<'a>(&'a Queue);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// Run one photo's export holding its working memory from [`crate::memory::export_gate`]; a panic
/// becomes that photo's error, not the batch's end.
fn run_gated(item: PreparedExport, streaming: bool) -> Result<Ran, String> {
    let _held = crate::memory::export_gate().acquire(item.weight);
    let what = format!("exporting {}", item.file_name);
    crate::guard::catch(&what, || item.run_with_copy(streaming)).and_then(|r| r)
}

/// The photos of a batch shared by its lanes: each lane takes the next one, at most
/// [`Queue::ahead`] past the last placed. That bounds the finished files waiting in memory for
/// their turn too (their working memory is given back to the gate as soon as they are encoded).
struct Queue {
    lane: std::sync::Mutex<Lane>,
    cv: std::sync::Condvar,
    streaming: bool,
    ahead: usize,
}

struct Lane {
    items: Vec<Option<PreparedExport>>,
    /// The next photo to start.
    next: usize,
    /// Photos handed to the placer so far.
    placed: usize,
    stop: bool,
    done: std::collections::HashMap<usize, Result<Ran, String>>,
}

impl Lane {
    fn take_next(&mut self) -> Option<(usize, PreparedExport)> {
        let i = self.next;
        let item = self.items.get_mut(i)?.take()?;
        self.next += 1;
        Some((i, item))
    }
}

impl Queue {
    fn lock(&self) -> std::sync::MutexGuard<'_, Lane> {
        self.lane.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Waits until a lane frees a slot or the batch stops.
    fn wait<'a>(&self, g: std::sync::MutexGuard<'a, Lane>) -> std::sync::MutexGuard<'a, Lane> {
        self.cv.wait(g).unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Record photo `i`'s result and wake the placer waiting on it.
    fn finish(&self, i: usize, r: Result<Ran, String>) {
        self.lock().done.insert(i, r);
        self.cv.notify_all();
    }

    /// A lane thread: run photos until none is left or the batch stops.
    fn work(&self) {
        loop {
            let mut l = self.lock();
            let (i, item) = loop {
                if l.stop || l.next >= l.items.len() {
                    return;
                }
                if l.next < l.placed.saturating_add(self.ahead) {
                    match l.take_next() {
                        Some(t) => break t,
                        None => return,
                    }
                }
                l = self.wait(l);
            };
            drop(l);
            self.finish(i, run_gated(item, self.streaming));
        }
    }

    /// Photo `i`'s result, waiting for it; run here when no lane has started it yet.
    fn result(&self, i: usize) -> Result<Ran, String> {
        let mut l = self.lock();
        loop {
            if let Some(r) = l.done.remove(&i) {
                l.placed = i + 1;
                drop(l);
                self.cv.notify_all();
                return r;
            }
            if l.next == i {
                let Some((_, item)) = l.take_next() else {
                    return Err("export: photo missing from the batch".into());
                };
                drop(l);
                self.finish(i, run_gated(item, self.streaming));
                l = self.lock();
                continue;
            }
            l = self.wait(l);
        }
    }

    fn stop(&self) {
        self.lock().stop = true;
        self.cv.notify_all();
    }
}
