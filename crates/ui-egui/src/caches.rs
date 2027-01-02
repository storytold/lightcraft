use std::collections::{BTreeMap, HashMap};

use super::{Caches, album_picker, i18n, panels};

/// The left panel's counts.
#[derive(Clone, Copy, Debug, Default)]
pub struct LibraryCounts {
    pub total: usize,
    pub picks: usize,
    pub deleted: usize,
}

/// How often every library photo's file is checked for the Missing Photos count (each one once,
/// after whatever the panels ask: a library on a share is not checked over and over).
pub(crate) const SWEEP_SECONDS: f64 = 300.0;

/// How long after a check of every file that could not be started (no thread for it) it is tried
/// again: not on every frame, and without waiting for the next round.
const RETRY_SECONDS: f64 = 10.0;

/// The most photos a frame gathers for a check of every file.
const FILE_LIST_STEP: usize = 1_024;

/// The photos gathered so far for a check of every file ([`Caches::check_files`]): taken in steps,
/// so no frame looks at every photo or copies the catalog.
pub(crate) struct FileList {
    /// The sweep they are for ([`lightcraft_engine::availability::Availability::restart_sweeps`]).
    epoch: u64,
    /// Where the walk over the library stopped.
    after: Option<lightcraft_catalog::PhotoId>,
    photos: Vec<std::sync::Arc<lightcraft_catalog::Photo>>,
}

/// The albums' counts as the sidebar shows them ([`Caches::album_counts`]).
pub(crate) struct AlbumCounts {
    /// The library they are of ([`lightcraft_engine::Session::library_generation`]).
    library: u64,
    /// The minute they are of while a smart album asks about "the last N days" (else empty).
    minute: String,
    /// What follows edits to a photo or a few.
    tally: lightcraft_catalog::tally::AlbumTally,
    /// The counts as the panels take them.
    shown: std::sync::Arc<std::collections::HashMap<lightcraft_catalog::AlbumId, usize>>,
}

/// A count of every photo on a worker thread ([`Caches::album_counts`]).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct AlbumRecount {
    /// The library, minute and catalog revision it counts.
    library: u64,
    minute: String,
    revision: u64,
    /// The count, sent before the repaint is asked for, so the frame it wakes finds it.
    done: std::sync::mpsc::Receiver<Result<lightcraft_catalog::tally::AlbumTally, String>>,
    /// The thread, until it has let go of its copy of the catalog.
    worker: std::thread::JoinHandle<()>,
}

/// The values the filter bar's pickers offer.
#[derive(Clone, Debug, Default)]
pub struct FilterValues {
    pub cameras: Vec<String>,
    /// What the picker shows for a value of [`Self::cameras`] ([`lightcraft_catalog::Meta::camera_name`]). One whose
    /// name is another's name or value too has no entry: two rows that read the same could not be told apart.
    pub camera_names: BTreeMap<String, String>,
    pub lenses: Vec<String>,
    pub keywords: Vec<String>,
    pub film_stocks: Vec<String>,
    pub film_cameras: Vec<String>,
    pub film_lenses: Vec<String>,
}

fn camera_names<'a>(photos: impl Iterator<Item = &'a lightcraft_catalog::Meta>) -> BTreeMap<String, String> {
    let mut cameras: BTreeMap<&str, &lightcraft_catalog::Meta> = BTreeMap::new();
    photos.for_each(|meta| {
        cameras.entry(&meta.camera).or_insert(meta);
    });
    let names: BTreeMap<&str, String> = cameras.iter().filter_map(|(camera, meta)| Some((*camera, meta.camera_name()?))).collect();
    let mut uses: HashMap<&str, usize> = HashMap::new();
    names.values().for_each(|name| *uses.entry(name).or_default() += 1);
    // (a row without an entry shows its value)
    cameras.keys().filter(|camera| names.get(**camera).is_none_or(|name| name != **camera)).for_each(|camera| *uses.entry(camera).or_default() += 1);
    names.iter().filter(|(_, name)| uses.get(name.as_str()) == Some(&1)).map(|(camera, name)| ((*camera).to_owned(), name.clone())).collect()
}

/// What the smart-album rule dialog shows besides the rules themselves: their problems (each row
/// marks its own) and the albums an Album rule picks from. (How many photos the rules match is a [`Count`].)
pub struct RulesView {
    pub problems: Vec<lightcraft_catalog::rules::Problem>,
    pub albums: Vec<album_picker::AlbumEntry>,
}

/// The smart album being edited (if any) and the saved conditions cleared in this draft.
#[derive(Clone, Copy, Debug, Default)]
pub struct Editing {
    pub id: Option<u64>,
    pub cleared: crate::state::ClearedAlbumFilters,
}

/// How many photos a dialog's filter matches ([`LiveCount::of`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Count {
    /// The count of this filter, if one has been made (none while the first is still running, or after one failed).
    pub n: Option<usize>,
    /// The catalog has changed since `n` was counted, and a new count is waiting or running: the dialog marks it.
    pub updating: bool,
}

/// How many of a filter's counts may still be running after its filter changed (a count can't be stopped).
#[cfg(not(target_arch = "wasm32"))]
const MAX_LET_GO: usize = 2;

/// How long a frame waits for a count it has just started: a small library is counted in well under this, and shows
/// the count at once instead of a frame of "counting…" for each change.
#[cfg(not(target_arch = "wasm32"))]
const QUICK: std::time::Duration = std::time::Duration::from_millis(4);

/// The longest a count of the same rules rests after one that took long: counts of a catalog that changes under them
/// follow each other no closer than the last one took (at most this), so one core isn't counting for a whole import.
#[cfg(not(target_arch = "wasm32"))]
const MAX_REST: std::time::Duration = std::time::Duration::from_secs(2);

/// How long a count that waits for the worker gate (counts of rules since changed, still running) waits before it asks
/// again: the repaint such a worker asks for as it ends can come before its thread has, and nothing else need repaint.
#[cfg(not(target_arch = "wasm32"))]
const GATE_RETRY: std::time::Duration = std::time::Duration::from_millis(100);

/// What a count was made of: the catalog revision, and the minute "in the last…" rules counted back from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    revision: u64,
    minute: u64,
}

/// A count of the photos a filter matches, made on a worker thread: counting every photo takes seconds in a large
/// library, and an import changes the catalog on every frame, so a count per catalog revision would hold the UI
/// thread (or the worker) for the whole import. The count is of what is counted (`what`: the filter and the folder
/// it carries, in one library), not of the catalog revision or the minute: while either changes the last count stays
/// shown, marked as updating, and the next one starts when the worker is free (and has rested, for a library so
/// large that counting it takes long). Where no thread can be had (wasm32) the count is made on the spot.
#[derive(Default)]
pub struct LiveCount {
    /// The last count to finish, with what it counted and when.
    done: Option<(u64, Stamp, usize)>,
    /// The count running now.
    #[cfg(not(target_arch = "wasm32"))]
    job: Option<CountJob>,
    /// Counts of a filter that has since changed, still running: they end on their own, and new counts wait for
    /// them only when several are.
    #[cfg(not(target_arch = "wasm32"))]
    let_go: Vec<std::thread::JoinHandle<()>>,
    /// The what and stamp of a count that failed (already logged): not tried again for the same catalog.
    failed: Option<(u64, Stamp)>,
    /// The rules (`what`) of the last count to end on the worker, and the time before which no count of them starts
    /// again: that count's own duration after it ended, whether it counted or failed.
    #[cfg(not(target_arch = "wasm32"))]
    rest: Option<(u64, std::time::Instant)>,
    /// The pass (of the `egui::Context`) of the last call: a dialog that asked for the count in the last pass is
    /// still open. Headless settling waits for a count only while one is.
    asked: Option<u64>,
    /// The last call answered "updating" with no count running: a count is still to start (resting, or waiting for
    /// the gate).
    waiting: bool,
    /// How many counts ran on the worker, and how many on the UI thread (no thread to spare, or wasm).
    pub jobs: usize,
    pub ui_thread_scans: usize,
    /// Tests: how long each worker count waits before it counts (a large library's seconds, made small).
    #[cfg(test)]
    pub(crate) slow: Option<std::time::Duration>,
    /// Tests: each worker says it has started, then waits to be let count.
    #[cfg(test)]
    pub(crate) hold: Option<Hold>,
    /// Tests: every count ends in an error.
    #[cfg(test)]
    pub(crate) fails: bool,
    /// Tests: no worker thread can be had (the count is made on the spot, as on wasm32).
    #[cfg(test)]
    pub(crate) no_thread: bool,
}

/// What a worker's count answers: how many (or why not), and how long it took.
#[cfg(not(target_arch = "wasm32"))]
type Counted = (Result<usize, String>, std::time::Duration);

/// A count of every photo on a worker thread ([`LiveCount`]).
#[cfg(not(target_arch = "wasm32"))]
struct CountJob {
    what: u64,
    stamp: Stamp,
    /// The count, sent before the repaint is asked for, so the frame it wakes finds it.
    done: std::sync::mpsc::Receiver<Counted>,
    worker: std::thread::JoinHandle<()>,
}

/// Tests: a worker count that says it has started, and counts only once released, so a test sees it pending for as
/// long as it needs to, whatever the machine's load.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct Hold {
    started: std::sync::mpsc::Sender<()>,
    released: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

#[cfg(test)]
impl Hold {
    /// A hold, and what each worker it holds says as it starts.
    pub(crate) fn new() -> (Hold, std::sync::mpsc::Receiver<()>) {
        let (started, said) = std::sync::mpsc::channel();
        (Hold { started, released: std::sync::Arc::default() }, said)
    }

    /// Let every worker held, and every one to come, count.
    pub(crate) fn release(&self) {
        let (open, cv) = &*self.released;
        if let Ok(mut open) = open.lock() {
            *open = true;
        }
        cv.notify_all();
    }

    /// (on the worker) Say it has started, and wait until released.
    #[cfg(not(target_arch = "wasm32"))]
    fn wait(&self) {
        let _ = self.started.send(());
        let (open, cv) = &*self.released;
        if let Ok(open) = open.lock() {
            drop(cv.wait_while(open, |open| !*open));
        }
    }
}

impl LiveCount {
    /// The last count to finish, and the catalog revision it counted (tests).
    #[cfg(test)]
    pub(crate) fn last(&self) -> Option<(usize, u64)> {
        self.done.map(|(_, stamp, n)| (n, stamp.revision))
    }

    /// Whether a dialog drawn in the last pass still waits for its count: one running on the worker (it has not
    /// finished, taken or not), or one still to start (a recount that rests or waits for the worker gate). Not while
    /// no dialog asks for it any more, though its worker may still be counting.
    pub(crate) fn running(&self, ctx: &egui::Context) -> bool {
        if !self.asked.is_some_and(|pass| pass.saturating_add(1) >= ctx.cumulative_pass_nr()) {
            return false;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.job.as_ref().is_some_and(|job| !job.worker.is_finished()) {
            return true;
        }
        self.waiting
    }

    /// The count of `what` (`filter`) in `cat`: the one made, or the one before while a new one
    /// runs. "In the last…" rules count back from `now`, of which `minute` is the part that tells a new count from
    /// the last. `ctx` repaints when the worker is done.
    pub(crate) fn of(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
        what: u64,
        minute: &str,
        filter: &lightcraft_catalog::Filter,
        now: &str,
        ctx: &egui::Context,
    ) -> Count {
        #[cfg(not(target_arch = "wasm32"))]
        self.collect(what);
        self.asked = Some(ctx.cumulative_pass_nr());
        self.waiting = false;
        let stamp = Stamp { revision: cat.revision, minute: key_of(minute) };
        if let Some((of, at, n)) = &mut self.done
            && *of == what
            && (*at == stamp || (at.minute == stamp.minute && minute.is_empty() && still_right(cat, at.revision, cat.filter_reads(filter))))
        {
            *at = stamp;
            return Count { n: Some(*n), updating: false };
        }
        if self.failed == Some((what, stamp)) {
            return Count::default();
        }
        self.recount(cat, what, stamp, filter, now, ctx)
    }

    /// A count of `what` as `cat` is now: started on a worker thread when it is free (new rules at once; the same rules
    /// again, once the catalog has changed, after a rest), the count of it shown so far staying, marked, until it ends.
    #[cfg(not(target_arch = "wasm32"))]
    fn recount(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
        what: u64,
        stamp: Stamp,
        filter: &lightcraft_catalog::Filter,
        now: &str,
        ctx: &egui::Context,
    ) -> Count {
        let before = self.done.filter(|(of, _, _)| *of == what).map(|(_, _, n)| n);
        self.let_go.retain(|w| !w.is_finished());
        if self.job.is_none() && self.let_go.len() < MAX_LET_GO {
            if let Some(rest) = self.rest(what) {
                ctx.request_repaint_after(rest);
            } else if let Some(n) = self.start(cat, what, stamp, filter.clone(), now, ctx) {
                return Count { n: Some(n), updating: false };
            } else if self.failed == Some((what, stamp)) {
                // (it ended at once, in an error: not "counting…")
                return Count::default();
            }
        } else if self.job.is_none() {
            ctx.request_repaint_after(GATE_RETRY);
        }
        if self.job.is_none() {
            self.waiting = true;
        }
        Count { n: before, updating: true }
    }

    /// A count of `what` as `cat` is now, made here: there is no thread to be had on wasm32.
    #[cfg(target_arch = "wasm32")]
    fn recount(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
        what: u64,
        stamp: Stamp,
        filter: &lightcraft_catalog::Filter,
        now: &str,
        _ctx: &egui::Context,
    ) -> Count {
        Count { n: self.count_here(cat, what, stamp, filter, now), updating: false }
    }

    /// How much longer a count of `what` waits, if it does (the last count to end was of the same rules).
    #[cfg(not(target_arch = "wasm32"))]
    fn rest(&self, what: u64) -> Option<std::time::Duration> {
        let (of, until) = self.rest?;
        if of != what {
            return None;
        }
        until.checked_duration_since(std::time::Instant::now())
    }

    /// Start a count of every photo on a worker thread, and say how many if it ends at once; or, where no thread can
    /// be had, count them here.
    #[cfg(not(target_arch = "wasm32"))]
    fn start(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
        what: u64,
        stamp: Stamp,
        filter: lightcraft_catalog::Filter,
        now: &str,
        ctx: &egui::Context,
    ) -> Option<usize> {
        // (the copy shares the photos up to a thousand at a time, and an edit while it is held copies those it touches:
        // cheap for ids added in runs, a step per photo where deletions left one per thousand ids; counts of a catalog
        // that keeps changing rest between them)
        let (copy, worker_ctx, worker_now) = (cat.clone(), ctx.clone(), now.to_string());
        #[cfg(test)]
        let (slow, fails, hold) = (self.slow, self.fails, self.hold.clone());
        let (tx, done) = std::sync::mpsc::channel();
        #[cfg(test)]
        let no_thread = self.no_thread;
        #[cfg(not(test))]
        let no_thread = false;
        let spawned = if no_thread {
            Err(std::io::Error::other("no thread to spare"))
        } else {
            std::thread::Builder::new().name("lc-rules-count".into()).spawn({
                let filter = filter.clone();
                move || {
                    let began = std::time::Instant::now();
                    #[cfg(test)]
                    if let Some(hold) = hold {
                        hold.wait();
                    }
                    #[cfg(test)]
                    if let Some(wait) = slow {
                        std::thread::sleep(wait);
                    }
                    let counted = lightcraft_engine::guard::catch("Counting the photos a filter matches", || {
                        lightcraft_catalog::rules::set_now(Some(worker_now));
                        copy.count(&filter)
                    });
                    #[cfg(test)]
                    let counted = counted.and_then(|n| if fails { Err("the count fails".to_string()) } else { Ok(n) });
                    let _ = tx.send((counted, began.elapsed()));
                    worker_ctx.request_repaint();
                }
            })
        };
        match spawned {
            Ok(worker) => {
                self.jobs += 1;
                match done.recv_timeout(QUICK) {
                    Ok(counted) => self.finish_worker(what, stamp, counted),
                    Err(_) => {
                        self.job = Some(CountJob { what, stamp, done, worker });
                        None
                    }
                }
            }
            Err(e) => {
                log::warn!("photo count: can't start a thread ({e}); counting here");
                let began = std::time::Instant::now();
                let counted = self.count_here(cat, what, stamp, &filter, now);
                // (the next count of these rules rests as long as this one took, as one made on a worker does)
                self.rest = Some((what, std::time::Instant::now() + began.elapsed().min(MAX_REST)));
                counted
            }
        }
    }

    /// Count the photos `filter` matches on this (the UI) thread, and say how many.
    fn count_here(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
        what: u64,
        stamp: Stamp,
        filter: &lightcraft_catalog::Filter,
        now: &str,
    ) -> Option<usize> {
        self.ui_thread_scans += 1;
        lightcraft_catalog::rules::set_now(Some(now.to_string()));
        let counted = lightcraft_engine::guard::catch("Counting the photos a filter matches", || cat.count(filter));
        #[cfg(test)]
        let counted = counted.and_then(|n| if self.fails { Err("the count fails".to_string()) } else { Ok(n) });
        self.finish(what, stamp, counted)
    }

    /// Take the worker's count of `what` once it is done (of whatever catalog revision: it shows, marked, while the
    /// next is made), and let a count of other rules go unread (it ends on its own).
    #[cfg(not(target_arch = "wasm32"))]
    fn collect(&mut self, what: u64) {
        if let Some(job) = self.job.take_if(|j| j.what != what) {
            self.let_go.push(job.worker);
        }
        if let Some(job) = &self.job {
            let counted = match job.done.try_recv() {
                Ok(counted) => Some(counted),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    log::error!("photo count: the count stopped without an answer");
                    // (how long it ran is not known: no rest)
                    Some((Err("stopped without an answer".to_string()), std::time::Duration::ZERO))
                }
            };
            if let Some(counted) = counted
                && let Some(job) = self.job.take()
            {
                self.finish_worker(job.what, job.stamp, counted);
            }
        }
    }

    /// A worker's count of `what` ended: as [`LiveCount::finish`], and the next count of the same rules rests as long
    /// as this one took, whether it counted or failed.
    #[cfg(not(target_arch = "wasm32"))]
    fn finish_worker(&mut self, what: u64, stamp: Stamp, (counted, took): Counted) -> Option<usize> {
        self.rest = Some((what, std::time::Instant::now() + took.min(MAX_REST)));
        self.finish(what, stamp, counted)
    }

    /// A count of `what` ended: shown from now on, or (when it failed) not tried again for this catalog. Says how many.
    fn finish(&mut self, what: u64, stamp: Stamp, counted: Result<usize, String>) -> Option<usize> {
        match counted {
            Ok(n) => {
                self.failed = None;
                self.done = Some((what, stamp, n));
                Some(n)
            }
            Err(_) => {
                self.failed = Some((what, stamp));
                None
            }
        }
    }
}

pub(crate) fn key_of(parts: impl std::hash::Hash) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    BuildHasherDefault::<DefaultHasher>::default().hash_one(parts)
}

/// Whether a tally of the library made when the catalog was at `revision` is still right, given that it reads only
/// `reads` of a photo: nothing changed since, or only other things of some photos did (a rating changes no folder's
/// count, a slider changes none at all). Each of these tallies asks every photo, so one kept is a pass over the
/// library saved on every edit.
pub(crate) fn still_right(cat: &lightcraft_catalog::Catalog, revision: u64, reads: lightcraft_catalog::Aspects) -> bool {
    cat.unchanged_for(revision, reads)
}

/// Runs `list` on a thread of its own (named for the library's files) with `flag` set for as long as it runs. The flag
/// is cleared however the thread ends, a panic included, and when no thread could be started.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn run_listing(flag: &std::sync::Arc<std::sync::atomic::AtomicBool>, list: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    struct Done(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl Drop for Done {
        fn drop(&mut self) {
            self.0.store(false, std::sync::atomic::Ordering::Release);
        }
    }
    flag.store(true, std::sync::atomic::Ordering::Release);
    let done = Done(flag.clone());
    // (a thread that did not start drops the closure, and with it the guard)
    std::thread::Builder::new()
        .name("lc-library-files".into())
        .spawn(move || {
            let _done = done;
            list();
        })
        .map(drop)
}

/// What the tallies below read of a photo, besides whether it is in the library.
const READS_FILE: lightcraft_catalog::Aspects = lightcraft_catalog::Aspects::PRESENCE.with(lightcraft_catalog::Aspects::FILE);

const READS_META: lightcraft_catalog::Aspects = lightcraft_catalog::Aspects::PRESENCE.with(lightcraft_catalog::Aspects::META);

/// The keyword tree: the keywords photos carry, and the keyword list's own.
const READS_KEYWORDS: lightcraft_catalog::Aspects =
    lightcraft_catalog::Aspects::PRESENCE.with(lightcraft_catalog::Aspects::KEYWORDS).with(lightcraft_catalog::Aspects::KEYWORD_LIST);

/// The pick lists: the cameras, lenses and film notes of the photos in the library, and their keywords. The rest of the
/// metadata leaves them as they were: a background face scan sets it photo by photo.
const READS_FILTER_VALUES: lightcraft_catalog::Aspects = READS_KEYWORDS.with(lightcraft_catalog::Aspects::GEAR);

const READS_PEOPLE: lightcraft_catalog::Aspects = READS_META.with(lightcraft_catalog::Aspects::ANALYSIS);

pub(crate) const READS_CAPTURED: lightcraft_catalog::Aspects = lightcraft_catalog::Aspects::PRESENCE.with(lightcraft_catalog::Aspects::CAPTURED);

const READS_FLAG: lightcraft_catalog::Aspects = lightcraft_catalog::Aspects::PRESENCE.with(lightcraft_catalog::Aspects::FLAG);

/// All catalog aspects except develop settings and history.
pub(crate) const READS_NO_DEVELOP: lightcraft_catalog::Aspects = lightcraft_catalog::Aspects::ALL_BUT_DEVELOP;

impl Caches {
    /// The folders the library's photos were imported from.
    pub fn folder_tree(&mut self, cat: &lightcraft_catalog::Catalog) -> std::sync::Arc<Vec<lightcraft_catalog::FolderNode>> {
        let kept = self.folder_tree.take().filter(|(r, _)| still_right(cat, *r, READS_FILE)).map(|(_, t)| t);
        let t = kept.unwrap_or_else(|| std::sync::Arc::new(cat.folder_tree()));
        self.folder_tree = Some((cat.revision, t.clone()));
        t
    }
    /// The folder tree as last built, when it still holds (a read-only check cannot rebuild it).
    pub(crate) fn folder_tree_if_fresh(&self, cat: &lightcraft_catalog::Catalog) -> Option<std::sync::Arc<Vec<lightcraft_catalog::FolderNode>>> {
        self.folder_tree.as_ref().filter(|(r, _)| still_right(cat, *r, READS_FILE)).map(|(_, t)| t.clone())
    }
    /// The library's keyword tree.
    pub fn keyword_tree(&mut self, cat: &lightcraft_catalog::Catalog) -> std::sync::Arc<Vec<lightcraft_catalog::KeywordNode>> {
        let kept = self.keyword_tree.take().filter(|(r, _)| still_right(cat, *r, READS_KEYWORDS)).map(|(_, t)| t);
        let t = kept.unwrap_or_else(|| std::sync::Arc::new(cat.keyword_tree()));
        self.keyword_tree = Some((cat.revision, t.clone()));
        t
    }
    /// The Keyword List's keywords in the tree's order, with their counts: read again with each new
    /// keyword tree, and laid out again only when the keywords themselves change.
    pub(crate) fn keyword_flat(&mut self, cat: &lightcraft_catalog::Catalog) -> std::sync::Arc<panels::keyword_list::Flat> {
        let tree = self.keyword_tree(cat);
        match &self.keyword_flat {
            Some((t, f)) if std::sync::Arc::ptr_eq(t, &tree) => f.clone(),
            last => {
                let f = std::sync::Arc::new(panels::keyword_list::Flat::after(last.as_ref().map(|(_, f)| f.as_ref()), &tree));
                self.keyword_flat = Some((tree, f.clone()));
                f
            }
        }
    }
    /// The Keyword List's rows for a `filter` and the `open` levels, worked out again only when
    /// one of them or the keywords change (not every frame: a vocabulary can run to 200 000). While
    /// a filter is set the open levels don't count: the filter opens the levels itself.
    pub(crate) fn keyword_rows(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
        filter: &str,
        open: &[String],
    ) -> (std::sync::Arc<panels::keyword_list::Flat>, std::sync::Arc<Vec<panels::keyword_list::Shown>>) {
        let flat = self.keyword_flat(cat);
        let filter_key = filter.trim().to_lowercase();
        let key = key_of((&filter_key, if filter_key.is_empty() { open } else { &[] }));
        match &self.keyword_rows {
            Some((f, k, rows)) if f.same_layout(&flat) && *k == key => (flat, rows.clone()),
            _ => {
                let rows = std::sync::Arc::new(flat.rows(filter, open));
                self.keyword_rows = Some((flat.clone(), key, rows.clone()));
                (flat, rows)
            }
        }
    }
    /// The Keywording box's read-only names for the selection: what exported files carry
    /// (`export`), or the keywords with those containing them.
    pub(crate) fn keyword_names(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
        selection: &[lightcraft_catalog::PhotoId],
        export: bool,
    ) -> std::sync::Arc<Vec<panels::keywording::Chip>> {
        let key = key_of((selection, export));
        match &mut self.keyword_names {
            Some((r, k, c)) if *k == key && still_right(cat, *r, READS_KEYWORDS) => {
                *r = cat.revision;
                c.clone()
            }
            _ => {
                let c = std::sync::Arc::new(if export {
                    panels::keywording::will_export(cat, selection)
                } else {
                    panels::keywording::with_containing(cat, selection)
                });
                self.keyword_names = Some((cat.revision, key, c.clone()));
                c
            }
        }
    }
    /// The selection's keywords (the Keywording box's chips).
    pub(crate) fn keyword_chips(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
        selection: &[lightcraft_catalog::PhotoId],
    ) -> std::sync::Arc<Vec<panels::keywording::Chip>> {
        let key = key_of(selection);
        match &mut self.keyword_chips {
            Some((r, k, c)) if *k == key && still_right(cat, *r, READS_KEYWORDS) => {
                *r = cat.revision;
                c.clone()
            }
            _ => {
                let c = std::sync::Arc::new(panels::keywording::chips(cat, selection));
                self.keyword_chips = Some((cat.revision, key, c.clone()));
                c
            }
        }
    }
    /// How many photos the selection is: each once, those the library has (what the Keywording
    /// box's "N of M" counts).
    pub(crate) fn selected_photos(&mut self, cat: &lightcraft_catalog::Catalog, selection: &[lightcraft_catalog::PhotoId]) -> usize {
        let key = key_of(selection);
        match &mut self.selected_photos {
            Some((r, k, n)) if *k == key && still_right(cat, *r, READS_NO_DEVELOP) => {
                *r = cat.revision;
                *n
            }
            _ => {
                let n = panels::keywording::distinct(cat, selection).len();
                self.selected_photos = Some((cat.revision, key, n));
                n
            }
        }
    }
    /// The selection's keywords grouped by the keyword they are inside (the grouped Keywording box).
    pub(crate) fn keyword_groups(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
        selection: &[lightcraft_catalog::PhotoId],
    ) -> std::sync::Arc<Vec<panels::keywording::Group>> {
        let key = key_of(selection);
        match &mut self.keyword_groups {
            Some((r, k, g)) if *k == key && still_right(cat, *r, READS_KEYWORDS) => {
                *r = cat.revision;
                g.clone()
            }
            _ => {
                let chips = self.keyword_chips(cat, selection);
                let g = std::sync::Arc::new(panels::keywording::grouped(&chips));
                self.keyword_groups = Some((cat.revision, key, g.clone()));
                g
            }
        }
    }
    /// How many selected photos have each keyword (the Keyword List's tick boxes).
    pub(crate) fn keyword_ticks(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
        selection: &[lightcraft_catalog::PhotoId],
    ) -> std::sync::Arc<panels::keyword_list::Ticks> {
        let key = key_of(selection);
        match &mut self.keyword_ticks {
            Some((r, k, t)) if *k == key && still_right(cat, *r, READS_KEYWORDS) => {
                *r = cat.revision;
                t.clone()
            }
            _ => {
                let t = std::sync::Arc::new(panels::keyword_list::Ticks::of(cat, selection));
                self.keyword_ticks = Some((cat.revision, key, t.clone()));
                t
            }
        }
    }
    /// What the People view lists people and unnamed faces from: the library, source, folder, filter bar (its person
    /// aside) and the session clock's minute for relative rules. A develop edit changes none of those dependencies.
    pub(crate) fn people_scope(&mut self, s: &lightcraft_engine::Session) -> String {
        let cat = &s.catalog;
        let filter = lightcraft_catalog::Filter { person: None, ..s.filter.clone() };
        let base = format!("{}|{:?}|{:?}|{:?}|{filter:?}", s.library_generation(), s.source, s.browse, s.library_folder);
        let clocked = match &mut self.people_scope_reads {
            Some((r, b, c, _)) if *b == base && still_right(cat, *r, READS_NO_DEVELOP) => {
                *r = cat.revision;
                *c
            }
            _ => {
                let filter = s.people_filter();
                let clocked = cat.filter_depends_on_clock(&filter);
                let reads = if clocked { lightcraft_catalog::Aspects::ALL } else { cat.filter_reads(&filter) };
                self.people_scope_reads = Some((cat.revision, base.clone(), clocked, reads));
                clocked
            }
        };
        if !clocked {
            return base;
        }
        let now = (s.clock)();
        format!("{base}|{}", now.get(..16).unwrap_or(&now))
    }
    /// The people named on faces among the photos the view shows (its source and filter bar, the
    /// filter's own `person` aside: [`lightcraft_engine::Session::people_filter`]), with the most photos first.
    pub fn people(&mut self, s: &lightcraft_engine::Session) -> std::sync::Arc<Vec<lightcraft_catalog::Person>> {
        self.people_sorted(s, crate::state::PeopleSort::Photos)
    }

    /// The same people and photo counts as [`Self::people`], in the requested order.
    pub(crate) fn people_sorted(
        &mut self,
        s: &lightcraft_engine::Session,
        sort: crate::state::PeopleSort,
    ) -> std::sync::Arc<Vec<lightcraft_catalog::Person>> {
        let key = self.people_scope(s);
        let reads = self.people_scope_reads.as_ref().map_or(lightcraft_catalog::Aspects::ALL, |(_, _, _, reads)| *reads);
        match &mut self.people {
            Some((r, k, o, t)) if *k == key && *o == sort && still_right(&s.catalog, *r, reads) => {
                *r = s.catalog.revision;
                t.clone()
            }
            _ => {
                let t = std::sync::Arc::new(s.people_in_view_sorted(sort == crate::state::PeopleSort::Name));
                self.people = Some((s.catalog.revision, key, sort, t.clone()));
                t
            }
        }
    }
    /// All Photos / Picks / Recently Deleted counts.
    pub fn counts(&mut self, cat: &lightcraft_catalog::Catalog) -> LibraryCounts {
        if let Some((r, c)) = self.counts
            && still_right(cat, r, READS_FLAG)
        {
            self.counts = Some((cat.revision, c));
            return c;
        }
        let mut c = LibraryCounts::default();
        for p in cat.photos() {
            if p.in_library() {
                c.total += 1;
                if p.flag == lightcraft_catalog::Flag::Pick {
                    c.picks += 1;
                }
            } else if p.deleted {
                c.deleted += 1;
            }
        }
        self.counts = Some((cat.revision, c));
        c
    }
    /// Missing Photos' count: the library photos whose file the background checks found gone
    /// (see [`crate::missing_count::MissingCount`]). The files of photos that came in or moved are asked
    /// about at once; every file is handed to the checks when the sidebar first shows the library and
    /// every [`SWEEP_SECONDS`] (see [`Caches::check_files`]), and again when changes to the library
    /// couldn't be followed photo by photo; never once per edit.
    pub fn missing_count(&mut self, cat: &lightcraft_catalog::Catalog, library: u64, files: &lightcraft_engine::availability::Availability) -> usize {
        let (n, lost) = self.missing.update(cat, library, files);
        // photos changed while nobody followed them: a check of every file covers them, unless
        // the last one started after them
        self.files_unchecked |= lost && self.files_swept.is_none_or(|(of, revision, _)| of != library || revision < cat.revision);
        n
    }
    /// Whether the Missing Photos count is walking over the photos in steps (the panel asks for the next frame).
    pub fn missing_walking(&self) -> bool {
        self.missing.walking()
    }
    /// Drop the check of a library that is no longer the open one: what is left of its sweep is not
    /// what to check now, and a list of its files being made must not start a sweep (the new
    /// library's check is due at once). The app calls this on every frame, so it happens with the
    /// sidebar hidden too.
    pub(crate) fn drop_other_library_check(&mut self, library: u64, files: &lightcraft_engine::availability::Availability) {
        if self.files_swept.is_some_and(|(of, _, _)| of != library) {
            files.restart_sweeps();
            self.files_gathering = None;
            self.files_listing = std::sync::Arc::default();
            self.files_swept = None;
        }
    }
    /// Hand every library photo's file to the background checks (one at a time, after what is
    /// asked) when the library is new here, files came in that no check was asked for,
    /// [`SWEEP_SECONDS`] passed since the last check ended, or [`RETRY_SECONDS`] since one that
    /// could not be started ([`Caches::check_failed`]); `now` is egui's time. The sidebar calls
    /// this, so checks start only while it is drawn. The photos are gathered a step at a time (the
    /// first here, the rest by [`Caches::step_file_list`]) and the list of their files is made on
    /// a worker thread. Returns whether a check is going on: the caller keeps asking for frames
    /// then, because the time the last one ended is the time of the last frame that saw it going on.
    pub fn check_files(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
        library: u64,
        files: &lightcraft_engine::availability::Availability,
        now: f64,
    ) -> bool {
        self.drop_other_library_check(library, files);
        let checking = files.sweeping() > 0 || self.listing_files();
        if checking {
            // (the next one is due a while after this one ends, however long it takes)
            if let Some((_, _, at)) = self.files_swept.as_mut() {
                *at = now;
            }
        }
        let wait = if self.check_failed() { RETRY_SECONDS } else { SWEEP_SECONDS };
        let due = self.files_unchecked || self.files_swept.is_none_or(|(_, _, at)| now - at >= wait);
        if !due || !files.is_background() || checking {
            return checking;
        }
        self.files_swept = Some((library, cat.revision, now));
        self.files_unchecked = false;
        self.files_taken = std::sync::Arc::default();
        self.files_gathering = Some(FileList { epoch: files.restart_sweeps(), after: None, photos: Vec::new() });
        self.step_file_list(cat, files);
        true
    }
    /// Gather the next step of photos for a check of every file, and hand the list of their files
    /// to the checks once all are gathered. The app calls this on every frame, so a check that has
    /// started goes on with the sidebar hidden too. Returns whether photos are left to gather (the
    /// caller asks for the next frame).
    pub(crate) fn step_file_list(&mut self, cat: &lightcraft_catalog::Catalog, files: &lightcraft_engine::availability::Availability) -> bool {
        let Some(mut list) = self.files_gathering.take() else { return false };
        let before = list.photos.len();
        list.photos.extend(cat.photos_after(list.after).take(FILE_LIST_STEP).cloned());
        if list.photos.len() - before == FILE_LIST_STEP {
            list.after = list.photos.last().map(|p| p.id);
            self.files_gathering = Some(list);
            return true;
        }
        let (FileList { epoch, photos, .. }, files) = (list, files.clone());
        let taken = self.files_taken.clone();
        let sweep = move || {
            if files.sweep_in(epoch, photos.iter().filter_map(|p| p.library_file().map(str::to_string)).collect()) {
                taken.store(true, std::sync::atomic::Ordering::Release);
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        if let Err(e) = run_listing(&self.files_listing, sweep) {
            // the list was not taken, so the check is due again soon
            log::warn!("missing photos: no thread to list the library's files: {e}");
        }
        // (no threads there; the checks never run in the background, so none is started here)
        #[cfg(target_arch = "wasm32")]
        sweep();
        false
    }
    /// Whether the check of every file last started never reached the checks (no thread to list
    /// the files or to check them): it is due again, and nothing of it is done.
    pub(crate) fn check_failed(&self) -> bool {
        // (the list first: its thread says the list was taken before it says it is done)
        self.files_swept.is_some() && !self.listing_files() && !self.files_taken.load(std::sync::atomic::Ordering::Acquire)
    }
    /// Whether photos are still being gathered for a check of every file.
    pub(crate) fn gathering_files(&self) -> bool {
        self.files_gathering.is_some()
    }
    /// Whether the list of every file is being made for the checks: its photos gathered, or their
    /// files listed.
    pub(crate) fn listing_files(&self) -> bool {
        self.gathering_files() || self.files_listing.load(std::sync::atomic::Ordering::Acquire)
    }
    /// Everyone named on a face in the library (for completing a name as it is typed).
    pub fn person_names(&mut self, cat: &lightcraft_catalog::Catalog) -> std::sync::Arc<Vec<String>> {
        let kept = self.person_names.take().filter(|(r, _)| still_right(cat, *r, READS_PEOPLE)).map(|(_, v)| v);
        let v = kept.unwrap_or_else(|| std::sync::Arc::new(cat.people().into_iter().map(|p| p.name).collect::<Vec<_>>()));
        self.person_names = Some((cat.revision, v.clone()));
        v
    }
    /// The By Date tree.
    pub fn date_groups(&mut self, cat: &lightcraft_catalog::Catalog) -> std::sync::Arc<Vec<lightcraft_catalog::DateGroup>> {
        let kept = self.date_groups.take().filter(|(r, _)| still_right(cat, *r, READS_CAPTURED)).map(|(_, g)| g);
        let g = kept.unwrap_or_else(|| std::sync::Arc::new(cat.date_groups()));
        self.date_groups = Some((cat.revision, g.clone()));
        g
    }
    /// Cameras, lenses, keywords and film notes in the library (filter bar pickers, Info panel menus).
    pub fn filter_values(&mut self, cat: &lightcraft_catalog::Catalog) -> std::sync::Arc<FilterValues> {
        match &mut self.filter_values {
            Some((r, v)) if still_right(cat, *r, READS_FILTER_VALUES) => {
                *r = cat.revision;
                v.clone()
            }
            _ => {
                let distinct = |mut v: Vec<String>| {
                    v.retain(|s| !s.trim().is_empty());
                    // by lowercase, then exact spelling: case variants stay together and exact duplicates are adjacent for dedup
                    v.sort_by_cached_key(|s| (s.to_lowercase(), s.clone()));
                    v.dedup();
                    v
                };
                let lib = || cat.photos().filter(|p| p.in_library());
                let v = std::sync::Arc::new(FilterValues {
                    cameras: distinct(lib().map(|p| p.meta.camera.clone()).collect()),
                    camera_names: camera_names(lib().map(|p| &p.meta)),
                    lenses: distinct(lib().map(|p| p.meta.lens.clone()).collect()),
                    keywords: cat.keywords().into_iter().map(|(k, _)| k).collect(),
                    film_stocks: distinct(lib().map(|p| p.meta.film_stock.clone()).collect()),
                    film_cameras: distinct(lib().map(|p| p.meta.film_camera.clone()).collect()),
                    film_lenses: distinct(lib().map(|p| p.meta.film_lens.clone()).collect()),
                });
                self.filter_values = Some((cat.revision, v.clone()));
                v
            }
        }
    }
    /// What the Add keyword box offers for `typed` (see [`panels::keywording::offers`]). Kept apart
    /// from [`Self::suggestions`]: both are asked for on every frame of typing, and each looks
    /// through the library's keywords.
    pub(crate) fn completions(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
        current: &[String],
        typed: &str,
    ) -> std::sync::Arc<panels::keywording::Offers> {
        let k = key_of((current, typed));
        match &mut self.completions {
            Some((r, h, v)) if *h == k && still_right(cat, *r, READS_KEYWORDS) => {
                *r = cat.revision;
                v.clone()
            }
            _ => {
                let v = std::sync::Arc::new(panels::keywording::offers(cat, current, typed));
                self.completions = Some((cat.revision, k, v.clone()));
                v
            }
        }
    }
    /// Keyword suggestions for a photo with `current` keywords and the typed `prefix`.
    pub fn suggestions(&mut self, cat: &lightcraft_catalog::Catalog, current: &[String], prefix: &str, n: usize) -> std::sync::Arc<Vec<String>> {
        let k = key_of((current, prefix, n));
        match &mut self.suggestions {
            Some((r, h, v)) if *h == k && still_right(cat, *r, READS_KEYWORDS) => {
                *r = cat.revision;
                v.clone()
            }
            _ => {
                let v = std::sync::Arc::new(cat.keyword_suggestions(current, prefix, n));
                self.suggestions = Some((cat.revision, k, v.clone()));
                v
            }
        }
    }
    /// [`RulesView`] for `rules` edited in smart album `editing` (`None`: a new album), within the constraints that album
    /// keeps when its rules are replaced (the source folder or album, and any saved conditions still selected).
    /// The problems and album choices follow changes to the rules, the library and the language. How many photos the rules match in
    /// the library `library` ([`lightcraft_engine::Session::library_generation`]) is counted on a worker thread
    /// ([`LiveCount`]): the [`Count`] is the last one made while the catalog changes under it (an import commits a
    /// batch per frame), and none while a rule edit's count is still running.
    pub fn rules_view(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
        library: u64,
        rules: &lightcraft_catalog::RuleSet,
        draft: Editing,
        now: &str,
        ctx: &egui::Context,
    ) -> (std::sync::Arc<RulesView>, Count) {
        let Editing { id: editing, cleared } = draft;
        let saved = editing.and_then(|id| cat.album(lightcraft_catalog::AlbumId(id))).and_then(|a| a.smart.as_deref());
        let mut scope = saved.map(|f| f.album_rule_scope(cat)).unwrap_or_default();
        if cleared.missing {
            scope.missing = None;
        }
        if cleared.jpeg {
            scope.jpeg_only = false;
        }
        if cleared.kind {
            scope.kind = None;
        }
        let written = serde_json::to_string(rules).unwrap_or_default();
        let k = key_of((library, &written, editing, &scope.library_folder, i18n::language().code()));
        let view = match &mut self.rules_view {
            Some((revision, key, v)) if *key == k && still_right(cat, *revision, READS_NO_DEVELOP) => {
                *revision = cat.revision;
                v.clone()
            }
            _ => {
                let problems = rules.check_for(cat, editing.map(lightcraft_catalog::AlbumId));
                let v = std::sync::Arc::new(RulesView { problems, albums: panels::dialogs::album_entries(cat, editing) });
                self.rules_view_scans += 1;
                self.rules_view = Some((cat.revision, k, v.clone()));
                v
            }
        };
        if !view.problems.is_empty() {
            return (view, Count::default());
        }
        // Include the album's saved scope: its rules alone do not determine which photos can match.
        let what = key_of((library, &written, &scope.library_folder, scope.album, &scope.missing, scope.jpeg_only, scope.kind));
        let filter = lightcraft_catalog::Filter { rule_set: Some(rules.clone()), ..scope };
        let minute = if cat.filter_depends_on_clock(&filter) { now.get(..16).unwrap_or(now) } else { "" };
        let count = self.rules_count.of(cat, what, minute, &filter, now, ctx);
        (view, count)
    }

    /// How many photos `filter` matches in the library `library`, for Create Smart Album's live count: counted on a
    /// worker thread like [`Caches::rules_view`]'s.
    pub(crate) fn smart_album_count(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
        library: u64,
        filter: &lightcraft_catalog::Filter,
        now: &str,
        ctx: &egui::Context,
    ) -> Count {
        // (a view that matches nothing is known to count 0: no copy of the catalog, no worker)
        if filter.only_none {
            return Count { n: Some(0), updating: false };
        }
        let minute = if cat.filter_depends_on_clock(filter) { now.get(..16).unwrap_or(now) } else { "" };
        let what = key_of((library, format!("{filter:?}")));
        self.new_smart_album_count.of(cat, what, minute, filter, now, ctx)
    }

    /// Whether a dialog drawn in the last pass still waits for its count: running on a worker (a frame may still
    /// have to take it), or a recount still to start ([`LiveCount::running`]). A closed dialog's count is not waited for.
    pub fn count_running(&self, ctx: &egui::Context) -> bool {
        self.rules_count.running(ctx) || self.new_smart_album_count.running(ctx)
    }

    /// A count an open dialog shows (photos a filter matches, photos with a keyword…): `count` runs
    /// again only when the catalog or `what` (what is counted) changes, not every frame.
    pub(crate) fn dialog_count(&mut self, cat: &lightcraft_catalog::Catalog, what: impl std::hash::Hash, count: impl FnOnce() -> usize) -> usize {
        let k = key_of((cat.revision, what));
        if let Some((key, n)) = self.dialog_count
            && key == k
        {
            return n;
        }
        let n = count();
        self.dialog_count_scans += 1;
        self.dialog_count = Some((k, n));
        n
    }

    /// The problems of every saved smart album that has some (`Catalog::smart_album_problems`),
    /// for the sidebar's ⚠ marks: worked out again only when the catalog changes.
    pub fn smart_album_problems(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
    ) -> std::sync::Arc<std::collections::HashMap<lightcraft_catalog::AlbumId, Vec<lightcraft_catalog::rules::Problem>>> {
        if let Some((rev, v)) = &mut self.smart_problems
            && still_right(cat, *rev, READS_NO_DEVELOP)
        {
            *rev = cat.revision;
            return v.clone();
        }
        let v: std::sync::Arc<std::collections::HashMap<_, _>> = std::sync::Arc::new(
            cat.albums().filter(|a| a.is_smart()).map(|a| (a.id, cat.smart_album_problems(a.id))).filter(|(_, p)| !p.is_empty()).collect(),
        );
        self.smart_problem_scans += 1;
        self.smart_problems = Some((cat.revision, v.clone()));
        v
    }

    /// How many photos each album of the library `library` ([`lightcraft_engine::Session::library_generation`])
    /// shows, `now` being the session clock ("in the last…" rules count back from it).
    ///
    /// An edit to a photo or a few is followed at once: a smart album asks only those photos again (a keyword
    /// created and given to them too: the keyword list itself counts in no album). Anything more (an album's rules
    /// or photos changed, a stack, an edit to many photos such as a keyword renamed across them, a new minute while
    /// a smart album asks about "the last N days", another library) counts every photo again, seconds in a large
    /// library. That count runs on a worker thread (natively) while the counts shown before stay (none the first
    /// time, and none of another library); `ctx` repaints when it is done, and edits made meanwhile are followed
    /// from it.
    pub fn album_counts(
        &mut self,
        cat: &lightcraft_catalog::Catalog,
        library: u64,
        now: &str,
        ctx: &egui::Context,
    ) -> std::sync::Arc<std::collections::HashMap<lightcraft_catalog::AlbumId, usize>> {
        let relative = match self.album_counts_clocked {
            Some((generation, revision, relative)) if generation == library && revision == cat.revision => relative,
            _ => {
                let relative = cat.albums().any(|a| a.smart.as_ref().is_some_and(|f| f.depends_on_now()));
                self.album_counts_clocked = Some((library, cat.revision, relative));
                relative
            }
        };
        let minute = if relative { now.get(..16).unwrap_or(now) } else { "" };
        self.collect_album_recount(library);
        // (album ids start again in every library: another one's counts would be shown on this one's albums)
        if self.album_counts.as_ref().is_some_and(|c| c.library != library) {
            self.album_counts = None;
        }
        if let Some(counts) = self.album_counts.as_ref().filter(|c| c.minute == minute && c.tally.revision() == cat.revision) {
            return counts.shown.clone();
        }
        if relative {
            // "in the last N days" counts back from the session clock, as in the grid. (Within a minute an edit asks
            // only the photos it touched, at this second; the others were asked earlier in the minute. That is as
            // far out as the counts already were between edits, and the next minute counts them all again.)
            lightcraft_catalog::rules::set_now(Some(now.to_string()));
        }
        if let Some(counts) = self.album_counts.as_mut().filter(|c| c.minute == minute)
            && counts.tally.update(cat)
        {
            counts.shown = std::sync::Arc::new(counts.tally.counts().clone());
            return counts.shown.clone();
        }
        self.recount_albums(cat, library, minute, now, relative, ctx);
        self.album_counts.as_ref().map(|c| c.shown.clone()).unwrap_or_default()
    }

    /// A count of every photo is running ([`Caches::album_counts`]).
    pub fn album_recount_running(&self) -> bool {
        self.album_recount.as_ref().is_some_and(|job| !job.worker.is_finished())
    }

    /// Count every photo for [`Caches::album_counts`]: on a worker thread when one can be started, else here.
    fn recount_albums(&mut self, cat: &lightcraft_catalog::Catalog, library: u64, minute: &str, now: &str, relative: bool, ctx: &egui::Context) {
        // one at a time: what it finds is followed up to the catalog as it is by then, or counted again
        let failed = self.album_recount_failed.as_ref().is_some_and(|(l, r, m)| *l == library && *r == cat.revision && m == minute);
        if self.album_recount.is_some() || failed {
            return;
        }
        self.album_count_scans += 1;
        #[cfg(not(target_arch = "wasm32"))]
        {
            // (the copy shares the photos up to a thousand at a time: cheap unless deletions left one per thousand ids)
            let (copy, ctx, now) = (cat.clone(), ctx.clone(), relative.then(|| now.to_string()));
            let (tx, done) = std::sync::mpsc::channel();
            let spawned = std::thread::Builder::new().name("lc-album-counts".into()).spawn(move || {
                let counted = lightcraft_engine::guard::catch("Counting the albums' photos", || {
                    lightcraft_catalog::rules::set_now(now);
                    lightcraft_catalog::tally::AlbumTally::of(&copy)
                });
                let _ = tx.send(counted);
                ctx.request_repaint();
            });
            match spawned {
                Ok(worker) => {
                    self.album_recount = Some(AlbumRecount { library, minute: minute.to_string(), revision: cat.revision, done, worker });
                    return;
                }
                Err(e) => log::warn!("album counts: can't start a thread ({e}); counting them here"),
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (now, relative, ctx);
        // (`album_counts` has set the clock on this thread)
        let counted = lightcraft_engine::guard::catch("Counting the albums' photos", || lightcraft_catalog::tally::AlbumTally::of(cat));
        self.finish_album_recount(library, cat.revision, minute.to_string(), counted);
    }

    /// Take the worker's count once it is done; a count of another library is let go (its thread ends on its own).
    fn collect_album_recount(&mut self, library: u64) {
        let Some(job) = &self.album_recount else { return };
        if job.library != library {
            self.album_recount = None;
            return;
        }
        let counted = match job.done.try_recv() {
            Ok(counted) => counted,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                log::error!("album counts: the count stopped without an answer");
                Err("stopped without an answer".to_string())
            }
        };
        let Some(job) = self.album_recount.take() else { return };
        self.finish_album_recount(job.library, job.revision, job.minute, counted);
    }

    /// The counts a count of every photo made are the ones shown. One that failed (already logged) leaves those
    /// shown before, and isn't tried again for the same library, catalog and minute.
    fn finish_album_recount(&mut self, library: u64, revision: u64, minute: String, counted: Result<lightcraft_catalog::tally::AlbumTally, String>) {
        match counted {
            Ok(tally) => {
                self.album_recount_failed = None;
                let shown = std::sync::Arc::new(tally.counts().clone());
                self.album_counts = Some(AlbumCounts { library, minute, tally, shown });
            }
            Err(_) => self.album_recount_failed = Some((library, revision, minute)),
        }
    }
}

#[cfg(test)]
mod cache_tests {
    use lightcraft_catalog::{Album, AlbumId, Catalog, Filter, Op, Photo, PhotoId, RuleSet, Sort, Source};

    fn photo(id: u64, captured: &str, rating: u8) -> Op {
        let mut p = Photo::new(PhotoId(id), Source::Demo { scene: 0 }, &format!("p{id}.jpg"), "JPEG", 60, 40, "2026-01-01T00:00:00");
        p.captured = Some(captured.into());
        p.rating = rating;
        Op::AddPhoto { photo: Box::new(p) }
    }

    /// The sidebar's Recently Deleted badge counts what the view lists, deleted Local photos included (#5584).
    #[test]
    fn the_recently_deleted_count_is_what_the_view_lists() {
        let mut cat = Catalog::default();
        for (id, local, deleted) in [(1, false, true), (2, true, true), (3, true, false), (4, false, false)] {
            let mut p = Photo::new(PhotoId(id), Source::Demo { scene: 0 }, &format!("p{id}.jpg"), "JPEG", 60, 40, "2026-01-01T00:00:00");
            p.local = local;
            p.deleted = deleted;
            cat.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        let listed = cat.query(&Filter { deleted: true, ..Default::default() }, &Sort::default()).len();
        assert!(listed > 0, "the view lists deleted photos");
        assert_eq!(super::Caches::default().counts(&cat).deleted, listed);
    }

    fn smart(id: u64, rules: serde_json::Value) -> Op {
        let mut a = Album::new(AlbumId(id), format!("smart {id}"));
        let rules: RuleSet = serde_json::from_value(rules).unwrap();
        a.smart = Some(Box::new(Filter { rule_set: Some(rules), ..Default::default() }));
        Op::AddAlbum { album: a }
    }

    type Counts = std::sync::Arc<std::collections::HashMap<AlbumId, usize>>;

    /// [`super::Caches::album_counts`] of library `library` once a count of every photo it started is done and
    /// taken.
    fn counted_in(c: &mut super::Caches, cat: &Catalog, library: u64, now: &str) -> Counts {
        let ctx = egui::Context::default();
        let t0 = std::time::Instant::now();
        loop {
            let shown = c.album_counts(cat, library, now, &ctx);
            if c.album_recount.is_none() {
                return shown;
            }
            assert!(t0.elapsed() < std::time::Duration::from_secs(30), "the count is done");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn counted(c: &mut super::Caches, cat: &Catalog, now: &str) -> Counts {
        counted_in(c, cat, 0, now)
    }

    /// The sidebar asks for the keyword tree every frame: metadata set without touching the keywords
    /// (the face scan adds a region to photo after photo) keeps the tree; a keyword change builds it
    /// anew (#5465).
    #[test]
    fn the_keyword_tree_is_kept_until_a_keyword_changes() {
        let mut cat = Catalog::default();
        let mut c = super::Caches::default();
        cat.apply(photo(1, "2026-09-30T11:00:00", 0)).unwrap();
        let tagged = lightcraft_catalog::Meta { keywords: vec!["travel|Rome".into()], ..Default::default() };
        cat.apply(Op::SetMeta { id: PhotoId(1), meta: Box::new(tagged.clone()) }).unwrap();
        let tree = c.keyword_tree(&cat);
        let titled = lightcraft_catalog::Meta { title: "Forum".into(), ..tagged };
        cat.apply(Op::SetMeta { id: PhotoId(1), meta: Box::new(titled.clone()) }).unwrap();
        assert!(std::sync::Arc::ptr_eq(&tree, &c.keyword_tree(&cat)), "the same tree");
        let renamed = lightcraft_catalog::Meta { keywords: vec!["travel|Roma".into()], ..titled };
        cat.apply(Op::SetMeta { id: PhotoId(1), meta: Box::new(renamed) }).unwrap();
        let after = c.keyword_tree(&cat);
        assert!(!std::sync::Arc::ptr_eq(&tree, &after), "a new tree");
        assert!(after[0].children.iter().any(|k| k.name == "Roma"), "{after:?}");
    }

    /// A develop edit (one slider tick: settings, edit time and a History step) changes nothing the sidebar's
    /// trees, counts and keyword lists read, nor the rule dialog's count for rules that read no develop state: none
    /// is worked out again. Rules testing Has Edits or Cropped (directly or through an Album rule) follow the edit.
    #[test]
    fn develop_edits_only_redo_what_reads_develop_state() {
        let mut session = lightcraft_engine::Session::new();
        let mut c = super::Caches::default();
        for i in 0..3u64 {
            session.catalog.apply(photo(i + 1, "2026-09-30T11:00:00", if i == 0 { 5 } else { 1 })).unwrap();
        }
        session.catalog.apply(smart(10, serde_json::json!({"rules": [{"field": "rating", "op": "gte", "value": 3}]}))).unwrap();
        let now = "2026-09-30T12:00:00";
        let rating = rule_set(3);
        let cropped: RuleSet = serde_json::from_value(serde_json::json!({"rules": [{"field": "cropped", "op": "is", "value": true}]})).unwrap();
        let develop = |cat: &mut Catalog, id: u64, f: &dyn Fn(&mut lightcraft_develop::DevelopSettings)| {
            let mut s = (*cat.photo(PhotoId(id)).unwrap().develop).clone();
            f(&mut s);
            let settings = std::sync::Arc::new(s);
            let step = lightcraft_catalog::HistoryStep { label: "Edit".into(), settings: settings.clone(), start: false, control: None };
            let set = Op::SetDevelop { id: PhotoId(id), settings, label: "Edit".into(), edited: Some(now.into()) };
            cat.apply(Op::Batch { ops: vec![set, Op::PushHistory { id: PhotoId(id), step }] }).unwrap();
        };
        let selection = [PhotoId(2)];
        let ctx = egui::Context::default();
        let (rules_view, initial) = rules_counted(&mut c, &session.catalog, &rating, now);
        let count_scans = c.rules_count.jobs + c.rules_count.ui_thread_scans;
        let (tree, values, people) = (c.keyword_tree(&session.catalog), c.filter_values(&session.catalog), c.people(&session));
        let (chips, ticks, problems) =
            (c.keyword_chips(&session.catalog, &selection), c.keyword_ticks(&session.catalog, &selection), c.smart_album_problems(&session.catalog));
        let suggestions = c.suggestions(&session.catalog, &[], "", 5);
        for i in 0..20 {
            develop(&mut session.catalog, 2, &|s| s.light.exposure = i as f64 / 10.0);
            let (view, count) = c.rules_view(&session.catalog, 0, &rating, super::Editing::default(), now, &ctx);
            assert_eq!(count, initial);
            assert!(std::sync::Arc::ptr_eq(&rules_view, &view));
            assert!(std::sync::Arc::ptr_eq(&tree, &c.keyword_tree(&session.catalog)));
            assert!(std::sync::Arc::ptr_eq(&values, &c.filter_values(&session.catalog)));
            assert!(std::sync::Arc::ptr_eq(&people, &c.people(&session)));
            assert!(std::sync::Arc::ptr_eq(&chips, &c.keyword_chips(&session.catalog, &selection)));
            assert!(std::sync::Arc::ptr_eq(&ticks, &c.keyword_ticks(&session.catalog, &selection)));
            assert!(std::sync::Arc::ptr_eq(&problems, &c.smart_album_problems(&session.catalog)));
            assert!(std::sync::Arc::ptr_eq(&suggestions, &c.suggestions(&session.catalog, &[], "", 5)));
        }
        assert_eq!((c.rules_view_scans, c.smart_problem_scans), (1, 1), "slider ticks don't work them out again");
        assert_eq!(c.rules_count.jobs + c.rules_count.ui_thread_scans, count_scans);
        // a rating is no develop edit: what reads ratings follows it
        session.catalog.apply(Op::SetRating { id: PhotoId(2), rating: 4 }).unwrap();
        assert_eq!(rules_counted(&mut c, &session.catalog, &rating, now).1.n, Some(2));
        // what reads develop state follows the edit
        assert_eq!(rules_counted(&mut c, &session.catalog, &cropped, now).1.n, Some(0));
        session.catalog.apply(smart(11, serde_json::json!({"rules": [{"field": "edited", "op": "is", "value": true}]}))).unwrap();
        assert_eq!(counted(&mut c, &session.catalog, now)[&AlbumId(11)], 1, "photo 2 has edits");
        develop(&mut session.catalog, 3, &|s| s.crop.geometry.rect = lightcraft_geom::Rect::new(0.1, 0.1, 0.9, 0.9));
        assert_eq!(counted(&mut c, &session.catalog, now)[&AlbumId(11)], 2, "a smart album testing Has Edits counts the new edit");
        assert_eq!(rules_counted(&mut c, &session.catalog, &cropped, now).1.n, Some(1), "a rule testing Cropped sees the crop");
        // and a rule that tests such an album through an Album rule
        let via: RuleSet = serde_json::from_value(serde_json::json!({"rules": [{"field": "album", "op": "is", "value": 11}]})).unwrap();
        assert_eq!(rules_counted(&mut c, &session.catalog, &via, now).1.n, Some(2));
        develop(&mut session.catalog, 1, &|s| s.light.exposure = 1.0);
        assert_eq!(rules_counted(&mut c, &session.catalog, &via, now).1.n, Some(3));
        assert_eq!(counted(&mut c, &session.catalog, now)[&AlbumId(11)], 3);
    }

    /// A keyword list edit changes no photo (`Aspects::KEYWORD_LIST` only), but the keyword caches read the list:
    /// the chips spell a keyword as the list does, and the Add keyword box offers to create only what isn't listed.
    #[test]
    fn keyword_list_edits_redo_the_keyword_caches() {
        let mut cat = Catalog::default();
        let mut c = super::Caches::default();
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "p1.jpg", "JPEG", 60, 40, "2026-01-01T00:00:00");
        p.meta.keywords = vec!["rome".into()];
        cat.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let selection = [PhotoId(1)];
        assert_eq!(c.keyword_chips(&cat, &selection)[0].path, "rome");
        assert!(c.completions(&cat, &[], "Italy").create.is_some());
        cat.apply(Op::SetKeyword { path: "Rome".into(), info: Some(Default::default()) }).unwrap();
        cat.apply(Op::SetKeyword { path: "Italy".into(), info: Some(Default::default()) }).unwrap();
        assert_eq!(c.keyword_chips(&cat, &selection)[0].path, "Rome", "spelled as the keyword list spells it");
        assert!(c.completions(&cat, &[], "Italy").create.is_none(), "a listed keyword is not offered to be created");
    }

    /// The filter bar's camera and lens pickers read photo metadata besides the keywords: a metadata edit that
    /// leaves the keywords as they were (`Aspects::META` without `Aspects::KEYWORDS`) still changes them.
    #[test]
    fn metadata_edits_that_keep_the_keywords_redo_the_filter_values() {
        let mut cat = Catalog::default();
        let mut c = super::Caches::default();
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "p1.jpg", "JPEG", 60, 40, "2026-01-01T00:00:00");
        p.meta.keywords = vec!["rome".into()];
        p.meta.camera = "Old Camera".into();
        let meta = p.meta.clone();
        cat.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        assert!(c.filter_values(&cat).cameras.contains(&"Old Camera".to_string()));
        let renamed = lightcraft_catalog::Meta { camera: "New Camera".into(), lens: "New Lens".into(), ..meta };
        cat.apply(Op::SetMeta { id: PhotoId(1), meta: Box::new(renamed) }).unwrap();
        let values = c.filter_values(&cat);
        assert!(values.cameras.contains(&"New Camera".to_string()), "{:?}", values.cameras);
        assert!(!values.cameras.contains(&"Old Camera".to_string()), "{:?}", values.cameras);
        assert!(values.lenses.contains(&"New Lens".to_string()), "{:?}", values.lenses);
    }

    /// Smart-album counts: unchanged frames reuse them; metadata and rule changes and (for
    /// "in the last…" rules) the clock crossing into a new minute recompute them.
    #[test]
    fn smart_album_counts_are_cached_until_something_changes() {
        let mut cat = Catalog::default();
        let mut c = super::Caches::default();
        for (i, d) in ["2026-09-30T11:59:30", "2026-09-29T08:00:00", "2026-01-01T08:00:00"].iter().enumerate() {
            cat.apply(photo(i as u64 + 1, d, if i == 0 { 5 } else { 1 })).unwrap();
        }
        cat.apply(smart(10, serde_json::json!({"rules": [{"field": "rating", "op": "gte", "value": 3}]}))).unwrap();
        cat.apply(smart(11, serde_json::json!({"rules": [{"field": "captureDate", "op": "inLast", "value": {"n": 1, "unit": "hours"}}]}))).unwrap();
        let now = "2026-09-30T12:00:00";
        let n = counted(&mut c, &cat, now);
        assert_eq!((n[&AlbumId(10)], n[&AlbumId(11)]), (1, 1));
        assert_eq!(c.album_count_scans, 1);
        for _ in 0..10 {
            counted(&mut c, &cat, "2026-09-30T12:00:40");
        }
        assert_eq!(c.album_count_scans, 1, "unchanged frames in the same minute don't rescan");
        // a photo rated: followed from that photo, not counted from every one
        cat.apply(Op::SetRating { id: PhotoId(2), rating: 4 }).unwrap();
        assert_eq!(counted(&mut c, &cat, now)[&AlbumId(10)], 2);
        assert_eq!(c.album_count_scans, 1);
        // rule change
        let rs: RuleSet = serde_json::from_value(serde_json::json!({"rules": [{"field": "rating", "op": "gte", "value": 5}]})).unwrap();
        cat.apply(Op::SetAlbumRules { id: AlbumId(10), rules: Box::new(Filter { rule_set: Some(rs), ..Default::default() }) }).unwrap();
        assert_eq!(counted(&mut c, &cat, now)[&AlbumId(10)], 1);
        // an hour later the 11:59:30 photo has left "in the last hour", with no catalog change
        assert_eq!(counted(&mut c, &cat, "2026-09-30T13:00:10")[&AlbumId(11)], 0);
        assert_eq!(c.album_count_scans, 3, "new rules and a new minute are counted from every photo; the rating was not");
        lightcraft_catalog::rules::set_now(None);
    }

    fn rule_set(v: u64) -> RuleSet {
        serde_json::from_value(serde_json::json!({"rules": [{"field": "rating", "op": "gte", "value": v}]})).unwrap()
    }

    type Shown = (std::sync::Arc<super::RulesView>, super::Count);

    /// [`super::Caches::rules_view`] of `rules` once the count it started is done and taken.
    fn rules_counted(c: &mut super::Caches, cat: &Catalog, rules: &RuleSet, now: &str) -> Shown {
        let ctx = egui::Context::default();
        let t0 = std::time::Instant::now();
        loop {
            let shown = c.rules_view(cat, 0, rules, super::Editing::default(), now, &ctx);
            if !shown.1.updating {
                return shown;
            }
            assert!(t0.elapsed() < std::time::Duration::from_secs(30), "the count is done");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn rated_library() -> Catalog {
        let mut cat = Catalog::default();
        for i in 0..3u64 {
            cat.apply(photo(i + 1, "2026-09-30T11:00:00", if i == 0 { 5 } else { 1 })).unwrap();
        }
        cat
    }

    /// The rule dialog's problems and album list are worked out once per change to the catalog or the rules, not
    /// every frame; so are the sidebar's smart-album problems. Its count is made once per rules (and catalog).
    #[test]
    fn rule_dialog_and_problems_are_cached_until_something_changes() {
        let mut cat = rated_library();
        let mut c = super::Caches::default();
        let now = "2026-09-30T12:00:00";
        let (view, count) = rules_counted(&mut c, &cat, &rule_set(3), now);
        assert_eq!((count.n, view.problems.len()), (Some(1), 0));
        let jobs = c.rules_count.jobs;
        for _ in 0..10 {
            rules_counted(&mut c, &cat, &rule_set(3), now);
        }
        assert_eq!(c.rules_count.jobs, jobs, "unchanged frames reuse it");
        assert_eq!(rules_counted(&mut c, &cat, &rule_set(1), now).1.n, Some(3), "a rule change");
        let (view, count) = rules_counted(&mut c, &cat, &rule_set(9), now);
        assert_eq!((view.problems.len(), count), (1, super::Count::default()), "rules with a problem count nothing");
        cat.apply(Op::SetRating { id: PhotoId(2), rating: 4 }).unwrap();
        assert_eq!(rules_counted(&mut c, &cat, &rule_set(3), now).1.n, Some(2), "a catalog change");
        assert_eq!(c.rules_count.ui_thread_scans, 0);
        // the sidebar's problems
        cat.apply(Op::AddAlbum { album: lightcraft_catalog::Album::new(AlbumId(20), "Trip") }).unwrap();
        cat.apply(smart(21, serde_json::json!({"rules": [{"field": "album", "op": "is", "value": 20}]}))).unwrap();
        assert!(c.smart_album_problems(&cat).get(&AlbumId(21)).is_none_or(Vec::is_empty));
        for _ in 0..10 {
            c.smart_album_problems(&cat);
        }
        assert_eq!(c.smart_problem_scans, 1);
        cat.apply(Op::RemoveAlbum { id: AlbumId(20) }).unwrap();
        assert!(c.smart_album_problems(&cat).get(&AlbumId(21)).is_some_and(|p| !p.is_empty()), "its album is gone");
        assert_eq!(c.smart_problem_scans, 2);
    }

    const SLOW: std::time::Duration = std::time::Duration::from_millis(120);

    /// Counting every photo takes seconds in a large library: it runs on a worker, never on the UI thread, and
    /// while the catalog changes (an import commits a batch per frame) the count made before stays, marked as
    /// updating, until the worker is free to make the next.
    #[test]
    fn the_rules_count_is_made_on_a_worker_and_follows_a_catalog_that_changes_every_frame() {
        let mut cat = rated_library();
        let mut c = super::Caches::default();
        c.rules_count.slow = Some(SLOW);
        let ctx = egui::Context::default();
        let now = "2026-09-30T12:00:00";
        let rules = rule_set(3);
        let first = c.rules_view(&cat, 0, &rules, super::Editing::default(), now, &ctx).1;
        assert_eq!(first, super::Count { n: None, updating: true }, "a count that takes a while has none to show yet");
        assert_eq!((c.rules_count.jobs, c.rules_count.ui_thread_scans), (1, 0));
        assert_eq!(rules_counted(&mut c, &cat, &rules, now).1, super::Count { n: Some(1), updating: false });
        // a revision a frame: the last count stays, and nothing is counted on this thread
        let (jobs, began) = (c.rules_count.jobs, std::time::Instant::now());
        let mut marked = 0;
        for i in 0..40u64 {
            cat.apply(Op::SetRating { id: PhotoId(1 + i % 3), rating: if i % 2 == 0 { 5 } else { 4 } }).unwrap();
            let count = c.rules_view(&cat, 0, &rules, super::Editing::default(), now, &ctx).1;
            assert!(count.n.is_some(), "the count made before is shown while the next is made");
            marked += usize::from(count.updating);
            std::thread::sleep(SLOW / 10);
        }
        assert_eq!(marked, 40, "every frame says the count is out of date");
        assert_eq!(c.rules_count.ui_thread_scans, 0, "no frame counted the library");
        let most = began.elapsed().as_millis() / SLOW.as_millis() + 1;
        assert!((c.rules_count.jobs - jobs) as u128 <= most, "one count at a time: {} in {most} counts' time", c.rules_count.jobs - jobs);
        // the changes stop: the count reaches the right value
        let right = cat.count(&Filter { rule_set: Some(rules.clone()), ..Default::default() });
        assert_eq!(rules_counted(&mut c, &cat, &rules, now).1, super::Count { n: Some(right), updating: false });
    }

    /// An edit to the rules shows the new rules' count once it is made, never the old rules' meanwhile; going back
    /// to the rules before keeps their count.
    #[test]
    fn a_rule_edit_shows_its_own_count_not_the_one_before() {
        let cat = rated_library();
        let mut c = super::Caches::default();
        c.rules_count.slow = Some(SLOW);
        let ctx = egui::Context::default();
        let now = "2026-09-30T12:00:00";
        assert_eq!(rules_counted(&mut c, &cat, &rule_set(3), now).1.n, Some(1));
        let edited = c.rules_view(&cat, 0, &rule_set(1), super::Editing::default(), now, &ctx).1;
        assert_eq!(edited, super::Count { n: None, updating: true }, "not the 1 of the rules before");
        // back to the first rules while the edit is being counted: their count is as it was, and stays so when the
        // edit's count ends
        let back = c.rules_view(&cat, 0, &rule_set(3), super::Editing::default(), now, &ctx).1;
        assert_eq!(back, super::Count { n: Some(1), updating: false });
        std::thread::sleep(SLOW * 3);
        assert_eq!(c.rules_view(&cat, 0, &rule_set(3), super::Editing::default(), now, &ctx).1, super::Count { n: Some(1), updating: false });
        assert_eq!(c.rules_count.jobs, 2, "no count of them again");
        // edits typed faster than counts end: the last rules' count is the one that shows
        for v in [2, 3, 4, 5, 1] {
            c.rules_view(&cat, 0, &rule_set(v), super::Editing::default(), now, &ctx);
        }
        assert_eq!(rules_counted(&mut c, &cat, &rule_set(1), now).1, super::Count { n: Some(3), updating: false });
        assert_eq!(c.rules_count.ui_thread_scans, 0);
    }

    /// "In the last…" rules count back from the session clock on the worker too; a new minute is a count out of date
    /// like a change to the catalog (the count before stays, marked), not new rules.
    #[test]
    fn a_new_minute_marks_the_count_and_the_worker_counts_back_from_the_session_clock() {
        let mut cat = Catalog::default();
        for i in 0..3u64 {
            cat.apply(photo(i + 1, "2026-09-30T11:30:00", 1)).unwrap();
        }
        let mut c = super::Caches::default();
        c.rules_count.slow = Some(SLOW);
        let ctx = egui::Context::default();
        let last_hour: RuleSet =
            serde_json::from_value(serde_json::json!({"rules": [{"field": "captureDate", "op": "inLast", "value": {"n": 1, "unit": "hours"}}]}))
                .unwrap();
        // (the session's clock, not the machine's, which is long past these photos)
        let t0 = std::time::Instant::now();
        let mut shown = c.rules_view(&cat, 0, &last_hour, super::Editing::default(), "2026-09-30T12:00:00", &ctx).1;
        while shown.updating {
            assert!(t0.elapsed() < std::time::Duration::from_secs(30), "the count is done");
            std::thread::sleep(std::time::Duration::from_millis(1));
            shown = c.rules_view(&cat, 0, &last_hour, super::Editing::default(), "2026-09-30T12:00:00", &ctx).1;
        }
        assert_eq!(shown.n, Some(3), "counted back from the session clock");
        let later = c.rules_view(&cat, 0, &last_hour, super::Editing::default(), "2026-09-30T12:40:00", &ctx).1;
        assert_eq!(later, super::Count { n: Some(3), updating: true }, "the minute changed: the count before, marked");
        assert_eq!(rules_counted(&mut c, &cat, &last_hour, "2026-09-30T12:40:00").1.n, Some(0), "an hour and ten minutes on");
        lightcraft_catalog::rules::set_now(None);
    }

    /// A count of the same rules waits a while after one that took long, so a catalog that changes every frame
    /// doesn't keep a core counting.
    #[test]
    fn counts_of_the_same_rules_rest_between_them() {
        let mut cat = rated_library();
        let mut c = super::Caches::default();
        c.rules_count.slow = Some(SLOW);
        let ctx = egui::Context::default();
        let now = "2026-09-30T12:00:00";
        let rules = rule_set(3);
        assert_eq!(rules_counted(&mut c, &cat, &rules, now).1.n, Some(1));
        let jobs = c.rules_count.jobs;
        // (the count took SLOW: the next waits as long)
        cat.apply(Op::SetRating { id: PhotoId(2), rating: 4 }).unwrap();
        assert_eq!(c.rules_view(&cat, 0, &rules, super::Editing::default(), now, &ctx).1, super::Count { n: Some(1), updating: true });
        assert_eq!(c.rules_count.jobs, jobs, "resting");
        let t0 = std::time::Instant::now();
        loop {
            assert!(t0.elapsed() < std::time::Duration::from_secs(30), "the rest ends");
            std::thread::sleep(std::time::Duration::from_millis(5));
            assert_eq!(c.rules_view(&cat, 0, &rules, super::Editing::default(), now, &ctx).1, super::Count { n: Some(1), updating: true });
            if c.rules_count.jobs != jobs {
                break;
            }
        }
        assert_eq!(c.rules_count.jobs, jobs + 1, "rested, counting");
        assert_eq!(rules_counted(&mut c, &cat, &rules, now).1.n, Some(2));
    }

    /// A pass of `ctx` with nothing drawn: the dialog that asked for the count is no longer open.
    fn pass_without_the_dialog(ctx: &egui::Context) {
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
    }

    /// Headless settling waits for a recount that is still to start (the catalog changed after the last count, which
    /// rests before the next), not only for one that is running: a screenshot then never shows the stale count.
    #[test]
    fn a_recount_that_waits_keeps_the_headless_view_busy_until_the_count_is_current() {
        let mut cat = rated_library();
        let mut c = super::Caches::default();
        c.rules_count.slow = Some(SLOW);
        let ctx = egui::Context::default();
        let now = "2026-09-30T12:00:00";
        let rules = rule_set(3);
        let mut shown = c.rules_view(&cat, 0, &rules, super::Editing::default(), now, &ctx).1;
        let t0 = std::time::Instant::now();
        while shown.updating {
            assert!(t0.elapsed() < std::time::Duration::from_secs(30), "the count is done");
            std::thread::sleep(std::time::Duration::from_millis(1));
            shown = c.rules_view(&cat, 0, &rules, super::Editing::default(), now, &ctx).1;
        }
        assert!(!c.count_running(&ctx), "a current count is nothing to wait for");
        let jobs = c.rules_count.jobs;
        cat.apply(Op::SetRating { id: PhotoId(2), rating: 4 }).unwrap();
        assert_eq!(c.rules_view(&cat, 0, &rules, super::Editing::default(), now, &ctx).1, super::Count { n: Some(1), updating: true });
        assert_eq!(c.rules_count.jobs, jobs, "resting: no worker runs");
        assert!(c.count_running(&ctx), "the recount is still to come");
        // the dialog is closed (nothing asks for the count any more): nothing is waited for
        pass_without_the_dialog(&ctx);
        pass_without_the_dialog(&ctx);
        assert!(!c.count_running(&ctx), "a count nobody shows is not waited for");
        // open again: the recount is waited for, until it is made and shown
        c.rules_view(&cat, 0, &rules, super::Editing::default(), now, &ctx);
        assert!(c.count_running(&ctx));
        assert_eq!(rules_counted_in(&mut c, &cat, &rules, now, &ctx).1.n, Some(2));
        assert!(!c.count_running(&ctx), "current again");
    }

    /// [`rules_counted`] with the caller's `ctx`.
    fn rules_counted_in(c: &mut super::Caches, cat: &Catalog, rules: &RuleSet, now: &str, ctx: &egui::Context) -> Shown {
        let t0 = std::time::Instant::now();
        loop {
            let shown = c.rules_view(cat, 0, rules, super::Editing::default(), now, ctx);
            if !shown.1.updating {
                return shown;
            }
            assert!(t0.elapsed() < std::time::Duration::from_secs(30), "the count is done");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// Wait (at most half a minute each) until `n` workers held by a [`super::Hold`] have started.
    fn started(said: &std::sync::mpsc::Receiver<()>, n: usize) {
        for _ in 0..n {
            said.recv_timeout(std::time::Duration::from_secs(30)).expect("the held worker starts");
        }
    }

    /// Two counts of rules since changed fill the worker gate; a count of the latest rules that has to wait for
    /// them asks to be tried again soon, because the repaint a finishing worker asks for can come before its thread
    /// has ended (and nothing else need repaint).
    #[test]
    fn a_count_held_back_by_the_workers_let_go_asks_to_be_tried_again() {
        let cat = rated_library();
        let mut c = super::Caches::default();
        let (hold, said) = super::Hold::new();
        c.rules_count.hold = Some(hold.clone());
        let ctx = egui::Context::default();
        let delays = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        ctx.set_repaint_observer({
            let delays = delays.clone();
            move |info| delays.lock().unwrap().push(info.delay)
        });
        let now = "2026-09-30T12:00:00";
        for v in [3, 1] {
            assert_eq!(c.rules_view(&cat, 0, &rule_set(v), super::Editing::default(), now, &ctx).1, super::Count { n: None, updating: true });
        }
        assert_eq!(c.rules_count.jobs, 2, "both counts run (the second's rules have since changed)");
        started(&said, 2);
        delays.lock().unwrap().clear();
        // the third rules: the gate holds (both before are still counting), and it will not open by itself
        assert_eq!(c.rules_view(&cat, 0, &rule_set(2), super::Editing::default(), now, &ctx).1, super::Count { n: None, updating: true });
        assert_eq!(c.rules_count.jobs, 2, "held back");
        assert!(delays.lock().unwrap().iter().any(|d| !d.is_zero()), "a later try is asked for: {:?}", delays.lock().unwrap());
        assert!(c.count_running(&ctx), "headless settling waits for it");
        // (once they end the held count is made)
        hold.release();
        assert_eq!(rules_counted_in(&mut c, &cat, &rule_set(2), now, &ctx).1.n, Some(1));
    }

    /// Headless settling waits for a count only while a dialog still asks for it: once the dialog is closed, a count
    /// still running on the worker is not waited for (it still holds its place at the worker gate).
    #[test]
    fn a_running_count_whose_dialog_closed_is_not_waited_for() {
        let cat = rated_library();
        let mut c = super::Caches::default();
        let (hold, said) = super::Hold::new();
        c.rules_count.hold = Some(hold.clone());
        let ctx = egui::Context::default();
        let now = "2026-09-30T12:00:00";
        assert_eq!(c.rules_view(&cat, 0, &rule_set(3), super::Editing::default(), now, &ctx).1, super::Count { n: None, updating: true });
        started(&said, 1);
        assert!(c.count_running(&ctx), "the open dialog's count is waited for");
        pass_without_the_dialog(&ctx);
        pass_without_the_dialog(&ctx);
        assert!(c.rules_count.job.as_ref().is_some_and(|job| !job.worker.is_finished()), "its worker still counts");
        assert!(!c.count_running(&ctx), "a count nobody shows is not waited for");
        // open again: waited for until it is shown
        c.rules_view(&cat, 0, &rule_set(3), super::Editing::default(), now, &ctx);
        assert!(c.count_running(&ctx));
        hold.release();
        assert_eq!(rules_counted_in(&mut c, &cat, &rule_set(3), now, &ctx).1.n, Some(1));
        assert!(!c.count_running(&ctx), "current");
    }

    /// Going back to rules counted before keeps their count, even when the count of the edit in between has ended
    /// before the frame that goes back: a count of rules no longer asked for is let go, not shown in their place.
    #[test]
    fn a_finished_count_of_rules_left_behind_does_not_replace_the_count_shown() {
        let cat = rated_library();
        let mut c = super::Caches::default();
        let ctx = egui::Context::default();
        let now = "2026-09-30T12:00:00";
        assert_eq!(rules_counted(&mut c, &cat, &rule_set(3), now).1.n, Some(1));
        let (hold, said) = super::Hold::new();
        c.rules_count.hold = Some(hold.clone());
        assert_eq!(c.rules_view(&cat, 0, &rule_set(1), super::Editing::default(), now, &ctx).1, super::Count { n: None, updating: true });
        started(&said, 1);
        let jobs = c.rules_count.jobs;
        // the edit's count ends before any frame takes it
        hold.release();
        let t0 = std::time::Instant::now();
        while !c.rules_count.job.as_ref().is_some_and(|job| job.worker.is_finished()) {
            assert!(t0.elapsed() < std::time::Duration::from_secs(30), "the edit's count ends");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(c.rules_view(&cat, 0, &rule_set(3), super::Editing::default(), now, &ctx).1, super::Count { n: Some(1), updating: false });
        assert_eq!(c.rules_count.jobs, jobs, "the rules gone back to are not counted again");
    }

    /// A count that failed after counting a while rests before the next count of the same rules, as one that
    /// succeeded does: a count that keeps failing while an import changes the catalog every frame doesn't keep a
    /// core counting.
    #[test]
    fn a_count_that_failed_rests_before_the_next_count_of_the_same_rules() {
        let mut cat = rated_library();
        let mut c = super::Caches::default();
        // (long enough that the frames below come well within the rest it earns)
        (c.rules_count.slow, c.rules_count.fails) = (Some(SLOW * 4), true);
        let ctx = egui::Context::default();
        let now = "2026-09-30T12:00:00";
        let rules = rule_set(3);
        let t0 = std::time::Instant::now();
        while c.rules_view(&cat, 0, &rules, super::Editing::default(), now, &ctx).1.updating {
            assert!(t0.elapsed() < std::time::Duration::from_secs(30), "the failure is taken");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(c.rules_count.jobs, 1);
        cat.apply(Op::SetRating { id: PhotoId(2), rating: 4 }).unwrap();
        assert_eq!(c.rules_view(&cat, 0, &rules, super::Editing::default(), now, &ctx).1, super::Count { n: None, updating: true });
        assert_eq!(c.rules_count.jobs, 1, "resting");
        assert!(c.count_running(&ctx), "the count to come is waited for");
        let t0 = std::time::Instant::now();
        while c.rules_count.jobs == 1 {
            assert!(t0.elapsed() < std::time::Duration::from_secs(30), "the rest ends");
            std::thread::sleep(std::time::Duration::from_millis(5));
            c.rules_view(&cat, 0, &rules, super::Editing::default(), now, &ctx);
        }
        assert_eq!(c.rules_count.jobs, 2, "rested, tried again for the changed catalog");
    }

    /// A count that fails at once is the failed state on the first frame, not "counting…" until some other repaint:
    /// it ended on the worker before the frame stopped waiting for it, or where no thread can be had it ended
    /// on the spot.
    #[test]
    fn a_count_that_fails_at_once_shows_the_failed_state_on_the_first_frame() {
        let cat = rated_library();
        let ctx = egui::Context::default();
        let now = "2026-09-30T12:00:00";
        // no thread: counted here, and it fails
        let mut c = super::Caches::default();
        (c.rules_count.no_thread, c.rules_count.fails) = (true, true);
        assert_eq!(c.rules_view(&cat, 0, &rule_set(3), super::Editing::default(), now, &ctx).1, super::Count::default());
        assert_eq!(c.rules_count.ui_thread_scans, 1);
        assert_eq!(c.rules_view(&cat, 0, &rule_set(3), super::Editing::default(), now, &ctx).1, super::Count::default(), "and stays so");
        assert_eq!(c.rules_count.ui_thread_scans, 1, "not tried again for this catalog");
        // a worker that fails within the wait (a few photos, no delay: it ends in microseconds)
        let mut c = super::Caches::default();
        c.rules_count.fails = true;
        let first = c.rules_view(&cat, 0, &rule_set(3), super::Editing::default(), now, &ctx).1;
        if c.rules_count.failed.is_some() {
            assert_eq!(first, super::Count::default());
        } else {
            // (a machine so busy that the worker missed the wait: the count was still pending)
            assert_eq!(first, super::Count { n: None, updating: true });
        }
        assert_eq!(c.rules_count.jobs, 1);
        let t0 = std::time::Instant::now();
        while c.rules_view(&cat, 0, &rule_set(3), super::Editing::default(), now, &ctx).1.updating {
            assert!(t0.elapsed() < std::time::Duration::from_secs(30), "the failure is taken");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(c.rules_count.jobs, 1, "not tried again for this catalog");
        // a count that is only slow is still pending on the first frame
        let mut c = super::Caches::default();
        c.rules_count.slow = Some(SLOW);
        assert_eq!(c.rules_view(&cat, 0, &rule_set(3), super::Editing::default(), now, &ctx).1, super::Count { n: None, updating: true });
    }

    /// Create Smart Album's count is made the same way.
    #[test]
    fn the_new_smart_album_count_is_made_on_a_worker_too() {
        let mut cat = rated_library();
        let mut c = super::Caches::default();
        c.new_smart_album_count.slow = Some(SLOW);
        let ctx = egui::Context::default();
        let now = "2026-09-30T12:00:00";
        let filter = Filter { rule_set: Some(rule_set(3)), ..Default::default() };
        let t0 = std::time::Instant::now();
        let mut count = c.smart_album_count(&cat, 0, &filter, now, &ctx);
        assert_eq!(count.n, None);
        while count.updating {
            assert!(t0.elapsed() < std::time::Duration::from_secs(30), "the count is done");
            std::thread::sleep(std::time::Duration::from_millis(1));
            count = c.smart_album_count(&cat, 0, &filter, now, &ctx);
        }
        assert_eq!(count.n, Some(1));
        cat.apply(Op::SetRating { id: PhotoId(2), rating: 4 }).unwrap();
        std::thread::sleep(SLOW * 2);
        assert_eq!(c.smart_album_count(&cat, 0, &filter, now, &ctx), super::Count { n: Some(1), updating: true }, "the count before, marked");
        assert_eq!(c.new_smart_album_count.ui_thread_scans, 0);
    }

    /// Without "in the last…" rules the clock never causes a rescan.
    #[test]
    fn absolute_rules_ignore_the_clock() {
        let mut cat = Catalog::default();
        let mut c = super::Caches::default();
        cat.apply(photo(1, "2026-09-30T11:59:30", 5)).unwrap();
        cat.apply(smart(10, serde_json::json!({"rules": [{"field": "rating", "op": "gte", "value": 3}]}))).unwrap();
        counted(&mut c, &cat, "2026-09-30T12:00:00");
        counted(&mut c, &cat, "2027-01-01T00:00:00");
        assert_eq!(c.album_count_scans, 1);
    }

    #[test]
    fn album_counts_follow_the_clock_after_switching_libraries_at_the_same_revision() {
        let mut first = Catalog::default();
        let mut second = Catalog::default();
        for cat in [&mut first, &mut second] {
            cat.apply(photo(1, "2026-09-30T11:59:30", 5)).unwrap();
        }
        first.apply(smart(10, serde_json::json!({"rules": [{"field": "rating", "op": "gte", "value": 3}]}))).unwrap();
        second
            .apply(smart(10, serde_json::json!({"rules": [{"field": "captureDate", "op": "inLast", "value": {"n": 1, "unit": "hours"}}]})))
            .unwrap();
        assert_eq!(first.revision, second.revision);

        let mut c = super::Caches::default();
        let now = "2026-09-30T12:00:00";
        assert_eq!(counted_in(&mut c, &first, 1, now)[&AlbumId(10)], 1);
        assert_eq!(counted_in(&mut c, &second, 2, now)[&AlbumId(10)], 1);
        assert_eq!(counted_in(&mut c, &second, 2, "2026-09-30T13:00:10")[&AlbumId(10)], 0);
        lightcraft_catalog::rules::set_now(None);
    }

    /// Counting every photo again (an album's rules changed, an edit to many photos) takes seconds in a large
    /// library: it runs off the UI thread, and the sidebar keeps the counts it showed until the new ones are ready.
    #[test]
    fn a_count_of_every_photo_runs_in_the_background_and_the_counts_shown_stay_meanwhile() {
        let mut cat = Catalog::default();
        let mut c = super::Caches::default();
        for i in 0..3u64 {
            cat.apply(photo(i + 1, "2026-09-30T11:00:00", if i == 0 { 5 } else { 1 })).unwrap();
        }
        cat.apply(smart(10, serde_json::json!({"rules": [{"field": "rating", "op": "gte", "value": 3}]}))).unwrap();
        let now = "2026-09-30T12:00:00";
        assert_eq!(counted(&mut c, &cat, now)[&AlbumId(10)], 1);
        // new rules: every photo is asked again
        let rs: RuleSet = serde_json::from_value(serde_json::json!({"rules": [{"field": "rating", "op": "gte", "value": 1}]})).unwrap();
        cat.apply(Op::SetAlbumRules { id: AlbumId(10), rules: Box::new(Filter { rule_set: Some(rs), ..Default::default() }) }).unwrap();
        let ctx = egui::Context::default();
        assert_eq!(c.album_counts(&cat, 0, now, &ctx)[&AlbumId(10)], 1, "the frame after the change shows the counts it had");
        assert!(c.album_recount.is_some(), "and every photo is counted elsewhere");
        // done counting is said whether or not a frame has taken the count yet (a folded Albums section takes none)
        let t0 = std::time::Instant::now();
        while c.album_recount_running() {
            assert!(t0.elapsed() < std::time::Duration::from_secs(30), "the count ends");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        // a photo rated meanwhile: followed from what the count finds
        cat.apply(Op::SetRating { id: PhotoId(3), rating: 0 }).unwrap();
        assert_eq!(counted(&mut c, &cat, now)[&AlbumId(10)], 2, "three photos rated at least 1, then one not");
        assert_eq!(c.album_count_scans, 2, "counted whole once for the new rules; the rating was followed");
        // the first time there is nothing to show yet: no count, rather than a wrong one
        let mut fresh = super::Caches::default();
        assert!(fresh.album_counts(&cat, 0, now, &ctx).get(&AlbumId(10)).is_none());
        assert_eq!(counted(&mut fresh, &cat, now)[&AlbumId(10)], 2);
    }

    /// Album ids start again in every library: once another library is open, the albums of the one before never
    /// lend it their counts, nor does a count of that library still running when it closed.
    #[test]
    fn another_library_never_shows_the_counts_of_the_one_before() {
        let library = |rated: &[u8]| {
            let mut cat = Catalog::default();
            for (i, r) in rated.iter().enumerate() {
                cat.apply(photo(i as u64 + 1, "2026-09-30T11:00:00", *r)).unwrap();
            }
            cat.apply(smart(10, serde_json::json!({"rules": [{"field": "rating", "op": "gte", "value": 3}]}))).unwrap();
            cat
        };
        let (mut first, second) = (library(&[5, 1, 1]), library(&[5, 5, 1]));
        let (mut c, ctx, now) = (super::Caches::default(), egui::Context::default(), "2026-09-30T12:00:00");
        assert_eq!(counted_in(&mut c, &first, 1, now)[&AlbumId(10)], 1);
        assert!(c.album_counts(&second, 2, now, &ctx).get(&AlbumId(10)).is_none(), "nothing until its own are counted");
        assert_eq!(counted_in(&mut c, &second, 2, now)[&AlbumId(10)], 2);
        // a count of the first library under way when the second opens is let go
        let mut c = super::Caches::default();
        assert_eq!(counted_in(&mut c, &first, 1, now)[&AlbumId(10)], 1);
        let rs: RuleSet = serde_json::from_value(serde_json::json!({"rules": [{"field": "rating", "op": "gte", "value": 1}]})).unwrap();
        first.apply(Op::SetAlbumRules { id: AlbumId(10), rules: Box::new(Filter { rule_set: Some(rs), ..Default::default() }) }).unwrap();
        assert_eq!(c.album_counts(&first, 1, now, &ctx)[&AlbumId(10)], 1);
        assert!(c.album_recount.is_some(), "the first library is being counted");
        assert_eq!(counted_in(&mut c, &second, 2, now)[&AlbumId(10)], 2, "the second library's own count");
    }

    /// A library's catalog starts again at revision 0 when it is opened: the count a dialog made in one library never
    /// answers for the same rules in another, though the revision and the minute are the same. (Rule dialog and
    /// Create Smart Album both.)
    #[test]
    fn a_dialog_count_of_one_library_never_answers_for_another() {
        let library = |rated: &[u8]| {
            let mut cat = Catalog::default();
            for (i, r) in rated.iter().enumerate() {
                cat.apply(photo(i as u64 + 1, "2026-09-30T11:00:00", *r)).unwrap();
            }
            cat
        };
        let (first, second) = (library(&[5, 1, 1]), library(&[5, 5, 1]));
        assert_eq!(first.revision, second.revision, "(as with two libraries just opened)");
        let (mut c, ctx, now) = (super::Caches::default(), egui::Context::default(), "2026-09-30T12:00:00");
        let rules = rule_set(3);
        let filter = Filter { rule_set: Some(rules.clone()), ..Default::default() };
        for (cat, generation, right) in [(&first, 1, 1), (&second, 2, 2)] {
            let t0 = std::time::Instant::now();
            loop {
                let in_dialog = c.rules_view(cat, generation, &rules, super::Editing::default(), now, &ctx).1;
                let in_create = c.smart_album_count(cat, generation, &filter, now, &ctx);
                if generation == 2 {
                    assert_ne!(in_dialog.n, Some(1), "the first library's count, in the rule dialog");
                    assert_ne!(in_create.n, Some(1), "the first library's count, in Create Smart Album");
                }
                if !in_dialog.updating && !in_create.updating {
                    assert_eq!((in_dialog.n, in_create.n), (Some(right), Some(right)));
                    break;
                }
                assert!(t0.elapsed() < std::time::Duration::from_secs(30), "the count is done");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }
}
