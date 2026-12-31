//! Downloading a model's files, only when the user asked for it: from an ordered list of mirrors
//! (the next one when a mirror fails), resuming partial files, with connect and stall timeouts,
//! a size cap, progress and cancellation, and checked (exact size, SHA-256 where pinned) before
//! each file is moved into the model folder. Runs on whatever thread calls [`download`] (the
//! engine uses a background thread; the UI thread never waits for the network). Pure Rust: the
//! HTTPS client is rustls with the RustCrypto provider (see [`http`]).
//!
//! Files are written to `<name>.part` next to their final place and renamed when verified, so a
//! model folder never holds a half-written file under a real name, and an interrupted download
//! resumes from where it stopped. A file that fails its check is deleted, never kept.
//!
//! What to download and where from belongs to the caller: it passes the [`FileSpec`]s and the
//! default mirrors (see [`mirrors`]). `lightcraft-segment` does so for the SAM 3 weights, which
//! are never part of LightCraft (SAM License, see docs/ai-masks.md).
//!
//! Native only: on wasm32 this crate is empty (the web build downloads no models).

#![cfg(not(target_arch = "wasm32"))]
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod http;

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};

use craft_http_url::parse_content_range;
use http::{HttpError, Limits, Url};

/// One file of the model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileSpec<'a> {
    pub name: &'a str,
    /// Exact size in bytes, when pinned (then the download resumes and is checked against it).
    pub size: Option<u64>,
    /// SHA-256 (lower-case hex), when pinned.
    pub sha256: Option<&'a str>,
    /// Largest size accepted when `size` is not pinned.
    pub max: u64,
}

/// Most mirrors used (a hostile list can't make a download loop forever).
const MAX_MIRRORS: usize = 16;
/// Redirects followed per request.
const MAX_REDIRECTS: usize = 8;

/// The mirrors to try, in order: `env`'s (base URLs separated by commas, spaces or newlines), then
/// the mirrors file's (one base URL per line, `#` comments), then `defaults`; duplicates and
/// unusable URLs dropped, at most 16. A mirror can be `http(s)://`, `file://<absolute path>` or an
/// absolute folder path: files from a local folder are copied (then checked like a download).
/// A plain `http://` mirror is used only for a loopback host or a file pinned to a SHA-256.
pub fn mirrors(env: Option<&str>, file: Option<&Path>, defaults: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |s: &str| {
        let s = s.trim();
        // a local folder (an absolute path) is the same as its `file://` URL
        let s = if Path::new(s).is_absolute() { format!("file://{}", s.replace('%', "%25")) } else { s.to_string() };
        let s = keep_root(s.trim_end_matches('/'));
        let s = s.as_str();
        let usable = local_path(s).is_some() || Url::parse(s).is_ok();
        if !s.is_empty() && usable && !out.iter().any(|m| m == s) && out.len() < MAX_MIRRORS {
            out.push(s.to_string());
        }
    };
    if let Some(env) = env {
        env.split([',', ' ', '\n', '\t']).for_each(&mut add);
    }
    // a small text file; anything larger isn't a mirror list
    if let Some(text) = file.and_then(|f| std::fs::metadata(f).ok().filter(|m| m.len() < 64 * 1024).and_then(|_| std::fs::read_to_string(f).ok())) {
        text.lines().map(|l| l.split('#').next().unwrap_or_default()).for_each(&mut add);
    }
    defaults.iter().for_each(|m| add(m));
    out
}

/// Download settings.
#[derive(Clone, Debug)]
pub struct Options {
    /// Longest wait to connect to a mirror.
    pub connect_timeout: Duration,
    /// Longest wait for the next bytes once connected.
    pub stall_timeout: Duration,
    /// Tries per mirror and file (each resumes where the last one stopped).
    pub attempts: u32,
    /// The environment variable holding a bearer token, sent to each configured mirror's own host (only over https,
    /// never to a host a redirect leads to), so list only mirrors that may see it. `None`: nothing is ever sent, so one model's token cannot leak to another's server.
    pub token_env: Option<&'static str>,
    /// File `f` arrives as `f.<part>`. Downloads of different files under one name need their own, so that neither
    /// resumes what the other left.
    pub part: &'static str,
    /// Where a file is under a mirror, by name, when that is not `<mirror>/<name>`.
    pub paths: &'static [(&'static str, &'static str)],
}

impl Default for Options {
    fn default() -> Self {
        Options {
            connect_timeout: Duration::from_secs(15),
            stall_timeout: Duration::from_secs(30),
            attempts: 3,
            token_env: None,
            part: "part",
            paths: &[],
        }
    }
}

/// Where a download is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub file: String,
    /// Bytes of all files on disk so far, and the total expected (pinned sizes + announced ones).
    pub done: u64,
    pub total: u64,
    /// The mirror in use (without query).
    pub mirror: String,
}

/// Why a download failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadError {
    /// No mirror is configured.
    NoMirrors,
    /// Invalid filename, size, hash or aggregate bound supplied by the caller.
    Invalid(String),
    Cancelled,
    /// A local file problem (folder not writable, disk full…).
    Disk(String),
    /// Every mirror failed for `file`; the reason for each.
    AllMirrorsFailed {
        file: String,
        errors: Vec<String>,
    },
}

impl std::fmt::Display for DownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DownloadError::Invalid(e) => write!(f, "invalid download: {e}"),
            DownloadError::NoMirrors => write!(f, "no download location is configured for this model in this build"),
            DownloadError::Cancelled => write!(f, "the download was cancelled"),
            DownloadError::Disk(e) => write!(f, "{e}"),
            DownloadError::AllMirrorsFailed { file, errors } => write!(f, "could not download {file}: {}", errors.join("; ")),
        }
    }
}

/// One mirror's failure for one file; `Retry` resumes on the same mirror.
enum Fail {
    Retry(String),
    NextMirror(String),
    Cancelled,
    Disk(String),
}

/// Fetch a single file from its exact URL, preserving any query string. The local filename
/// remains `file.name`; it never comes from redirects or response headers.
pub fn download_url(
    file: &FileSpec<'_>,
    url: &str,
    dir: &Path,
    opts: &Options,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(&Progress),
) -> Result<(), DownloadError> {
    download_source(std::slice::from_ref(file), &[url.to_string()], dir, opts, cancel, progress, true)
}

/// Download `files` into `dir` from `mirrors` (in order; see [`mirrors`]). Verified files
/// are kept. `progress` is called as bytes arrive (often: throttle in it).
pub fn download(
    files: &[FileSpec<'_>],
    mirrors: &[String],
    dir: &Path,
    opts: &Options,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(&Progress),
) -> Result<(), DownloadError> {
    download_source(files, mirrors, dir, opts, cancel, progress, false)
}

fn download_source(
    files: &[FileSpec<'_>],
    mirrors: &[String],
    dir: &Path,
    opts: &Options,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(&Progress),
    exact_urls: bool,
) -> Result<(), DownloadError> {
    let total = validate_files(files)?;
    if mirrors.len() > MAX_MIRRORS {
        return Err(DownloadError::Invalid("too many mirrors".into()));
    }
    std::fs::create_dir_all(dir).map_err(|e| DownloadError::Disk(format!("can't create {}: {e}", dir.display())))?;
    // what's left to fetch
    let mut todo = Vec::new();
    // (this check replaces nothing, so it runs to the end: a caller cancelled meanwhile learns that the file is
    // there, and discards its own staged copy)
    let never = AtomicBool::new(false);
    for f in files {
        if !verified(f, &dir.join(f.name), &never)? {
            todo.push(f);
        }
    }
    if todo.is_empty() {
        return Ok(());
    }
    if mirrors.is_empty() {
        return Err(DownloadError::NoMirrors);
    }
    let mut before: u64 = files.iter().filter(|f| !todo.contains(f)).filter_map(|f| f.size).sum();
    // what is there now, to replace: a file put in its place while the download runs is somebody's newer one
    let there: Vec<Stamp> = todo.iter().map(|f| stamp(&dir.join(f.name))).collect();
    for (f, there) in todo.into_iter().zip(there) {
        let path = opts.paths.iter().find(|(name, _)| *name == f.name).map_or(f.name, |(_, path)| *path);
        let mut errors = Vec::new();
        let mut ok = false;
        'mirrors: for m in mirrors {
            let url = if exact_urls { m.clone() } else { file_url_in(m, path) };
            for _ in 0..opts.attempts.clamp(1, 16) {
                if cancel.load(Ordering::Relaxed) {
                    return Err(DownloadError::Cancelled);
                }
                let mut report = |n: u64, announced: u64| {
                    let mirror = short(m);
                    progress(&Progress {
                        file: f.name.to_string(),
                        done: before.saturating_add(n),
                        total: total.max(before.saturating_add(announced)),
                        mirror,
                    })
                };
                match fetch_file(f, there, &url, dir, opts, cancel, &mut report) {
                    Ok(()) => {
                        ok = true;
                        break 'mirrors;
                    }
                    Err(Fail::Cancelled) => return Err(DownloadError::Cancelled),
                    Err(Fail::Disk(e)) => return Err(DownloadError::Disk(e)),
                    Err(Fail::Retry(e)) => {
                        log::warn!("download of {}: {e} (retrying)", short(&url));
                        errors.push(format!("{}: {e}", short(m)));
                    }
                    Err(Fail::NextMirror(e)) => {
                        log::warn!("download of {}: {e}", short(&url));
                        errors.push(format!("{}: {e}", short(m)));
                        continue 'mirrors;
                    }
                }
            }
        }
        if !ok {
            return Err(DownloadError::AllMirrorsFailed { file: f.name.to_string(), errors });
        }
        before = before.saturating_add(std::fs::metadata(dir.join(f.name)).map(|m| m.len()).unwrap_or(0));
    }
    Ok(())
}

/// Validate before touching disk, including names supplied by a user model catalog.
fn validate_files(files: &[FileSpec<'_>]) -> Result<u64, DownloadError> {
    if files.len() > 256 {
        return Err(DownloadError::Invalid("too many files".into()));
    }
    // (names that differ only in case are one file on a case-insensitive file system)
    let mut seen = std::collections::HashSet::new();
    let mut total = 0u64;
    for f in files {
        let stem = f.name.split('.').next().unwrap_or_default().to_ascii_uppercase();
        let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || stem
                .strip_prefix("COM")
                .or_else(|| stem.strip_prefix("LPT"))
                .is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"));
        if reserved
            || f.name.ends_with(['.', ' '])
            || f.name.ends_with(".part")
            || f.name.is_empty()
            || f.name.len() > 255
            || f.name.starts_with('.')
            || f.name.contains(['/', '\\', ':'])
            || f.name.chars().any(char::is_control)
            || !seen.insert(f.name.to_lowercase())
        {
            return Err(DownloadError::Invalid("a filename must be a unique, ordinary filename".into()));
        }
        if f.max == 0
            || f.size.is_some_and(|n| n == 0 || n > f.max)
            || f.sha256.is_some_and(|h| h.len() != 64 || !h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        {
            return Err(DownloadError::Invalid("invalid file size or SHA-256".into()));
        }
        total = total.checked_add(f.size.unwrap_or(0)).ok_or_else(|| DownloadError::Invalid("total size overflow".into()))?;
    }
    Ok(total)
}

/// The bearer token to send to `url`: only a non-empty one, only over https, and only to the host the download began
/// at (`origin`), never to the host a redirect leads to.
fn bearer<'a>(token: Option<&'a str>, url: &Url, origin: &str) -> Option<&'a str> {
    token.map(str::trim).filter(|t| !t.is_empty() && url.tls && url.host == origin)
}

/// Whether `url` may fetch `f`: HTTPS, a file pinned to a SHA-256, or a loopback test server.
/// Plain HTTP without a hash could deliver altered bytes to an attacker on the path.
fn allows_plain_http(f: &FileSpec<'_>, url: &Url) -> bool {
    f.sha256.is_some() || url.tls || url.host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// A mirror for messages (no query string: it may hold a token).
fn short(m: &str) -> String {
    if local_path(m).is_some() {
        return m.to_string();
    }
    Url::parse(m).map(|u| u.display()).unwrap_or_else(|_| "mirror".into())
}

/// Whether `path` is already the right file (exact size and hash when pinned).
fn verified(f: &FileSpec<'_>, path: &Path, cancel: &AtomicBool) -> Result<bool, DownloadError> {
    let Ok(meta) = std::fs::metadata(path) else { return Ok(false) };
    if !meta.is_file() || meta.len() == 0 {
        return Ok(false);
    }
    if f.size.is_some_and(|s| s != meta.len()) || meta.len() > f.max {
        return Ok(false);
    }
    match f.sha256 {
        Some(want) => Ok(sha256_file(path, cancel).map_err(DownloadError::Disk)?.ok_or(DownloadError::Cancelled)? == want),
        None => Ok(true),
    }
}

/// The file's SHA-256; `None` when the download was cancelled meanwhile (a large file takes a while).
fn sha256_file(path: &Path, cancel: &AtomicBool) -> Result<Option<String>, String> {
    let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let n = file.read(&mut buf).map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        h.update(buf.get(..n).unwrap_or_default());
    }
    Ok(Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect()))
}

/// A new, empty partial download at `part`, created exclusively after removing whatever was there (a link itself,
/// never its target).
fn new_part(part: &Path) -> std::io::Result<File> {
    if std::fs::symlink_metadata(part).is_ok() {
        std::fs::remove_file(part)?;
    }
    OpenOptions::new().write(true).create_new(true).open(part)
}

/// The partial download opened for appending, refusing a link: the check before it and this open are two steps, and a link
/// put there between them must not be appended through (#6006). Where there is no such open flag, the check stands alone.
fn open_append(part: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    options.open(part)
}

fn part_path(dir: &Path, name: &str, part: &str) -> PathBuf {
    dir.join(format!("{name}.{part}"))
}

/// A file's size and time, to tell whether it is still the same one; `None` when there is none.
type Stamp = Option<(u64, Option<std::time::SystemTime>)>;

fn stamp(path: &Path) -> Stamp {
    std::fs::symlink_metadata(path).ok().map(|m| (m.len(), m.modified().ok()))
}

/// Fetch one file from one mirror into `<name>.part` (resuming it when its size is pinned),
/// check it and move it into place, unless the file there is no longer `there`.
fn fetch_file(
    f: &FileSpec<'_>,
    there: Stamp,
    url: &str,
    dir: &Path,
    opts: &Options,
    cancel: &AtomicBool,
    report: &mut dyn FnMut(u64, u64),
) -> Result<(), Fail> {
    let part = part_path(dir, f.name, opts.part);
    let limit = f.size.unwrap_or(f.max);
    let disk = |e: std::io::Error| Fail::Disk(format!("{}: {e}", part.display()));
    // resume only a pinned file (an unpinned one can't be checked after resuming), and only a plain file: anything
    // else at that name (a link, which `metadata` would follow) is removed, never written through (issue #1502)
    let mut have = match std::fs::symlink_metadata(&part) {
        Ok(m) if m.is_file() && f.size.is_some() && m.len() <= limit => m.len(),
        Ok(_) => {
            std::fs::remove_file(&part).map_err(disk)?;
            0
        }
        Err(_) => 0,
    };
    let local = local_path(url);
    let fetched = local.is_some() || f.size != Some(have) || have == 0;
    // the server added to what an earlier run left
    let mut resumed = false;
    if let Some(src) = local {
        copy_local(&src, &part, limit, f.size, cancel, report)?;
    } else if fetched {
        let limits = Limits { connect: opts.connect_timeout, stall: opts.stall_timeout, cancel, deadline: None };
        let mut url = Url::parse(url).map_err(|e| Fail::NextMirror(e.to_string()))?;
        let origin = url.host.clone();
        let mut redirects = 0;
        let mut resp = loop {
            if !allows_plain_http(f, &url) {
                return Err(Fail::NextMirror(format!(
                    "{}: plain http is refused for a file without a pinned SHA-256; use https or pin the file",
                    url.display()
                )));
            }
            let mut headers = vec![];
            if have > 0 {
                headers.push(("Range", format!("bytes={have}-")));
            }
            // a token for the configured host only (never sent on to a redirect's host)
            if let Some(t) = bearer(opts.token_env.and_then(|name| std::env::var(name).ok()).as_deref(), &url, &origin) {
                headers.push(("Authorization", format!("Bearer {t}")));
            }
            let r = http::get(&url, &headers, &limits).map_err(http_fail)?;
            match r.status {
                301 | 302 | 303 | 307 | 308 => {
                    redirects += 1;
                    if redirects > MAX_REDIRECTS {
                        return Err(Fail::NextMirror("too many redirects".into()));
                    }
                    let loc = r.header("location").ok_or_else(|| Fail::NextMirror("redirect without a location".into()))?;
                    url = url.join(loc).map_err(|e| Fail::NextMirror(e.to_string()))?;
                }
                _ => break r,
            }
        };
        let mut file = match resp.status {
            200 => {
                // the whole file (from the start, also when a range was asked for)
                if resp.content_length().is_some_and(|n| n > limit || f.size.is_some_and(|s| s != n)) {
                    return Err(Fail::NextMirror(format!("the server's file has the wrong size ({:?} bytes)", resp.content_length())));
                }
                have = 0;
                new_part(&part).map_err(disk)?
            }
            206 if have > 0 => {
                let range = resp.header("content-range").unwrap_or_default();
                let (start, total) = parse_content_range(range).ok_or_else(|| Fail::NextMirror(format!("bad Content-Range `{range}`")))?;
                if start != have || total.is_some_and(|t| Some(t) != f.size) {
                    return Err(Fail::NextMirror(format!("the server resumed at the wrong place ({range})")));
                }
                // (still the plain file checked above: a link put there meanwhile is not appended to)
                if !std::fs::symlink_metadata(&part).is_ok_and(|m| m.is_file()) {
                    return Err(Fail::Retry("the partial download changed; starting over".into()));
                }
                resumed = true;
                open_append(&part).map_err(disk)?
            }
            416 => {
                // the partial file doesn't fit what the server has: start over
                std::fs::remove_file(&part).map_err(disk)?;
                return Err(Fail::Retry("the partial download didn't match; starting over".into()));
            }
            401 | 403 => return Err(Fail::NextMirror(format!("access denied (HTTP {})", resp.status))),
            404 | 410 => return Err(Fail::NextMirror(format!("not found (HTTP {})", resp.status))),
            s if s >= 500 => return Err(Fail::Retry(format!("server error (HTTP {s})"))),
            s => return Err(Fail::NextMirror(format!("HTTP {s}"))),
        };
        let announced = f.size.unwrap_or_else(|| resp.content_length().unwrap_or(0));
        report(have, announced);
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = match resp.read(&mut buf, &limits) {
                Ok(n) => n,
                Err(e) => {
                    let _ = file.flush();
                    if f.size.is_none() {
                        drop(file);
                        let _ = std::fs::remove_file(&part);
                    }
                    return Err(http_fail(e));
                }
            };
            if n == 0 {
                break;
            }
            if have.saturating_add(n as u64) > limit {
                drop(file);
                let _ = std::fs::remove_file(&part);
                return Err(Fail::NextMirror(format!("the server sent more than the expected {limit} bytes")));
            }
            file.write_all(buf.get(..n).unwrap_or_default()).map_err(disk)?;
            have = have.saturating_add(n as u64);
            report(have, announced);
        }
        file.sync_all().map_err(disk)?;
    }
    // checks: exact size, hash
    let len = std::fs::metadata(&part).map_err(disk)?.len();
    if f.size.is_some_and(|s| s != len) {
        return Err(Fail::Retry(format!("incomplete ({len} of {} bytes)", f.size.unwrap_or(0))));
    }
    if len == 0 {
        let _ = std::fs::remove_file(&part);
        return Err(Fail::NextMirror("the server sent an empty file".into()));
    }
    if let Some(want) = f.sha256 {
        // (all bytes are here: said before the check, so a cancel asked for from now on is seen by it)
        report(len, f.size.unwrap_or(len));
        let got = sha256_file(&part, cancel).map_err(Fail::Disk)?.ok_or(Fail::Cancelled)?;
        if got != want {
            std::fs::remove_file(&part).map_err(disk)?;
            let why = format!("the file is damaged or not the official one (SHA-256 {got})");
            // a partial file from an earlier run that was damaged, or another file's, isn't this mirror's fault
            return Err(if fetched && !resumed { Fail::NextMirror(why) } else { Fail::Retry(why) });
        }
    }
    let place = dir.join(f.name);
    // once cancelled nothing is put in place; the complete partial file stays for the next run
    if cancel.load(Ordering::Relaxed) {
        return Err(Fail::Cancelled);
    }
    if stamp(&place) != there {
        std::fs::remove_file(&part).map_err(disk)?;
        // (another download may have brought this very file)
        return match verified(f, &place, cancel) {
            Ok(true) => Ok(()),
            Err(DownloadError::Cancelled) => Err(Fail::Cancelled),
            _ => Err(Fail::Disk(format!("{}: another file was put here during the download, and was kept", place.display()))),
        };
    }
    std::fs::rename(&part, place).map_err(disk)?;
    Ok(())
}

/// The local path of a `file://` URL (absolute only; `file:///C:/x` → `C:/x` on Windows).
/// A mirror with its trailing separators taken off, except a filesystem root's: `file:///` and `file:///D:/` stay
/// as they are (without it neither is an absolute path).
fn keep_root(s: &str) -> String {
    match s {
        "file:" => "file:///".to_string(),
        s if s.starts_with("file://") && s.ends_with(':') => format!("{s}/"),
        s => s.to_string(),
    }
}

/// The URL of file `name` on mirror `m`: one separator between them (a root mirror already ends with one), and on a
/// local mirror the name's own `%` escaped, so the decoded path is that very name.
fn file_url_in(m: &str, name: &str) -> String {
    let name = if local_path(m).is_some() { name.replace('%', "%25") } else { name.to_string() };
    if m.ends_with('/') { format!("{m}{name}") } else { format!("{m}/{name}") }
}

fn local_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let rest = if rest.get(2..3) == Some(":") { rest.strip_prefix('/').unwrap_or(rest) } else { rest };
    let rest = percent_decode(rest)?;
    let p = PathBuf::from(&rest);
    if p.is_absolute() && !rest.chars().any(char::is_control) { Some(p) } else { None }
}

/// Decode `%XX` escapes (a `file://` URL's path); `None` for a broken escape or non-UTF-8 result.
fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while let Some(&c) = b.get(i) {
        if c == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(c);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Copy a file from a local mirror into `part` (from the start; it is checked afterwards like a download).
fn copy_local(src: &Path, part: &Path, limit: u64, size: Option<u64>, cancel: &AtomicBool, report: &mut dyn FnMut(u64, u64)) -> Result<(), Fail> {
    let disk = |e: std::io::Error| Fail::Disk(format!("{}: {e}", part.display()));
    let meta = std::fs::metadata(src).map_err(|e| Fail::NextMirror(format!("{}: {e}", src.display())))?;
    if !meta.is_file() {
        return Err(Fail::NextMirror(format!("{} is not a file", src.display())));
    }
    if meta.len() > limit || size.is_some_and(|s| s != meta.len()) {
        return Err(Fail::NextMirror(format!("{} has the wrong size ({} bytes)", src.display(), meta.len())));
    }
    let mut input = File::open(src).map_err(|e| Fail::NextMirror(format!("{}: {e}", src.display())))?;
    // (a fresh file: an old one at that name may be a hard link to the source, which truncating would empty)
    let mut out = new_part(part).map_err(disk)?;
    let announced = size.unwrap_or(meta.len());
    let mut have = 0u64;
    report(0, announced);
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(out);
            let _ = std::fs::remove_file(part);
            return Err(Fail::Cancelled);
        }
        let n = match input.read(&mut buf) {
            Ok(n) => n,
            Err(e) => {
                drop(out);
                let _ = std::fs::remove_file(part);
                return Err(Fail::NextMirror(format!("{}: {e}", src.display())));
            }
        };
        if n == 0 {
            break;
        }
        if have.saturating_add(n as u64) > limit {
            drop(out);
            let _ = std::fs::remove_file(part);
            return Err(Fail::NextMirror(format!("{} grew past the expected {limit} bytes", src.display())));
        }
        out.write_all(buf.get(..n).unwrap_or_default()).map_err(disk)?;
        have = have.saturating_add(n as u64);
        report(have, announced);
    }
    // a source rewritten (or cut short) after its size was read: what was copied is not that file, and a partial
    // left behind would be resumed by the next mirror, failing its hash; so it goes, and the next mirror starts over
    if have != announced {
        drop(out);
        let _ = std::fs::remove_file(part);
        return Err(Fail::NextMirror(format!("{} changed while it was copied ({have} of {announced} bytes)", src.display())));
    }
    out.sync_all().map_err(disk)
}

fn http_fail(e: HttpError) -> Fail {
    match e {
        HttpError::Cancelled => Fail::Cancelled,
        HttpError::Stalled | HttpError::TooSlow | HttpError::Io(_) | HttpError::Protocol(_) => Fail::Retry(e.to_string()),
        HttpError::BadUrl(_) | HttpError::Connect(_) | HttpError::TlsCertificate(_) | HttpError::Tls(_) => Fail::NextMirror(e.to_string()),
    }
}

#[cfg(test)]
mod tests;
