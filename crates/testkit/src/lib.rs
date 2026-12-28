//! Test tooling shared by the workspace's tests. A dev-dependency only: `cargo xtask layers`
//! refuses it as a normal dependency. Std only, so every crate can use it at no build cost.
//!
//! **Skips.** libtest has no "skipped" status and hides the output of passing tests, so a test that
//! needs a GPU, a corpus file, the craft-fonts faces or a model, and returns early without them,
//! passes silently: "all steps passed" could mean the GPU tests never ran. Such a test calls
//! [`skip!`] before it returns:
//!
//! ```no_run
//! # let gpu_available = false;
//! if !gpu_available {
//!     lightcraft_testkit::skip!(Gpu, "no GPU adapter");
//!     return;
//! }
//! ```
//!
//! It prints the note to stderr as before and, when the [`SKIP_LOG_ENV`] variable names a file
//! (`cargo xtask ci` sets it), appends one JSON line there:
//! `{"need":"gpu","reason":"no GPU adapter","test":"equivalence::camera_tone","binary":"it","location":"crates/gpu/tests/it/equivalence.rs:22"}`.
//! `cargo xtask ci` lists the skips by need and reason in its summary and in
//! `target/ci/report.json`. A test that runs part of its checks (e.g. only the CPU half) records
//! the part it could not run the same way.
//!
//! A log that can't be written loses the entry, not the run: [`record`] warns and the test goes
//! on. A run that relies on the log being complete sets [`SKIP_LOG_REQUIRED_ENV`]`=1` as well
//! (`cargo xtask ci`'s `gpu-software` step, which fails on any GPU skip it didn't expect): then
//! a skip that can't be logged (the variable unset, the file missing or unwritable) fails its test:
//! [`record`] returns the error and [`skip!`] asserts on it in the test that skipped.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// The environment variable naming the file skips are appended to (JSON lines).
pub const SKIP_LOG_ENV: &str = "LIGHTCRAFT_SKIP_LOG";

/// `1`: every skip must reach the [`SKIP_LOG_ENV`] file, which must already exist (the run
/// creates it); a skip that can't be logged fails its test instead of warning.
pub const SKIP_LOG_REQUIRED_ENV: &str = "LIGHTCRAFT_SKIP_LOG_REQUIRED";

/// The package directory of the test's crate, for files a test reads at run time. Pass
/// `env!("CARGO_MANIFEST_DIR")` (it must be the caller's, so this cannot do it): that is where the
/// build ran. A test binary can run on another machine than the one that built it (a cross-built
/// Windows binary run on a Windows runner), so the `CARGO_MANIFEST_DIR` variable that `cargo test`
/// and `cargo xtask` set at run time wins when it is set and non-empty.
pub fn manifest_dir(built: &'static str) -> PathBuf {
    match std::env::var_os("CARGO_MANIFEST_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from(built),
    }
}

/// What a skipped test needed and didn't find.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// A usable GPU adapter (`lightcraft_gpu::available()`).
    Gpu,
    /// A file from the gitignored `corpus/` (`cargo xtask corpus --download`) or a private corpus.
    Corpus,
    /// Faces from craft-fonts, embedded only in builds with `CRAFT_FONTS_DIR`.
    Fonts,
    /// A model file named by an environment variable (SAM 3, YuNet, …).
    Model,
    /// An input file named by an environment variable (opt-in tests).
    Input,
    /// Something the operating system provides (system ICC profiles, …).
    System,
    /// Support this build doesn't have yet (a decoder that refuses a file variant, an optional
    /// cargo feature that is off).
    Feature,
}

impl Need {
    /// The name in the skip log and the CI summary.
    pub fn as_str(self) -> &'static str {
        match self {
            Need::Gpu => "gpu",
            Need::Corpus => "corpus",
            Need::Fonts => "fonts",
            Need::Model => "model",
            Need::Input => "input",
            Need::System => "system",
            Need::Feature => "feature",
        }
    }
}

/// Record that this test (or part of it) can't run here: `skip!(Gpu, "no GPU adapter ({why})")`.
/// The first argument names a [`Need`] variant; the rest is a `format!` message. Doesn't return
/// from the test: follow it with `return` (or `continue`) as the test needs. Its value is `()`, so
/// `return skip!(..)` works too. Fails the test, through an `assert!` in it, only when [`record`]
/// can't log a skip that [`SKIP_LOG_REQUIRED_ENV`] says must be logged.
#[macro_export]
macro_rules! skip {
    ($need:ident, $($arg:tt)+) => {{
        let logged = $crate::record($crate::Need::$need, &::std::format!($($arg)+), ::std::file!(), ::std::line!());
        ::std::assert!(logged.is_ok(), "{}", logged.err().unwrap_or_default());
    }};
}

/// What [`skip!`] calls: print the note and append it to the skip log, if one is set. A log that
/// can't be written is a warning and `Ok`, unless [`SKIP_LOG_REQUIRED_ENV`] asks for a complete log:
/// then the error, for the test to fail on.
pub fn record(need: Need, reason: &str, file: &str, line: u32) -> Result<(), String> {
    eprintln!("skipped ({}): {reason}", need.as_str());
    let log = std::env::var_os(SKIP_LOG_ENV).filter(|p| !p.is_empty());
    let required = std::env::var_os(SKIP_LOG_REQUIRED_ENV).is_some_and(|v| v == "1");
    let thread = std::thread::current();
    let binary = std::env::current_exe().ok().and_then(|p| p.file_stem().map(|s| binary_name(&s.to_string_lossy()).to_owned()));
    let entry = entry(need, reason, thread.name().unwrap_or(""), binary.as_deref().unwrap_or(""), file, line);
    log_entry(log.as_deref().map(Path::new), required, &entry)
}

/// Append `entry` to `log`. When it can't be (or there is no log): a warning and `Ok`, or with
/// `required` the error, since a run that checks the log would otherwise not see this skip.
fn log_entry(log: Option<&Path>, required: bool, entry: &str) -> Result<(), String> {
    let written = match log {
        Some(log) => append(log, entry, !required),
        None if required => Err(format!("{SKIP_LOG_REQUIRED_ENV}=1 but {SKIP_LOG_ENV} is not set")),
        None => Ok(()),
    };
    match written {
        Err(e) if required => Err(format!("{e} ({SKIP_LOG_REQUIRED_ENV}=1: this skip must be logged)")),
        Err(e) => {
            eprintln!("{e}");
            Ok(())
        }
        Ok(()) => Ok(()),
    }
}

/// Append one line with one `write_all` on a file opened for appending; `create`: the file may be
/// created (else it must exist). On a local file system a line this short lands whole, so lines from
/// parallel tests don't interleave in practice, but nothing guarantees it: a short write, or a network
/// file system, can split one. A split line is dropped from the report (`read_skips`), and the
/// `gpu-software` step reports it as "not a skip record" and fails.
fn append(path: &Path, line: &str, create: bool) -> Result<(), String> {
    let file = std::fs::OpenOptions::new().create(create).append(true).open(path);
    file.and_then(|mut f| f.write_all(line.as_bytes())).map_err(|e| format!("{SKIP_LOG_ENV}: can't append to {}: {e}", path.display()))
}

/// A test binary's name without the hash cargo appends (`equivalence-0123abcd` → `equivalence`).
fn binary_name(stem: &str) -> &str {
    match stem.rsplit_once('-') {
        Some((name, hash)) if !name.is_empty() && hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) => name,
        _ => stem,
    }
}

/// One skip-log line (JSON, newline-terminated).
fn entry(need: Need, reason: &str, test: &str, binary: &str, file: &str, line: u32) -> String {
    let mut s = String::from("{");
    for (i, (key, value)) in [("need", need.as_str()), ("reason", reason), ("test", test), ("binary", binary)].into_iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        let _ = write!(s, "\"{key}\":\"{}\"", escape(value));
    }
    let _ = writeln!(s, ",\"location\":\"{}:{line}\"}}", escape(&file.replace('\\', "/")));
    s
}

/// A JSON string's contents.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_is_one_json_line_with_its_text_escaped() {
        let line = entry(Need::Corpus, "skip: C:\\corpus\\raw \"absent\"\n\u{1}", "corpus::decodes", "it", "crates\\raw\\tests\\it\\corpus.rs", 28);
        assert!(line.ends_with('\n'));
        assert_eq!(line.matches('\n').count(), 1, "{line}");
        assert_eq!(
            line,
            "{\"need\":\"corpus\",\"reason\":\"skip: C:\\\\corpus\\\\raw \\\"absent\\\"\\n\\u0001\",\"test\":\"corpus::decodes\",\
             \"binary\":\"it\",\"location\":\"crates/raw/tests/it/corpus.rs:28\"}\n"
        );
    }

    #[test]
    fn binary_names_lose_cargos_hash_only() {
        assert_eq!(binary_name("equivalence-0f3a9c2b1d4e5f60"), "equivalence");
        assert_eq!(binary_name("lightcraft_engine-0f3a9c2b1d4e5f60"), "lightcraft_engine");
        assert_eq!(binary_name("sparse_corpus"), "sparse_corpus");
        assert_eq!(binary_name("cr3-corpus"), "cr3-corpus");
        assert_eq!(binary_name("-0f3a9c2b1d4e5f60"), "-0f3a9c2b1d4e5f60");
        assert_eq!(binary_name("tool-cafe"), "tool-cafe");
    }

    #[test]
    fn appended_lines_accumulate() {
        // Exclusive, private: the pid-derived name in a shared /tmp can be planted by another account
        // (CWE-59), so an existing directory fails the test instead of it symlinking inside.
        let dir = std::env::temp_dir().join(format!("lightcraft-testkit-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let log = dir.join("skips.jsonl");
        if std::fs::symlink_metadata(&log).is_ok() {
            std::fs::remove_file(&log).unwrap();
        }
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let log = log.clone();
                std::thread::spawn(move || append(&log, &entry(Need::Gpu, &format!("no GPU {i}"), "t", "b", "f.rs", i), true).unwrap())
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let text = std::fs::read_to_string(&log).unwrap();
        assert_eq!(text.lines().count(), 8);
        assert!(text.lines().all(|l| l.starts_with("{\"need\":\"gpu\"") && l.ends_with('}')));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_log_directory_does_not_fail_the_test() {
        assert!(append(Path::new("/nonexistent-lightcraft-dir/skips.jsonl"), "{}\n", true).is_err());
        assert_eq!(log_entry(Some(Path::new("/nonexistent-lightcraft-dir/skips.jsonl")), false, "{}\n"), Ok(()));
        assert_eq!(log_entry(None, false, "{}\n"), Ok(()));
    }

    #[test]
    fn a_required_log_that_cant_be_written_is_an_error() {
        let e = log_entry(Some(Path::new("/nonexistent-lightcraft-dir/skips.jsonl")), true, "{}\n").unwrap_err();
        assert!(e.contains("can't append to /nonexistent-lightcraft-dir/skips.jsonl"), "{e}");
    }

    #[test]
    fn a_required_log_must_be_named() {
        let e = log_entry(None, true, "{}\n").unwrap_err();
        assert!(e.contains("LIGHTCRAFT_SKIP_LOG is not set"), "{e}");
    }

    #[test]
    fn a_required_log_must_already_exist() {
        let dir = std::env::temp_dir().join(format!("lightcraft-testkit-required-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let log = dir.join("skips.jsonl");
        assert!(log_entry(Some(&log), true, "{}\n").is_err(), "strict mode doesn't create a log the run didn't prepare");
        assert!(!log.exists());
        std::fs::write(&log, "").unwrap();
        log_entry(Some(&log), true, "{\"need\":\"gpu\"}\n").unwrap();
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "{\"need\":\"gpu\"}\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
