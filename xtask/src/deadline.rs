//! Time limits for the test processes `cargo xtask` waits on (#3060).
//!
//! Stable libtest has no per-test timeout, so a test that hangs (a GPU device that never answers,
//! a deadlock) used to hang `ci` and `cargo xtask test` with it, and with them the machine-wide CI
//! slot ([`crate::ci_lock`]) that every other run on the machine waits for. Here the process that
//! starts the tests bounds them: each test binary gets [`TEST_BINARY_TIMEOUT_ENV`] minutes
//! (by default [`DEFAULT_TEST_BINARY_TIMEOUT_MIN`], or [`DEFAULT_SHARD_TIMEOUT_MIN`] under a `ci --shard`
//! that splits the tests; `0` or `off` for no limit).
//!
//! - A test binary xtask starts itself ([`run_test_binary`]: `cargo xtask test`, `ci --quick`,
//!   each binary of a `ci --shard`) is timed from its start. The `--list` run a shard starts each
//!   binary with first ([`list_for_shard`]) gets the same limit, at most [`SHARD_LIST_LIMIT`].
//! - A `cargo test` run ([`run_cargo_tests`]: the full `ci`'s test and heif steps, doctests) is timed
//!   per test binary, from the `Running` (or `Doc-tests`) line cargo prints as it starts each one,
//!   and again from the binary's own first `running N tests` line (later ones are a test's own
//!   output); the build before the first one isn't bounded. Rustdoc compiles doctests after the
//!   `Doc-tests` line, so that counts toward their limit. Clearing the clock until they start would
//!   not be safe: that line comes on stderr and their header on stdout, and read in the other order
//!   they would be left with no limit. A test that prints cargo's indented `Running` line itself
//!   restarts the clock: nothing tells the two apart. So the program it names is started (for its
//!   `--list`) only if it is a test binary cargo built ([`cargo_test_binary`]). Cargo runs loud for this
//!   (`CARGO_TERM_QUIET=false`, no `-q`): a quiet cargo prints no `Running` lines. Nor verbose
//!   (`CARGO_TERM_VERBOSE=false`, no `-v`): that prints one for every compiler it runs.
//!   `cargo nextest run` prints none, so xtask doesn't time it: nextest's own `slow-timeout` in `.config/nextest.toml` ends a hung test instead, whatever
//!   [`TEST_BINARY_TIMEOUT_ENV`] says ([`nextest_note`]).
//!
//! The output streams through as it arrives, and is read on the way for libtest's lines: `running N
//! tests`, `test NAME ... ok` as each test finishes (or `test NAME ... ` as it starts, when one runs
//! at a time), and `test NAME has been running for over 60 seconds`. What is kept of it is bounded
//! ([`MAX_LINE`], [`NAME_BUDGET`]). On timeout the binary and every process it started are killed,
//! and the report names the binary, the tests still running and the tests that never reported a
//! result (from `--list`, itself bounded in time and size).
//!
//! Containment, and never a process xtask didn't start: every process xtask watches gets an
//! environment variable of its own ([`Marker`], `LIGHTCRAFT_XTASK_RUN_<pid>_<nonce>_<n>=1`, the
//! nonce random per xtask process so an earlier xtask with the same pid had another) that
//! everything it starts inherits. On timeout ([`kill`]) the binary (while unreaped, so its pid is
//! its own) is frozen with SIGSTOP, and on Linux so is everything it started, level by level: its
//! process tree, and every process of this user whose `/proc/<pid>/environ` holds the exact entry,
//! which finds those that outlived their parent. Each of those is held by a pidfd, opened before
//! what makes it ours is read again, and signalled only through it, so a pid that passed to
//! another process in between is never signalled. Once no new one turns up they are killed with
//! SIGKILL; one it fails for is tried again and then continued with SIGCONT rather than left
//! stopped, and the report says how many were killed and names any that failed or are still alive.
//! Only a process that clears its environment and leaves the tree escapes there. The child stays in
//! xtask's process group, so Ctrl-C in the terminal still reaches the test binaries as before.
//! Without pidfds (Unix other than Linux, Linux before 5.3 or with them blocked), or under a `/proc`
//! of another PID namespace (its pids name other processes here), the run gets a
//! process group instead, led by a guard process that kills it on timeout, and when xtask dies
//! (which covers Ctrl-C); a process that moves to another group escapes ([`guard`]). If the guard
//! fails, at most xtask's own child is killed (the test binary, or under the full `ci` cargo) and the
//! report says so. Windows uses `taskkill /T /F` (bounded).
//!
//! A timeout xtask's clock found (not one of nextest's) also turns off the optional probes after it
//! in the same run ([`any_timed_out`]): the GPU probe, which runs bounded too
//! ([`capture_cargo`], [`probe_limit`]), and the translation gaps report.

use std::collections::BTreeSet;
use std::hash::{BuildHasher, Hasher};
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
mod guard;
mod kill;
use kill::{kill_run, needs_guard};

/// Only Unix runs are contained by a guard ([`needs_guard`]).
#[cfg(not(unix))]
mod guard {
    pub(super) enum Guard {}

    impl Guard {
        pub(super) fn start(_run: &mut std::process::Command) -> Result<Self, String> {
            Err("not supported on this OS".to_owned())
        }

        pub(super) fn release(self) {
            match self {}
        }

        pub(super) fn kill(&mut self) -> Result<(), String> {
            match *self {}
        }

        pub(super) fn reaped_by_kernel(&mut self) -> Option<bool> {
            match *self {}
        }
    }
}

/// The limit, in minutes, on each test binary's run.
pub const TEST_BINARY_TIMEOUT_ENV: &str = "LIGHTCRAFT_TEST_BINARY_TIMEOUT";
/// The default of [`TEST_BINARY_TIMEOUT_ENV`] for a test binary run whole: the slowest, the ui-egui
/// library tests, takes about 5 minutes on a 32-thread machine under `ci`'s caps, but its four gate
/// shards on GitHub's runners took 38 to 56 minutes together (16 main runs, 2026-12-28).
pub const DEFAULT_TEST_BINARY_TIMEOUT_MIN: u64 = 90;
/// The default of [`TEST_BINARY_TIMEOUT_ENV`] under a `ci --shard` of more than one shard, which
/// splits the slow binaries: one gate shard's quarter of the ui-egui library tests took up to 19
/// minutes in the same runs.
pub const DEFAULT_SHARD_TIMEOUT_MIN: u64 = 30;
/// The longest limit a variable may set (a week); `0` or `off` means none.
const MAX_MINUTES: f64 = 7.0 * 24.0 * 60.0;
/// How often the waits check the child and the clock.
const TICK: Duration = Duration::from_millis(50);
/// How long, after the child ends, to wait for its output pipes to close (a process it started
/// that outlives it may hold them open).
const DRAIN: Duration = Duration::from_secs(5);
/// How long the `--list` run of a timed-out binary may take, start to exit (it runs no tests).
const LIST_LIMIT: Duration = Duration::from_secs(15);
/// The most the `--list` run a shard starts each test binary with may take ([`list_for_shard`]): the
/// binary's first start, so it leaves room for a cold cache and a virus scan.
const SHARD_LIST_LIMIT: Duration = Duration::from_secs(5 * 60);
/// The most `--list` output read; the rest is cut.
const LIST_MAX_BYTES: usize = 16 << 20;
/// The longest line of output parsed for test names; longer ones stream through unparsed.
const MAX_LINE: usize = 64 * 1024;
/// The bytes of test names one [`Names`] keeps (finished, slow or listed tests of one binary).
const NAME_BUDGET: usize = 8 << 20;
/// How many never-finished tests the timeout report names.
const NAMED: usize = 20;

/// A time limit in minutes from `value` (the variable `var`'s), `default_min` when it's unset or
/// blank. `Ok(None)` is no limit (`0`, `off`, `none`, `never`). Fractions are allowed (`0.5`); a
/// value that isn't a number of minutes from 0 to a week is an error naming the variable.
pub fn parse_minutes(var: &str, value: Option<&str>, default_min: u64) -> Result<Option<Duration>, String> {
    let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(Some(Duration::from_secs(default_min.saturating_mul(60))));
    };
    if matches!(v.to_ascii_lowercase().as_str(), "off" | "none" | "never") {
        return Ok(None);
    }
    let bad = || format!("{var}={v}: not a number of minutes (e.g. 30 or 0.5; 0 or off for no limit; at most {MAX_MINUTES} = a week)");
    let minutes: f64 = v.parse().map_err(|_| bad())?;
    if !minutes.is_finite() || minutes < 0.0 || minutes > MAX_MINUTES {
        return Err(bad());
    }
    if minutes <= 0.0 {
        return Ok(None);
    }
    Duration::try_from_secs_f64(minutes * 60.0).map(Some).map_err(|_| bad())
}

/// [`parse_minutes`] for the environment variable `var` (one that isn't Unicode is an error).
pub fn minutes_from_env(var: &str, default_min: u64) -> Result<Option<Duration>, String> {
    let value = match std::env::var(var) {
        Ok(v) => Some(v),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(v)) => return Err(format!("{var}={}: not a number of minutes", v.to_string_lossy())),
    };
    parse_minutes(var, value.as_deref(), default_min)
}

/// The per-binary test limit from [`TEST_BINARY_TIMEOUT_ENV`]; the default depends on whether the run
/// is one of several shards (`sharded`), which split the slow binaries.
pub fn test_binary_timeout(sharded: bool) -> Result<Option<Duration>, String> {
    minutes_from_env(TEST_BINARY_TIMEOUT_ENV, if sharded { DEFAULT_SHARD_TIMEOUT_MIN } else { DEFAULT_TEST_BINARY_TIMEOUT_MIN })
}

/// What to say when the tests run under `cargo nextest run` and [`TEST_BINARY_TIMEOUT_ENV`] is
/// set: nextest prints no `Running` lines for xtask's clock, so the `slow-timeout` of xtask's nextest
/// profile (`.config/nextest.toml`, 30 minutes per test) applies instead, whatever the variable says
/// (`0` included). `None` when the variable isn't set.
pub fn nextest_note(value: Option<&std::ffi::OsStr>) -> Option<String> {
    let value = value.filter(|v| !v.is_empty())?;
    Some(format!(
        "note: {TEST_BINARY_TIMEOUT_ENV}={} doesn't apply under cargo nextest: the slow-timeout of .config/nextest.toml's \
         xtask profile ends a test after 30 minutes instead (NEXTEST_PROFILE=default runs without it)",
        value.to_string_lossy()
    ))
}

/// `30 min`, `1.5 min`, `20 s`, `1.2 s`, `300 ms`: a limit as the reports show it.
pub fn show(limit: Duration) -> String {
    let secs = limit.as_secs_f64();
    let minutes = secs / 60.0;
    if secs >= 60.0 && (minutes * 10.0).fract().abs() < 1e-6 {
        format!("{} min", (minutes * 10.0).round() / 10.0)
    } else if secs >= 1.0 {
        format!("{} s", (secs * 10.0).round() / 10.0)
    } else {
        format!("{} ms", limit.as_millis())
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `line` without ANSI escape sequences (cargo's and libtest's colours).
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        // CSI: ESC [ parameters… final byte in @..~; anything else: drop the ESC and the next char
        if chars.next() == Some('[') {
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        }
    }
    out
}

/// Splits output into lines as it arrives, dropping (not parsing) lines over [`MAX_LINE`].
#[derive(Default)]
struct Lines {
    buf: Vec<u8>,
    overlong: bool,
}

impl Lines {
    /// Feed `chunk`; `each` gets every whole line it completes.
    fn feed(&mut self, chunk: &[u8], mut each: impl FnMut(&str)) {
        for piece in chunk.split_inclusive(|b| *b == b'\n') {
            if !self.overlong {
                self.buf.extend_from_slice(piece);
                if self.buf.len() > MAX_LINE {
                    self.buf.clear();
                    self.overlong = true;
                }
            }
            if piece.ends_with(b"\n") {
                if !self.overlong {
                    each(&String::from_utf8_lossy(&self.buf));
                }
                self.buf.clear();
                self.overlong = false;
            }
        }
    }

    /// The line begun and not yet ended.
    fn rest(&self) -> String {
        String::from_utf8_lossy(&self.buf).into_owned()
    }
}

/// Test names in the order first seen, without repeats, up to [`NAME_BUDGET`] bytes; past that
/// they are dropped and [`Names::cut`] says so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Names {
    order: Vec<String>,
    index: BTreeSet<String>,
    bytes: usize,
    budget: usize,
    /// Some names were dropped for the budget.
    pub cut: bool,
}

impl Default for Names {
    fn default() -> Self {
        Self::with_budget(NAME_BUDGET)
    }
}

impl Names {
    fn with_budget(budget: usize) -> Self {
        Self { order: Vec::new(), index: BTreeSet::new(), bytes: 0, budget, cut: false }
    }

    fn insert(&mut self, name: &str) {
        if self.index.contains(name) {
            return;
        }
        // kept twice (order and index)
        let cost = name.len().saturating_mul(2);
        if self.bytes.saturating_add(cost) > self.budget {
            self.cut = true;
            return;
        }
        self.bytes += cost;
        self.order.push(name.to_owned());
        self.index.insert(name.to_owned());
    }

    fn contains(&self, name: &str) -> bool {
        self.index.contains(name)
    }

    fn len(&self) -> usize {
        self.order.len()
    }

    fn iter(&self) -> impl Iterator<Item = &str> {
        self.order.iter().map(String::as_str)
    }

    fn clear(&mut self) {
        *self = Self::with_budget(self.budget);
    }
}

/// Whether `result`, what follows `test NAME ... `, is one of libtest's results.
fn is_result(result: &str) -> bool {
    let r = result.trim();
    matches!(r, "ok" | "FAILED" | "ignored")
        || r.starts_with("ignored, ")
        || r.starts_with("bench:")
        || r.starts_with("ok <")
        || r.starts_with("FAILED <")
        || r.starts_with("FAILED (")
}

/// `test NAME ... REST` (REST may be empty: a test a single-threaded run just started): the name
/// and the rest.
fn test_line(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix("test ")?;
    if let Some((name, result)) = rest.split_once(" ... ") {
        return Some((name, result));
    }
    rest.trim_end().strip_suffix(" ...").map(|name| (name, ""))
}

/// What a line of output meant for the clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Cargo started a test binary (`Running`, `Doc-tests`).
    Binary,
    /// A test binary started its tests (`running N tests`).
    Tests,
    Other,
}

/// What a test run's output said so far: the test binary cargo started last and, from libtest's
/// lines, how many tests it runs, which finished and which ran long.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// The test binary cargo started last, as its `Running` / `Doc-tests` line names it.
    pub binary: Option<String>,
    /// That binary's executable (the path in the `Running` line's parentheses).
    pub exe: Option<PathBuf>,
    /// `running N tests`.
    pub total: Option<usize>,
    /// The tests that reported a result (`test NAME ... ok`, `FAILED`, `ignored`, `bench:`).
    pub finished: Names,
    /// The tests libtest said had been running for over 60 seconds, in that order.
    pub slow: Names,
    /// The test a single-threaded run started (`test NAME ... `) and has no result for yet; the
    /// test's own output may come between.
    pub active: Option<String>,
    /// The unfinished last line of stdout: `test NAME ... ` while a single-threaded run runs NAME.
    pub pending: String,
    /// A `running N tests` line counted for the clock since cargo's last `Running` / `Doc-tests`
    /// line (or since the start): later ones are a test's own output and don't restart it.
    pub header_seen: bool,
}

impl Progress {
    /// Read one whole line of output.
    pub fn line(&mut self, raw: &str) -> Event {
        let clean = strip_ansi(raw);
        let line = clean.trim_end();
        let text = line.trim_start();
        // cargo right-aligns its status word, so its lines start with spaces
        let cargo_status = line.starts_with(' ');
        if let Some(rest) = text.strip_prefix("Running ").filter(|_| cargo_status) {
            let exe = rest.strip_suffix(')').and_then(|r| r.rsplit_once(" (")).map(|(_, path)| PathBuf::from(path));
            self.start_binary(rest.to_owned(), exe);
            return Event::Binary;
        }
        if let Some(rest) = text.strip_prefix("Doc-tests ").filter(|_| cargo_status) {
            self.start_binary(format!("doctests of {rest}"), None);
            return Event::Binary;
        }
        if let Some(rest) = text.strip_prefix("running ") {
            let mut words = rest.split_whitespace();
            if let (Some(n), Some("test" | "tests"), None) = (words.next().and_then(|n| n.parse().ok()), words.next(), words.next()) {
                self.reset();
                self.total = Some(n);
                // one per binary restarts the clock: uncaptured test output can print the same
                // line, and must not keep a hung binary alive. The binary's header can be read
                // before cargo's `Running` line for it (stdout and stderr are read apart); then
                // that `Running` line restarts the clock instead.
                if std::mem::replace(&mut self.header_seen, true) {
                    return Event::Other;
                }
                return Event::Tests;
            }
            return Event::Other;
        }
        if let Some((name, result)) = test_line(text) {
            if is_result(result) {
                self.finish(name);
            } else {
                // started; what follows is the test's own output (single-threaded, --nocapture)
                self.active = Some(name.to_owned());
            }
            return Event::Other;
        }
        if let Some((name, _)) = text.strip_prefix("test ").and_then(|r| r.split_once(" has been running for over ")) {
            self.slow.insert(name);
            return Event::Other;
        }
        // the result of the active test, after its output
        if is_result(text)
            && let Some(name) = self.active.take()
        {
            self.finished.insert(&name);
        }
        Event::Other
    }

    fn finish(&mut self, name: &str) {
        self.finished.insert(name);
        if self.active.as_deref() == Some(name) {
            self.active = None;
        }
    }

    /// Cargo started a test binary. The test lines stay until its `running N tests`: cargo's line
    /// comes on stderr and the binary's on stdout, read by two threads, so the first lines of the
    /// new binary can be read before cargo's.
    fn start_binary(&mut self, name: String, exe: Option<PathBuf>) {
        self.binary = Some(name);
        self.exe = exe;
        self.header_seen = false;
    }

    fn reset(&mut self) {
        self.total = None;
        self.finished.clear();
        self.slow.clear();
        self.active = None;
        self.pending.clear();
    }

    /// The tests still running: warned about as slow and not finished, then the one a
    /// single-threaded run started last.
    pub fn running(&self) -> Vec<String> {
        let mut running: Vec<String> = self.slow.iter().filter(|s| !self.finished.contains(s)).map(str::to_owned).collect();
        let pending = strip_ansi(&self.pending);
        let started = test_line(pending.trim_start()).filter(|(_, result)| !is_result(result)).map(|(name, _)| name);
        for name in [self.active.as_deref(), started].into_iter().flatten() {
            if !self.finished.contains(name) && !running.iter().any(|r| r == name) {
                running.push(name.to_owned());
            }
        }
        running
    }
}

/// When a run's time limit starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clock {
    /// When the process starts: a test binary run directly.
    Start,
    /// At each test binary cargo starts (its `Running` / `Doc-tests` line, and its own first `running
    /// N tests` line): the limit is per binary, and the build before the first isn't bounded.
    EachBinary,
}

/// The environment variable that marks every process one watched run starts (see the module
/// docs). Its name holds xtask's pid, a random number drawn once per xtask process and a run
/// counter, so it is this run's alone: nested runs keep each other's, and the leftovers of an
/// earlier xtask that had the same pid carry a different one.
pub struct Marker {
    key: String,
}

/// The value every marker has; a process is marked only by the exact entry `KEY=1`.
const MARK_VALUE: &str = "1";

/// A number drawn once per xtask process: std's randomly seeded hasher, fed the pid and the time.
fn process_nonce() -> u64 {
    static NONCE: OnceLock<u64> = OnceLock::new();
    *NONCE.get_or_init(|| {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u32(std::process::id());
        h.write_u128(SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        h.finish()
    })
}

impl Marker {
    fn new() -> Self {
        static RUNS: AtomicU64 = AtomicU64::new(0);
        Self::with(std::process::id(), process_nonce(), RUNS.fetch_add(1, Ordering::Relaxed))
    }

    fn with(pid: u32, nonce: u64, run: u64) -> Self {
        Self { key: format!("LIGHTCRAFT_XTASK_RUN_{pid}_{nonce:016x}_{run}") }
    }

    /// The exact environment entry that marks the run's processes.
    #[cfg(any(test, target_os = "linux"))]
    fn entry(&self) -> String {
        format!("{}={MARK_VALUE}", self.key)
    }
}

/// Spawn `cmd` with a fresh [`Marker`].
fn spawn_marked(cmd: &mut Command) -> std::io::Result<(Child, Marker)> {
    let marker = Marker::new();
    cmd.env(&marker.key, MARK_VALUE);
    Ok((cmd.spawn()?, marker))
}

/// What ends a run with all it started ([`kill_run`]).
struct Contained {
    marker: Marker,
    /// The leader of the run's process group, where its processes can't be held one by one.
    guard: Option<guard::Guard>,
    /// Why the run has no guard though it needed one: it is in xtask's own group.
    unguarded: Option<String>,
}

impl Contained {
    /// The run ended by itself: what it left behind lives on.
    fn release(self) {
        if let Some(guard) = self.guard {
            guard.release();
        }
    }
}

/// [`spawn_marked`], in the process group of a guard if `guarded` ([`needs_guard`]).
fn spawn_contained(cmd: &mut Command, guarded: bool) -> std::io::Result<(Child, Contained)> {
    let (guard, unguarded) = match guarded.then(|| guard::Guard::start(cmd)) {
        None => (None, None),
        Some(Ok(guard)) => (Some(guard), None),
        Some(Err(why)) => (None, Some(why)),
    };
    let (child, marker) = spawn_marked(cmd)?;
    Ok((child, Contained { marker, guard, unguarded }))
}

/// Set when a watched run runs out of time: the optional probes after it (the GPU probe, the
/// translation gaps report) are skipped, as what hung the tests would hang them too.
static TIMED_OUT: AtomicBool = AtomicBool::new(false);

/// Whether a watched run in this xtask process ran out of time.
pub fn any_timed_out() -> bool {
    TIMED_OUT.load(Ordering::Relaxed)
}

/// How a watched run ended.
#[derive(Debug)]
pub enum Ended {
    Exited(ExitStatus),
    /// Out of time: killed (what the kill did), with what its output said by then.
    TimedOut(Box<Progress>, String),
}

/// Where a watched run's output goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    /// Through to xtask's stdout and stderr, as it arrives.
    Stream,
    /// Kept: stdout up to [`CAPTURE_MAX`] bytes, the last [`STDERR_TAIL`] lines of stderr.
    Capture,
}

/// The most stdout a captured run keeps.
const CAPTURE_MAX: usize = 1 << 20;
/// How many of the last stderr lines a captured run keeps.
const STDERR_TAIL: usize = 20;

/// A watched run: how it ended and, when captured, its output.
#[derive(Debug)]
pub struct Watched {
    pub ended: Ended,
    pub stdout: String,
    pub stderr_tail: Vec<String>,
    /// The run's output wasn't done [`DRAIN`] after the run ended: a process it started still held
    /// a pipe open, or a reader was still writing to a stalled sink. From then on what is read is
    /// dropped, not shown (a write already under way still completes).
    pub held_open: bool,
}

struct Watch {
    progress: Progress,
    /// When the current limit started, `None` while it doesn't run.
    since: Option<Instant>,
    stdout: Vec<u8>,
    stderr_tail: std::collections::VecDeque<String>,
}

/// Where a streamed run's output goes (`true`: stdout): xtask's own stdout and stderr ([`stdio`]),
/// or a test's writer.
type Sink = Arc<dyn Fn(bool, &[u8]) + Send + Sync>;

/// xtask's stdout and stderr, flushed after each chunk.
fn stdio() -> Sink {
    Arc::new(|is_stdout, chunk| {
        if is_stdout {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(chunk).and_then(|()| out.flush());
        } else {
            let mut err = std::io::stderr().lock();
            let _ = err.write_all(chunk).and_then(|()| err.flush());
        }
    })
}

/// What a watched run's output readers share with [`watch`].
struct Shared {
    state: Mutex<Watch>,
    sink: Sink,
    /// Set once `watch` returns: from then on the readers drop what they read (see [`pump`]).
    closed: AtomicBool,
}

/// Run `cmd` with its output streamed through (or captured) and read for libtest's lines, until it
/// exits or `limit` runs out (timed as `clock` says); then kill it and every process it started.
pub fn watch(cmd: Command, limit: Duration, clock: Clock, output: Output) -> Result<Watched, String> {
    watch_into(cmd, limit, clock, output, stdio(), DRAIN, needs_guard())
}

/// [`watch`], streaming to `sink` and waiting `drain` for the output pipes to close after the run,
/// which is contained by a guard if `guarded`.
fn watch_into(
    mut cmd: Command,
    limit: Duration,
    clock: Clock,
    output: Output,
    sink: Sink,
    drain: Duration,
    guarded: bool,
) -> Result<Watched, String> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let (mut child, mut run) = spawn_contained(&mut cmd, guarded).map_err(|e| format!("failed to start: {e}"))?;
    let shared = Arc::new(Shared {
        state: Mutex::new(Watch {
            progress: Progress::default(),
            since: (clock == Clock::Start).then(Instant::now),
            stdout: Vec::new(),
            stderr_tail: std::collections::VecDeque::new(),
        }),
        sink,
        closed: AtomicBool::new(false),
    });
    let (done_tx, done_rx) = mpsc::channel();
    let mut readers = 0;
    let pipes: [(Option<Box<dyn Read + Send>>, bool); 2] = [
        (child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>), true),
        (child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>), false),
    ];
    for (pipe, is_stdout) in pipes {
        let Some(pipe) = pipe else { continue };
        let (reader, done) = (Arc::clone(&shared), done_tx.clone());
        let spawned = std::thread::Builder::new().name("xtask-output".into()).spawn(move || {
            pump(pipe, is_stdout, clock, output, &reader);
            let _ = done.send(());
        });
        if let Err(e) = spawned {
            shared.closed.store(true, Ordering::Release);
            kill_run(Some(&mut child), &mut run);
            return Err(format!("could not start a thread to read its output: {e}"));
        }
        readers += 1;
    }
    drop(done_tx);
    // Whether every reader was done (its pipe closed, its last write made) within `drain`. A
    // process the run started that outlives it may hold a pipe open longer: past `drain` the
    // readers stop forwarding (they keep reading, so that process never blocks on a full pipe),
    // and later binaries' and steps' output isn't interleaved with its, but for a write already
    // under way.
    let drained = |readers: usize| {
        let until = Instant::now() + drain;
        let closed = (0..readers).all(|_| done_rx.recv_timeout(until.saturating_duration_since(Instant::now())).is_ok());
        shared.closed.store(true, Ordering::Release);
        closed
    };
    let finish = |ended: Ended, held_open: bool| {
        let mut w = lock(&shared.state);
        let stdout = String::from_utf8_lossy(&std::mem::take(&mut w.stdout)).into_owned();
        Watched { ended, stdout, stderr_tail: w.stderr_tail.drain(..).collect(), held_open }
    };
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                run.release();
                let held_open = !drained(readers);
                return Ok(finish(Ended::Exited(status), held_open));
            }
            Ok(None) => {}
            Err(e) => {
                shared.closed.store(true, Ordering::Release);
                kill_run(Some(&mut child), &mut run);
                return Err(format!("waiting for it failed: {e}"));
            }
        }
        if lock(&shared.state).since.is_some_and(|since| since.elapsed() >= limit) {
            TIMED_OUT.store(true, Ordering::Relaxed);
            // not reaped yet (try_wait said it runs): its pid is still its own
            let killed = kill_run(Some(&mut child), &mut run);
            let held_open = !drained(readers);
            let progress = Box::new(lock(&shared.state).progress.clone());
            return Ok(finish(Ended::TimedOut(progress, killed), held_open));
        }
        std::thread::sleep(TICK);
    }
}

/// Copy `pipe` to the sink as it arrives (or keep it, bounded), feeding whole lines to the
/// progress. The sink is written outside the lock: a reader of xtask's output that stalls blocks
/// only this thread (and, through the pipe, the run), never [`watch`]'s check of the clock, so a
/// hung run is still killed on time. (xtask's own later writes to that stalled stream, the
/// timeout report say, block like any write to it until it is read again.) Under
/// [`Clock::EachBinary`] a stderr stalled past the limit can end a healthy run too: cargo's next
/// `Running` line isn't read, so the clock isn't restarted. Once `watch` has returned what is read
/// is dropped; a write already under way completes.
fn pump(mut pipe: Box<dyn Read + Send>, is_stdout: bool, clock: Clock, output: Output, shared: &Shared) {
    let mut buf = [0u8; 8192];
    let mut lines = Lines::default();
    loop {
        let n = match pipe.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        if shared.closed.load(Ordering::Acquire) {
            continue;
        }
        let chunk = buf.get(..n).unwrap_or_default();
        {
            let mut watch = lock(&shared.state);
            if output == Output::Capture && is_stdout {
                let room = CAPTURE_MAX.saturating_sub(watch.stdout.len());
                watch.stdout.extend_from_slice(chunk.get(..room.min(chunk.len())).unwrap_or_default());
            }
            lines.feed(chunk, |line| {
                let event = watch.progress.line(line);
                if clock == Clock::EachBinary && event != Event::Other {
                    watch.since = Some(Instant::now());
                }
                if output == Output::Capture && !is_stdout {
                    if watch.stderr_tail.len() >= STDERR_TAIL {
                        watch.stderr_tail.pop_front();
                    }
                    watch.stderr_tail.push_back(line.trim_end().to_owned());
                }
            });
            if is_stdout {
                watch.progress.pending = lines.rest();
            }
        }
        if output == Output::Stream && !shared.closed.load(Ordering::Acquire) {
            (shared.sink)(is_stdout, chunk);
        }
    }
}

/// The note when a run's output was still held open after it ended ([`Watched::held_open`]).
fn held_open_note() -> String {
    format!(
        "note: the run's output wasn't done {} after it ended (a process it started may still hold it open); xtask shows no more of it",
        show(DRAIN)
    )
}

/// Whether a NUL-separated environment block holds exactly `entry` (`KEY=VALUE`), not as part of
/// another variable's name or value.
#[cfg(any(test, target_os = "linux"))]
fn has_entry(environ: &[u8], entry: &str) -> bool {
    environ.split(|b| *b == 0).any(|var| var == entry.as_bytes())
}

/// A copy of `cmd`, a test binary's command (its program, arguments, directory and environment
/// changes), with `options` added before any `--`: libtest takes what follows one as filters.
fn with_options(cmd: &Command, options: &[&str]) -> Command {
    let mut c = Command::new(cmd.get_program());
    c.args(cmd.get_args().take_while(|a| *a != "--"));
    c.args(options);
    c.args(cmd.get_args().skip_while(|a| *a != "--"));
    run_as(&mut c, cmd);
    c
}

/// Have `c` run in `cmd`'s directory and with its environment changes.
fn run_as(c: &mut Command, cmd: &Command) {
    if let Some(dir) = cmd.get_current_dir() {
        c.current_dir(dir);
    }
    for (key, value) in cmd.get_envs() {
        match value {
            Some(v) => c.env(key, v),
            None => c.env_remove(key),
        };
    }
}

/// The tests a test binary would run (`--list`), as far as they were read.
#[derive(Debug)]
pub struct Listed {
    pub names: Names,
    /// The output passed [`LIST_MAX_BYTES`] or the names their budget: the list is incomplete.
    pub cut: bool,
}

/// The tests a timed-out test binary would run, for its report: [`list_run`] of `c` (the binary with
/// its arguments) plus `--list`, `None` when that fails.
fn list_tests(c: Command, limit: Duration, max_bytes: usize) -> Option<Listed> {
    list_run(with_options(&c, &["--list"]), limit, max_bytes, needs_guard()).ok()
}

/// The names of the tests a shard's test binary would run, from `cmd` (its `--list` run, arguments
/// included). `limit` is the test binaries' own, and this run gets at most [`SHARD_LIST_LIMIT`] of it
/// (`None`: no limit). The names are counted, so a list too long to keep whole is an error.
pub fn list_for_shard(mut cmd: Command, limit: Option<Duration>) -> Result<Vec<String>, String> {
    let Some(limit) = limit else {
        let out = cmd.output().map_err(|e| format!("failed to start: {e}"))?;
        if !out.status.success() {
            return Err(format!("exited with {}", out.status));
        }
        return Ok(String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.strip_suffix(": test")).map(str::to_owned).collect());
    };
    let listed = list_run(cmd, limit.min(SHARD_LIST_LIMIT), LIST_MAX_BYTES, needs_guard())?;
    if listed.cut {
        return Err("named more tests than xtask keeps".to_owned());
    }
    Ok(listed.names.iter().map(str::to_owned).collect())
}

/// Run `c`, a test binary's `--list`, and read the tests it names; the error says why it failed: it
/// didn't start, exited with an error, or took over `limit` from start to exit. At most `max_bytes`
/// of its output are read. Whatever it started is killed when it is done, early or not, including
/// processes that outlived it and hold its output open (by its guard if `guarded`).
fn list_run(mut c: Command, limit: Duration, max_bytes: usize, guarded: bool) -> Result<Listed, String> {
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let until = Instant::now() + limit;
    let (mut child, mut run) = spawn_contained(&mut c, guarded).map_err(|e| format!("failed to start: {e}"))?;
    let unread = || "gave no output to read".to_owned();
    let Some(mut stdout) = child.stdout.take() else {
        kill_run(Some(&mut child), &mut run);
        return Err(unread());
    };
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::Builder::new().name("xtask-list".into()).spawn(move || {
        let (mut names, mut lines, mut read, mut buf) = (Names::default(), Lines::default(), 0usize, [0u8; 8192]);
        let mut each = |line: &str| {
            if let Some(name) = line.trim_end().strip_suffix(": test") {
                names.insert(name);
            }
        };
        let mut cut = false;
        loop {
            let n = match stdout.read(&mut buf) {
                Ok(0) => {
                    // the last line may have no newline
                    each(&lines.rest());
                    break;
                }
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    let _ = tx.send(Err(format!("reading its output failed: {e}")));
                    return;
                }
            };
            let room = max_bytes.saturating_sub(read);
            let chunk = buf.get(..n.min(room)).unwrap_or_default();
            read = read.saturating_add(chunk.len());
            lines.feed(chunk, &mut each);
            if n > room {
                cut = true;
                break;
            }
        }
        let cut = cut || names.cut;
        let _ = tx.send(Ok(Listed { names, cut }));
    });
    if let Err(e) = reader {
        kill_run(Some(&mut child), &mut run);
        return Err(format!("could not start a thread to read its output: {e}"));
    }
    let (mut status, mut listed) = (None, None);
    // `None`: out of time
    let result = loop {
        if status.is_none() {
            match child.try_wait() {
                Ok(s) => status = s,
                Err(e) => break Some(Err(format!("waiting for it failed: {e}"))),
            }
        }
        if listed.is_none() {
            match rx.try_recv() {
                Ok(Ok(l)) => listed = Some(l),
                Ok(Err(e)) => break Some(Err(e)),
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => break Some(Err(unread())),
            }
        }
        match (status, listed.take()) {
            // read as much as it may: whatever more it writes (or how the cut pipe ends it) doesn't matter
            (_, Some(l)) if l.cut => break Some(Ok(l)),
            (Some(s), Some(l)) => break Some(if s.success() { Ok(l) } else { Err(format!("exited with {s}")) }),
            (_, l) => listed = l,
        }
        if Instant::now() >= until {
            break None;
        }
        std::thread::sleep(TICK);
    };
    // its pid is signalled only while it is unreaped; after that, only its group or the marked processes
    let killed = kill_run(if status.is_none() { Some(&mut child) } else { None }, &mut run);
    result.unwrap_or_else(|| {
        TIMED_OUT.store(true, Ordering::Relaxed);
        Err(format!("timed out after {} ({killed})", show(limit)))
    })
}

/// What to tell about a test binary that ran out of `limit`: the lines to print and the one-line
/// error. `listed` is every test it would run (`--list`), when known; `killed` what the kill did.
pub fn report(limit: Duration, binary: &str, progress: &Progress, listed: Option<&Listed>, killed: &str) -> (Vec<String>, String) {
    let running = progress.running();
    let mut lines = vec![format!("timed out after {}: {binary}", show(limit)), format!("  {killed}")];
    if running.is_empty() {
        lines.push("  no test was reported as running (libtest warns about a test after 60 s)".to_owned());
    } else {
        lines.push(format!("  still running: {}", running.join(", ")));
    }
    let never: Option<Vec<&str>> =
        listed.map(|l| l.names.iter().filter(|t| !progress.finished.contains(t) && !running.iter().any(|r| r.as_str() == *t)).collect());
    match (never, progress.total) {
        (Some(never), _) if !never.is_empty() => {
            let shown: Vec<&str> = never.iter().take(NAMED).copied().collect();
            let more = never.len().saturating_sub(NAMED);
            let more = if more > 0 { format!(" and {more} more") } else { String::new() };
            lines.push(format!(
                "  no result from {} other test(s) of {} (not started, or started less than 60 s before): {}{more}",
                never.len(),
                listed.map_or(0, |l| l.names.len()),
                shown.join(", ")
            ));
        }
        (None, Some(total)) => {
            lines.push(format!("  {} of {total} test(s) had finished", progress.finished.len().min(total)));
        }
        _ => {}
    }
    if listed.is_some_and(|l| l.cut) || progress.finished.cut || progress.slow.cut {
        lines.push("  (the output named more tests than xtask keeps, so these lists may be incomplete)".to_owned());
    }
    lines.push(format!("  {TEST_BINARY_TIMEOUT_ENV}=<minutes> changes the limit (0 for none)"));
    let still = if running.is_empty() { String::new() } else { format!(" (still running: {})", running.join(", ")) };
    (lines, format!("timed out after {}{still}", show(limit)))
}

fn print(lines: &[String]) {
    let mut err = std::io::stderr().lock();
    if !lines.is_empty() {
        // the killed binary's last line may have no end (`test NAME ... `)
        let _ = writeln!(err);
    }
    for line in lines {
        let _ = writeln!(err, "{line}");
    }
}

/// Whether `cmd`'s arguments already choose libtest's colours.
fn sets_color(cmd: &Command) -> bool {
    cmd.get_args().any(|a| a.to_str().is_some_and(|a| a == "--color" || a.starts_with("--color=")))
}

/// Run a test binary (`cmd`, already given its arguments) under `limit` (`None`: no limit, and the
/// output isn't piped). The error says how it ended: its exit status, the signal that killed it,
/// that it ran out of time (and the tests still running), or why it didn't start.
pub fn run_test_binary(cmd: Command, label: &str, limit: Option<Duration>) -> Result<(), String> {
    let mut lines = Vec::new();
    let result = test_binary(cmd, label, limit, &mut lines);
    print(&lines);
    result
}

/// [`run_test_binary`], with the timeout report added to `shown` rather than printed.
fn test_binary(mut cmd: Command, label: &str, limit: Option<Duration>, shown: &mut Vec<String>) -> Result<(), String> {
    let Some(limit) = limit else {
        let status = cmd.status().map_err(|e| format!("failed to start: {e}"))?;
        return if status.success() { Ok(()) } else { Err(crate::test::describe(status)) };
    };
    let lister = with_options(&cmd, &[]);
    // its stdout is a pipe now: keep libtest's colours when ours is a terminal
    if std::io::stdout().is_terminal() && !sets_color(&cmd) {
        cmd = with_options(&cmd, &["--color", "always"]);
    }
    let watched = watch(cmd, limit, Clock::Start, Output::Stream)?;
    if watched.held_open {
        shown.push(held_open_note());
    }
    match watched.ended {
        Ended::Exited(status) if status.success() => Ok(()),
        Ended::Exited(status) => Err(crate::test::describe(status)),
        Ended::TimedOut(progress, killed) => {
            let listed = list_tests(lister, LIST_LIMIT, LIST_MAX_BYTES);
            let (lines, error) = report(limit, label, &progress, listed.as_ref(), &killed);
            shown.extend(lines);
            Err(error)
        }
    }
}

/// `cmd`, a cargo command, made to print the `Running` lines the per-binary clock starts from, and
/// for test binaries only: no `-q` / `--quiet` nor `-v` / `-vv` / `--verbose` (which prints a `Running`
/// line for each compiler) among cargo's own arguments (those before `--`), and
/// `CARGO_TERM_QUIET=false` and `CARGO_TERM_VERBOSE=false` over any such setting in the environment
/// or cargo's config.
fn loud(cmd: &Command) -> Command {
    let mut c = Command::new(cmd.get_program());
    let mut cargos = true;
    for arg in cmd.get_args() {
        if arg == "--" {
            cargos = false;
        }
        if !(cargos && arg.to_str().is_some_and(|a| matches!(a, "-q" | "--quiet" | "-v" | "-vv" | "--verbose"))) {
            c.arg(arg);
        }
    }
    run_as(&mut c, cmd);
    c.env("CARGO_TERM_QUIET", "false").env("CARGO_TERM_VERBOSE", "false");
    c
}

/// What `cmd`, a cargo command, passes each test binary: its arguments after `--` (filters,
/// `--exact`, `--skip`, …), so the `--list` of a timed-out binary names only the tests the run
/// selected. A filter among cargo's own arguments (`cargo test NAME`) isn't seen: callers put it
/// after `--`.
fn lister_args(cmd: &Command) -> Vec<std::ffi::OsString> {
    cmd.get_args().skip_while(|a| *a != "--").skip(1).map(std::ffi::OsStr::to_os_string).collect()
}

/// The `cargo metadata` of the workspace `cmd`, a cargo command, runs in.
fn metadata_of(cmd: &Command) -> Command {
    let mut c = Command::new(cmd.get_program());
    c.args(["metadata", "--format-version", "1", "--no-deps"]);
    run_as(&mut c, cmd);
    c
}

/// `exe`, which a line like cargo's `Running` named, if it is a test binary cargo built where
/// `metadata` ([`metadata_of`] the run) says this run's are; `None` when it isn't or can't be told. A
/// test can print such a line too, naming any program.
fn cargo_test_binary(metadata: Command, exe: &Path) -> Option<PathBuf> {
    let exe = metadata.get_current_dir().map_or_else(|| exe.to_path_buf(), |dir| dir.join(exe)).canonicalize().ok()?;
    let found = watch(metadata, LIST_LIMIT, Clock::Start, Output::Capture).ok()?;
    if !matches!(found.ended, Ended::Exited(status) if status.success()) {
        return None;
    }
    let found: serde_json::Value = serde_json::from_str(&found.stdout).ok()?;
    // where cargo builds, which is the target directory unless `build.build-dir` is set
    let dir = found.get("build_directory").or_else(|| found.get("target_directory"))?.as_str()?;
    (exe.starts_with(Path::new(dir).canonicalize().ok()?) && is_test_build(&exe)?).then_some(exe)
}

/// Whether cargo built `exe`, `<crate>-<hash>`, as a test binary rather than an app or an example: the
/// fingerprint directory of that build holds a `test-<kind>-<target>` file for that crate. Cargo 1.100
/// and later keep both in `<profile>/build/<package>/<hash>/`, as `out/<exe>` and `fingerprint/`; older
/// ones have `<profile>/deps/<exe>` and `<profile>/.fingerprint/<package>-<hash>/`. The whole file name
/// counts, so another file with a test's hash isn't one.
fn is_test_build(exe: &Path) -> Option<bool> {
    let (krate, hash) = exe.file_name()?.to_str()?.strip_suffix(std::env::consts::EXE_SUFFIX)?.rsplit_once('-')?;
    let of_crate = |file: &str| {
        let target = file.strip_prefix("test-")?;
        let name = ["lib-", "bin-", "integration-test-", "example-", "bench-"].iter().find_map(|kind| target.strip_prefix(kind))?;
        Some(name.replace('-', "_") == krate)
    };
    let holds_test = |fingerprint: PathBuf| {
        fingerprint.read_dir().is_ok_and(|files| files.flatten().any(|f| f.file_name().to_str().and_then(of_crate) == Some(true)))
    };
    let dir = exe.parent()?.parent()?;
    if dir.file_name()? == hash {
        return Some(holds_test(dir.join("fingerprint")));
    }
    let mut builds = dir.join(".fingerprint").read_dir().ok()?.flatten();
    Some(builds.any(|b| b.file_name().to_str().and_then(|n| n.rsplit_once('-')).is_some_and(|(_, h)| h == hash) && holds_test(b.path())))
}

/// Whether `cmd` is a `cargo nextest` command.
fn is_nextest(cmd: &Command) -> bool {
    cmd.get_args().next().is_some_and(|a| a == "nextest")
}

/// Run `cmd`, a `cargo test` (or `cargo nextest run`) command, with each test binary it starts
/// under `limit` ([`Clock::EachBinary`]; `None`: no limit, and the output isn't piped). Nextest runs
/// without it: its many processes would share one clock, started by the first `running 1 test` it
/// shows (a failed test's output, `--no-capture`) and restarted by none.
pub fn run_cargo_tests(cmd: Command, limit: Option<Duration>) -> Result<(), String> {
    let mut lines = Vec::new();
    let result = cargo_tests(cmd, limit, &mut lines);
    print(&lines);
    result
}

/// [`run_cargo_tests`], with the timeout report added to `shown` rather than printed.
fn cargo_tests(cmd: Command, limit: Option<Duration>, shown: &mut Vec<String>) -> Result<(), String> {
    let mut cmd = cmd;
    let Some(limit) = limit.filter(|_| !is_nextest(&cmd)) else {
        let status = cmd.status().map_err(|e| format!("failed to spawn: {e}"))?;
        return if status.success() { Ok(()) } else { Err(format!("exited with {status}")) };
    };
    let mut cmd = loud(&cmd);
    // cargo's stderr is a pipe now: keep its colours when ours is a terminal
    if std::io::stderr().is_terminal() && std::env::var_os("CARGO_TERM_COLOR").is_none() {
        cmd.env("CARGO_TERM_COLOR", "always");
    }
    let (metadata, filters) = (metadata_of(&cmd), lister_args(&cmd));
    let watched = watch(cmd, limit, Clock::EachBinary, Output::Stream)?;
    if watched.held_open {
        shown.push(held_open_note());
    }
    match watched.ended {
        Ended::Exited(status) if status.success() => Ok(()),
        Ended::Exited(status) => Err(format!("exited with {status}")),
        Ended::TimedOut(progress, killed) => {
            let listed = progress.exe.as_ref().and_then(|exe| cargo_test_binary(metadata, exe)).and_then(|exe| {
                let mut lister = Command::new(exe);
                lister.args(&filters);
                list_tests(lister, LIST_LIMIT, LIST_MAX_BYTES)
            });
            let binary = progress.binary.clone().unwrap_or_else(|| "a test binary".to_owned());
            let (lines, error) = report(limit, &binary, &progress, listed.as_ref(), &killed);
            shown.extend(lines);
            Err(format!("{error}: {binary}"))
        }
    }
}

/// The longest a probe of the machine (the GPU probe) may run, per test binary it starts.
const PROBE_LIMIT: Duration = Duration::from_secs(5 * 60);

/// The limit of a probe: [`PROBE_LIMIT`], or the test binaries' limit when that is shorter. A
/// probe is optional, so it keeps its own limit when the tests have none.
pub fn probe_limit(test_limit: Option<Duration>) -> Duration {
    test_limit.map_or(PROBE_LIMIT, |l| l.min(PROBE_LIMIT))
}

/// A captured cargo run: how it ended (`Err`: out of time, and what was killed) and its output.
#[derive(Debug)]
pub struct Captured {
    pub status: Result<ExitStatus, String>,
    pub stdout: String,
    pub stderr_tail: Vec<String>,
}

/// Run `cmd`, a cargo command that runs test binaries, with its output kept rather than shown
/// ([`Output::Capture`]) and each test binary it starts under `limit`, as [`run_cargo_tests`] does.
pub fn capture_cargo(cmd: &Command, limit: Duration) -> Result<Captured, String> {
    let watched = watch(loud(cmd), limit, Clock::EachBinary, Output::Capture)?;
    let status = match watched.ended {
        Ended::Exited(status) => Ok(status),
        Ended::TimedOut(progress, killed) => {
            let binary = progress.binary.clone().unwrap_or_else(|| "a test binary".to_owned());
            Err(format!("timed out after {}: {binary} ({killed})", show(limit)))
        }
    };
    Ok(Captured { status, stdout: watched.stdout, stderr_tail: watched.stderr_tail })
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) const MIN: Duration = Duration::from_secs(60);

    #[test]
    fn limits_parse_as_minutes_and_hostile_values_are_errors() {
        let p = |v: Option<&str>| parse_minutes("V", v, 30);
        assert_eq!(p(None), Ok(Some(MIN * 30)), "unset: the default");
        assert_eq!(p(Some("  ")), Ok(Some(MIN * 30)), "blank: the default");
        assert_eq!(p(Some("45")), Ok(Some(MIN * 45)));
        assert_eq!(p(Some(" 0.5 ")), Ok(Some(Duration::from_secs(30))));
        assert_eq!(p(Some("1e1")), Ok(Some(MIN * 10)));
        for none in ["0", "0.0", "-0", "off", "OFF", "none", "never"] {
            assert_eq!(p(Some(none)), Ok(None), "{none}");
        }
        for bad in ["-1", "abc", "30m", "NaN", "inf", "-inf", "1e300", "10081", "18446744073709551616"] {
            let err = p(Some(bad)).unwrap_err();
            assert!(err.starts_with(&format!("V={bad}:")) && err.contains("0 or off for no limit"), "{err}");
        }
        assert_eq!(p(Some("10080")), Ok(Some(MIN * 10080)), "a week is allowed");
        assert_eq!(parse_minutes("V", None, u64::MAX), Ok(Some(Duration::from_secs(u64::MAX))), "saturates");
    }

    #[test]
    fn limits_show_in_minutes_seconds_or_milliseconds() {
        assert_eq!(show(MIN * 30), "30 min");
        assert_eq!(show(Duration::from_secs(90)), "1.5 min");
        assert_eq!(show(Duration::from_secs(20)), "20 s");
        assert_eq!(show(Duration::from_secs(61)), "61 s");
        assert_eq!(show(Duration::from_millis(1200)), "1.2 s");
        assert_eq!(show(Duration::from_millis(300)), "300 ms");
    }

    #[test]
    fn reads_libtest_and_cargo_lines() {
        let mut p = Progress::default();
        assert_eq!(p.line("     Running unittests src/lib.rs (target/debug/deps/geom-1a2b)\n"), Event::Binary);
        assert_eq!(p.binary.as_deref(), Some("unittests src/lib.rs (target/debug/deps/geom-1a2b)"));
        assert_eq!(p.exe, Some(PathBuf::from("target/debug/deps/geom-1a2b")));
        assert_eq!(p.line("running 4 tests"), Event::Tests);
        assert_eq!(p.total, Some(4));
        p.line("test a::one ... ok");
        p.line("test a::two ... \u{1b}[31mFAILED\u{1b}[0m");
        p.line("test a::three has been running for over 60 seconds");
        p.line("test a::four has been running for over 60 seconds");
        p.line("test a::four ... ok");
        p.line("test result: FAILED. 2 passed; 1 failed");
        assert_eq!(p.line("Running is not cargo's when it starts the line"), Event::Other);
        assert_eq!(p.finished.iter().collect::<BTreeSet<_>>(), BTreeSet::from(["a::four", "a::one", "a::two"]));
        assert_eq!(p.running(), ["a::three"], "warned about and not finished");
        assert_eq!(p.line("\u{1b}[1m\u{1b}[92m   Doc-tests\u{1b}[0m lightcraft_geom"), Event::Binary, "coloured, as with CARGO_TERM_COLOR=always");
        assert_eq!(p.binary.as_deref(), Some("doctests of lightcraft_geom"));
        assert_eq!(p.exe, None);
        assert_eq!(p.total, Some(4), "the test lines stay until the new binary's own `running` line");
        p.line("running 1 test");
        assert_eq!((p.total, p.finished.len(), p.running().len()), (Some(1), 0, 0), "which starts afresh");
        p.pending = "test src/lib.rs - f (line 3) ... ".to_owned();
        assert_eq!(p.running(), ["src/lib.rs - f (line 3)"], "a single-threaded run prints the name as the test starts");
    }

    #[test]
    fn only_libtest_results_finish_a_test_and_its_output_between_does_not() {
        let mut p = Progress::default();
        p.line("running 5 tests");
        // single-threaded --nocapture: the test's output follows its name on the same line
        p.line("test a::hang ... connecting to server");
        p.line("still connecting");
        p.line("test a::hang has been running for over 60 seconds");
        assert!(!p.finished.contains("a::hang"));
        assert_eq!(p.running(), ["a::hang"]);
        // the result on a line of its own, after the output
        p.line("ok");
        assert!(p.finished.contains("a::hang") && p.running().is_empty());
        p.line("test b ... ");
        p.line("log line");
        p.line("FAILED");
        p.line("test c ... ignored, needs a GPU");
        p.line("test d ... bench:      1,234 ns/iter (+/- 56)");
        p.line("test e ... ok <0.003s>");
        assert_eq!(p.finished.iter().collect::<Vec<_>>(), ["a::hang", "b", "c", "d", "e"]);
        p.line("ok");
        assert_eq!(p.finished.len(), 5, "a stray result with no test running is nobody's");
        for not_a_result in ["okay", "ok then", "FAILED to connect", "ignoredx"] {
            assert!(!is_result(not_a_result), "{not_a_result}");
        }
    }

    #[test]
    fn what_is_kept_of_the_output_is_bounded() {
        let mut names = Names::with_budget(100);
        for i in 0..100 {
            names.insert(&format!("test_{i:03}"));
        }
        assert!(names.cut && names.len() == 6, "{} names kept (16 bytes each)", names.len());
        names.insert("test_000");
        assert_eq!(names.len(), 6, "no repeats");
        let mut lines = Lines::default();
        let mut seen = Vec::new();
        let long = vec![b'x'; MAX_LINE + 10];
        lines.feed(&long, |l| seen.push(l.len()));
        assert!(lines.rest().is_empty(), "an overlong line isn't kept");
        lines.feed(b"xx\nshort\npart", |l| seen.push(l.len()));
        assert_eq!(seen, [6], "the overlong line is skipped to its end; `short` is read");
        assert_eq!(lines.rest(), "part");
    }

    #[test]
    fn a_marker_is_an_exact_environment_entry_of_this_process_and_run() {
        let m = Marker::with(42, 0xabc, 3);
        assert_eq!(m.entry(), "LIGHTCRAFT_XTASK_RUN_42_0000000000000abc_3=1");
        let env = |vars: &[&str]| vars.join("\0").into_bytes();
        assert!(has_entry(&env(&["HOME=/h", &m.entry(), "PATH=/bin"]), &m.entry()));
        assert!(!has_entry(&env(&[&format!("OTHER={}", m.entry())]), &m.entry()), "another variable's value");
        assert!(!has_entry(&env(&[&format!("X{}", m.entry())]), &m.entry()), "another variable's name");
        assert!(!has_entry(&env(&[&format!("{}0", m.entry())]), &m.entry()), "another value");
        assert!(!has_entry(&env(&[&Marker::with(42, 0xabd, 3).entry()]), &m.entry()), "the same pid and run of another xtask");
        let (a, b) = (Marker::new(), Marker::new());
        assert_ne!(a.entry(), b.entry(), "each run its own");
        assert!(a.key.starts_with(&format!("LIGHTCRAFT_XTASK_RUN_{}_{:016x}_", std::process::id(), process_nonce())));
    }

    /// Only a process carrying the exact entry is found: not one with the text in an argument, in
    /// another variable, or with an earlier xtask's marker of the same pid.
    #[cfg(target_os = "linux")]
    #[test]
    fn only_processes_with_the_exact_marker_are_found() {
        if let Err(e) = kill::proc_pids() {
            lightcraft_testkit::skip!(System, "{e}");
            return;
        }
        let marker = Marker::new();
        let stale = Marker::with(std::process::id(), process_nonce() ^ 1, 0);
        let spawn = |args: &[&str], env: Option<(&str, &str)>| {
            let mut c = Command::new("/bin/sh");
            // `read` is a builtin: the shell itself waits, with these arguments and environment
            c.args(["-c", "read x"]).args(args).stdin(Stdio::piped()).stdout(Stdio::null());
            if let Some((k, v)) = env {
                c.env(k, v);
            }
            c.spawn().unwrap()
        };
        let mut ours = spawn(&[], Some((&marker.key, MARK_VALUE)));
        let other_value = format!("x {}", marker.entry());
        let mut decoys = [
            spawn(&["sh", &marker.entry()], None),
            spawn(&[], Some(("OTHER", &other_value))),
            spawn(&[], Some((&stale.key, MARK_VALUE))),
            spawn(&[], Some((&marker.key, "2"))),
        ];
        let until = Instant::now() + Duration::from_secs(10);
        while kill::marked(&marker.entry()).is_empty() && Instant::now() < until {
            std::thread::sleep(TICK);
        }
        // give the decoys time to start too, then look again
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(kill::marked(&marker.entry()), [ours.id()]);
        for c in decoys.iter_mut().chain([&mut ours]) {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    #[test]
    fn the_report_names_the_binary_the_running_tests_and_the_rest() {
        let mut p = Progress::default();
        for l in ["running 4 tests", "test a ... ok", "test b has been running for over 60 seconds"] {
            p.line(l);
        }
        let mut names = Names::default();
        for n in ["a", "b", "c", "d"] {
            names.insert(n);
        }
        let listed = Listed { names, cut: false };
        let (lines, error) = report(MIN * 30, "geom (geom-1)", &p, Some(&listed), "killed it");
        assert_eq!(error, "timed out after 30 min (still running: b)");
        let text = lines.join("\n");
        assert!(text.starts_with("timed out after 30 min: geom (geom-1)\n  killed it\n"), "{text}");
        assert!(text.contains("still running: b") && text.contains("no result from 2 other test(s) of 4") && text.contains(": c, d"), "{text}");
        assert!(text.contains(TEST_BINARY_TIMEOUT_ENV) && !text.contains("incomplete"), "{text}");
        let (lines, _) = report(MIN, "x", &p, None, "");
        assert!(lines.join("\n").contains("1 of 4 test(s) had finished"), "without --list: {lines:?}");
        let mut names = Names::default();
        for i in 0..30 {
            names.insert(&format!("t{i}"));
        }
        let (lines, _) = report(MIN, "x", &Progress::default(), Some(&Listed { names, cut: true }), "");
        let text = lines.join("\n");
        assert!(text.contains("no test was reported as running") && text.contains("t19 and 10 more") && !text.contains("t20"), "{text}");
        assert!(text.contains("may be incomplete"), "a cut list says so: {text}");
    }

    #[test]
    fn loud_cargo_drops_quiet_flags_before_the_separator_and_overrides_the_config() {
        let mut c = Command::new("cargo");
        c.args(["test", "-q", "--workspace", "--quiet", "--", "-q", "--quiet"]).env("CARGO_TERM_QUIET", "true").env("X", "1");
        let l = loud(&c);
        assert_eq!(l.get_args().collect::<Vec<_>>(), ["test", "--workspace", "--", "-q", "--quiet"], "the test binaries' -q stays");
        let envs: Vec<_> = l.get_envs().collect();
        assert!(envs.contains(&(std::ffi::OsStr::new("CARGO_TERM_QUIET"), Some(std::ffi::OsStr::new("false")))), "{envs:?}");
        assert!(envs.contains(&(std::ffi::OsStr::new("X"), Some(std::ffi::OsStr::new("1")))));
    }

    /// Whether a process a script starts runs, told by a named pipe it holds open (`3>'PATH'`) rather
    /// than by its pid, which names another process in the `/proc` of another PID namespace.
    #[cfg(unix)]
    pub(super) struct Lifeline {
        started: mpsc::Receiver<()>,
        ended: mpsc::Receiver<()>,
        seen: std::cell::Cell<bool>,
    }

    #[cfg(unix)]
    impl Lifeline {
        pub(super) fn new(path: &Path) -> Self {
            assert!(Command::new("mkfifo").arg(path).status().unwrap().success());
            let ((start, started), (end, ended)) = (mpsc::channel(), mpsc::channel());
            let path = path.to_path_buf();
            std::thread::spawn(move || {
                // waits for the process to open its end
                let mut pipe = std::fs::File::open(path).unwrap();
                let _ = start.send(());
                // ends once it, and whatever inherited the pipe from it, has exited
                pipe.read_to_end(&mut Vec::new()).unwrap();
                let _ = end.send(());
            });
            Self { started, ended, seen: std::cell::Cell::new(false) }
        }

        /// Whether it started (waited for) and hasn't ended.
        pub(super) fn runs(&self) -> bool {
            self.seen.set(self.seen.get() || self.started.recv_timeout(Duration::from_secs(10)).is_ok());
            self.seen.get() && self.ended.try_recv().is_err()
        }

        /// Whether it started and ended, waited for.
        pub(super) fn ends(&self) -> bool {
            self.ended.recv_timeout(Duration::from_secs(10)).is_ok()
        }
    }

    /// A directory this test made, only its user's. Dropped, also when the test fails, it is removed with
    /// what is in it, which ends the processes that wait for that.
    #[cfg(unix)]
    pub(super) struct Scratch(PathBuf);

    #[cfg(unix)]
    impl Scratch {
        pub(super) fn new(name: &str) -> Self {
            let base = std::env::temp_dir().join(format!("xtask-deadline-{name}-{}", std::process::id()));
            Self::first_free((0..).map(|n: u32| base.with_added_extension(n.to_string())))
        }

        /// The first of `candidates` that nobody has made yet: one that exists, a link included, is left alone.
        fn first_free(mut candidates: impl Iterator<Item = PathBuf>) -> Self {
            use std::os::unix::fs::DirBuilderExt;
            let made = candidates.find(|dir| match std::fs::DirBuilder::new().mode(0o700).create(dir) {
                Ok(()) => true,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
                Err(e) => panic!("{}: {e}", dir.display()),
            });
            Self(made.unwrap())
        }
    }

    #[cfg(unix)]
    impl std::ops::Deref for Scratch {
        type Target = Path;

        fn deref(&self) -> &Path {
            &self.0
        }
    }

    #[cfg(unix)]
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// One left by an earlier process with this one's id, say, is neither used nor removed.
    #[cfg(unix)]
    #[test]
    fn a_scratch_directory_is_never_one_that_exists() {
        let parent = Scratch::new("scratch");
        let (taken, free) = (parent.join("taken"), parent.join("free"));
        std::fs::create_dir(&taken).unwrap();
        std::fs::write(taken.join("sentinel"), b"sentinel").unwrap();
        let made = Scratch::first_free([taken.clone(), free.clone()].into_iter());
        assert_eq!(*made, *free);
        drop(made);
        assert!(!free.exists(), "the one made here is removed");
        assert_eq!(std::fs::read(taken.join("sentinel")).unwrap(), b"sentinel");
    }

    #[cfg(unix)]
    pub(super) fn sh(script: &str) -> Command {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", script]);
        c
    }

    #[cfg(unix)]
    #[test]
    fn a_hung_binary_is_killed_with_the_processes_it_started_and_named() {
        let dir = Scratch::new("hung");
        let pipe = dir.join("grandchild");
        let grandchild = Lifeline::new(&pipe);
        // a "test binary" that reports one test, warns about another, starts a grandchild and hangs;
        // `sh -c SCRIPT --list` (how the report lists the tests) sets $0 to `--list`
        let script = format!(
            "case \"$0\" in --list) printf 'a: test\\nb: test\\nc: test\\n\\n3 tests, 0 benchmarks\\n'; exit;; esac; \
             printf 'running 3 tests\\ntest a ... ok\\ntest b has been running for over 60 seconds\\n'; \
             sleep 300 3>'{}' & wait",
            pipe.display()
        );
        let t = Instant::now();
        let mut shown = Vec::new();
        let err = test_binary(sh(&script), "fake (sh)", Some(Duration::from_secs(2)), &mut shown).unwrap_err();
        assert!(t.elapsed() < Duration::from_secs(14), "the limit ended it, and --list answered: {:?}", t.elapsed());
        assert_eq!(err, "timed out after 2 s (still running: b)");
        let shown = shown.join("\n");
        let killed = if needs_guard() { "all that was in its process group" } else { "the 1 process(es) it started" };
        assert!(shown.starts_with(&format!("timed out after 2 s: fake (sh)\n  killed it and {killed}")), "{shown}");
        assert!(shown.contains("no result from 1 other test(s) of 3") && shown.ends_with("(0 for none)"), "c, from --list: {shown}");
        assert!(grandchild.ends(), "the sleep it started was killed too");
    }

    #[cfg(unix)]
    #[test]
    fn a_process_that_outlived_its_parent_is_killed_too() {
        let dir = Scratch::new("orphan");
        let pipe = dir.join("orphan");
        let orphan = Lifeline::new(&pipe);
        // the subshell starts a sleep and exits: the sleep is reparented, no longer a descendant
        let script = format!("case \"$0\" in --list) exit;; esac; (sleep 300 3>'{}' &); sleep 300", pipe.display());
        let mut shown = Vec::new();
        let err = test_binary(sh(&script), "fake (sh)", Some(Duration::from_secs(1)), &mut shown).unwrap_err();
        assert!(err.starts_with("timed out after 1 s"), "{err}");
        assert!(orphan.ends(), "the reparented sleep was found by its marker and killed: {shown:?}");
        let killed = shown.get(1).cloned().unwrap_or_default();
        assert!(needs_guard() || (killed.contains("2 process(es)") && killed.contains("reparented ones too")), "{killed}");
        assert!(!killed.contains("still alive"), "{killed}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_binary_that_started_nothing_is_reported_as_such() {
        if needs_guard() {
            lightcraft_testkit::skip!(System, "what the run started is counted through pidfds, and there are none here");
            return;
        }
        let mut shown = Vec::new();
        let script = "case \"$0\" in --list) exit;; esac; exec sleep 300";
        assert!(test_binary(sh(script), "fake", Some(Duration::from_millis(500)), &mut shown).is_err());
        assert_eq!(
            shown.get(1).map(String::as_str),
            Some("  killed it; it had started no other process (looked for in its process tree and by the run's environment marker)")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_list_run_that_hangs_is_bounded_and_killed() {
        let dir = Scratch::new("list");
        let pipe = dir.join("list");
        let started = Lifeline::new(&pipe);
        // closes its stdout, so the output is done, but never exits
        let script = format!("exec >&-; sleep 300 3>'{}' & wait", pipe.display());
        let t = Instant::now();
        assert!(list_tests(sh(&script), Duration::from_secs(1), LIST_MAX_BYTES).is_none());
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        assert!(started.ends(), "what it started was killed");
    }

    /// A `--list` run that exits but leaves a process holding its output: past the deadline that
    /// process is killed by its marker or its group (the exited run's own pid is not signalled).
    #[cfg(unix)]
    #[test]
    fn what_an_exited_list_run_left_behind_is_killed() {
        let dir = Scratch::new("list-left");
        let (hung, cut) = (dir.join("hung"), dir.join("cut"));
        let (hung_sleep, cut_sleep) = (Lifeline::new(&hung), Lifeline::new(&cut));
        // (the script opens the pipe before it goes on: a sleep killed before it opened its own end never started)
        let script = format!("exec 3>'{}'; sleep 300 & exit 0", hung.display());
        let t = Instant::now();
        assert!(list_tests(sh(&script), Duration::from_secs(1), LIST_MAX_BYTES).is_none(), "its output never ended");
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        assert!(hung_sleep.ends(), "the sleep holding its output was killed");
        // the same when the output is cut short
        let script = format!("exec 3>'{}'; sleep 300 & i=0; while [ $i -lt 1000 ]; do echo \"t$i: test\"; i=$((i+1)); done; exit 0", cut.display());
        assert!(list_tests(sh(&script), MIN, 1000).is_some_and(|l| l.cut));
        assert!(cut_sleep.ends(), "the sleep of a cut list was killed");
    }

    #[cfg(unix)]
    #[test]
    fn a_captured_cargo_run_is_bounded_and_keeps_its_output() {
        let ok = capture_cargo(&sh("echo 'gpu_probe: {}'; echo warn >&2; echo last >&2"), MIN).unwrap();
        assert!(ok.status.as_ref().is_ok_and(ExitStatus::success));
        assert_eq!((ok.stdout.as_str(), ok.stderr_tail.as_slice()), ("gpu_probe: {}\n", ["warn".to_owned(), "last".to_owned()].as_slice()));
        // a probe whose GPU never answers: the binary cargo started hangs
        let script = "echo '     Running tests/it/main.rs (target/debug/deps/it-2)' >&2; i=0; \
            while [ $i -lt 30 ]; do echo \"line $i\" >&2; i=$((i+1)); done; head -c 3000000 /dev/zero; sleep 300";
        let t = Instant::now();
        let hung = capture_cargo(&sh(script), Duration::from_secs(1)).unwrap();
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        let err = hung.status.unwrap_err();
        assert!(err.starts_with("timed out after 1 s: tests/it/main.rs (target/debug/deps/it-2) (killed it"), "{err}");
        assert_eq!(hung.stdout.len(), CAPTURE_MAX, "stdout is kept up to its cap");
        assert_eq!(hung.stderr_tail.len(), STDERR_TAIL);
        assert_eq!(hung.stderr_tail.last().map(String::as_str), Some("line 29"));
        assert!(any_timed_out(), "the optional probes after it are skipped");
        assert_eq!(probe_limit(None), PROBE_LIMIT);
        assert_eq!(probe_limit(Some(MIN)), MIN);
        assert_eq!(probe_limit(Some(MIN * 60)), PROBE_LIMIT);
    }

    #[cfg(unix)]
    #[test]
    fn a_list_run_is_read_only_so_far() {
        let listed = list_tests(sh("i=0; while [ $i -lt 1000 ]; do echo \"t$i: test\"; i=$((i+1)); done"), MIN, 1000).unwrap();
        assert!(listed.cut && listed.names.len() > 50 && listed.names.len() < 200, "{} names", listed.names.len());
        assert_eq!(listed.names.iter().next(), Some("t0"));
        let listed = list_tests(sh("echo 'a: test'; echo 'b: bench'; echo; echo '1 test, 1 benchmark'"), MIN, LIST_MAX_BYTES).unwrap();
        assert_eq!((listed.names.iter().collect::<Vec<_>>(), listed.cut), (vec!["a"], false));
        assert!(list_tests(sh("echo 'a: test'; exit 1"), MIN, LIST_MAX_BYTES).is_none(), "a failed --list lists nothing");
        // a shard skips a binary that lists no tests, so the last line counts without its newline too
        assert_eq!(list_for_shard(sh("printf 'a: test'"), Some(MIN)), Ok(vec!["a".to_owned()]));
    }

    #[cfg(unix)]
    #[test]
    fn a_binary_that_ends_in_time_passes_or_fails_as_before() {
        let run = |script: &str| run_test_binary(sh(script), "fake (sh)", Some(MIN));
        assert_eq!(run("echo running 0 tests"), Ok(()));
        assert_eq!(run("exit 3"), Err("exit status: 3".to_owned()));
        assert!(run("kill -9 $$").unwrap_err().contains("SIGKILL"));
    }

    #[cfg(unix)]
    #[test]
    fn under_cargo_each_binary_gets_the_limit_and_the_build_does_not_count() {
        // the "build" outlasts the limit, then each "binary" finishes in time
        let script = "sleep 1; \
            echo '     Running unittests src/lib.rs (target/debug/deps/a-1)' >&2; echo 'running 1 test'; echo 'test x ... ok'; \
            echo '     Running tests/it/main.rs (target/debug/deps/it-2)' >&2; echo 'running 0 tests'";
        assert_eq!(run_cargo_tests(sh(script), Some(Duration::from_millis(500))), Ok(()));

        let dir = Scratch::new("cargo");
        let pipe = dir.join("binary");
        let binary = Lifeline::new(&pipe);
        let script = format!(
            "echo '     Running tests/it/main.rs (target/debug/deps/it-2)' >&2; \
             sh -c 'echo running 2 tests; printf \"test slow ... \"; sleep 300' 3>'{}' & wait",
            pipe.display()
        );
        let mut shown = Vec::new();
        let err = cargo_tests(sh(&script), Some(Duration::from_secs(2)), &mut shown).unwrap_err();
        assert!(shown.first().is_some_and(|l| l.starts_with("timed out after 2 s: tests/it/main.rs")), "{shown:?}");
        assert_eq!(err, "timed out after 2 s (still running: slow): tests/it/main.rs (target/debug/deps/it-2)");
        assert!(binary.ends(), "the test binary cargo started was killed too");
    }

    #[cfg(unix)]
    #[test]
    fn a_quiet_or_verbose_cargo_configuration_still_starts_the_clock_at_the_binary() {
        // a "cargo" that prints no Running line when quiet (-q or CARGO_TERM_QUIET=true), then
        // starts a binary that hangs before it prints anything
        let script = "quiet=; for a in \"$@\"; do [ \"$a\" = -q ] && quiet=1; done; [ \"$CARGO_TERM_QUIET\" = true ] && quiet=1; \
            [ -z \"$quiet\" ] && echo '     Running tests/it/main.rs (target/debug/deps/it-2)' >&2; sleep 300";
        let mut c = sh(script);
        c.args(["cargo", "test", "-q"]).env("CARGO_TERM_QUIET", "true");
        let t = Instant::now();
        let err = cargo_tests(c, Some(Duration::from_secs(1)), &mut Vec::new()).unwrap_err();
        assert!(t.elapsed() < Duration::from_secs(10) && err.starts_with("timed out after 1 s"), "{err} after {:?}", t.elapsed());

        // a "cargo" whose build outlasts the limit and that, when verbose, names each compiler it runs
        let script = "verbose=; for a in \"$@\"; do case $a in -v|-vv|--verbose) verbose=1;; esac; done; \
            [ \"$CARGO_TERM_VERBOSE\" = true ] && verbose=1; \
            [ -n \"$verbose\" ] && echo '     Running `rustc --crate-name a`' >&2; sleep 1; echo 'running 0 tests'";
        for (flag, env) in [("-v", "false"), ("-vv", "false"), ("--verbose", "false"), ("--workspace", "true")] {
            let mut c = sh(script);
            c.args(["cargo", "test", flag]).env("CARGO_TERM_VERBOSE", env);
            assert_eq!(cargo_tests(c, Some(Duration::from_millis(500)), &mut Vec::new()), Ok(()), "{flag}, CARGO_TERM_VERBOSE={env}");
        }

        // and without any Running line at all, the binary's own `running N tests` starts it
        let err = cargo_tests(sh("echo 'running 1 test'; sleep 300"), Some(Duration::from_secs(1)), &mut Vec::new()).unwrap_err();
        assert_eq!(err, "timed out after 1 s: a test binary");
    }

    /// A test can print a line like cargo's too. Whatever program it names, the timeout report's `--list`
    /// starts only the test binaries cargo built: not a script, the app built beside them, nor a file named with a test's hash.
    #[cfg(unix)]
    #[test]
    fn only_a_test_binary_cargo_built_is_started_for_the_report() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Scratch::new("decoy");
        let (helper, helper_ran, app_ran) = (dir.join("helper"), dir.join("helper.ran"), dir.join("app.ran"));
        std::fs::write(&helper, format!("#!/bin/sh\necho > '{}'\n", helper_ran.display())).unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        for sub in ["src", "tests"] {
            std::fs::create_dir(dir.join(sub)).unwrap();
        }
        let manifest = "[package]\nname = \"app\"\nversion = \"0.0.0\"\nedition = \"2024\"\n[[bin]]\nname = \"app\"\ntest = false\n[workspace]\n";
        std::fs::write(dir.join("Cargo.toml"), manifest).unwrap();
        std::fs::write(dir.join("src/main.rs"), format!("fn main() {{ std::fs::write({app_ran:?}, []).unwrap(); }}")).unwrap();
        let tests = format!(
            "use std::{{io::Write, path::{{Path, PathBuf}}}};
            fn hang() {{ std::thread::sleep(std::time::Duration::from_secs(300)) }}
            fn print(exe: &Path) {{ writeln!(std::io::stderr(), \"     Running decoy ({{}})\", exe.display()).unwrap(); }}
            fn app() -> PathBuf {{
                // beside this binary, or from cargo 1.100 on in the `out` of another build of the package
                let own = std::env::current_exe().unwrap();
                let builds = own.ancestors().nth(3).unwrap().read_dir().unwrap().map(|b| b.unwrap().path().join(\"out\"));
                let dirs = std::iter::once(own.parent().unwrap().to_path_buf()).chain(builds);
                let built = dirs.filter_map(|d| d.read_dir().ok()).flatten().map(|f| f.unwrap().path());
                let is_app = |name: &str| name == \"app\" || name.starts_with(\"app-\");
                built.filter(|p| p.extension().is_none()).find(|p| is_app(p.file_name().unwrap().to_str().unwrap())).unwrap()
            }}
            #[test] fn hangs() {{ hang() }}
            #[test] fn names_a_helper() {{ print(Path::new({helper:?})); hang() }}
            fn beside(name: impl Fn(&str, &str) -> String) -> PathBuf {{
                let own = std::env::current_exe().unwrap();
                let (krate, hash) = own.file_name().unwrap().to_str().unwrap().rsplit_once('-').unwrap();
                let copy = own.with_file_name(name(krate, hash));
                std::fs::copy({helper:?}, &copy).unwrap();
                copy
            }}
            #[test] fn names_the_app() {{ print(&app()); hang() }}
            #[test] fn names_a_copy() {{ print(&beside(|_, hash| format!(\"helper-{{hash}}\"))); hang() }}
            #[test] fn names_a_backup() {{ print(&beside(|krate, hash| format!(\"{{krate}}-{{hash}}.old\"))); hang() }}"
        );
        std::fs::write(dir.join("tests/it.rs"), tests).unwrap();
        let cargo = |args: &[&str]| {
            let mut c = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
            c.args(["test", "--test", "it"]).args(args).current_dir(&*dir);
            for var in ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_BUILD_DIR"] {
                c.env_remove(var);
            }
            c
        };
        assert!(cargo(&["--no-run"]).status().unwrap().success());
        let timed_out = |test: &str| {
            let mut shown = Vec::new();
            let err = cargo_tests(cargo(&["--", test]), Some(Duration::from_secs(4)), &mut shown).unwrap_err();
            (err, shown.join("\n"))
        };
        std::thread::scope(|s| {
            let runs = ["hangs", "names_a_helper", "names_the_app", "names_a_copy", "names_a_backup"].map(|test| s.spawn(move || timed_out(test)));
            let [own, helped, app, copy, backup] = runs.map(|run| run.join().unwrap());
            assert!(own.1.contains("no result from 1 other test(s) of 1") && own.1.contains(": hangs"), "cargo's own line: {own:?}");
            assert!(helped.0.ends_with(&format!("decoy ({})", helper.display())), "the test's line was read: {helped:?}");
            assert!(app.0.contains("decoy ("), "the test's line was read: {app:?}");
            assert!(copy.0.contains("/helper-"), "the test's line was read: {copy:?}");
            assert!(backup.0.ends_with(".old)"), "the test's line was read: {backup:?}");
        });
        assert!(!helper_ran.exists(), "the script was started");
        assert!(!app_ran.exists(), "the app was started");
    }

    #[cfg(unix)]
    #[test]
    fn a_nextest_run_is_not_timed_from_the_first_header_it_shows() {
        let dir = Scratch::new("nextest");
        // `sh nextest run`: a "cargo" that shows one test's libtest header, then runs past the limit
        std::fs::write(dir.join("nextest"), "echo 'running 1 test'; sleep 2").unwrap();
        let mut c = Command::new("sh");
        c.args(["nextest", "run"]).current_dir(&*dir);
        assert_eq!(run_cargo_tests(c, Some(Duration::from_millis(300))), Ok(()));
    }

    /// A sink that keeps what it gets, and blocks a stdout write while `gate` is shut.
    #[cfg(unix)]
    fn sink(gate: Arc<(Mutex<bool>, std::sync::Condvar)>) -> (Sink, Arc<Mutex<(Vec<u8>, Vec<u8>)>>) {
        let got = Arc::new(Mutex::new((Vec::new(), Vec::new())));
        let kept = Arc::clone(&got);
        let sink: Sink = Arc::new(move |is_stdout, chunk| {
            if is_stdout {
                let (open, cv) = &*gate;
                let mut open = open.lock().unwrap();
                while !*open {
                    open = cv.wait(open).unwrap();
                }
            }
            let mut got = kept.lock().unwrap();
            if is_stdout { &mut got.0 } else { &mut got.1 }.extend_from_slice(chunk);
        });
        (sink, got)
    }

    #[cfg(unix)]
    fn open_gate(gate: &(Mutex<bool>, std::sync::Condvar)) {
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
    }

    /// A reader of xtask's output that stops reading (a paused terminal, a full pipe) blocks the
    /// thread that forwards the output, never the check of the clock: the run still times out.
    #[cfg(unix)]
    #[test]
    fn a_blocked_output_sink_cannot_stop_the_timeout() {
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let (sink, got) = sink(Arc::clone(&gate));
        let (tx, rx) = mpsc::channel();
        let t = Instant::now();
        let watcher = std::thread::spawn(move || {
            let watched = watch_into(
                sh("echo out; exec sleep 300"),
                Duration::from_secs(1),
                Clock::Start,
                Output::Stream,
                sink,
                Duration::from_millis(300),
                needs_guard(),
            );
            let _ = tx.send(watched.map(|w| matches!(w.ended, Ended::TimedOut(..))));
        });
        let timed_out = rx.recv_timeout(Duration::from_secs(15));
        let took = t.elapsed();
        open_gate(&gate);
        watcher.join().unwrap();
        assert_eq!(timed_out, Ok(Ok(true)), "the limit ended the run while the sink was blocked ({took:?})");
        assert!(took < Duration::from_secs(10), "{took:?}");
        // the blocked write goes through once the reader reads again
        let until = Instant::now() + Duration::from_secs(5);
        while got.lock().unwrap().0.is_empty() && Instant::now() < until {
            std::thread::sleep(TICK);
        }
        assert_eq!(got.lock().unwrap().0, b"out\n");
    }

    /// A process that outlives the run and holds its output: what it writes once the run is over
    /// isn't forwarded into what xtask runs next, and the run says so.
    #[cfg(unix)]
    #[test]
    fn output_after_the_run_ended_is_not_forwarded() {
        let gate = Arc::new((Mutex::new(true), std::sync::Condvar::new()));
        let (sink, got) = sink(gate);
        let dir = Scratch::new("late");
        let done = dir.join("done");
        let go = dir.join("go");
        // the leftover writes only once the test says so (after watch returned), waiting 20 s at most
        let script = format!(
            "(i=0; while [ ! -e '{}' ] && [ $i -lt 400 ]; do sleep 0.05; i=$((i+1)); done; echo late; echo late >&2; touch '{}') & \
             echo early; echo early >&2",
            go.display(),
            done.display()
        );
        let watched = watch_into(sh(&script), MIN, Clock::Start, Output::Stream, sink, Duration::from_millis(300), needs_guard()).unwrap();
        assert!(matches!(watched.ended, Ended::Exited(s) if s.success()));
        assert!(watched.held_open, "the subshell still held the pipes");
        std::fs::write(&go, b"").unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while !done.exists() && Instant::now() < until {
            std::thread::sleep(TICK);
        }
        assert!(done.exists(), "the leftover wrote its lines (it never blocked on the pipe)");
        std::thread::sleep(Duration::from_millis(300));
        let got = got.lock().unwrap();
        assert_eq!((got.0.as_slice(), got.1.as_slice()), (&b"early\n"[..], &b"early\n"[..]), "what came during the drain only");
        assert!(held_open_note().contains("shows no more of it"));
    }

    #[test]
    fn only_the_first_header_after_each_running_line_restarts_the_clock() {
        let mut p = Progress::default();
        assert_eq!(p.line("running 2 tests"), Event::Tests, "before any Running line (a quiet cargo)");
        assert_eq!(p.line("running 1 test"), Event::Other, "a test's own output");
        assert_eq!(p.line("     Running unittests src/lib.rs (target/debug/deps/a-1)"), Event::Binary);
        assert_eq!(p.line("running 3 tests"), Event::Tests);
        assert_eq!(p.total, Some(3));
        p.line("test x ... ok");
        for _ in 0..3 {
            assert_eq!(p.line("running 9 tests"), Event::Other, "printed by a test, again and again");
        }
        // the next binary's header read before cargo's line for it: that line restarts the clock
        assert_eq!(p.line("running 4 tests"), Event::Other);
        assert_eq!(p.line("     Running tests/it/main.rs (target/debug/deps/it-2)"), Event::Binary);
        assert_eq!(p.line("\u{1b}[1m\u{1b}[92m   Doc-tests\u{1b}[0m a"), Event::Binary);
        assert_eq!(p.line("running 5 tests"), Event::Tests, "rustdoc's header, after it compiled them");
        assert_eq!(p.line("running 2 tests"), Event::Other);
    }

    #[test]
    fn a_timed_out_binary_is_listed_with_the_runs_filters() {
        let mut c = Command::new("cargo");
        c.args(["test", "-p", "lightcraft-engine", "--lib", "--", "heic", "--skip", "slow", "--exact"]);
        assert_eq!(lister_args(&c), ["heic", "--skip", "slow", "--exact"]);
        let mut c = Command::new("cargo");
        c.args(["test", "--workspace"]);
        assert!(lister_args(&c).is_empty(), "no filter: every test");
        let mut c = Command::new("cargo");
        c.args(["test", "--", "--", "x"]);
        assert_eq!(lister_args(&c), ["--", "x"], "only the first `--` is cargo's");
    }

    #[test]
    fn xtasks_own_options_never_become_filters() {
        let mut c = Command::new("it");
        c.args(["a", "--exact", "--", "b"]).env("K", "v");
        let added = with_options(&c, &["--list"]);
        assert_eq!(added.get_args().collect::<Vec<_>>(), ["a", "--exact", "--list", "--", "b"]);
        assert!(added.get_envs().eq(c.get_envs()), "its environment is kept");
    }

    #[test]
    fn a_limit_set_under_nextest_is_noted_as_not_applying() {
        assert_eq!(nextest_note(None), None);
        assert_eq!(nextest_note(Some(std::ffi::OsStr::new(""))), None);
        let note = nextest_note(Some(std::ffi::OsStr::new("0"))).unwrap();
        assert!(
            note.starts_with("note: LIGHTCRAFT_TEST_BINARY_TIMEOUT=0 doesn't apply under cargo nextest") && note.contains("NEXTEST_PROFILE"),
            "{note}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn no_limit_runs_as_before() {
        assert_eq!(run_cargo_tests(sh("exit 0"), None), Ok(()));
        assert_eq!(run_test_binary(sh("exit 4"), "fake", None), Err("exit status: 4".to_owned()));
    }
}
