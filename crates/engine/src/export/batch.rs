use super::ExportOptions;
use super::place::{Disk, Made, Placer};
use super::prepare::{Destination, PreparedExport};
use super::record::MadeFrom;
use crate::memory::{WorkGate, export_gate};
use std::sync::atomic::{AtomicBool, Ordering};

/// Run prepared exports in order. Unique and Skip use [`Disk::publish_new`] when supplied.
/// Overwrite and disks without that operation use `write`. The disk also reports whether a
/// path is taken and whether two paths are one file. The conflict
/// policy applies to a file and its sidecars as one: with Unique both get the same free name, with
/// Skip the photo is skipped when either is taken. Two photos of the batch with the same name both
/// get written, the later one numbered, whatever the policy: Overwrite and Skip are for files that
/// were already there. That holds too when a sidecar of the first fails after its image was written. So are two names that differ only in letter case or Unicode form where
/// `disk` says they are one file (`Sunset.jpg` and `sunset.jpg` on a disk that doesn't tell case
/// apart, a composed and a decomposed `Café.jpg` on APFS). A
/// path that is a catalogued original (or its sidecar) is refused whatever the policy.
/// `progress(done, next file)` is called before each photo; returning false cancels the rest.
/// [`run_batch_with_history_cancellable`] can also cancel during Update's destination preflight.
/// With Update, a photo whose file is up to date isn't rendered.
/// Returns one JSON object per photo: `{path, width, height, bytes, sidecars}`,
/// `{skipped: path}` (with Update also `reason`: `upToDate`, `changed` or `unknown`) or (unless `stop_on_error`) `{photo, file, error}`.
///
/// Several photos render side by side ([`export_parallelism`], within the memory of
/// [`crate::memory::export_gate`]), so one photo's decode, encode or GPU wait overlaps another's
/// render (issue #496). A batch of 16-bit or linear float photos that the GPU will all attempt
/// reserves one render slot, held only while a photo develops, beside its encoder lanes (issue #6331),
/// also when the GPU is busy finishing a render that timed out when the batch starts; the others use whole-photo lanes. Paths, writes, results and `progress` still follow the batch order, and the files
/// are the same as one at a time.
pub fn run_batch(
    items: Vec<PreparedExport>,
    o: &ExportOptions,
    to: &Destination,
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    disk: Disk<'_>,
    stop_on_error: bool,
    progress: &mut dyn FnMut(usize, &str) -> bool,
) -> Result<Vec<serde_json::Value>, String> {
    let lanes = export_parallelism(items.len());
    run_batch_with(items, &mut Placer::new(o, to, write, disk, stop_on_error), progress, lanes)
}

pub struct PublishedBatch {
    pub files: Result<Vec<serde_json::Value>, String>,
    /// Looks that were actually published, even when a later file failed or the batch was cancelled.
    pub history: Vec<super::HistoryExport>,
    /// How many photos were made and recorded in the library: with Update, one that was up to date isn't made.
    pub recorded: usize,
}

/// Run a catalog export and return the successful publications for the owning session to record.
pub fn run_batch_with_history(
    items: Vec<PreparedExport>,
    o: &ExportOptions,
    to: &Destination,
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    disk: Disk<'_>,
    stop_on_error: bool,
    progress: &mut dyn FnMut(usize, &str) -> bool,
) -> PublishedBatch {
    run_batch_with_history_cancellable(items, o, to, write, disk, stop_on_error, &mut |step| photo_progress(step, progress))
}

/// Where a cancellable export can stop.
pub enum BatchStep<'a> {
    /// Looking for existing destinations under Update, before any photo is rendered.
    Preflight,
    /// The next photo in batch order, with the number of photos already processed.
    Photo { done: usize, name: &'a str },
}

fn photo_progress(step: BatchStep<'_>, progress: &mut dyn FnMut(usize, &str) -> bool) -> bool {
    match step {
        BatchStep::Preflight => true,
        BatchStep::Photo { done, name } => progress(done, name),
    }
}

/// Run a catalog export with cancellation during destination preflight as well as between photos.
/// A `Preflight` callback polls cancellation without advancing photo progress. Return false to stop the batch.
pub fn run_batch_with_history_cancellable(
    items: Vec<PreparedExport>,
    o: &ExportOptions,
    to: &Destination,
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    disk: Disk<'_>,
    stop_on_error: bool,
    progress: &mut dyn FnMut(BatchStep<'_>) -> bool,
) -> PublishedBatch {
    publish_batch(items, &mut Placer::new(o, to, write, disk, stop_on_error), progress)
}

fn publish_batch(items: Vec<PreparedExport>, placer: &mut Placer<'_>, progress: &mut dyn FnMut(BatchStep<'_>) -> bool) -> PublishedBatch {
    // by position, not photo: a batch may name a photo twice, each time as another look
    let mut looks: Vec<_> = items.iter().map(|item| item.history.clone()).collect();
    let lanes = export_parallelism(items.len());
    let files = run_batch_until(items, placer, progress, lanes);
    let history = placer.published.drain(..).filter_map(|at| looks.get_mut(at)?.take()).collect();
    PublishedBatch { files, history, recorded: placer.recorded }
}

/// How many photos of a batch were `written`, are `upToDate`, were `skipped` for another reason, and `failed`, from its
/// results `files` ([`run_batch`]).
pub fn counts(files: &[serde_json::Value]) -> serde_json::Value {
    let count = |of: fn(&serde_json::Value) -> bool| files.iter().filter(|f| of(f)).count();
    let up_to_date = count(|f| f["reason"] == "upToDate");
    serde_json::json!({
        "written": count(|f| f.get("path").is_some()),
        "upToDate": up_to_date,
        "skipped": count(|f| f.get("skipped").is_some()) - up_to_date,
        "failed": count(|f| f.get("error").is_some()),
    })
}

/// The error of a batch of several photos whose results `files` ([`run_batch`]) are all errors: it is no success, however
/// many photos it reports (issue #5413). `None` when a photo was exported or skipped.
pub fn all_failed(files: &[serde_json::Value]) -> Option<String> {
    let [first, _, ..] = files else { return None };
    if files.iter().any(|f| f.get("error").is_none()) {
        return None;
    }
    let (file, error) = (first["file"].as_str().unwrap_or_default(), first["error"].as_str().unwrap_or_default());
    // (most errors already start with the file)
    let first = if error.contains(file) { error.to_string() } else { format!("{file}: {error}") };
    Some(format!("every photo of the export failed ({}); the first: {first}", files.len()))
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

/// [`run_batch`] with `lanes` whole-photo workers or `lanes` encoders for deep GPU exports.
pub(super) fn run_batch_with(
    items: Vec<PreparedExport>,
    placer: &mut Placer<'_>,
    progress: &mut dyn FnMut(usize, &str) -> bool,
    lanes: usize,
) -> Result<Vec<serde_json::Value>, String> {
    run_batch_until(items, placer, &mut |step| photo_progress(step, progress), lanes)
}

fn run_batch_until(
    items: Vec<PreparedExport>,
    placer: &mut Placer<'_>,
    progress: &mut dyn FnMut(BatchStep<'_>) -> bool,
    lanes: usize,
) -> Result<Vec<serde_json::Value>, String> {
    let staged = stages_gpu(items.len(), items.iter().all(PreparedExport::is_deep_render), lightcraft_gpu::in_use);
    run_scheduled(items, placer, progress, lanes.max(1), staged)
}

/// Whether a batch of `n` photos (`deep`: all of them 16-bit or linear float renders) goes through the
/// GPU's one render slot ([`Stages`]). `in_use` ([`lightcraft_gpu::in_use`]) also holds while the GPU
/// is only busy with a render that timed out: the whole-photo lanes have no slot, and several of them
/// would render on the GPU together once it is back. Each photo asks whether it is available when it
/// develops, so one that finds the GPU still busy renders on the CPU. `in_use` is asked only for a
/// batch that could be staged.
fn stages_gpu(n: usize, deep: bool, in_use: fn() -> bool) -> bool {
    n > 1 && deep && in_use()
}

/// Run `items` across `lanes` worker threads, handing each worker the caller's automation roots.
fn run_scheduled(
    mut items: Vec<PreparedExport>,
    placer: &mut Placer<'_>,
    progress: &mut dyn FnMut(BatchStep<'_>) -> bool,
    lanes: usize,
    staged: bool,
) -> Result<Vec<serde_json::Value>, String> {
    placer.to.validate_count(items.len())?;
    if !placer.look(&mut items, &mut || !progress(BatchStep::Preflight)) {
        return Ok(Vec::new());
    }
    if (lanes <= 1 || items.len() <= 1) && !staged {
        for (i, item) in items.into_iter().enumerate() {
            if !progress(BatchStep::Photo { done: i, name: &item.file_name }) {
                break;
            }
            let (photo, name, guard, source_dir, subfolder) =
                (item.photo, item.file_name.clone(), item.guard.clone(), item.source_dir.clone(), item.subfolder.clone());
            let e = still_left(run_gated(item, None), placer, None);
            placer.place(photo, name, source_dir.as_deref(), Some(&subfolder), &guard, e)?;
        }
        return Ok(std::mem::take(&mut placer.out));
    }
    let heads: Vec<_> = items.iter().map(|i| (i.photo, i.file_name.clone(), i.guard.clone(), i.source_dir.clone(), i.subfolder.clone())).collect();
    let ahead = if staged { lanes.saturating_add(1).min(items.len()) } else { lanes };
    let workers = if staged { ahead } else { lanes - 1 };
    let queue = Queue {
        lane: std::sync::Mutex::new(Lane { items: items.into_iter().map(Some).collect(), next: 0, placed: 0, stop: false, done: Default::default() }),
        cv: std::sync::Condvar::new(),
        ahead,
        stages: staged.then(|| Stages::new(lanes)),
    };
    // the lanes have no roots of their own: they read each original under the ones in force here
    let roots = crate::file_access::handoff();
    std::thread::scope(|sc| {
        // stops the lanes however this thread leaves the scope: a panic in `progress` or the placer
        // would otherwise leave them waiting and the scope's join would never return
        let _stop = StopOnDrop(&queue);
        for k in 0..workers {
            let q = &queue;
            let lane_roots = roots.clone();
            // a lane that can't start leaves its photos to the others (and to this thread)
            if std::thread::Builder::new()
                .name(format!("export-{}", k + 1))
                .spawn_scoped(sc, move || {
                    if crate::guard::catch("export worker", || lane_roots.run(|| q.work())).is_err() {
                        q.stop();
                    }
                })
                .is_err()
            {
                break;
            }
        }
        let placed = || {
            for (i, (photo, name, guard, source_dir, subfolder)) in heads.into_iter().enumerate() {
                if !progress(BatchStep::Photo { done: i, name: &name }) {
                    break;
                }
                let e = still_left(queue.result(i), placer, queue.stages.as_ref());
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
fn run_gated(mut item: PreparedExport, stages: Option<&Stages>) -> Result<Made, String> {
    let what = format!("exporting {}", item.file_name);
    crate::guard::catch(&what, || {
        // (before the original is read: one that changes meanwhile makes the next Update render it again)
        let made_from = item.made_from();
        let item = match item.left_alone(made_from, Disk::native()) {
            Ok(left) => return Ok(left),
            Err(item) => *item,
        };
        if let Some(stages) = stages {
            stages.run(export_gate(), item.weight, |before_develop| item.render_for_batch(before_develop))
        } else {
            let _memory = export_gate().acquire(item.weight);
            item.run()
        }
        // (an original that is there but can't be read is rendered from its Smart Preview too)
        .map(|files| {
            let made_from = MadeFrom { proxy: files.from_proxy, ..made_from };
            Made::Files(files, made_from)
        })
    })?
}

/// Photo `made` when its turn comes: one that wasn't made for the files in its place is, if they have gone since.
fn still_left(made: Result<Made, String>, placer: &Placer<'_>, stages: Option<&Stages>) -> Result<Made, String> {
    match made {
        Ok(Made::Left(left)) if !placer.leaves(&left) => run_gated(left.item, stages),
        made => made,
    }
}

struct Stages {
    render: WorkGate,
    encode: WorkGate,
    stop: AtomicBool,
    /// Whether the GPU is still in use. The render slot serves the GPU's one render at a time; once the
    /// GPU stops mid-batch the photos render on the CPU and no longer wait for that slot.
    gpu: fn() -> bool,
}

impl Stages {
    fn new(encoders: usize) -> Self {
        Self { render: WorkGate::new(1), encode: WorkGate::new(encoders), stop: AtomicBool::new(false), gpu: lightcraft_gpu::available }
    }

    /// Hold the render slot, when the GPU is in use, until it is waiting for an encoder.
    /// `render` gets a callback to run right before it develops, once its source is loaded: that
    /// takes the slot, so the decodes of the photos in a batch overlap and only the develop step
    /// is one at a time. A photo that stops using the GPU while it waits for the slot goes on and
    /// renders on the CPU; a photo that has no slot never renders on the GPU.
    fn run<T, F>(
        &self,
        memory: &WorkGate,
        weight: usize,
        render: impl FnOnce(&mut dyn FnMut() -> Result<bool, String>) -> Result<F, String>,
    ) -> Result<T, String>
    where
        F: FnOnce() -> Result<T, String>,
    {
        let stopped = || "export batch stopped".to_string();
        // Memory first: the decode needs it. Photos waiting for the render slot hold only their
        // own reservation, which the memory gate already bounds.
        let _memory = memory.acquire_unless(weight, &self.stop).ok_or_else(stopped)?;
        let mut rendering = None;
        let encode = render(&mut || {
            if self.stop.load(Ordering::Relaxed) {
                return Err(stopped());
            }
            // Checked again after the wait: the GPU may have stopped while this photo queued.
            if (self.gpu)() {
                let slot = self.render.acquire_until(1, || self.stop.load(Ordering::Relaxed) || !(self.gpu)());
                if slot.is_none() && self.stop.load(Ordering::Relaxed) {
                    return Err(stopped());
                }
                rendering = slot.filter(|_| (self.gpu)());
            }
            // The GPU is used only under the slot: without it the photo renders on the CPU, even if
            // the GPU comes back before the render starts.
            Ok(rendering.is_some())
        })?;
        // Keep the render slot until the pixels can go straight to an encoder. Thus at
        // most one photo is developing or holding pixels waiting for an encoder (while the GPU is in use).
        let _encoding = self.encode.acquire_unless(1, &self.stop).ok_or_else(stopped)?;
        drop(rendering);
        encode()
    }
}

/// The photos of a batch shared by its lanes: each lane takes the next one, at most
/// [`Queue::ahead`] past the last placed. That bounds the finished files waiting in memory for
/// their turn too (their working memory is given back to the gate as soon as they are encoded).
struct Queue {
    lane: std::sync::Mutex<Lane>,
    cv: std::sync::Condvar,
    ahead: usize,
    stages: Option<Stages>,
}

struct Lane {
    items: Vec<Option<PreparedExport>>,
    /// The next photo to start.
    next: usize,
    /// Photos handed to the placer so far.
    placed: usize,
    stop: bool,
    done: std::collections::HashMap<usize, Result<Made, String>>,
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

    fn wait<'a>(&self, g: std::sync::MutexGuard<'a, Lane>) -> std::sync::MutexGuard<'a, Lane> {
        self.cv.wait(g).unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn finish(&self, i: usize, r: Result<Made, String>) {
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
            self.finish(i, run_gated(item, self.stages.as_ref()));
        }
    }

    /// Photo `i`'s result, waiting for it; run here when no lane has started it yet.
    fn result(&self, i: usize) -> Result<Made, String> {
        let mut l = self.lock();
        loop {
            if l.stop {
                return Err("export batch stopped before the photo finished".into());
            }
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
                self.finish(i, run_gated(item, self.stages.as_ref()));
                l = self.lock();
                continue;
            }
            l = self.wait(l);
        }
    }

    fn stop(&self) {
        self.lock().stop = true;
        if let Some(stages) = &self.stages {
            stages.stop.store(true, Ordering::Relaxed);
        }
        self.cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::{BatchStep, Destination, Disk, ExportOptions, Made, Placer, Stages, WorkGate, run_gated, run_scheduled, still_left};
    use crate::export::prepare_batch;
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    use serde_json::json;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    #[test]
    fn update_with_a_missing_first_photo_uses_the_batch_record() {
        let dir = crate::tests::TestDir::new("export-update-missing-photo");
        let mut s = crate::Session::with_demo();
        let photo = s.visible()[0];
        let missing = PhotoId(987_654);
        let to = Destination { dir: dir.to_string_lossy().into_owned(), exact: None };
        let options = |edge| ExportOptions::from_json(&json!({"format": "jpeg", "longEdge": edge, "conflict": "update"}));
        let export = |s: &mut crate::Session, ids: &[PhotoId], edge| {
            let options = options(edge);
            let items = prepare_batch(s, ids, &options).unwrap();
            super::run_batch_with_history(items, &options, &to, &mut crate::export::write_file, Disk::native(), false, &mut |_, _| true)
                .files
                .unwrap()
        };

        let first = export(&mut s, &[photo], 48);
        assert!(first[0]["path"].is_string(), "{first:?}");
        let decoy = dir.join(format!("photo {}", missing.0));
        std::fs::write(&decoy, b"unrelated file").unwrap();
        let updated = export(&mut s, &[missing, photo], 64);
        assert!(updated[0]["error"].as_str().is_some_and(|e| e.contains("no longer in the library")), "{updated:?}");
        assert_eq!(updated[1]["path"], first[0]["path"], "{updated:?}");
        assert_eq!(std::fs::read(decoy).unwrap(), b"unrelated file");
    }

    /// Update left a photo unmade for its up-to-date file, which another program saves or deletes before the photo's turn
    /// comes: it is made, and placed by what is there then.
    #[test]
    fn a_photo_whose_file_changes_while_it_waits_is_made_after_all() {
        let dir = crate::tests::TestDir::new("export-update-deleted");
        let mut s = crate::Session::with_demo();
        let ids = [s.visible()[0]];
        let options = ExportOptions::from_json(&json!({"format": "jpeg", "longEdge": 48, "conflict": "update"}));
        let to = Destination { dir: dir.to_string_lossy().into_owned(), exact: None };
        let items = prepare_batch(&mut s, &ids, &options).unwrap();
        let mut write = crate::export::write_file;
        let batch = super::run_batch_with_history(items, &options, &to, &mut write, Disk::native(), false, &mut |_, _| true);

        let file = batch.files.unwrap()[0]["path"].as_str().unwrap().to_owned();
        let ours = std::fs::read(&file).unwrap();
        let stamp = std::fs::metadata(&file).unwrap().modified().unwrap();
        let equal_stamp = || {
            let mut different = ours.clone();
            different[0] ^= 1;
            std::fs::write(&file, different)?;
            std::fs::File::options().write(true).open(&file)?.set_modified(stamp)?;
            assert_eq!(std::fs::metadata(&file)?.modified()?, stamp);
            Ok(())
        };
        let check = |s: &mut crate::Session, change: &dyn Fn() -> std::io::Result<()>| {
            let mut items = prepare_batch(s, &ids, &options).unwrap();
            let mut write = crate::export::write_file;
            let mut placer = Placer::new(&options, &to, &mut write, Disk::native(), false);
            placer.look(&mut items, &mut || false);
            let made = still_left(run_gated(items.remove(0), None), &placer, None);
            assert!(matches!(made, Ok(Made::Left(_))));
            change().unwrap();
            assert!(matches!(still_left(made, &placer, None), Ok(Made::Files(..))));
        };
        check(&mut s, &equal_stamp);
        std::fs::write(&file, &ours).unwrap();
        check(&mut s, &|| std::fs::write(&file, b"retouched elsewhere"));
        std::fs::write(&file, &ours).unwrap();
        check(&mut s, &|| std::fs::remove_file(&file));
        #[cfg(any(unix, windows))]
        {
            std::fs::write(&file, &ours).unwrap();
            let at = std::path::PathBuf::from(&file);
            let moved = dir.join("moved.jpg");
            std::fs::write(&moved, &ours).unwrap();
            #[cfg(unix)]
            use std::os::unix::fs::symlink as link;
            #[cfg(windows)]
            use std::os::windows::fs::symlink_file as link;
            let probe = dir.join("probe.jpg");
            if let Err(err) = link(&moved, &probe) {
                lightcraft_testkit::skip!(System, "this account can't make symbolic links: {err}");
                return;
            }
            std::fs::remove_file(probe).unwrap();
            std::fs::remove_file(&moved).unwrap();
            check(&mut s, &|| {
                std::fs::rename(&at, &moved)?;
                link(&moved, &at)
            });
        }
    }

    /// Skip leaves a photo unmade for the file in its place, whoever wrote it, and makes it after all when that file goes
    /// before the photo's turn. Photos of one name are still told apart when the first is written, also in place of a file
    /// that went.
    #[test]
    fn skip_makes_no_photo_whose_file_is_there() {
        let dir = crate::tests::TestDir::new("export-skip-unmade");
        let mut s = crate::Session::with_demo();
        let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
        let options = |naming| ExportOptions::from_json(&json!({"format": "jpeg", "longEdge": 48, "conflict": "skip", "naming": naming}));
        let to = Destination { dir: dir.to_string_lossy().into_owned(), exact: None };
        let export = |s: &mut crate::Session, options: &ExportOptions, before_first: &dyn Fn()| {
            let items = prepare_batch(s, &ids, options).unwrap();
            let mut progress = |done: usize, _: &str| {
                if done == 0 {
                    before_first();
                }
                true
            };
            let mut write = crate::export::write_file;
            let mut placer = Placer::new(options, &to, &mut write, Disk::native(), false);
            super::run_batch_with(items, &mut placer, &mut progress, 1).unwrap()
        };
        let looked = |s: &mut crate::Session, options: &ExportOptions| {
            let mut items = prepare_batch(s, &ids, options).unwrap();
            let mut write = crate::export::write_file;
            let mut placer = Placer::new(options, &to, &mut write, Disk::native(), false);
            placer.look(&mut items, &mut || false);
            items.into_iter().map(|item| still_left(run_gated(item, None), &placer, None)).collect::<Vec<_>>()
        };

        let each = options("{seq}");
        let there = dir.join(&prepare_batch(&mut s, &ids, &each).unwrap()[0].file_name);
        std::fs::write(&there, b"another program's").unwrap();
        let made = looked(&mut s, &each);
        assert!(matches!(made[..], [Ok(Made::Left(_)), Ok(Made::Files(..))]));
        let files = export(&mut s, &each, &|| ());
        let (skipped, written) = (files[0]["skipped"].as_str().unwrap(), files[1]["path"].as_str().unwrap());
        assert_eq!((std::path::Path::new(skipped), files[0].get("reason")), (there.as_path(), None));
        assert!(std::path::Path::new(written).is_file());
        assert_eq!(std::fs::read(&there).unwrap(), b"another program's");

        let first = made.into_iter().next().unwrap();
        std::fs::remove_file(&there).unwrap();
        let mut write = crate::export::write_file;
        assert!(matches!(still_left(first, &Placer::new(&each, &to, &mut write, Disk::native(), false), None), Ok(Made::Files(..))));

        let same = options("same");
        let there = dir.join(&prepare_batch(&mut s, &ids, &same).unwrap()[0].file_name);
        std::fs::write(&there, b"another program's").unwrap();
        let files = export(&mut s, &same, &|| std::fs::remove_file(&there).unwrap());
        assert!(files.iter().all(|f| f["path"].is_string()) && files[0]["path"] != files[1]["path"], "{files:?}");
        assert!(looked(&mut s, &same).iter().all(|made| matches!(made, Ok(Made::Left(_)))));
    }

    #[test]
    fn cancellation_stops_update_preflight_between_photos_and_during_numbering() {
        use crate::export::record::{MadeFrom, Written};
        use std::sync::atomic::{AtomicBool, Ordering};

        let mut s = crate::Session::with_demo();
        let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
        let options = ExportOptions::from_json(&json!({"format": "jpeg", "longEdge": 48, "conflict": "update", "naming": "{seq}"}));
        let to = Destination { dir: "out".into(), exact: None };
        for occupied in [false, true] {
            let items = prepare_batch(&mut s, &ids, &options).unwrap();
            let first = format!("out/{}", items[0].file_name);
            let second = format!("{}-2.jpg", first.strip_suffix(".jpg").unwrap());
            if occupied {
                let old = MadeFrom { hash: lightcraft_preview::Hash128(0), proxy: false };
                for path in [&first, &second] {
                    items[0].known.save(Written::new(ids[1], old, &[(path, b"already exported")]).unwrap());
                }
            }
            let cancel = AtomicBool::new(false);
            let probed = std::cell::RefCell::new(Vec::new());
            let exists = |path: &str| {
                probed.borrow_mut().push(path.to_owned());
                if !occupied || path != first {
                    cancel.store(true, Ordering::Relaxed);
                }
                occupied && (path == first || path == second)
            };
            let disk = Disk::with_exists(&exists);
            let result =
                super::run_batch_with_history_cancellable(
                    items,
                    &options,
                    &to,
                    &mut |_, _| panic!("no writes"),
                    disk,
                    false,
                    &mut |step| match step {
                        BatchStep::Preflight => !cancel.load(Ordering::Relaxed),
                        BatchStep::Photo { .. } => panic!("no render progress"),
                    },
                );
            assert!(result.files.unwrap().is_empty());
            assert!(result.history.is_empty());
            let expected = if occupied { vec![first, second] } else { vec![first] };
            assert_eq!(*probed.borrow(), expected);
        }
    }

    /// The HDR rendition of a gain map is decoded by itself: when only that one came from the Smart Preview, the export
    /// did.
    #[test]
    fn an_original_lost_between_the_two_renditions_marks_the_export_as_of_the_smart_preview() {
        let dir = crate::tests::TestDir::new("export-update-hdr");
        let source = dir.join("shot.png");
        let image = lightcraft_raster::Rgba8::from_fn(16, 16, |x, y| [x as u8 * 9, y as u8 * 9, 90, 255]);
        let png = ExportOptions::from_json(&json!({"format": "png"}));
        std::fs::write(&source, crate::export::encode_image(&image, &png).unwrap()).unwrap();
        let mut s = crate::Session::new().with_fs();
        s.media.smart_dir = Some(dir.join("smart"));
        s.execute("library.import", &json!({"paths": [source.to_string_lossy()]})).unwrap();
        let id = s.catalog.photos().next().unwrap().id;
        assert_eq!(s.execute("library.smartPreviews", &json!({"ids": [id.0]})).unwrap()["built"], 1);
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        s.execute("develop.hdr", &json!({"enabled": true})).unwrap();
        let options = ExportOptions::from_json(&json!({"hdr": true}));
        let from_proxy = |s: &mut crate::Session, lost: bool| {
            let item = prepare_batch(s, &[id], &options).unwrap().remove(0);
            let rendered = item.render_for_batch(&mut || {
                if lost {
                    std::fs::remove_file(&source).unwrap();
                }
                Ok(false)
            });
            rendered.unwrap()().unwrap().from_proxy
        };
        assert!(!from_proxy(&mut s, false));
        assert!(from_proxy(&mut s, true));
    }

    /// Stages as when the GPU renders: no device is needed to test the order of the stages.
    fn with_gpu(encoders: usize) -> Stages {
        Stages { gpu: || true, ..Stages::new(encoders) }
    }

    #[test]
    fn a_batch_stays_staged_while_the_gpu_catches_up_on_a_late_render() {
        use super::stages_gpu;
        assert!(stages_gpu(2, true, || true), "the GPU is in use, also while it catches up on a late render");
        assert!(!stages_gpu(2, true, || false), "no GPU (or it has stopped)");
        assert!(!stages_gpu(1, true, || true), "a single photo has nothing to stage");
        assert!(!stages_gpu(2, false, || true), "photos the GPU does not all attempt");
    }

    #[test]
    fn photos_render_side_by_side_once_the_gpu_has_stopped() {
        let stages = &Stages { gpu: || false, ..Stages::new(1) };
        let memory = &WorkGate::new(2);
        std::thread::scope(|scope| {
            let (rendering, rendered) = channel();
            let mut release = Vec::new();
            for _ in 0..2 {
                let (tx, rx) = channel();
                release.push(tx);
                let rendering = rendering.clone();
                scope.spawn(move || {
                    stages
                        .run(memory, 1, |develop| {
                            assert!(!develop()?, "the CPU renders");
                            rendering.send(stages.render.usage().0).unwrap();
                            // both photos are inside `render` before either goes on
                            rx.recv().map_err(|e| e.to_string())?;
                            Ok(|| Ok(()))
                        })
                        .unwrap();
                });
            }
            let timeout = Duration::from_secs(60);
            for _ in 0..2 {
                assert_eq!(rendered.recv_timeout(timeout).unwrap(), 0, "no render slot is held");
            }
            for tx in release {
                tx.send(()).unwrap();
            }
        });
        assert_eq!((stages.render.usage().0, stages.encode.usage().0, memory.usage().0), (0, 0, 0));
    }

    #[test]
    fn photos_load_side_by_side_and_develop_one_at_a_time() {
        let stages = &with_gpu(2);
        let memory = &WorkGate::new(2);
        std::thread::scope(|scope| {
            let (loading, loaded) = channel();
            let (developing, developed) = channel();
            let mut release = Vec::new();
            for _ in 0..2 {
                let (tx, rx) = channel();
                release.push(tx);
                let (loading, developing) = (loading.clone(), developing.clone());
                scope.spawn(move || {
                    stages
                        .run(memory, 1, |develop| {
                            // the source is loaded before the render slot is taken
                            loading.send(stages.render.usage().0).unwrap();
                            rx.recv().map_err(|e| e.to_string())?;
                            develop()?;
                            developing.send(stages.render.usage().0).unwrap();
                            Ok(|| Ok(()))
                        })
                        .unwrap();
                });
            }
            let timeout = Duration::from_secs(60);
            // both photos are loading at once, neither holds the slot
            for _ in 0..2 {
                assert_eq!(loaded.recv_timeout(timeout).unwrap(), 0);
            }
            for tx in release {
                tx.send(()).unwrap();
            }
            for _ in 0..2 {
                assert_eq!(developed.recv_timeout(timeout).unwrap(), 1, "the slot is held while developing");
            }
        });
        assert_eq!((stages.render.usage().0, stages.encode.usage().0, memory.usage().0), (0, 0, 0));
    }

    #[test]
    fn a_photo_waiting_for_the_render_slot_goes_on_when_the_gpu_stops() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static GPU_UP: AtomicBool = AtomicBool::new(true);
        let stages = &Stages { gpu: || GPU_UP.load(Ordering::Relaxed), ..Stages::new(2) };
        let memory = &WorkGate::new(2);
        std::thread::scope(|scope| {
            let (holding, held) = channel();
            let (finish_first, first_may_finish) = channel::<()>();
            scope.spawn(move || {
                stages
                    .run(memory, 1, |develop| {
                        develop()?;
                        holding.send(()).unwrap();
                        first_may_finish.recv().map_err(|e| e.to_string())?;
                        Ok(|| Ok(()))
                    })
                    .unwrap();
            });
            let timeout = Duration::from_secs(60);
            held.recv_timeout(timeout).unwrap();
            let (waiting, waited) = channel();
            let (second_done, second) = channel();
            scope.spawn(move || {
                stages
                    .run(memory, 1, |develop| {
                        waiting.send(()).unwrap();
                        let gpu = develop()?;
                        second_done.send(gpu).unwrap();
                        Ok(|| Ok(()))
                    })
                    .unwrap();
            });
            waited.recv_timeout(timeout).unwrap();
            assert!(second.recv_timeout(Duration::from_millis(200)).is_err(), "it waits while the GPU is in use");
            GPU_UP.store(false, Ordering::Relaxed);
            // the first photo still holds the slot, and the second does not wait for it
            assert!(!second.recv_timeout(timeout).unwrap(), "without the slot it renders on the CPU");
            assert_eq!(stages.render.usage().0, 1);
            finish_first.send(()).unwrap();
        });
        assert_eq!((stages.render.usage().0, stages.encode.usage().0, memory.usage().0), (0, 0, 0));
    }

    #[test]
    fn a_stopped_batch_does_not_develop_on_the_cpu() {
        for gpu in [true, false] {
            let stages = Stages { gpu: if gpu { || true } else { || false }, ..Stages::new(1) };
            let memory = WorkGate::new(1);
            let developed = std::cell::Cell::new(false);
            let result = stages.run(&memory, 1, |develop| {
                // the stop arrives while the source loads
                stages.stop.store(true, std::sync::atomic::Ordering::Relaxed);
                develop()?;
                developed.set(true);
                Ok(|| Ok(()))
            });
            assert!(!developed.get(), "gpu {gpu}: a stopped batch does not develop");
            assert!(result.is_err());
            assert_eq!((stages.render.usage().0, memory.usage().0), (0, 0));
        }
    }

    #[test]
    fn another_photo_renders_while_all_encoders_hold_their_pixels() {
        for encoders in [1, 2] {
            let stages = &with_gpu(encoders);
            let memory = &WorkGate::new(encoders + 1);
            std::thread::scope(|scope| {
                let (encoding, started) = channel();
                let mut release = Vec::new();
                for _ in 0..encoders {
                    let (tx, rx) = channel();
                    release.push(tx);
                    let encoding = encoding.clone();
                    scope.spawn(move || {
                        stages
                            .run(memory, 1, |develop| {
                                develop()?;
                                Ok(move || {
                                    encoding.send(()).unwrap();
                                    rx.recv().map_err(|e| e.to_string())
                                })
                            })
                            .unwrap();
                    });
                }
                // Timeouts only bound a deadlock. The channels determine the stage ordering.
                let timeout = Duration::from_secs(60);
                for _ in 0..encoders {
                    started.recv_timeout(timeout).unwrap();
                }
                let (rendering, rendered) = channel();
                let extra = scope.spawn(move || {
                    stages.run(memory, 1, |develop| {
                        develop()?;
                        rendering.send((memory.usage().0, stages.encode.usage().0)).unwrap();
                        Ok(|| Ok(()))
                    })
                });
                assert_eq!(rendered.recv_timeout(timeout).unwrap(), (encoders + 1, encoders));
                for tx in release {
                    tx.send(()).unwrap();
                }
                extra.join().unwrap().unwrap();
            });
            assert_eq!(memory.usage().0, 0);
        }
    }

    #[test]
    fn stop_discards_rendered_pixels_while_the_encoder_is_busy() {
        let stages = &with_gpu(1);
        let memory = &WorkGate::new(2);
        std::thread::scope(|scope| {
            let _busy = stages.encode.acquire(1);
            let (rendering, rendered) = channel();
            let (finished, done) = channel();
            scope.spawn(move || {
                let result = stages.run(memory, 1, |develop| {
                    develop()?;
                    rendering.send(()).unwrap();
                    Ok(|| Ok(()))
                });
                finished.send(result).unwrap();
            });
            let timeout = Duration::from_secs(60);
            rendered.recv_timeout(timeout).unwrap();
            stages.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            assert!(done.recv_timeout(timeout).unwrap().is_err());
            assert_eq!((stages.render.usage().0, memory.usage().0), (0, 0));
        });
    }

    #[test]
    fn stage_errors_and_panics_release_the_slots_and_memory() {
        let stages = with_gpu(1);
        let memory = WorkGate::new(1);
        let result = stages.run(&memory, 1, |_| Err::<fn() -> Result<(), String>, _>("render failed".into()));
        assert_eq!(result.unwrap_err(), "render failed");
        assert_eq!((stages.render.usage().0, memory.usage().0), (0, 0));

        let result = crate::guard::catch("encoding", || {
            stages.run(&memory, 1, |develop| {
                develop()?;
                Ok(|| -> Result<(), String> { panic!("encoding panicked") })
            })
        });
        assert!(result.unwrap_err().contains("encoding panicked"));
        assert_eq!((stages.render.usage().0, stages.encode.usage().0, memory.usage().0), (0, 0, 0));
    }

    #[test]
    fn staged_files_and_render_errors_follow_batch_order() {
        let mut session = crate::Session::with_demo();
        let mut ids: Vec<_> = session.visible().iter().copied().take(3).collect();
        let missing = PhotoId(6_331);
        let photo = Photo::new(missing, Source::File { path: "no/such/dir/gone.jpg".into() }, "gone.jpg", "JPEG", 600, 400, "2026-10-09T00:00:00");
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        ids.insert(1, missing);
        let o = ExportOptions::from_json(&json!({"format": "png", "bitDepth": 16, "width": 40, "naming": "{seq}"}));
        let to = Destination { dir: "out".into(), exact: None };
        for (stop_on_error, cancel_at, writes, progress_count) in [
            (false, usize::MAX, &["out/001.png", "out/003.png", "out/004.png"][..], 4),
            (true, usize::MAX, &["out/001.png"][..], 2),
            (false, 2, &["out/001.png"][..], 3),
        ] {
            let items = prepare_batch(&mut session, &ids, &o).unwrap();
            let mut paths = Vec::new();
            let mut write = |p: &str, _: &[u8]| {
                paths.push(p.to_owned());
                Ok(())
            };
            let mut seen = Vec::new();
            let mut progress = |step: BatchStep<'_>| match step {
                BatchStep::Preflight => true,
                BatchStep::Photo { done, .. } => {
                    seen.push(done);
                    done < cancel_at
                }
            };
            let mut placer = Placer::new(&o, &to, &mut write, Disk::with_exists(&|_| false), stop_on_error);
            let result = run_scheduled(items, &mut placer, &mut progress, 1, true);
            assert_eq!(paths, writes);
            assert_eq!(seen, (0..progress_count).collect::<Vec<_>>());
            if stop_on_error {
                assert!(result.is_err());
            } else {
                let files = result.unwrap();
                assert_eq!(files.len(), writes.len() + 1);
                assert_eq!(files[1]["photo"].as_u64(), Some(missing.0));
                assert!(files[1]["error"].is_string());
            }
        }
    }
}
