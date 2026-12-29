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
//! - **Nobody but the writer changes a living marker.** Only a marker whose lock this copy got is
//!   ever written, read for a report or removed: a copy that can't lock its own new marker (a file
//!   system without locks, such as some network shares) keeps none, and its stages go to the log
//!   only; a scan leaves every marker it can't lock alone. So a start on such a folder that dies
//!   is not reported. A folder that gives locks on one computer and not on another: the copies on
//!   the second keep no marker and touch none, and the markers of starts that died on the first
//!   wait for a launch there. A file system that grants locks it doesn't enforce between computers
//!   (or drops one a copy holds, as a share may when its connection is lost) can still let another
//!   computer's launch take a running copy's marker; that is not handled.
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
//!   written: the stages still go to the log, without a marker. The marker holds the version and
//!   process id, then one line per record: a stage and the time since launch it was written (on
//!   entering the stage, then at each of the watchdog's marks, so a start that hung shows roughly
//!   how long); never a path or a library name.
//! - **Only ever added to:** a record is appended after the ones before it, never written over
//!   them, so whenever the process is killed (or the disk fills) the last complete record is in
//!   the file. The next launch reads the last line that ends; a torn last line is ignored. The
//!   header is written before the marker gets its name, so a `.marker` always has it. Stages only
//!   move forward and the watchdog has three marks, so a marker holds at most ten records.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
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

/// The marker's first line. Version 2 appends one `stage <key> <ms>` line per record; version 1
/// (never released) rewrote `stage <key>` and `after_ms <ms>` in place, and still reads.
const MAGIC: &str = "lightcraft-startup 2";
/// The start of [`MAGIC`] every version of the marker keeps.
const MAGIC_WORD: &str = "lightcraft-startup ";
/// A marker is a few short lines; anything longer is not one of ours. The writer stops adding
/// records before this (it never has more than ten, each under 50 bytes).
const MAX_MARKER_BYTES: u64 = 1024;
/// Leftover markers looked at per launch (each is one process that died while starting).
const MAX_LEFTOVERS: usize = 16;
/// A `.new` file older than this is one a copy made and died before renaming (a copy renames it
/// within moments of creating it).
const STALE_NEW: Duration = Duration::from_secs(60);

/// The marker's header, written once, before its first record.
fn marker_header(version: &str, pid: u32) -> String {
    format!("{MAGIC}\nversion {}\npid {pid}\n", clean(version))
}

/// One record: `stage` reached (or still current) `after` the launch. One line, so a record is
/// complete exactly when its line ends.
fn marker_record(stage: Stage, after: Duration) -> String {
    format!("stage {} {}\n", stage.key(), after.as_millis())
}

/// A whole marker as it reads after `records`, for tests.
#[cfg(test)]
fn marker_text(version: &str, pid: u32, records: &[(Stage, Duration)]) -> String {
    let mut text = marker_header(version, pid);
    for (stage, after) in records {
        text.push_str(&marker_record(*stage, *after));
    }
    text
}

/// Where records are appended; a `File` in the app, a fault-injecting buffer in tests.
trait RecordFile: Write + Seek {
    fn truncate_to(&mut self, len: u64) -> std::io::Result<()>;
}

impl RecordFile for File {
    fn truncate_to(&mut self, len: u64) -> std::io::Result<()> {
        self.set_len(len)
    }
}

/// Append `record` at `end` (the length of the complete records before it) and return the new
/// end. The records before `end` are never written over. On a failure (a full disk) the part
/// written is cut off again, best effort; one left behind is a line that never ends, which the
/// reader ignores and the next record writes over. Only this writer changes the file (it holds
/// its lock), so `end` is where the complete records stop.
fn append_record(file: &mut impl RecordFile, end: u64, record: &str) -> std::io::Result<u64> {
    let new_end = end.saturating_add(record.len() as u64);
    if new_end > MAX_MARKER_BYTES {
        return Err(std::io::Error::other("the stage marker is full"));
    }
    let written = file.seek(SeekFrom::Start(end)).and_then(|_| file.write_all(record.as_bytes()));
    if let Err(e) = written {
        let _ = file.truncate_to(end);
        return Err(e);
    }
    Ok(new_end)
}

/// The end of a start: `file` (the marker, still locked) is emptied, then let go and removed
/// with `remove`. Emptied first: a copy that looks between the unlock and the removal finds an
/// empty marker, not a start that died; and if the removal fails, the empty file is what the next
/// launch finds, which it removes unreported. `Err` only when neither worked: the file then still
/// holds this start's records.
fn clear_marker<F: RecordFile>(mut file: F, remove: impl FnOnce() -> std::io::Result<()>) -> std::io::Result<()> {
    let emptied = file.truncate_to(0);
    drop(file);
    match remove() {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound && emptied.is_err() => Err(e),
        _ => Ok(()),
    }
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
    /// Read a marker's bytes. Only lines that end count: a last line cut short by a kill or a
    /// full disk is ignored, so the record before it is the one read. `None`: no record (empty, a
    /// start that finished or had reached no stage, or one being cleared) or not ours.
    fn parse(bytes: &[u8]) -> Option<Self> {
        let complete = bytes.get(..bytes.iter().rposition(|&b| b == b'\n')?.saturating_add(1))?;
        let text = std::str::from_utf8(complete).ok()?;
        let mut lines = text.lines();
        if !lines.next()?.starts_with(MAGIC_WORD) {
            return None;
        }
        let (mut version, mut stage, mut after) = (None, None, None);
        for line in lines {
            let Some((key, value)) = line.split_once(' ') else { continue };
            match key {
                "version" => version = Some(clean(value)).filter(|v| !v.is_empty()),
                "stage" => {
                    let mut parts = value.split(' ');
                    let name = parts.next().unwrap_or_default();
                    // (a record with no stage in it is no record)
                    if name.is_empty() {
                        continue;
                    }
                    stage = Some(Stage::parse(name).ok_or_else(|| clean(name)));
                    after = parts.next().and_then(parse_ms);
                }
                // version 1: the time of the stage line before it
                "after_ms" => after = parse_ms(value),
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
        // the time the stage was last written (on entry, then at the watchdog's marks): the start
        // stopped at or after it, never before
        let after = self.after.map(|a| format!(", last recorded {:.1} s after it was launched", a.as_secs_f64())).unwrap_or_default();
        format!("startup: an earlier start of LightCraft{version} did not finish: it stopped while {stage}{after}")
    }
}

fn parse_ms(value: &str) -> Option<Duration> {
    value.trim().parse::<u64>().ok().map(Duration::from_millis)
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
    /// This copy's marker, its lock held; `None`: no marker (no folder, it can't be written or
    /// locked, or startup finished). Its own lock, so no file is written under `state`'s.
    marker: Mutex<Option<Marker>>,
    wake: Condvar,
    /// `state.finished`, readable without its lock: the window asks every frame.
    done: AtomicBool,
    clock: Clock,
}

struct State {
    stage: Option<Stage>,
    finished: bool,
}

struct Marker {
    file: File,
    path: PathBuf,
    /// The length of the header and the complete records: the next record goes here.
    end: u64,
    /// The stage last written and its time: a stage or a time written late by another thread
    /// never rewinds it.
    written: Option<(Stage, Duration)>,
}

impl Journal {
    /// Start the journal: report and remove what earlier starts left behind in `dir` (a settings
    /// folder; `None` writes nothing), then create this copy's marker.
    pub fn begin(dir: Option<PathBuf>, version: &str, clock: Clock) -> Self {
        let mut marker = None;
        if let Some(dir) = dir.map(|d| d.join("startup")) {
            for leftover in take_leftovers(&dir, File::try_lock) {
                log::warn!("{}", leftover.message());
            }
            marker = create_marker(&dir, &marker_header(version, std::process::id()), File::try_lock)
                .map(|(file, path, end)| Marker { file, path, end, written: None })
                .map_err(|e| log::warn!("startup: no stage marker in the settings folder ({e}); stages go to the log only"))
                .ok();
        }
        Self {
            state: Mutex::new(State { stage: None, finished: false }),
            marker: Mutex::new(marker),
            wake: Condvar::new(),
            done: AtomicBool::new(false),
            clock,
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

    /// Write `stage`, at `after` the launch, to the marker unless it holds a later stage, or the
    /// same one at the same time or later, already. The watchdog rewrites the current stage at its
    /// marks, so the marker of a start that hangs in one stage tells how long it lasted.
    fn write_marker(&self, stage: Stage, after: Duration) {
        let mut marker = self.marker();
        // (gone: startup finished meanwhile; written further: a later stage or time got here first)
        let Some(m) = marker.as_mut().filter(|m| m.written.is_none_or(|w| w < (stage, after))) else { return };
        m.written = Some((stage, after));
        // appended, never over the records before it: whenever this stops, the last complete
        // record is in the file. No sync: the page cache outlives a process that dies
        match append_record(&mut m.file, m.end, &marker_record(stage, after)) {
            Ok(end) => m.end = end,
            Err(e) => log::warn!("startup: could not write the stage marker: {e}"),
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
        if let Some(Marker { file, path, .. }) = marker
            && let Err(e) = clear_marker(file, || std::fs::remove_file(&path))
        {
            log::warn!("startup: could not clear the stage marker ({e}); the next launch may report this start as one that did not finish");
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

    /// The watchdog's line for `slow`, and the stage written to the marker with the time now (a
    /// stage reached quietly is written once it has lasted; one written already gets a later time). `false`, with nothing logged: startup is over. The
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

/// Takes a file's OS lock without waiting: [`File::try_lock`], or a stand-in in tests.
type TryLock = fn(&File) -> Result<(), TryLockError>;

/// Markers in `dir` that no running copy holds: read, then removed. Locked ones are starts in
/// flight and stay; so does any this copy can't lock (a file system without locks can't tell a
/// living start's from a dead one's). Empty ones (a start that finished as this looked, or whose
/// removal failed) are removed unreported.
fn take_leftovers(dir: &Path, lock: TryLock) -> Vec<Leftover> {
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
            remove_stale_new(&path, lock);
            continue;
        }
        if !is_journal_file(&path, "marker") {
            continue;
        }
        let Ok(mut file) = OpenOptions::new().read(true).write(true).open(&path) else { continue };
        match lock(&file) {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => continue,
            Err(TryLockError::Error(e)) => {
                log::info!("startup: can't lock a stage marker ({e}); left alone");
                continue;
            }
        }
        let Some(bytes) = read_own(&mut file) else { continue };
        if let Some(leftover) = Leftover::parse(&bytes) {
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

/// The contents of a journal-named file, read through `file` (its locked handle: on Windows a
/// lock refuses reads through any other), when they are what this journal writes; `None` for
/// anything else, which is someone else's and stays, and for a file that can't be read (it can't
/// be told from someone else's). Ours: empty (a start that finished, or a `.new` file made and not
/// yet written), or text of at most [`MAX_MARKER_BYTES`] that starts with the journal's word, or
/// that is the start of that word (a header write cut short). A marker is plain text, a torn last
/// line too: a prefix of an ASCII record, or the zeros a file system may leave after a crash.
fn read_own(file: &mut File) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(MAX_MARKER_BYTES + 1).read_to_end(&mut bytes).ok()?;
    let word = MAGIC_WORD.as_bytes();
    let ours = bytes.len() as u64 <= MAX_MARKER_BYTES && (bytes.starts_with(word) || word.starts_with(&bytes)) && std::str::from_utf8(&bytes).is_ok();
    ours.then_some(bytes)
}

/// A `.new` file a copy died with before renaming it: removed once it is old, its lock can be
/// had and its contents are the journal's (see [`read_own`]).
fn remove_stale_new(path: &Path, lock: TryLock) {
    let old = std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > STALE_NEW);
    if !old {
        return;
    }
    let Ok(mut file) = OpenOptions::new().read(true).write(true).open(path) else { return };
    if lock(&file).is_err() || read_own(&mut file).is_none() {
        return;
    }
    drop(file);
    let _ = std::fs::remove_file(path);
}

/// This copy's marker, locked while it runs, holding `header` (returned: its length); each stage
/// adds a record. No lock, no marker: one another copy can't see as held could be taken from it.
///
/// Made as `<name>.new`, which the scan of a copy launching at the same moment skips, locked, and
/// only then renamed to `<name>.marker`: a scan sees it locked or not at all. The name is new
/// (process id plus a random part, created only if it doesn't exist), so making it never opens
/// or empties another copy's marker, even one from another computer sharing the folder.
fn create_marker(dir: &Path, header: &str, lock: TryLock) -> std::io::Result<(File, PathBuf, u64)> {
    use std::hash::{BuildHasher, Hasher};
    std::fs::create_dir_all(dir)?;
    // a random key per call (std seeds it from the OS), plus the time for platforms that don't
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    let name = format!("{}-{:016x}", std::process::id(), hasher.finish());
    let staging = dir.join(format!("{name}.new"));
    let path = dir.join(format!("{name}.marker"));
    let mut file = OpenOptions::new().read(true).write(true).create_new(true).open(&staging)?;
    let made = (|| {
        match lock(&file) {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(std::io::Error::other("the new stage marker is locked by another process")),
            Err(TryLockError::Error(e)) => return Err(std::io::Error::new(e.kind(), format!("the folder gives no file locks: {e}"))),
        }
        // the header before the name: a `.marker` always starts as one does (a full disk here
        // means no marker, not a torn one)
        file.write_all(header.as_bytes())?;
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
    Ok((file, path, header.len() as u64))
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

    /// A start that hangs in one stage and is then ended: the watchdog rewrites the marker at its
    /// marks, so the next launch gives a time well after the stage began, and words it as when the
    /// stage was last recorded, not as the moment the start stopped.
    #[test]
    fn a_hung_start_reports_when_its_stage_was_last_recorded() {
        let d = dir("hung");
        let (ms, c) = clock();
        let journal = Journal::begin(Some(d.clone()), "1", c);
        let entered = Duration::from_millis(600);
        ms.store(600, Ordering::Relaxed);
        journal.reach(Stage::OpeningLibrary);
        // a minute later, the watchdog at one of its marks
        ms.store(60_000, Ordering::Relaxed);
        let slow = SlowStart { running: Duration::from_secs(60), paused: Duration::ZERO };
        assert!(journal.report(&slow));
        // a stale write of the same stage at an earlier time never rewinds the marker
        journal.write_marker(Stage::OpeningLibrary, entered);
        die(journal);

        let left = take_leftovers(&d.join("startup"), File::try_lock);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].stage, Ok(Stage::OpeningLibrary));
        assert!(left[0].after.is_some_and(|a| a > entered * 10), "the hang's length shows: {:?}", left[0].after);
        let message = left[0].message();
        assert!(message.contains("last recorded"), "the time is when the stage was last recorded: {message}");
        let _ = std::fs::remove_dir_all(&d);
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

        let left = take_leftovers(&d.join("startup"), File::try_lock);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].stage, Ok(Stage::OpeningLibrary), "the last stage reached is the one it stopped at");
        assert!(left[0].after.is_some_and(|a| a >= Duration::from_secs(2)));
        assert!(left[0].message().contains(Stage::OpeningLibrary.describe()));
        assert!(markers(&d).is_empty(), "read once, then gone");
        assert!(take_leftovers(&d.join("startup"), File::try_lock).is_empty(), "not reported twice");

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
        assert!(take_leftovers(&d.join("startup"), File::try_lock).is_empty(), "a locked marker is a start in flight");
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
        assert!(take_leftovers(&d.join("startup"), File::try_lock).is_empty(), "both are starts in flight");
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
        assert!(take_leftovers(&folder, File::try_lock).is_empty());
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
        old(&died, &marker_text("1", 4, &[(Stage::OpeningLibrary, Duration::from_secs(1))]));
        let stale = folder.join("5-00000000000000e5.new");
        old(&stale, "");
        let left = take_leftovers(&folder, File::try_lock);
        assert_eq!(left.len(), 1, "the start that died is reported: {left:?}");
        assert!(!died.exists() && !stale.exists(), "the journal's own leftovers are cleared");
        for kept in [&backup, &not_a_marker] {
            assert_eq!(std::fs::read_to_string(kept).unwrap(), "someone else's notes", "{kept:?} is untouched");
        }
        assert!(unrelated_new.exists(), "an old .new file the journal did not name stays");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A `.new` file with the journal's name shape is removed only when its bytes are the
    /// journal's: empty, a whole header, or a header cut short at any point. Anything else stays.
    #[test]
    fn a_stale_new_file_is_removed_only_with_the_journals_bytes() {
        let d = dir("new-bytes");
        let folder = d.join("startup");
        std::fs::create_dir_all(&folder).unwrap();
        let header = marker_header("1", 9);
        let mut own = vec![String::new(), header.clone()];
        // every cut of the header write, the first byte and one short of the journal's word too
        own.extend((1..header.len()).map(|n| header[..n].to_owned()));
        let foreign = [
            "someone else's notes".to_owned(),
            "lightcraft".to_owned() + "-notes",
            "x".repeat(MAX_MARKER_BYTES as usize + 1),
            MAGIC.to_owned() + &"x".repeat(MAX_MARKER_BYTES as usize),
        ];
        let write_old = |i: usize, bytes: &[u8]| {
            let path = folder.join(format!("{i}-{i:016x}.new"));
            std::fs::write(&path, bytes).unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(std::time::SystemTime::now() - Duration::from_secs(3600)).unwrap();
            path
        };
        let own_paths: Vec<_> = own.iter().enumerate().map(|(i, t)| write_old(i + 1, t.as_bytes())).collect();
        let foreign_paths: Vec<_> = foreign.iter().enumerate().map(|(i, t)| (write_old(1000 + i, t.as_bytes()), t)).collect();
        let binary = write_old(2000, &[0xff, 0xfe, 0x00, 0x80]);
        for path in &own_paths {
            remove_stale_new(path, File::try_lock);
            assert!(!path.exists(), "{path:?} holds the journal's own bytes and is cleared");
        }
        for (path, text) in &foreign_paths {
            remove_stale_new(path, File::try_lock);
            assert_eq!(&std::fs::read_to_string(path).unwrap(), *text, "{path:?} holds someone else's bytes and stays");
        }
        remove_stale_new(&binary, File::try_lock);
        assert_eq!(std::fs::read(&binary).unwrap(), [0xff, 0xfe, 0x00, 0x80], "bytes that aren't text stay");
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
        std::fs::write(&died, marker_text("1", 7, &[(Stage::OpeningLibrary, Duration::from_secs(1))])).unwrap();
        let left = take_leftovers(&folder, File::try_lock);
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
        assert!(markers(&d).is_empty() && take_leftovers(&d.join("startup"), File::try_lock).is_empty());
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

    /// A kill can stop a record at any byte: the next launch then reads the record before it,
    /// with its time, never a stage or a time cut short. Also the forms a crash leaves on disk: a
    /// line of zeros, an empty line, a record with no stage. The very first record torn leaves
    /// no stage to report, and the marker is still cleared.
    #[test]
    fn a_torn_last_record_reads_as_the_one_before() {
        let before = [(Stage::Settings, Duration::from_millis(40)), (Stage::OpeningLibrary, Duration::from_millis(2500))];
        let complete = marker_text("1.0", 9, &before);
        let next = marker_record(Stage::SettingUpWindow, Duration::from_millis(123_456));
        for cut in 0..next.len() {
            let mut bytes = complete.clone().into_bytes();
            bytes.extend_from_slice(next.as_bytes().get(..cut).unwrap());
            let left = Leftover::parse(&bytes).unwrap();
            assert_eq!((left.stage, left.after), (Ok(Stage::OpeningLibrary), Some(Duration::from_millis(2500))), "cut after {cut} bytes");
        }
        let mut whole = complete.clone();
        whole.push_str(&next);
        assert_eq!(Leftover::parse(whole.as_bytes()).unwrap().stage, Ok(Stage::SettingUpWindow), "a whole record counts");
        for tail in [&b"\0\0\0\0\0\0"[..], b"\n", b"stage \n", b"stage\n", b"\0\0\0\n"] {
            let mut bytes = complete.clone().into_bytes();
            bytes.extend_from_slice(tail);
            let left = Leftover::parse(&bytes).unwrap();
            assert_eq!((left.stage, left.after), (Ok(Stage::OpeningLibrary), Some(Duration::from_millis(2500))), "tail {tail:?}");
        }

        // through the scan, as the next launch reads it
        let d = dir("torn");
        let folder = d.join("startup");
        std::fs::create_dir_all(&folder).unwrap();
        let torn = folder.join("9-00000000000000c9.marker");
        std::fs::write(&torn, [complete.as_bytes(), &next.as_bytes()[..9]].concat()).unwrap();
        let first_torn = folder.join("10-00000000000000ca.marker");
        std::fs::write(&first_torn, format!("{}stage libr", marker_header("1.0", 10))).unwrap();
        let left = take_leftovers(&folder, File::try_lock);
        assert_eq!(left.len(), 1, "{left:?}");
        assert_eq!(left[0].stage, Ok(Stage::OpeningLibrary));
        assert!(markers(&d).is_empty(), "both are the journal's and are cleared");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A live journal only ever adds to its marker: the header is there before the first stage,
    /// and each record leaves every byte before it as it was.
    #[test]
    fn records_are_added_never_written_over() {
        let d = dir("append");
        let (ms, c) = clock();
        let journal = Journal::begin(Some(d.clone()), "1.0", c);
        let mut seen = read_marker(&journal);
        assert!(seen.starts_with(MAGIC), "the header is written before the marker has its name: {seen:?}");
        for (stage, t) in [(Stage::Settings, 5), (Stage::WindowRenderer, 300), (Stage::OpeningLibrary, 900)] {
            ms.store(t, Ordering::Relaxed);
            journal.reach(stage);
            let now = read_marker(&journal);
            assert!(now.starts_with(&seen) && now.len() > seen.len(), "{seen:?} then {now:?}");
            seen = now;
        }
        ms.store(30_000, Ordering::Relaxed);
        assert!(journal.report(&SlowStart { running: Duration::from_secs(30), paused: Duration::ZERO }));
        let now = read_marker(&journal);
        assert!(now.starts_with(&seen), "the watchdog's record is added too");
        let left = Leftover::parse(now.as_bytes()).unwrap();
        assert_eq!((left.stage, left.after), (Ok(Stage::OpeningLibrary), Some(Duration::from_secs(30))));
        journal.finish("finished");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A file that takes only so many more bytes, then fails, as a full disk does; its cut-back
    /// after a failed write and its emptying at the end can be made to fail too.
    struct FullDisk {
        bytes: std::io::Cursor<Vec<u8>>,
        room: usize,
        cut_back_fails: bool,
        empty_fails: bool,
    }

    impl FullDisk {
        fn new(bytes: &[u8], room: usize) -> Self {
            Self { bytes: std::io::Cursor::new(bytes.to_vec()), room, cut_back_fails: false, empty_fails: false }
        }
    }

    impl Write for FullDisk {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.room == 0 {
                return Err(std::io::Error::new(std::io::ErrorKind::StorageFull, "no space left"));
            }
            let n = buf.len().min(self.room);
            self.room -= n;
            self.bytes.write(buf.get(..n).unwrap())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Seek for FullDisk {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.bytes.seek(to)
        }
    }

    impl RecordFile for FullDisk {
        fn truncate_to(&mut self, len: u64) -> std::io::Result<()> {
            if (len == 0 && self.empty_fails) || (len > 0 && self.cut_back_fails) {
                return Err(std::io::Error::other("can't change the length"));
            }
            self.bytes.get_mut().truncate(usize::try_from(len).unwrap());
            Ok(())
        }
    }

    /// The end of a start lets its handle go before removing the file; a test keeps the buffer.
    impl RecordFile for &mut FullDisk {
        fn truncate_to(&mut self, len: u64) -> std::io::Result<()> {
            (**self).truncate_to(len)
        }
    }

    /// A full disk part way through a record: the records before it stay whole and are what the
    /// next launch reads; the part written is cut off, and once there is room the next record
    /// is added after the last whole one.
    #[test]
    fn a_full_disk_keeps_the_last_whole_record() {
        let header = marker_header("1.0", 3);
        let mut disk = FullDisk::new(header.as_bytes(), 0);
        let mut end = header.len() as u64;
        disk.room = 30;
        end = append_record(&mut disk, end, &marker_record(Stage::OpeningLibrary, Duration::from_millis(700))).unwrap();
        let kept = disk.bytes.get_ref().clone();
        assert!(append_record(&mut disk, end, &marker_record(Stage::SettingUpWindow, Duration::from_millis(9000))).is_err());
        assert_eq!(disk.bytes.get_ref(), &kept, "the part written is cut off again");
        assert_eq!(Leftover::parse(disk.bytes.get_ref()).unwrap().stage, Ok(Stage::OpeningLibrary));
        disk.room = 100;
        end = append_record(&mut disk, end, &marker_record(Stage::SettingUpWindow, Duration::from_millis(9500))).unwrap();
        assert_eq!(end, disk.bytes.get_ref().len() as u64);
        let left = Leftover::parse(disk.bytes.get_ref()).unwrap();
        assert_eq!((left.stage, left.after), (Ok(Stage::SettingUpWindow), Some(Duration::from_millis(9500))));
    }

    /// A full disk whose cut-back fails too leaves a torn tail of the writer's own. Only the
    /// writer changes its marker, so the next record goes at the end of the complete ones, over
    /// that tail, and reads; nothing about the tail makes the writer stop or let go.
    #[test]
    fn the_writers_own_torn_tail_is_written_over() {
        let header = marker_header("1.0", 3);
        let mut disk = FullDisk::new(header.as_bytes(), 5);
        disk.cut_back_fails = true;
        let end = header.len() as u64;
        assert!(append_record(&mut disk, end, &marker_record(Stage::OpeningLibrary, Duration::from_millis(700))).is_err());
        assert!(disk.bytes.get_ref().len() as u64 > end, "the torn tail stays");
        disk.room = 100;
        let end = append_record(&mut disk, end, &marker_record(Stage::SettingUpWindow, Duration::from_millis(900))).unwrap();
        assert_eq!(&disk.bytes.get_ref()[..], marker_text("1.0", 3, &[(Stage::SettingUpWindow, Duration::from_millis(900))]).as_bytes());
        assert_eq!(end, disk.bytes.get_ref().len() as u64);

        // the same through the journal: a tail past its end, then a stage, then the end of the start
        let d = dir("tail");
        let (ms, c) = clock();
        let journal = Journal::begin(Some(d.clone()), "1", c);
        journal.reach(Stage::Settings);
        {
            let mut marker = journal.marker();
            let m = marker.as_mut().unwrap();
            m.file.seek(SeekFrom::Start(m.end)).unwrap();
            m.file.write_all(b"stage").unwrap();
        }
        ms.store(400, Ordering::Relaxed);
        journal.reach(Stage::WindowRenderer);
        let left = Leftover::parse(read_marker(&journal).as_bytes()).unwrap();
        assert_eq!(left.stage, Ok(Stage::WindowRenderer), "the next record is written and reads");
        journal.finish("finished");
        assert_eq!(take_leftovers(&d.join("startup"), File::try_lock), vec![], "a finished start is never reported");
        assert!(markers(&d).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// THE rule: a start that reached its end is never reported by a later launch as one that did
    /// not finish, whatever failed on the way: a full disk at every byte of every record, with
    /// and without its cut-back, and at the end the emptying, the removal, or both. The one way
    /// left is that the file can be neither emptied nor removed; then the end says so.
    #[test]
    fn a_finished_start_is_never_reported_whatever_fails() {
        let header = marker_header("1.0", 7);
        let records: Vec<String> = [(Stage::Settings, 5), (Stage::OpeningLibrary, 600), (Stage::RestoringView, 30_000)]
            .iter()
            .map(|(s, t)| marker_record(*s, Duration::from_millis(*t)))
            .collect();
        let total: usize = records.iter().map(String::len).sum();
        let d = dir("relation");
        let folder = d.join("startup");
        let mut cases = 0;
        for room in 0..=total {
            for cut_back_fails in [false, true] {
                for (empty_fails, remove_fails) in [(false, false), (true, false), (false, true), (true, true)] {
                    let mut disk = FullDisk::new(header.as_bytes(), room);
                    disk.cut_back_fails = cut_back_fails;
                    disk.empty_fails = empty_fails;
                    let mut end = header.len() as u64;
                    for record in &records {
                        // as write_marker does: a failure is logged and the start goes on
                        if let Ok(new_end) = append_record(&mut disk, end, record) {
                            end = new_end;
                        }
                    }
                    let cleared = clear_marker(&mut disk, || if remove_fails { Err(std::io::Error::other("can't remove")) } else { Ok(()) });
                    assert_eq!(cleared.is_err(), empty_fails && remove_fails, "room {room}, cut-back fails {cut_back_fails}");
                    // the next launch, on what is left
                    let _ = std::fs::remove_dir_all(&folder);
                    std::fs::create_dir_all(&folder).unwrap();
                    if remove_fails {
                        std::fs::write(folder.join("7-00000000000000d7.marker"), disk.bytes.get_ref()).unwrap();
                    }
                    let reported = take_leftovers(&folder, File::try_lock);
                    if cleared.is_ok() {
                        assert_eq!(
                            reported,
                            vec![],
                            "room {room}, cut-back fails {cut_back_fails}, emptying fails {empty_fails}, removal fails {remove_fails}"
                        );
                        assert!(std::fs::read_dir(&folder).unwrap().next().is_none(), "and nothing is left for later launches");
                    }
                    cases += 1;
                }
            }
        }
        assert!(cases > 100);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A folder whose file system gives no locks: this copy keeps no marker (`begin` then writes
    /// the stages to the log only) and its scan leaves every marker, `.new` file and leftover alone, since it can't
    /// tell a living start's from a dead one's. A launch where locks work still reports the dead
    /// one, and never the living one.
    #[test]
    fn without_locks_a_start_keeps_no_marker_and_touches_none() {
        fn no_locks(_: &File) -> Result<(), TryLockError> {
            Err(TryLockError::Error(std::io::Error::new(std::io::ErrorKind::Unsupported, "no locks here")))
        }
        let d = dir("nolocks");
        let folder = d.join("startup");
        let (ms, c) = clock();
        let living = Journal::begin(Some(d.clone()), "1", c);
        living.reach(Stage::Settings);
        let (_, c) = clock();
        let dead = Journal::begin(Some(d.clone()), "1", c);
        dead.reach(Stage::OpeningLibrary);
        die(dead);
        std::fs::create_dir_all(&folder).unwrap();
        let stale = folder.join("2-00000000000000b2.new");
        let old = File::create(&stale).unwrap();
        old.set_modified(std::time::SystemTime::now() - Duration::from_secs(3600)).unwrap();
        drop(old);
        let snapshot = |folder: &Path| {
            let mut all: Vec<(PathBuf, Vec<u8>)> =
                std::fs::read_dir(folder).unwrap().flatten().map(|e| (e.path(), std::fs::read(e.path()).unwrap_or_default())).collect();
            all.sort();
            all
        };
        let before = snapshot(&folder);

        // a launch there, as `Journal::begin` does it: its scan, then its own marker
        assert_eq!(take_leftovers(&folder, no_locks), vec![], "nothing reported");
        assert!(create_marker(&folder, &marker_header("1", 5), no_locks).is_err(), "no lock, no marker");
        assert_eq!(snapshot(&folder), before, "nothing in the folder was made, changed or removed");

        // the living start goes on writing; a launch with locks reports only the dead one
        ms.store(900, Ordering::Relaxed);
        living.reach(Stage::WindowRenderer);
        let left = take_leftovers(&folder, File::try_lock);
        assert_eq!(left.iter().map(|l| l.stage.clone()).collect::<Vec<_>>(), vec![Ok(Stage::OpeningLibrary)]);
        assert_eq!(Leftover::parse(read_marker(&living).as_bytes()).unwrap().stage, Ok(Stage::WindowRenderer));
        living.finish("finished");
        assert!(markers(&d).is_empty(), "the dead one, the stale `.new` and the living one at its end are gone");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// An ordinary start writes every stage and mark, exactly, and the end removes the marker.
    #[test]
    fn an_ordinary_start_keeps_its_marker_to_the_end() {
        let d = dir("ordinary");
        let (ms, c) = clock();
        let journal = Journal::begin(Some(d.clone()), "1", c);
        let mut records = Vec::new();
        for (i, stage) in Stage::ALL.into_iter().enumerate() {
            let t = 100 * (i as u64 + 1);
            ms.store(t, Ordering::Relaxed);
            journal.reach(stage);
            records.push((stage, Duration::from_millis(t)));
        }
        for t in [10_000, 30_000, 120_000] {
            ms.store(t, Ordering::Relaxed);
            assert!(journal.report(&SlowStart { running: Duration::from_millis(t), paused: Duration::ZERO }));
            records.push((Stage::RestoringView, Duration::from_millis(t)));
        }
        assert_eq!(read_marker(&journal), marker_text("1", std::process::id(), &records));
        journal.finish("finished");
        assert!(markers(&d).is_empty(), "the end removes it");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Every record a start can write fits: seven stages, then the watchdog's three marks, at
    /// the longest times, with a long version text.
    #[test]
    fn a_marker_stays_small() {
        let mut records: Vec<(Stage, Duration)> = Stage::ALL.iter().map(|s| (*s, Duration::from_secs(u64::from(u32::MAX)))).collect();
        records.extend([(Stage::RestoringView, Duration::from_secs(u64::from(u32::MAX))); 3]);
        let text = marker_text(&"9".repeat(200), u32::MAX, &records);
        assert!((text.len() as u64) < MAX_MARKER_BYTES, "{} bytes", text.len());
    }

    /// Markers from another version still read: an unknown stage is named, not dropped; text
    /// that isn't a marker, or an emptied one, is no report.
    #[test]
    fn markers_read_leniently() {
        let newer = Leftover::parse(b"lightcraft-startup 3\nversion 9.9\nstage warp-drive 5 x\nextra x\n").unwrap();
        assert_eq!(newer.stage, Err("warp-drive".into()));
        assert!(newer.message().contains("warp-drive"));
        assert!(Leftover::parse(b"").is_none());
        // a version with nothing printable in it is no version
        let blank = Leftover::parse(b"lightcraft-startup 2\nversion \x07\npid 1\nstage library 5\n").unwrap();
        assert!(blank.version.is_none() && !blank.message().contains("()"), "{}", blank.message());
        assert!(Leftover::parse(b"something else\nstage library 5\n").is_none());
        // the first format, which rewrote one record in place
        let first = Leftover::parse(b"lightcraft-startup 1\nversion 1.0\npid 4\nstage library\nafter_ms 2500\n").unwrap();
        assert_eq!((first.stage, first.after), (Ok(Stage::OpeningLibrary), Some(Duration::from_millis(2500))));
        let hostile = Leftover::parse(format!("lightcraft-startup 1\nstage {}\u{7}\nafter_ms -5\n", "x".repeat(5000)).as_bytes()).unwrap();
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
