//! How far a start got (issue #260): each startup stage is written to the log and to a small
//! marker in the settings folder (`startup/<process id>-<random>.marker`), and the marker is removed once
//! startup has finished. A marker left behind is a start that died or was ended while it was still
//! starting: the next launch reports it in the log, with the stage it stopped at, and removes it.
//! A watchdog thread logs the current stage when startup takes unusually long.
//!
//! - **Not the window marker.** `window-init.marker` (`window_gpu`) means "this renderer failed"
//!   and makes the next start try another one; a start that stops later (opening the library,
//!   the first frame) must not change the renderer, so it has a marker of its own. The window
//!   renderer is one of its stages, so the log reads as one sequence.
//! - **Several copies at once:** one marker per process, each held under an OS lock while that
//!   copy runs. A copy that finds another's marker locked leaves it alone (a start in flight); a
//!   crash or kill releases the lock, so the marker is then a start that did not finish. A marker
//!   is created under a name the scan ignores (`.new`), locked, and only then renamed to
//!   `.marker`, so another copy's scan never sees it unlocked; the random part of the name keeps
//!   two computers that share a settings folder apart when their process ids match, and creating
//!   it never opens, let alone empties, an existing file.
//! - **File systems without locks** (some network shares): a running copy's marker can't be told
//!   from a dead one's there, so another copy's launch opens it, reports it as a start that did
//!   not finish and removes it; that copy then keeps its stages in the log only. Creating markers
//!   still never touches another copy's.
//! - **Finished** once the photo view has been drawn with part of it on screen and its own
//!   pictures are in (a frame that draws no view, such as the first one, which waits for its
//!   fonts, has asked for nothing, and that is not needing nothing; a window hidden after that
//!   still finishes when the pictures arrive), or once the user presses a key or button, types or
//!   scrolls (the pointer only moving over the window does not count). Also by a quit, a closed
//!   window or a relaunch during startup: those are ends LightCraft controls and reports itself,
//!   not a start that died.
//! - **Slow is not a failure:** the watchdog only writes to the log; it never stops anything. It
//!   counts time the process was running, so a computer that slept or a debugger that paused the
//!   process does not count as a slow start.
//! - **Best effort:** no settings folder (`--memory`, `LIGHTCRAFT_NO_PREFS`) or one that can't be
//!   written: the stages still go to the log, without a marker. The marker holds the version,
//!   process id, stage and time since launch; never a path or a library name.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// A start in progress, in order. Each names what startup is doing from that point on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    Settings,
    WindowRenderer,
    OpeningLibrary,
    SettingUpWindow,
    FirstFrame,
    /// The window draws frames, but none of them has drawn the photo view with part of it on
    /// screen yet (the first frame waits for its fonts; a modal shield pass draws no view), so it
    /// has asked for nothing. Reached quietly: see [`Journal::reach_quietly`].
    DrawingView,
    RestoringView,
}

impl Stage {
    const ALL: [Self; 7] =
        [Self::Settings, Self::WindowRenderer, Self::OpeningLibrary, Self::SettingUpWindow, Self::FirstFrame, Self::DrawingView, Self::RestoringView];

    /// The word in the marker: stable across versions, so an older or newer copy reads it.
    fn key(self) -> &'static str {
        match self {
            Self::Settings => "settings",
            Self::WindowRenderer => "window-renderer",
            Self::OpeningLibrary => "library",
            Self::SettingUpWindow => "setup",
            Self::FirstFrame => "first-frame",
            Self::DrawingView => "photo-view",
            Self::RestoringView => "last-view",
        }
    }

    fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.key() == key)
    }

    /// For the log: "stopped while …".
    pub fn describe(self) -> &'static str {
        match self {
            Self::Settings => "reading the settings",
            Self::WindowRenderer => "starting the window's renderer",
            Self::OpeningLibrary => "opening the library",
            Self::SettingUpWindow => "setting up the window",
            Self::FirstFrame => "drawing the first frame",
            Self::DrawingView => "waiting to draw the photo view",
            Self::RestoringView => "restoring the last view",
        }
    }
}

const MAGIC: &str = "lightcraft-startup 1";
/// The start of [`MAGIC`] every version of the marker keeps.
const MAGIC_WORD: &str = "lightcraft-startup ";
/// A marker is a few short lines; anything longer is not one of ours.
const MAX_MARKER_BYTES: u64 = 1024;
/// Leftover markers looked at per launch (each is one process that died while starting).
const MAX_LEFTOVERS: usize = 16;
/// A `.new` file older than this is one a copy made and died before renaming (a copy renames it
/// within moments of creating it).
const STALE_NEW: Duration = Duration::from_secs(60);

/// The marker's text for `stage`, reached `after` the launch.
fn marker_text(version: &str, pid: u32, stage: Stage, after: Duration) -> String {
    format!("{MAGIC}\nversion {version}\npid {pid}\nstage {}\nafter_ms {}\n", stage.key(), after.as_millis())
}

/// A start that did not finish, as its marker tells it.
#[derive(Debug, PartialEq, Eq)]
pub struct Leftover {
    version: Option<String>,
    /// `Err`: a stage this version doesn't know (a newer copy's), kept as text for the log.
    stage: Result<Stage, String>,
    after: Option<Duration>,
}

impl Leftover {
    /// Read a marker. `None`: empty (a start that finished, or one being cleared) or not ours.
    fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        if lines.next()? != MAGIC {
            return None;
        }
        let (mut version, mut stage, mut after) = (None, None, None);
        for line in lines {
            let Some((key, value)) = line.split_once(' ') else { continue };
            match key {
                "version" => version = Some(clean(value)),
                "stage" => stage = Some(Stage::parse(value).ok_or_else(|| clean(value))),
                "after_ms" => after = value.trim().parse::<u64>().ok().map(Duration::from_millis),
                _ => {}
            }
        }
        Some(Self { version, stage: stage?, after })
    }

    /// The log line for the next launch.
    pub fn message(&self) -> String {
        let version = self.version.as_deref().map(|v| format!(" ({v})")).unwrap_or_default();
        let stage = match &self.stage {
            Ok(stage) => stage.describe().to_owned(),
            Err(key) => format!("at a stage this version doesn't know ({key})"),
        };
        let after = self.after.map(|a| format!(", {:.1} s after it was launched", a.as_secs_f64())).unwrap_or_default();
        format!("startup: an earlier start of LightCraft{version} did not finish: it stopped while {stage}{after}")
    }
}

/// Text from a marker, for the log: short, printable, one line.
fn clean(value: &str) -> String {
    value.chars().filter(|c| c.is_ascii_graphic()).take(40).collect()
}

/// Time since the launch. Injected, so tests drive it by hand.
pub type Clock = Box<dyn Fn() -> Duration + Send + Sync>;

/// The stages of this start, shared by `main`, the window and the watchdog.
pub struct Journal {
    state: Mutex<State>,
    /// This copy's marker, its lock held; `None`: no marker (no folder, it can't be written, or
    /// startup finished). Its own lock, so no file is written under `state`'s.
    marker: Mutex<Option<Marker>>,
    wake: Condvar,
    /// `state.finished`, readable without its lock: the window asks every frame.
    done: AtomicBool,
    clock: Clock,
    version: String,
}

struct State {
    stage: Option<Stage>,
    finished: bool,
}

struct Marker {
    file: File,
    path: PathBuf,
    /// The stage last written: a stage written late by another thread never rewinds it.
    written: Option<Stage>,
}

impl Journal {
    /// Start the journal: report and remove what earlier starts left behind in `dir` (a settings
    /// folder; `None` writes nothing), then create this copy's marker.
    pub fn begin(dir: Option<PathBuf>, version: &str, clock: Clock) -> Self {
        let mut marker = None;
        if let Some(dir) = dir.map(|d| d.join("startup")) {
            for leftover in take_leftovers(&dir) {
                log::warn!("{}", leftover.message());
            }
            marker = create_marker(&dir)
                .map(|(file, path)| Marker { file, path, written: None })
                .map_err(|e| log::warn!("startup: no stage marker in the settings folder ({e}); stages go to the log only"))
                .ok();
        }
        Self {
            state: Mutex::new(State { stage: None, finished: false }),
            marker: Mutex::new(marker),
            wake: Condvar::new(),
            done: AtomicBool::new(false),
            clock,
            version: version.to_owned(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn marker(&self) -> MutexGuard<'_, Option<Marker>> {
        self.marker.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Startup has reached `stage`: log it and write it to the marker. A stage reached again, an
    /// earlier one, or any after the start finished changes nothing.
    pub fn reach(&self, stage: Stage) {
        if self.enter(stage) {
            let after = (self.clock)();
            log::info!("startup: {} ({} ms after launch)", stage.describe(), after.as_millis());
            self.write_marker(stage, after);
        }
    }

    /// Startup has reached `stage`, a wait every healthy start passes through for a frame or two:
    /// the watchdog's line and the marker name it only once that line is due, so a quick start
    /// logs and writes nothing for it.
    pub fn reach_quietly(&self, stage: Stage) {
        if self.enter(stage) {
            log::debug!("startup: {}", stage.describe());
        }
    }

    /// Move the record forward to `stage`; `false`: reached already, an earlier stage, or over.
    fn enter(&self, stage: Stage) -> bool {
        let mut state = self.state();
        if state.finished || state.stage.is_some_and(|s| s >= stage) {
            return false;
        }
        state.stage = Some(stage);
        true
    }

    /// Write `stage` to the marker unless it holds that stage or a later one already.
    fn write_marker(&self, stage: Stage, after: Duration) {
        let mut marker = self.marker();
        // (gone: startup finished meanwhile; written further: a later stage got here first)
        let Some(m) = marker.as_mut().filter(|m| m.written.is_none_or(|w| w < stage)) else { return };
        m.written = Some(stage);
        let text = marker_text(&self.version, std::process::id(), stage, after);
        // no sync: the page cache outlives a process that dies; only the OS going down loses it
        if let Err(e) = m.file.set_len(0).and_then(|()| m.file.rewind()).and_then(|()| m.file.write_all(text.as_bytes())) {
            log::warn!("startup: could not write the stage marker: {e}");
        }
    }

    /// The stage startup is at, `None` once it finished (or before the first stage).
    #[cfg(test)]
    pub fn current(&self) -> Option<Stage> {
        let state = self.state();
        if state.finished { None } else { state.stage }
    }

    /// Startup is over; no lock, so it costs nothing on the frames after it.
    pub fn finished(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    /// Startup is over (`how`: "finished", or how it ended early): log it, remove the marker, stop
    /// the watchdog. Later calls do nothing.
    pub fn finish(&self, how: &str) {
        let after = (self.clock)();
        {
            let mut state = self.state();
            if state.finished {
                return;
            }
            state.finished = true;
            self.done.store(true, Ordering::Release);
            // under the lock: the watchdog's line for this start comes before this one or not at all
            log::info!("startup: {how} ({} ms after launch)", after.as_millis());
        }
        self.wake.notify_all();
        let marker = self.marker().take();
        if let Some(Marker { file, path, .. }) = marker {
            // emptied through the locked handle first: a copy that looks between the unlock and
            // the removal finds an empty marker, not a start that died
            let _ = file.set_len(0);
            drop(file);
            if let Err(e) = std::fs::remove_file(&path)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                log::warn!("startup: could not remove the stage marker: {e}");
            }
        }
    }

    /// Log the stage at the [`Watchdog`]'s marks while startup runs; the thread ends when startup
    /// finishes or after the last mark. A thread that can't start is logged, nothing more.
    pub fn watch(self: &Arc<Self>) {
        let journal = self.clone();
        let spawned = std::thread::Builder::new().name("lc-startup-watch".into()).spawn(move || {
            let mut watchdog = Watchdog::new((journal.clock)());
            loop {
                {
                    let state = journal.state();
                    if state.finished {
                        return;
                    }
                    if journal.wake.wait_timeout(state, Watchdog::TICK).unwrap_or_else(PoisonError::into_inner).0.finished {
                        return;
                    }
                }
                match watchdog.observe((journal.clock)()) {
                    Check::Quiet => {}
                    Check::Report(slow) => {
                        if !journal.report(&slow) {
                            return;
                        }
                    }
                    Check::Done => return,
                }
            }
        });
        if let Err(e) = spawned {
            log::warn!("startup: no watchdog ({e})");
        }
    }

    /// The watchdog's line for `slow`, and the stage written to the marker (a stage reached
    /// quietly is written once it has lasted). `false`, with nothing logged: startup is over. The
    /// check and the line are under the state lock, which [`Self::finish`] logs its end under too,
    /// so a "still …" line never follows the end.
    fn report(&self, slow: &SlowStart) -> bool {
        let stage = {
            let state = self.state();
            if state.finished {
                return false;
            }
            log::warn!("{}", slow.with_stage(state.stage));
            state.stage
        };
        if let Some(stage) = stage {
            self.write_marker(stage, (self.clock)());
        }
        true
    }
}

/// When a start counts as taking unusually long, counting only time the process ran.
pub struct Watchdog {
    last: Duration,
    running: Duration,
    paused: Duration,
    next_mark: usize,
}

/// What a [`Watchdog`] tick found.
#[derive(Debug, PartialEq)]
pub enum Check {
    Quiet,
    Report(SlowStart),
    /// Past the last mark: nothing more to say.
    Done,
}

/// A start past one of the watchdog's marks.
#[derive(Debug, PartialEq)]
pub struct SlowStart {
    running: Duration,
    paused: Duration,
}

impl SlowStart {
    fn with_stage(&self, stage: Option<Stage>) -> String {
        let stage_text = stage.map_or("before its first stage", Stage::describe);
        let paused = if self.paused >= Duration::from_secs(1) {
            format!(" (not counting {:.0} s when the process was paused or the computer slept)", self.paused.as_secs_f64())
        } else {
            String::new()
        };
        let why = match stage {
            // the view has asked for nothing yet: a window that is hidden or never shown draws none
            Some(Stage::DrawingView) => "the photo view has not been drawn on screen yet (a window that is hidden or has not been shown draws none)",
            // the view is up: a first grid of photos with no thumbnails yet fills cell by cell,
            // which is slow, not stuck
            Some(Stage::RestoringView) => {
                "the photo view is up and its pictures are still being made; a grid of photos with no thumbnails yet fills slowly from a slow disk or network library"
            }
            _ => "a slow disk or network library can take this long",
        };
        format!("startup: still {stage_text} after {:.0} s{paused}; {why}", self.running.as_secs_f64())
    }
}

impl Watchdog {
    /// How often the thread looks.
    const TICK: Duration = Duration::from_secs(1);
    /// A gap longer than this between two looks is the process not running (sleep, a debugger,
    /// a stopped process), counted as one tick.
    const MAX_GAP: Duration = Duration::from_secs(3);
    /// Running time at which a start still going is logged.
    const MARKS: [Duration; 3] = [Duration::from_secs(10), Duration::from_secs(30), Duration::from_secs(120)];

    pub fn new(now: Duration) -> Self {
        Self { last: now, running: Duration::ZERO, paused: Duration::ZERO, next_mark: 0 }
    }

    /// A look at `now` (time since launch, from the same clock as [`Self::new`]).
    pub fn observe(&mut self, now: Duration) -> Check {
        let gap = now.saturating_sub(self.last);
        self.last = self.last.max(now);
        if gap > Self::MAX_GAP {
            self.running = self.running.saturating_add(Self::TICK);
            self.paused = self.paused.saturating_add(gap.saturating_sub(Self::TICK));
        } else {
            self.running = self.running.saturating_add(gap);
        }
        let Some(mark) = Self::MARKS.get(self.next_mark) else { return Check::Done };
        if self.running < *mark {
            return Check::Quiet;
        }
        // (a long stretch counts once, at the last mark it passed)
        while Self::MARKS.get(self.next_mark).is_some_and(|m| self.running >= *m) {
            self.next_mark += 1;
        }
        Check::Report(SlowStart { running: self.running, paused: self.paused })
    }
}

/// Markers in `dir` that no running copy holds: read, then removed. Locked ones are starts in
/// flight and stay. Empty ones (a start that finished as this looked) are removed unreported.
fn take_leftovers(dir: &Path) -> Vec<Leftover> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("startup: could not look for earlier starts' markers: {e}");
            }
            return Vec::new();
        }
    };
    let mut found = Vec::new();
    // only the journal's own files count toward the limit: other files, however many come first,
    // never hide a marker from every launch
    let mut looked_at = 0;
    for entry in entries.flatten() {
        if found.len() >= MAX_LEFTOVERS || looked_at >= MAX_LEFTOVERS * 4 {
            break;
        }
        let path = entry.path();
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        if is_journal_file(&path, "new") || is_journal_file(&path, "marker") {
            looked_at += 1;
        }
        if is_journal_file(&path, "new") {
            remove_stale_new(&path);
            continue;
        }
        if !is_journal_file(&path, "marker") {
            continue;
        }
        let Ok(mut file) = OpenOptions::new().read(true).write(true).open(&path) else { continue };
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => continue,
            // a file system without locks: can't tell a live start from a dead one; read it
            Err(TryLockError::Error(e)) => log::info!("startup: can't lock a stage marker ({e})"),
        }
        let mut bytes = Vec::new();
        // through the locked handle: on Windows a lock refuses reads through any other. A file
        // that can't be read can't be told from someone else's: left alone
        if (&mut file).take(MAX_MARKER_BYTES + 1).read_to_end(&mut bytes).is_err() {
            continue;
        }
        // a name like ours but bytes that aren't a marker (too long, or another program's): not
        // ours to empty; a marker any version wrote starts with the journal's word
        let empty = bytes.is_empty();
        if !empty && (bytes.len() as u64 > MAX_MARKER_BYTES || !bytes.starts_with(MAGIC_WORD.as_bytes())) {
            continue;
        }
        // (a marker is plain text)
        let Ok(text) = std::str::from_utf8(&bytes) else { continue };
        if let Some(leftover) = Leftover::parse(text) {
            found.push(leftover);
        }
        // emptied first: another copy that opened it meanwhile then reads nothing to report
        let _ = file.set_len(0);
        drop(file);
        let _ = std::fs::remove_file(&path);
    }
    found
}

/// A file this journal names: `<process id>-<16 hex digits>.<extension>` (see [`create_marker`]).
/// Anything else in the folder, whatever its extension, was put there by someone else and stays.
fn is_journal_file(path: &Path, extension: &str) -> bool {
    if path.extension().is_none_or(|e| e != extension) {
        return false;
    }
    let Some((pid, key)) = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.split_once('-')) else { return false };
    !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()) && key.len() == 16 && key.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A `.new` file a copy died with before renaming it: removed once it is old and nobody holds it.
fn remove_stale_new(path: &Path) {
    let old = std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > STALE_NEW);
    if !old {
        return;
    }
    let Ok(file) = OpenOptions::new().read(true).write(true).open(path) else { return };
    if let Err(TryLockError::WouldBlock) = file.try_lock() {
        return;
    }
    drop(file);
    let _ = std::fs::remove_file(path);
}

/// This copy's marker, locked while it runs. Created empty: a stage fills it.
///
/// Made as `<name>.new`, which the scan of a copy launching at the same moment skips, locked, and
/// only then renamed to `<name>.marker`: a scan sees it locked or not at all. The name is new
/// (process id plus a random part, created only if it doesn't exist), so making it never opens
/// or empties another copy's marker, even one from another computer sharing the folder.
fn create_marker(dir: &Path) -> std::io::Result<(File, PathBuf)> {
    use std::hash::{BuildHasher, Hasher};
    std::fs::create_dir_all(dir)?;
    // a random key per call (std seeds it from the OS), plus the time for platforms that don't
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    let name = format!("{}-{:016x}", std::process::id(), hasher.finish());
    let staging = dir.join(format!("{name}.new"));
    let path = dir.join(format!("{name}.marker"));
    let file = OpenOptions::new().read(true).write(true).create_new(true).open(&staging)?;
    let made = (|| {
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(std::io::Error::other("the new stage marker is locked by another process")),
            Err(TryLockError::Error(e)) => log::info!("startup: can't lock the stage marker ({e})"),
        }
        if path.try_exists()? {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "a stage marker of that name exists"));
        }
        std::fs::rename(&staging, &path)
    })();
    if let Err(e) = made {
        drop(file);
        let _ = std::fs::remove_file(&staging);
        return Err(e);
    }
    Ok((file, path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lc-startup-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// A clock the test moves by hand (milliseconds since launch).
    fn clock() -> (Arc<AtomicU64>, Clock) {
        let ms = Arc::new(AtomicU64::new(0));
        let read = ms.clone();
        (ms, Box::new(move || Duration::from_millis(read.load(Ordering::Relaxed))))
    }

    fn markers(d: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(d.join("startup")).map(|e| e.flatten().map(|e| e.path()).collect()).unwrap_or_default()
    }

    /// The marker's text, read through the journal's own handle: on Windows its lock refuses
    /// reads through any other (as `take_leftovers` reads).
    fn read_marker(journal: &Journal) -> String {
        let mut marker = journal.marker();
        let m = marker.as_mut().unwrap();
        m.file.rewind().unwrap();
        let mut text = String::new();
        (&m.file).read_to_string(&mut text).unwrap();
        text
    }

    /// Stand-in for a copy that died: its marker stays, its lock is gone.
    fn die(journal: Journal) {
        if let Some(m) = journal.marker.into_inner().unwrap() {
            m.file.unlock().unwrap();
        }
    }

    /// A start that died leaves the stage it was at; the next launch reads that stage and
    /// clears the marker, and its own normal start leaves nothing behind.
    #[test]
    fn a_start_that_died_is_reported_with_its_stage_once() {
        let d = dir("died");
        let (ms, c) = clock();
        let first = Journal::begin(Some(d.clone()), "1.2.3", c);
        first.reach(Stage::Settings);
        ms.store(2500, Ordering::Relaxed);
        first.reach(Stage::OpeningLibrary);
        die(first);

        let left = take_leftovers(&d.join("startup"));
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].stage, Ok(Stage::OpeningLibrary), "the last stage reached is the one it stopped at");
        assert!(left[0].after.is_some_and(|a| a >= Duration::from_secs(2)));
        assert!(left[0].message().contains(Stage::OpeningLibrary.describe()));
        assert!(markers(&d).is_empty(), "read once, then gone");
        assert!(take_leftovers(&d.join("startup")).is_empty(), "not reported twice");

        let (_, c) = clock();
        let next = Journal::begin(Some(d.clone()), "1.2.3", c);
        next.reach(Stage::Settings);
        assert!(!markers(&d).is_empty(), "a start in progress has a marker");
        next.finish("finished");
        assert!(markers(&d).is_empty(), "a finished start leaves no marker");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Two copies starting at once: neither reads the other's start in flight as one that died.
    #[test]
    fn another_copys_start_in_flight_is_not_a_failure() {
        let d = dir("two");
        let (_, c) = clock();
        let first = Journal::begin(Some(d.clone()), "1", c);
        first.reach(Stage::WindowRenderer);
        // the second copy's scan
        assert!(take_leftovers(&d.join("startup")).is_empty(), "a locked marker is a start in flight");
        assert!(!markers(&d).is_empty(), "and stays");
        first.finish("finished");
        assert!(markers(&d).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Two computers sharing a settings folder can run copies with the same process id (here: two
    /// journals in one process). The second start's marker is a new file: it neither empties the
    /// first one's marker nor takes it over, and its scan leaves the first's start in flight alone.
    #[test]
    fn a_marker_never_touches_another_copys_with_the_same_process_id() {
        let d = dir("same-pid");
        let (_, c) = clock();
        let first = Journal::begin(Some(d.clone()), "1", c);
        first.reach(Stage::OpeningLibrary);
        let (_, c) = clock();
        let second = Journal::begin(Some(d.clone()), "1", c);
        second.reach(Stage::Settings);
        let mine = |j: &Journal| j.marker().as_ref().map(|m| m.path.clone()).unwrap();
        assert_ne!(mine(&first), mine(&second), "each start has its own marker");
        let text = read_marker(&first);
        assert!(text.contains(&format!("stage {}", Stage::OpeningLibrary.key())), "the first start's stage is still there");
        assert!(take_leftovers(&d.join("startup")).is_empty(), "both are starts in flight");
        assert_eq!(markers(&d).len(), 2);
        first.finish("finished");
        second.finish("finished");
        assert!(markers(&d).is_empty(), "no staging file is left behind either");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A copy between creating its marker and locking it has only a `.new` file: a scan at that
    /// moment leaves it alone. One a copy died with long ago is cleared.
    #[test]
    fn an_unlocked_marker_being_made_is_not_scanned() {
        let d = dir("staging");
        let folder = d.join("startup");
        std::fs::create_dir_all(&folder).unwrap();
        let fresh = folder.join("1-00000000000000a1.new");
        std::fs::write(&fresh, "").unwrap();
        let stale = folder.join("2-00000000000000b2.new");
        let old = std::fs::File::create(&stale).unwrap();
        old.set_modified(std::time::SystemTime::now() - Duration::from_secs(3600)).unwrap();
        drop(old);
        assert!(take_leftovers(&folder).is_empty());
        assert!(fresh.exists(), "a marker being made is not touched");
        assert!(!stale.exists(), "a long-dead copy's staging file is cleared");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The folder may hold files the journal did not make. Only its own names are cleared, and a
    /// marker is emptied only when its text is a marker: another program's files stay as they are.
    #[test]
    fn files_the_journal_did_not_make_are_left_alone() {
        let d = dir("foreign");
        let folder = d.join("startup");
        std::fs::create_dir_all(&folder).unwrap();
        let old = |path: &Path, text: &str| {
            std::fs::write(path, text).unwrap();
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_modified(std::time::SystemTime::now() - Duration::from_secs(3600)).unwrap();
        };
        let backup = folder.join("backup.marker");
        old(&backup, "someone else's notes");
        let unrelated_new = folder.join("draft.new");
        old(&unrelated_new, "");
        let not_a_marker = folder.join("3-00000000000000c3.marker");
        old(&not_a_marker, "someone else's notes");
        let died = folder.join("4-00000000000000d4.marker");
        old(&died, &marker_text("1", 4, Stage::OpeningLibrary, Duration::from_secs(1)));
        let stale = folder.join("5-00000000000000e5.new");
        old(&stale, "");
        let left = take_leftovers(&folder);
        assert_eq!(left.len(), 1, "the start that died is reported: {left:?}");
        assert!(!died.exists() && !stale.exists(), "the journal's own leftovers are cleared");
        for kept in [&backup, &not_a_marker] {
            assert_eq!(std::fs::read_to_string(kept).unwrap(), "someone else's notes", "{kept:?} is untouched");
        }
        assert!(unrelated_new.exists(), "an old .new file the journal did not name stays");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Other files in the folder don't use up the scan: a marker after many of them is still
    /// found, and a journal-named file that isn't text is someone else's and stays.
    #[test]
    fn foreign_files_neither_hide_a_marker_nor_get_cleared() {
        let d = dir("crowded");
        let folder = d.join("startup");
        std::fs::create_dir_all(&folder).unwrap();
        // enough that the marker comes after the first few dozen entries in any listing order
        for i in 0..MAX_LEFTOVERS * 4 * 64 {
            std::fs::write(folder.join(format!("notes-{i}.txt")), "x").unwrap();
        }
        let binary = folder.join("6-00000000000000f6.marker");
        std::fs::write(&binary, [0xff, 0xfe, 0x00, 0x80]).unwrap();
        // begins as a marker does, and isn't text
        let mixed = folder.join("8-00000000000000b8.marker");
        let mixed_bytes = [MAGIC.as_bytes(), b"\n\xff\xfe"].concat();
        std::fs::write(&mixed, &mixed_bytes).unwrap();
        let died = folder.join("7-00000000000000a7.marker");
        std::fs::write(&died, marker_text("1", 7, Stage::OpeningLibrary, Duration::from_secs(1))).unwrap();
        let left = take_leftovers(&folder);
        assert_eq!(left.len(), 1, "the start that died is found past the other files: {left:?}");
        assert!(!died.exists());
        assert_eq!(std::fs::read(&binary).unwrap(), [0xff, 0xfe, 0x00, 0x80], "bytes that aren't a marker stay");
        assert_eq!(std::fs::read(&mixed).unwrap(), mixed_bytes, "so do those that only begin like one");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A quit, a closed window or a relaunch during startup is an end LightCraft controls: no
    /// leftover; and nothing written after it.
    #[test]
    fn a_quit_during_startup_leaves_nothing_and_ends_the_stages() {
        let d = dir("quit");
        let (_, c) = clock();
        let journal = Journal::begin(Some(d.clone()), "1", c);
        journal.reach(Stage::FirstFrame);
        journal.finish("ended by a quit during startup");
        journal.reach(Stage::RestoringView);
        assert!(journal.finished() && journal.current().is_none());
        assert!(markers(&d).is_empty() && take_leftovers(&d.join("startup")).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A wait every healthy start passes through is neither logged nor written until the
    /// watchdog speaks; then the marker names it, so a start that dies there says so.
    #[test]
    fn a_quiet_stage_reaches_the_marker_only_when_it_lasts() {
        let d = dir("quiet");
        let (_, c) = clock();
        let journal = Journal::begin(Some(d.clone()), "1", c);
        journal.reach(Stage::FirstFrame);
        journal.reach_quietly(Stage::DrawingView);
        assert_eq!(journal.current(), Some(Stage::DrawingView));
        let read = || read_marker(&journal);
        assert!(read().contains(Stage::FirstFrame.key()) && !read().contains(Stage::DrawingView.key()), "a quick pass writes nothing");
        let slow = SlowStart { running: Duration::from_secs(10), paused: Duration::ZERO };
        assert!(journal.report(&slow));
        assert!(read().contains(Stage::DrawingView.key()), "a wait that lasts is written");
        journal.finish("finished");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The watchdog's line never follows the end: once startup has finished, its report says
    /// nothing and stops it.
    #[test]
    fn the_watchdog_says_nothing_after_the_end() {
        let (_, c) = clock();
        let journal = Journal::begin(None, "1", c);
        journal.reach(Stage::OpeningLibrary);
        let slow = SlowStart { running: Duration::from_secs(10), paused: Duration::ZERO };
        assert!(journal.report(&slow), "a start still going is reported");
        journal.finish("finished");
        assert!(!journal.report(&slow), "a finished one is not");
    }

    /// Stages only move forward: a late call for an earlier stage doesn't rewind the record.
    #[test]
    fn stages_only_move_forward() {
        let (_, c) = clock();
        let journal = Journal::begin(None, "1", c);
        journal.reach(Stage::RestoringView);
        journal.reach(Stage::OpeningLibrary);
        assert_eq!(journal.current(), Some(Stage::RestoringView));
    }

    /// No settings folder (`--memory`, `LIGHTCRAFT_NO_PREFS`) or one that can't be written: the
    /// start goes on, with the stages in the log only.
    #[test]
    fn no_writable_folder_still_records_stages() {
        let (_, c) = clock();
        let none = Journal::begin(None, "1", c);
        none.reach(Stage::Settings);
        assert_eq!(none.current(), Some(Stage::Settings));
        none.finish("finished");

        // a file where the folder should be: the marker can't be created
        let d = dir("blocked");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("startup"), b"not a folder").unwrap();
        let (_, c) = clock();
        let blocked = Journal::begin(Some(d.clone()), "1", c);
        blocked.reach(Stage::OpeningLibrary);
        assert_eq!(blocked.current(), Some(Stage::OpeningLibrary));
        blocked.finish("finished");
        assert!(d.join("startup").is_file(), "nothing of the user's is touched");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The marker holds no path or name from the user's machine, whatever the folder is called.
    #[test]
    fn the_marker_holds_no_path() {
        let d = dir("private-Jane Doe");
        let (_, c) = clock();
        let journal = Journal::begin(Some(d.clone()), "1.0", c);
        journal.reach(Stage::OpeningLibrary);
        let text = read_marker(&journal);
        assert!(!text.is_empty() && !text.contains("Jane") && !text.contains(std::path::MAIN_SEPARATOR) && !text.contains(&*d.to_string_lossy()));
        journal.finish("finished");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Markers from another version still read: an unknown stage is named, not dropped; text
    /// that isn't a marker, or an emptied one, is no report.
    #[test]
    fn markers_read_leniently() {
        let newer = Leftover::parse("lightcraft-startup 1\nversion 9.9\nstage warp-drive\nextra x\n").unwrap();
        assert_eq!(newer.stage, Err("warp-drive".into()));
        assert!(newer.message().contains("warp-drive"));
        assert!(Leftover::parse("").is_none());
        assert!(Leftover::parse("something else\nstage library\n").is_none());
        let hostile = Leftover::parse(&format!("lightcraft-startup 1\nstage {}\u{7}\nafter_ms -5\n", "x".repeat(5000))).unwrap();
        assert!(hostile.message().len() < 300 && hostile.after.is_none());
    }

    /// The watchdog speaks at its marks, once each, counting running time only: a long gap (the
    /// computer slept, a debugger paused the process) doesn't make a start slow.
    #[test]
    fn the_watchdog_counts_running_time_and_reports_each_mark_once() {
        let mut w = Watchdog::new(Duration::ZERO);
        let mut reports = 0;
        let mut t = Duration::ZERO;
        while t < Duration::from_secs(9) {
            t += Watchdog::TICK;
            assert_eq!(w.observe(t), Check::Quiet, "not slow yet at {t:?}");
        }
        // an hour asleep counts as one tick: the first mark, not every mark at once
        t += Duration::from_secs(3600);
        let Check::Report(slow) = w.observe(t) else { panic!("the first mark is reported") };
        assert!(slow.running < Duration::from_secs(60) && slow.paused > slow.running, "the hour counts as paused, not running");
        assert!(slow.with_stage(None).contains("paused"));
        let mut last = Check::Quiet;
        for _ in 0..200 {
            t += Watchdog::TICK;
            last = w.observe(t);
            if matches!(last, Check::Report(_)) {
                reports += 1;
            }
            if last == Check::Done {
                break;
            }
        }
        assert_eq!(reports, Watchdog::MARKS.len() - 1, "every later mark once");
        assert_eq!(last, Check::Done, "and then it stops");

        // a clock that goes back (never from Instant, but harmless) counts nothing
        let mut w = Watchdog::new(Duration::from_secs(5));
        assert_eq!(w.observe(Duration::from_secs(1)), Check::Quiet);
    }

    /// The watchdog's line names the stage startup is at.
    #[test]
    fn the_slow_start_line_names_the_stage() {
        let slow = SlowStart { running: Duration::from_secs(10), paused: Duration::ZERO };
        assert!(slow.with_stage(Some(Stage::OpeningLibrary)).contains(Stage::OpeningLibrary.describe()));
        assert!(!slow.with_stage(Some(Stage::OpeningLibrary)).contains("paused"));
    }
}
