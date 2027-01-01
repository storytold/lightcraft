//! Talking to somebody's Immich from the engine: configuring servers, browsing them, and
//! importing photos from a self-hosted [Immich](https://immich.app) server.
//!
//! The servers are the whole configuration — URL, display name, and the API key the user created
//! in Immich. Nothing here knows any particular instance: no default host, no fallback, no
//! admin assumptions. Keys live in the user's per-user settings file
//! (`config_dir()/immich.json`, created `0600` on Unix), **never in the library**: the library
//! folder is what people back up and sync, and a key must not travel with it. The file holds the
//! keys unencrypted in v1; the OS-keychain follow-up is tracked with the design spec.
//!
//! Network calls are native only, like `lightcraft-fetch`. On wasm this module ships the
//! settings commands only. The CLI and MCP run `immich.import` synchronously (waiting for the
//! answer is the point); the UI's dialog runs the same command in `background` mode, where the
//! engine's own worker downloads and the session commits, so all three share one import path.
//! The dialog's searches and thumbnails still go over its own worker — they are browsing, not
//! import.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::{EngineError, Result, Session};
/// One Immich server the user configured: where it is, what to call it, and the key they created
/// in Immich's Settings ▸ API keys. `verified` is set when a test reached the server and it
/// answered — the UI keeps File ▸ Import from Immich disabled until some server has it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImmichServer {
    pub name: String,
    pub url: String,
    pub api_key: String,
    pub verified: bool,
}

/// The Immich part of the user's per-user settings (the config folder), not of a library.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ImmichPrefs {
    pub servers: Vec<ImmichServer>,
}

const MAX_SERVERS: usize = 32;

/// Where the user's Immich settings (the servers and their API keys) are kept: the per-user
/// config folder, never inside a library. A session may override the path (`immich_store`) for
/// tests, so they never read or write the real file.
fn store_path(s: &Session) -> Option<std::path::PathBuf> {
    s.immich_store.clone().or_else(|| crate::config::config_dir().map(|d| d.join("immich.json")))
}

/// Read the store for a writer. Only a missing file is an empty store: an unreadable or corrupt
/// one must not be replaced by the next edit, because that would silently discard its servers and
/// their keys.
fn load_store(path: &std::path::Path) -> Result<Vec<ImmichServer>> {
    let unreadable = |e: std::io::Error| {
        EngineError::Other(format!("immich: could not read the settings file {}: {e}; fix or move it aside before changing servers", path.display()))
    };
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<ImmichPrefs>(&bytes).map(|v| v.servers).map_err(|e| {
            EngineError::Other(format!(
                "immich: could not read the settings file {}: {e}; fix or move it aside before changing servers",
                path.display()
            ))
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(unreadable(e)),
    }
}

/// The configured servers for the session's startup snapshot. Writers do not use this: they read
/// the current file while holding the store lock, so a stale session cannot overwrite a newer one.
pub fn load(s: &Session) -> Vec<ImmichServer> {
    let Some(p) = store_path(s) else {
        return Vec::new();
    };
    match load_store(&p) {
        Ok(servers) => servers,
        Err(e) => {
            log::warn!("{e}; starting this session empty");
            Vec::new()
        }
    }
}

/// Persist the session's configured servers. The command writers use [`update_servers`] instead;
/// this remains for callers that only need to save an already-current session.
pub fn save(s: &Session) -> Result<()> {
    let p = store_path(s).ok_or_else(|| EngineError::Other("immich: no per-user settings folder is available on this platform".to_string()))?;
    write_servers(&p, &s.immich_servers)
}

/// Serialize the read-edit-replace of the settings file across app and CLI/MCP processes.
fn write_servers(path: &std::path::Path, servers: &[ImmichServer]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| EngineError::Other(format!("immich: could not create the settings folder: {e}")))?;
    }
    let v = serde_json::to_vec_pretty(&ImmichPrefs { servers: servers.to_vec() })
        .map_err(|e| EngineError::Other(format!("immich: could not encode the settings: {e}")))?;
    write_private(path, &v)
}

/// An exclusive operating-system lock on `<store filename>.lock`, held across the fresh read and
/// the atomic replace. The lock file stays in place (unlinking it would let another process lock a
/// different inode); the OS releases the lock when the file closes or the process ends.
#[cfg(not(target_arch = "wasm32"))]
struct StoreLock {
    file: std::fs::File,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for StoreLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl StoreLock {
    fn take(store: &std::path::Path) -> Result<Self> {
        if let Some(parent) = store.parent() {
            std::fs::create_dir_all(parent).map_err(|e| EngineError::Other(format!("immich: could not create the settings folder: {e}")))?;
        }
        let name = store.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "immich.json".to_string());
        let path = store.with_file_name(format!("{name}.lock"));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| EngineError::Other(format!("immich: could not open the settings lock {}: {e}", path.display())))?;
        match file.try_lock() {
            Ok(()) => Ok(StoreLock { file }),
            Err(std::fs::TryLockError::WouldBlock) => {
                Err(EngineError::Other("immich: the settings are being changed by another LightCraft window; try again".to_string()))
            }
            Err(std::fs::TryLockError::Error(e)) => Err(EngineError::Other(format!("immich: could not lock {}: {e}", path.display()))),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn with_store_lock<T>(store: &std::path::Path, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let _lock = StoreLock::take(store)?;
    f()
}

#[cfg(target_arch = "wasm32")]
fn with_store_lock<T>(_store: &std::path::Path, f: impl FnOnce() -> Result<T>) -> Result<T> {
    // Browser storage has no native file locks; the web host serializes its own writes.
    f()
}

/// Apply one settings edit to the current file, not the session's possibly stale snapshot, then
/// make that current state the session's. A failed edit or save leaves the session untouched.
fn update_servers(s: &mut Session, edit: impl FnOnce(&mut Vec<ImmichServer>) -> Result<()>) -> Result<()> {
    let path = store_path(s).ok_or_else(|| EngineError::Other("immich: no per-user settings folder is available on this platform".to_string()))?;
    with_store_lock(&path, || {
        let mut next = load_store(&path)?;
        edit(&mut next)?;
        let before = std::mem::replace(&mut s.immich_servers, next);
        if let Err(e) = write_servers(&path, &s.immich_servers) {
            s.immich_servers = before;
            return Err(e);
        }
        Ok(())
    })
}

/// Write `data` to `path` atomically (temp file in the same folder, then rename), with the file
/// born owner-only on Unix. The temp name is unique per call, so a crashed writer's leftover
/// cannot make the next save fail.
fn write_private(path: &std::path::Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static STORE_SEQ: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "immich.json".to_string());
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let tmp = path.with_file_name(format!(".{name}.{}-{nanos:x}-{:x}.tmp", std::process::id(), STORE_SEQ.fetch_add(1, Ordering::Relaxed)));
    let mut f = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)
        }
        #[cfg(not(unix))]
        {
            std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)
        }
    }
    .map_err(|e| EngineError::Other(format!("immich: could not create the settings file: {e}")))?;
    if let Err(e) = f.write_all(data) {
        let _ = std::fs::remove_file(&tmp);
        return Err(EngineError::Other(format!("immich: could not write the settings file: {e}")));
    }
    if let Err(e) = f.sync_all() {
        let _ = std::fs::remove_file(&tmp);
        return Err(EngineError::Other(format!("immich: could not sync the settings file: {e}")));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(EngineError::Other(format!("immich: could not save the settings file: {e}")));
    }
    Ok(())
}

/// One background `immich.import` run (the dialog's path). The engine's own worker threads do
/// the lookups, the downloads and the file-system half of the import (probing, hashing,
/// copying — the same split the app's own importer uses, so no frame waits on a disk); the
/// session thread commits the catalog through the same `library.import` the synchronous path
/// uses — one undo step for the whole import, into the library the run started in. The UI reads
/// the public fields every frame; the CLI and MCP never see this, they wait on the command.
#[cfg(not(target_arch = "wasm32"))]
pub struct ImmichImportJob {
    /// Stable identity for this run: the activity row's id, kept after [`ImmichImportJob::finish`]
    /// drops that row so a caller can still tell which run a finished job is.
    pub id: u64,
    /// The ids being imported.
    pub total: usize,
    /// Files whose download ended (successfully or not).
    pub done: usize,
    /// The file downloading now ("" between files).
    pub current_file: String,
    /// How much of the current file has arrived, and the announced total (0 when the server did not say).
    pub file_done: u64,
    pub file_total: u64,
    /// The whole run's byte progress. `bytes_total == 0` means the server did not size every
    /// image, so the total is indeterminate (the activity row is still byte-based).
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// Bytes of files that finished downloading (the current file's partial bytes live in
    /// `file_done`). Kept apart so the activity row can advance without double counting.
    completed_bytes: u64,
    /// One `{id, error}` per asset the server would not give (read while running and at the end).
    pub failed: Vec<Value>,
    /// `None` while it runs; at the end, `{report, failed}` (or `{failed, error}`).
    pub finished: Option<Value>,
    /// True once the user asked to stop it (the finished downloads still join).
    pub cancelled: bool,
    rx: Option<std::sync::mpsc::Receiver<ImportMsg>>,
    client: std::sync::Arc<lightcraft_immich::Client>,
    staging: std::path::PathBuf,
    /// The album the run joins when it commits (`immich.import`'s `album` / `albumName`, checked
    /// when the run starts so a bad id fails before anything downloads).
    album: Option<u64>,
    album_name: Option<String>,
    /// Where the copies go, and their folders inside it: taken from the source on screen (or the
    /// explicit parameters) when the run starts, so a later source switch cannot redirect it.
    destination: Option<String>,
    organize: Option<String>,
    /// The library generation when the run started: photo ids are per library, so the completion
    /// refuses to join a library opened after it.
    library: u64,
    /// The commit half once the downloads are in: a worker readies the files, the session commits
    /// what comes back.
    commit: Option<CommitPhase>,
    /// The activity-stack row for this run (docs/background-tasks.md). Held for exactly as long
    /// as the job runs — through the commit, until `finished` is set (then the row is gone).
    activity: Option<crate::activity::TaskGuard>,
}

/// The commit half of a background run (see [`ImmichImportJob::commit`]): what the session waits
/// on, and what it needs to commit the batch the worker readied.
#[cfg(not(target_arch = "wasm32"))]
struct CommitPhase {
    rx: std::sync::mpsc::Receiver<CommitMsg>,
    /// The options (and starting time — [`crate::import::commit_prepared`] wants the original)
    /// the commit runs with, kept here because the `ImportJob` they came from moves to the worker.
    opts: crate::import::ImportOptions,
    now: String,
    /// Stops preparation when the run is abandoned (the dialog closed); the worker's batch then
    /// never reaches the session, and the session removes what it already copied.
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// What the commit worker reports back: the readied files (with the probes a later import could
/// reuse), or the failure when it died (a panic in the file-system half is an error, never a
/// crash).
#[cfg(not(target_arch = "wasm32"))]
pub enum CommitMsg {
    Prepared { batch: Box<crate::import::Prepared>, cache: std::collections::HashMap<String, crate::media::ProbeInfo> },
    Failed(String),
}

/// A commit worker whose import was abandoned. The session keeps the receiver and cleans the
/// batch on its own thread, where the live catalog can say whether another import already
/// cataloged one of the copies.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct RetiredImmich {
    pub(crate) rx: std::sync::mpsc::Receiver<CommitMsg>,
    pub(crate) staging: std::path::PathBuf,
}

#[cfg(not(target_arch = "wasm32"))]
enum ImportMsg {
    /// The metadata preflight is done: the whole run's byte total (0 = indeterminate).
    Plan { total: u64 },
    /// A new file starts downloading: its staged name and the size the server announced for it
    /// (0 when it did not say).
    Start { name: String, total: u64 },
    /// Progress of the current file (bytes arrived, announced total).
    Progress { done: u64, total: u64 },
    /// The current file ended: the bytes that actually reached the staging folder (0 for a
    /// failed or empty download, whose partial file is removed).
    FileDone { bytes: u64 },
    /// The run is over: the staged files that should join the library, the fetch failures, and
    /// the bytes that actually arrived.
    Done { paths: Vec<String>, failed: Vec<Value>, bytes: u64 },
    /// The worker panicked before it could finish: the run cannot continue.
    WorkerFailed { error: String, failed: Vec<Value> },
}

#[cfg(not(target_arch = "wasm32"))]
impl ImmichImportJob {
    /// The Cancel button: in-flight transfers stop at the next chunk, no new file is started,
    /// and the finished downloads still join the library.
    pub fn cancel(&mut self) {
        self.cancelled = true;
        self.client.set_cancelled(true);
    }

    /// Drop the job because its owner went away (the dialog closed mid-import): stop the worker
    /// and hand its not-yet-committed batch to the session, which removes what never joined the
    /// library. Cleanup runs on the session thread so a copy another import has already cataloged
    /// is not unlinked. Best effort — the worker may be mid-write.
    pub fn abandon(&mut self, s: &mut Session) {
        self.cancelled = true;
        self.client.set_cancelled(true);
        let Some(phase) = self.commit.take() else {
            // the download worker only writes here; its cancel flag stops it, and a failed
            // final send removes whatever it was writing
            let _ = std::fs::remove_dir_all(&self.staging);
            return;
        };
        // The commit worker may still be reading the staged files: stop it, then let the
        // session take its batch (if it finishes one) and remove the copies and staging. Removing
        // staging here would race its reads.
        let CommitPhase { rx, cancel, .. } = phase;
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        s.retired_immich.push(RetiredImmich { rx, staging: self.staging.clone() });
    }

    /// The app is closing with this run unfinished: stop it and leave no download behind. The
    /// workers get until `deadline` to notice (a transfer stops at its next chunk, the commit
    /// worker between files); the staging folder is removed once the download worker has stopped
    /// (an open file would keep it on Windows). A commit worker that is still copying is handed to
    /// the session, whose retired batches [`Session::stop_immich_import_at_exit`] then waits for.
    pub fn stop_at_exit(&mut self, s: &mut Session, deadline: std::time::Instant) {
        self.cancel();
        if self.commit.is_some() {
            self.abandon(s);
            return;
        }
        if let Some(rx) = self.rx.take() {
            loop {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                match rx.recv_timeout(left) {
                    // the worker's last word, or no word more: it is over
                    Ok(ImportMsg::Done { .. } | ImportMsg::WorkerFailed { .. }) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        }
        let _ = std::fs::remove_dir_all(&self.staging);
        self.finish(json!({ "failed": self.failed.clone(), "error": "the app was closed while the import ran" }));
    }

    /// How much of the current file has arrived (1.0 when nothing is downloading).
    pub fn file_fraction(&self) -> f32 {
        if self.file_total == 0 {
            return 0.0;
        }
        (self.file_done as f32 / self.file_total as f32).min(1.0)
    }

    /// Where the run's files are staged (cleaned up by the session once they join).
    pub fn staging(&self) -> &std::path::Path {
        &self.staging
    }

    /// The library generation the run started in (photo ids are per library; the session refuses
    /// to commit after a switch).
    pub fn library(&self) -> u64 {
        self.library
    }

    /// What the session needs to commit the batch the worker readied: the options the import
    /// runs with, its timestamp, and the album the run joins. Missing when the commit worker is
    /// not running — a session should not be asking.
    pub fn commit_parts(&self) -> crate::Result<(crate::import::ImportOptions, String, Option<u64>, Option<String>)> {
        let Some(phase) = self.commit.as_ref() else {
            return Err(crate::EngineError::Other("the Immich import's commit is not running".into()));
        };
        Ok((phase.opts.clone(), phase.now.clone(), self.album, self.album_name.clone()))
    }

    /// The commit worker's outcome, once it is in (the session commits the batch — the catalog
    /// half — with [`Session::poll_immich_import`]).
    pub fn take_commit(&mut self) -> Option<CommitMsg> {
        self.commit.as_ref()?.rx.try_recv().ok()
    }

    /// The run's outcome is in (the session committed, or refused to): remember it and let the
    /// activity row go.
    pub fn finish(&mut self, value: Value) {
        self.finished = Some(value);
        self.commit = None;
        self.activity = None;
    }

    /// End a run that cannot produce a batch: drop its downloads and report why.
    fn fail(&mut self, error: String) {
        self.rx = None;
        self.current_file.clear();
        let _ = std::fs::remove_dir_all(&self.staging);
        self.finish(json!({ "failed": self.failed.clone(), "error": error }));
    }

    /// Take in what the workers brought back. Returns the staged files exactly once (when the
    /// download worker is done — the failures are in `failed` by then); the session then starts
    /// the commit half and stores the run's outcome in `finished` once that lands.
    pub fn poll(&mut self) -> Option<Vec<String>> {
        let mut done = None;
        let mut failed = None;
        let mut disconnected = false;
        if let Some(rx) = self.rx.as_ref() {
            loop {
                match rx.try_recv() {
                    Ok(msg) => match msg {
                        // the worker downloads one file at a time: a new start means the last one ended
                        ImportMsg::Plan { total } => {
                            self.bytes_total = total;
                        }
                        ImportMsg::Start { name, total } => {
                            if !self.current_file.is_empty() {
                                self.done += 1;
                            }
                            self.current_file = name;
                            self.file_done = 0;
                            self.file_total = total;
                        }
                        ImportMsg::Progress { done, total } => {
                            self.file_done = done;
                            if total > 0 {
                                self.file_total = total;
                            }
                            self.bytes_done = self.completed_bytes.saturating_add(done);
                        }
                        ImportMsg::FileDone { bytes } => {
                            self.completed_bytes = self.completed_bytes.saturating_add(bytes);
                            self.bytes_done = self.completed_bytes;
                            self.file_done = bytes;
                        }
                        ImportMsg::Done { paths, failed: f, bytes } => {
                            self.failed = f;
                            self.bytes_done = bytes;
                            done = Some(paths);
                        }
                        ImportMsg::WorkerFailed { error, failed: f } => {
                            failed = Some((error, f));
                            break;
                        }
                    },
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if let Some((error, failed)) = failed {
            self.failed = failed;
            self.fail(error);
            return None;
        }
        // A sender drops after Done too; only a disconnect with no outcome is a dead worker.
        if disconnected && done.is_none() {
            self.fail("the Immich download worker stopped unexpectedly".into());
            return None;
        }
        // the row's ✕ and `activity.cancel` raise the client's flag directly, without [`Self::cancel`]
        self.cancelled |= self.client.cancelled();
        // the activity row mirrors the run in bytes for its whole life: the whole-run total comes
        // from the metadata preflight (0 = indeterminate), and the current file's byte progress is
        // the detail line. The commit half does not switch the row back to file counts.
        if let Some(row) = self.activity.as_ref() {
            row.progress(self.bytes_done, self.bytes_total);
            if self.commit.is_some() {
                row.detail("");
            } else if !self.current_file.is_empty() {
                if self.file_total > 0 || self.file_done > 0 {
                    row.detail(&format!("{} · {}", self.current_file, bytes_of(self.file_done, self.file_total)));
                } else {
                    row.detail(&self.current_file);
                }
            }
        }
        if done.is_some() {
            self.rx = None;
            self.current_file.clear();
            self.done = self.total;
            if let Some(row) = self.activity.as_ref() {
                row.progress(self.bytes_done, self.bytes_total);
                row.detail("");
            }
            // the row stays: the commit half is still to run — `finish` lets it go
        }
        done
    }

    /// The downloads are in: set the run up to commit. [`crate::import::ImportJob::prepare`] —
    /// probing, hashing, copying, several files at once — runs on a worker of its own (the app's
    /// own importer uses the same split, so no frame waits on a disk); the session commits the
    /// batch that comes back as one `library.import` undo step.
    pub fn start_commit(&mut self, s: &mut Session, paths: Vec<String>) {
        let opts = crate::import::ImportOptions {
            mode: crate::import::ImportMode::Copy,
            temporary_sources: true,
            destination: self.destination.clone(),
            organize: self.organize.as_deref().and_then(crate::import::Organize::parse).unwrap_or_default(),
            // (as the synchronous path, which is a `library.import`)
            pair_raw_jpeg: crate::import::PairRawJpeg::Preference,
            ..Default::default()
        };
        let job = match crate::import::ImportJob::new(s, opts) {
            Ok(job) => job,
            Err(e) => {
                self.fail(e.to_string());
                return;
            }
        };
        let (opts, now) = (job.opts.clone(), job.now().to_string());
        // a fresh flag, not the client's cancel one: a Cancel must stop the transfers, and the
        // files that already finished must still join ("the finished downloads still join" is the
        // documented promise). The download worker keeps checking the client's flag.
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = spawn_commit_worker(tx, job, paths, cancel.clone(), self.staging.clone())
            .map_err(|e| format!("immich.import: could not start the commit worker: {e}"));
        match worker {
            // a dead worker simply never answers; the catch in `run_commit_worker` always does
            Ok(()) => self.commit = Some(CommitPhase { rx, opts, now, cancel }),
            Err(e) => self.fail(e),
        }
    }
}

/// What the preflight learned about one requested asset: the name its download lands under,
/// whether it is an image, and the size the whole-run byte total can use.
#[cfg(not(target_arch = "wasm32"))]
struct PlannedAsset {
    id: String,
    name: String,
    kind: Option<String>,
    size: Option<u64>,
    image: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl PlannedAsset {
    fn rejection(&self) -> Value {
        let kind = self.kind.as_deref().unwrap_or("this asset");
        json!({ "id": self.id, "error": format!("{kind} is not an image — only images are imported") })
    }
}

/// The metadata lookup each download needs anyway, done once: its safe file name, its type and
/// its EXIF size. A lookup that fails keeps the old fallback name and is treated as an image of
/// unknown size (the download may still work); an explicit non-image is rejected before any
/// bytes are fetched.
#[cfg(not(target_arch = "wasm32"))]
fn preflight(c: &lightcraft_immich::Client, id: &str) -> PlannedAsset {
    match c.asset(id) {
        Ok(a) => {
            let size = a.file_size_in_byte();
            let image = a.is_image();
            PlannedAsset { id: id.to_string(), name: safe_file_name(&a.original_file_name, id), kind: a.asset_type, size, image }
        }
        Err(_) => PlannedAsset { id: id.to_string(), name: safe_file_name("", id), kind: None, size: None, image: true },
    }
}

/// The whole-run total: every image's announced size, or 0 (indeterminate) when any is unknown
/// or the sum cannot be represented. Non-images are left out by the caller.
#[cfg(not(target_arch = "wasm32"))]
fn planned_total(plans: &[PlannedAsset]) -> u64 {
    let mut total = 0u64;
    for plan in plans {
        let Some(next) = plan.size.and_then(|size| total.checked_add(size)) else {
            return 0;
        };
        total = next;
    }
    total
}

/// Download `id`'s original into `staging` under the given name, reporting progress. Returns the
/// staged file and the bytes written, or the failure (as `immich.import` reports it). A partial
/// file left by a failure is removed — nothing half-downloaded ever stays staged.
#[cfg(not(target_arch = "wasm32"))]
fn download_one(
    c: &lightcraft_immich::Client,
    staging: &std::path::Path,
    id: &str,
    name: &str,
    progress: impl FnMut(u64, u64),
) -> std::result::Result<(std::path::PathBuf, u64), Value> {
    let dest = staged_path(staging, name);
    match std::fs::File::create(&dest) {
        Ok(mut f) => match c.download_original(id, &mut f, progress) {
            Ok(0) => {
                let _ = std::fs::remove_file(&dest);
                Err(json!({ "id": id, "error": "the server sent an empty file" }))
            }
            Ok(bytes) => Ok((dest, bytes)),
            Err(e) => {
                let _ = std::fs::remove_file(&dest);
                Err(json!({ "id": id, "error": e.to_string() }))
            }
        },
        Err(e) => Err(json!({ "id": id, "error": format!("could not write the download: {e}") })),
    }
}

#[cfg(target_arch = "wasm32")]
fn valid_url(url: &str) -> bool {
    url.len() <= 2000
        && (url.starts_with("http://") || url.starts_with("https://"))
        && url.chars().all(|c| !c.is_control() && !c.is_whitespace())
        && url.find("//").is_some_and(|i| !url[i + 2..].starts_with('/'))
}

/// The settings command and `Client::new` must accept exactly the same addresses: otherwise Add
/// succeeds and the first Test fails before a request is made. The browser build has no client, so
/// it keeps the local shape check.
fn valid_server_url(url: &str) -> bool {
    if url.len() > 2000 {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        lightcraft_immich::validate_base_url(url).is_ok()
    }
    #[cfg(target_arch = "wasm32")]
    {
        valid_url(url) && !url.contains('?')
    }
}

/// `http://host:2283/prefix` → `host:2283` — the display name when the user did not pick one.
fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let host = rest.split('/').next().unwrap_or_default();
    let host = host.rsplit('@').next().unwrap_or(host);
    if host.is_empty() { url.to_string() } else { host.to_string() }
}

impl ImmichServer {
    fn normalise(url: &str) -> String {
        url.trim().trim_end_matches('/').to_string()
    }
    fn matches_name(&self, name: &str) -> bool {
        !name.is_empty() && self.name.eq_ignore_ascii_case(name)
    }
    fn matches_url(&self, url: &str) -> bool {
        !url.is_empty() && Self::normalise(&self.url) == Self::normalise(url)
    }
    /// A caller that only has a free-form `server` selector gets either kind. Callers that know
    /// whether they hold a name or a URL use the typed methods, so a name that spells another
    /// server's URL cannot select that other server.
    fn matches(&self, sel: &str) -> bool {
        self.matches_name(sel) || self.matches_url(sel)
    }
    /// What commands may show: everything except the key.
    fn public(&self) -> Value {
        json!({
            "name": self.name,
            "url": self.url,
            "insecure": !self.url.starts_with("https://"),
            "key": if self.api_key.is_empty() { "missing" } else { "set" },
            "verified": self.verified,
        })
    }
}

fn current(s: &Session) -> Value {
    json!({ "servers": s.immich_servers.iter().map(ImmichServer::public).collect::<Vec<_>>() })
}

/// Resolve a combined name-or-URL selector. A name that equals another entry's URL can match two
/// entries, and silently choosing the first would authenticate or remove the wrong server.
fn server_index(servers: &[ImmichServer], sel: &str, cid: &'static str) -> Result<usize> {
    let mut found = None;
    for (i, server) in servers.iter().enumerate() {
        if server.matches(sel) {
            if found.is_some() {
                return Err(bad(cid, format!("Immich server `{sel}` is ambiguous — use a unique name or URL")));
            }
            found = Some(i);
        }
    }
    found.ok_or_else(|| {
        let names: Vec<&str> = servers.iter().map(|x| x.name.as_str()).collect();
        bad(cid, format!("unknown Immich server `{sel}` (configured: {})", names.join(", ")))
    })
}

/// Read, add and remove servers. The key goes in and never comes back out.
fn servers(s: &mut Session, p: &Value) -> Result<Value> {
    const CID: &str = "immich.servers";
    if p.get("add").is_none() && p.get("remove").is_none() {
        return Ok(current(s));
    }
    // The edit lands on the file as it is now, under the store lock: another window or a headless
    // session may have added a server since this session loaded its snapshot. Validation and both
    // operations share one read and one save, so a failure leaves the file and session untouched.
    update_servers(s, |next| {
        if let Some(a) = p.get("add") {
            let url = str_param(a, "url").unwrap_or_default().trim().to_string();
            if !valid_server_url(&url) {
                return Err(bad(
                    CID,
                    "`url` must be the http:// or https:// address of your Immich server, without a query (e.g. https://photos.lan:2283)",
                ));
            }
            let key = str_param(a, "apiKey").unwrap_or_default().trim().to_string();
            if key.is_empty() || key.len() > 200 || key.chars().any(char::is_control) {
                return Err(bad(CID, "`apiKey` is required — create one in Immich under Settings → API keys"));
            }
            let name = match str_param(a, "name").map(str::trim).filter(|n| !n.is_empty()) {
                Some(n) if n.chars().count() <= 100 && !n.chars().any(char::is_control) => n.to_string(),
                Some(_) => return Err(bad(CID, "`name` is too long")),
                None => host_of(&url),
            };
            // a fresh entry is unverified — File ▸ Import from Immich unlocks only after a Test
            let entry = ImmichServer { name, url, api_key: key, verified: false };
            let names = |skip: usize| next.iter().enumerate().any(|(j, x)| j != skip && x.name.eq_ignore_ascii_case(&entry.name));
            match next.iter().position(|x| x.matches_url(&entry.url)) {
                // an existing server with this address is replaced — but the name must not collide
                // with a *different* server's (a reversed proxy prefix means one host can be several)
                Some(i) => {
                    if names(i) {
                        return Err(bad(CID, format!("a server named `{}` already exists — remove it first", entry.name)));
                    }
                    next[i] = entry;
                }
                None => {
                    if next.len() >= MAX_SERVERS {
                        return Err(bad(CID, "too many servers configured (32)"));
                    }
                    if names(usize::MAX) {
                        return Err(bad(CID, format!("a server named `{}` already exists — remove it first", entry.name)));
                    }
                    next.push(entry);
                }
            }
        }
        if let Some(rm) = p.get("remove") {
            let name = str_param(rm, "name").map(str::trim).filter(|n| !n.is_empty());
            let url = str_param(rm, "url").map(str::trim).filter(|u| !u.is_empty());
            // A name that spells another server's URL must not remove both: the caller knows which
            // kind of selector it holds.
            let (sel, by_name) = match (name, url) {
                (Some(_), Some(_)) => return Err(bad(CID, "`remove` takes `name` or `url`, not both")),
                (Some(n), None) => (n, true),
                (None, Some(u)) => (u, false),
                (None, None) => return Err(bad(CID, "`remove` needs a `name` or `url`")),
            };
            let had = next.len();
            next.retain(|x| if by_name { !x.matches_name(sel) } else { !x.matches_url(sel) });
            if next.len() == had {
                return Err(bad(CID, format!("no Immich server `{sel}`")));
            }
        }
        Ok(())
    })?;
    Ok(current(s))
}

#[cfg(not(target_arch = "wasm32"))]
fn net(cid: &'static str) -> impl Fn(lightcraft_immich::Error) -> EngineError {
    move |e| EngineError::Other(format!("{cid}: {e}"))
}

#[cfg(not(target_arch = "wasm32"))]
fn server_of<'a>(s: &'a Session, p: &Value, cid: &'static str) -> Result<&'a ImmichServer> {
    let sel = str_param(p, "server").unwrap_or("").trim().to_string();
    if s.immich_servers.is_empty() {
        return Err(bad(cid, "no Immich server is configured — immich.servers {add: {url, apiKey}}"));
    }
    if sel.is_empty() {
        return s.immich_servers.first().ok_or_else(|| bad(cid, "no server"));
    }
    let i = server_index(&s.immich_servers, &sel, cid)?;
    Ok(&s.immich_servers[i])
}

/// Which moment of a day a date-only value means: the server wants a full date and time, and a range
/// that names a day covers all of it.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
enum DayEdge {
    Start,
    End,
}

/// A date parameter as the server wants it, a full ISO 8601 date and time in UTC: a date like
/// `2026-01-01` becomes the start of that day (`createdAfter`, `updatedAfter`) or its end
/// (`createdBefore`), a date and time without a zone is taken as UTC, and a date and time with a
/// zone is kept. Anything else (a number, a word, a date that does not exist) is refused; an
/// empty string is no filter.
#[cfg(not(target_arch = "wasm32"))]
fn date_param(p: &Value, key: &str, cid: &'static str, edge: DayEdge) -> Result<Option<String>> {
    use chrono::{DateTime, NaiveDate, NaiveDateTime};
    let refuse = || bad(cid, format!("`{key}` must be an ISO 8601 date like 2026-01-01 or 2026-01-01T00:00:00Z"));
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(d)) => {
            let d = d.trim();
            if d.is_empty() {
                return Ok(None);
            }
            if d.len() > 64 || d.chars().any(char::is_control) {
                return Err(refuse());
            }
            if d.len() == 10
                && let Ok(day) = NaiveDate::parse_from_str(d, "%Y-%m-%d")
            {
                let time = match edge {
                    DayEdge::Start => "T00:00:00.000Z",
                    DayEdge::End => "T23:59:59.999Z",
                };
                return Ok(Some(format!("{}{time}", day.format("%Y-%m-%d"))));
            }
            if DateTime::parse_from_rfc3339(d).is_ok() {
                return Ok(Some(d.to_string()));
            }
            if let Ok(at) = NaiveDateTime::parse_from_str(d, "%Y-%m-%dT%H:%M:%S%.f") {
                return Ok(Some(at.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()));
            }
            Err(refuse())
        }
        _ => Err(bad(cid, format!("`{key}` must be a date string"))),
    }
}

/// Is the Immich server up, and what does it report? The settings dialog's "Test" button.
/// A passing test marks the server verified (File ▸ Import from Immich needs one that is) — and
/// a test only counts once an *authenticated* call succeeded: ping and version are public
/// endpoints on Immich, so a key the server rejects must not mark a server ready.
#[cfg(not(target_arch = "wasm32"))]
fn test(s: &mut Session, p: &Value) -> Result<Value> {
    const CID: &str = "immich.test";
    let (url, key) = {
        let srv = server_of(s, p, CID)?;
        (srv.url.clone(), srv.api_key.clone())
    };
    let answer = test_network(&url, &key)?;
    mark_tested(s, &url, &key)?;
    Ok(answer)
}

/// The network half of [`test`]: no session needed, so a caller that must not wait for the server
/// can run it on a worker thread.
#[cfg(not(target_arch = "wasm32"))]
fn test_network(url: &str, key: &str) -> Result<Value> {
    const CID: &str = "immich.test";
    let c = lightcraft_immich::Client::new(url, key, Default::default()).map_err(net(CID))?;
    let pong = c.ping().map_err(net(CID))?;
    let version = c.version().map_err(net(CID))?;
    let _albums = c.albums().map_err(net(CID))?; // authenticated: proves the key is accepted
    Ok(json!({ "ok": true, "pong": pong, "version": version.to_string() }))
}

/// The session half of [`test`]. The network test ran without the store lock. Mark the fresh file
/// only if the entry it tested is still the entry on disk: another window may have replaced the
/// URL or key meanwhile, and a result for the old configuration must not verify the new one.
#[cfg(not(target_arch = "wasm32"))]
fn mark_tested(s: &mut Session, url: &str, key: &str) -> Result<()> {
    update_servers(s, |next| mark_test_passed(next, url, key, "immich.test"))
}

/// Record a passed authenticated test against the entry it actually tested. The URL and API key
/// must both still match: an entry replaced under the same name (or URL) is a different server
/// configuration and needs its own test.
fn mark_test_passed(servers: &mut [ImmichServer], url: &str, key: &str, cid: &'static str) -> Result<()> {
    match servers.iter_mut().find(|x| x.matches_url(url) && x.api_key == key) {
        Some(server) => {
            server.verified = true;
            Ok(())
        }
        None => Err(bad(cid, "the server's URL or API key changed while it was being tested — test it again")),
    }
}

/// Record that `server` passed a test. The UI runs its tests on a worker thread (the UI thread
/// never waits for the network), so it calls this with the answer; `immich.test` calls it itself.
/// No network happens here — the claim is only as good as the test that made it.
fn verify(s: &mut Session, p: &Value) -> Result<Value> {
    const CID: &str = "immich.verify";
    let sel = str_param(p, "server").unwrap_or("").trim().to_string();
    if sel.is_empty() {
        return Err(bad(CID, "`server` is the name or URL of a configured Immich server"));
    }
    // The UI tests on a worker and then calls this with the name it tested. The session's entry is
    // the tested configuration; only mark the fresh file when that same URL and key are still
    // there. A name that equals another entry's URL is ambiguous, not a match.
    let tested = {
        let i = server_index(&s.immich_servers, &sel, CID)?;
        let server = &s.immich_servers[i];
        (server.url.clone(), server.api_key.clone())
    };
    update_servers(s, |next| {
        let i = server_index(next, &sel, CID)?;
        let server = &mut next[i];
        if (server.url.clone(), server.api_key.clone()) != tested {
            return Err(bad(CID, "the server's URL or API key changed since it was tested — test it again"));
        }
        server.verified = true;
        Ok(())
    })?;
    Ok(current(s))
}

#[cfg(not(target_arch = "wasm32"))]
fn albums(s: &mut Session, p: &Value) -> Result<Value> {
    let srv = server_of(s, p, "immich.albums")?;
    albums_network(&srv.url, &srv.api_key)
}

/// The network half of [`albums`] (see [`test_network`]).
#[cfg(not(target_arch = "wasm32"))]
fn albums_network(url: &str, key: &str) -> Result<Value> {
    const CID: &str = "immich.albums";
    let c = lightcraft_immich::Client::new(url, key, Default::default()).map_err(net(CID))?;
    let list = c.albums().map_err(net(CID))?;
    Ok(json!({
        "albums": list.iter().map(|a| json!({ "id": a.id, "name": a.album_name, "assetCount": a.asset_count })).collect::<Vec<_>>(),
    }))
}

/// One page of a search. Answers are the crate's tolerant DTOs, so a 3.x server that adds or
/// drops fields changes what is `None`, never the shape of this answer.
#[cfg(not(target_arch = "wasm32"))]
fn browse(s: &mut Session, p: &Value) -> Result<Value> {
    let srv = server_of(s, p, "immich.browse")?;
    browse_network(&srv.url, &srv.api_key, p)
}

/// The network half of [`browse`] (see [`test_network`]).
#[cfg(not(target_arch = "wasm32"))]
fn browse_network(url: &str, key: &str, p: &Value) -> Result<Value> {
    use lightcraft_immich::SearchQuery;
    const CID: &str = "immich.browse";
    let c = lightcraft_immich::Client::new(url, key, Default::default()).map_err(net(CID))?;
    let rating = match p.get("rating") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_u64() {
            Some(n @ 1..=5) => Some(n as u32),
            _ => return Err(bad(CID, "`rating` is a whole number 1…5")),
        },
    };
    let mut q = SearchQuery {
        is_favorite: match p.get("isFavorite") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_bool().ok_or_else(|| bad(CID, "`isFavorite` must be true or false"))?),
        },
        rating,
        created_after: date_param(p, "createdAfter", CID, DayEdge::Start)?,
        created_before: date_param(p, "createdBefore", CID, DayEdge::End)?,
        updated_after: date_param(p, "updatedAfter", CID, DayEdge::Start)?,
        asset_type: match p.get("type") {
            None | Some(Value::Null) => Some("IMAGE".to_string()),
            Some(Value::String(t)) if t == "IMAGE" => Some(t.clone()),
            Some(Value::String(t)) if t == "VIDEO" => return Err(bad(CID, "only images can be browsed")),
            Some(_) => return Err(bad(CID, "`type` is \"IMAGE\" (this app imports images only)")),
        },
        page: p.get("page").and_then(Value::as_u64).unwrap_or(1).clamp(1, 100_000) as u32,
        page_size: p.get("pageSize").and_then(Value::as_u64).unwrap_or(60).clamp(1, 1000) as u32,
        ..Default::default()
    };
    if let Some(album) = str_param(p, "album").map(str::trim).filter(|a| !a.is_empty()) {
        let albums = c.albums().map_err(net(CID))?;
        match albums.iter().find(|a| a.id == album || a.album_name.eq_ignore_ascii_case(album)) {
            Some(a) => q.album_ids = vec![a.id.clone()],
            None => return Err(bad(CID, format!("no album `{album}` on the server — immich.albums lists them"))),
        }
    }
    let page = c.search(&q).map_err(net(CID))?;
    Ok(json!({
        "page": page.page,
        "maybeMore": page.maybe_more,
        "assets": page.items.iter().filter(|a| a.is_image()).map(|a| json!({
            "id": a.id,
            "checksum": a.checksum,
            "fileName": a.original_file_name,
            "createdAt": a.file_created_at,
            "isFavorite": a.is_favorite,
            "rating": a.rating,
        })).collect::<Vec<_>>(),
    }))
}

/// One of the commands that only wait for the server (`immich.test`, `immich.albums`,
/// `immich.browse`), split so the wait can happen off the thread that owns the session: the server
/// is chosen and its address and key copied under the session ([`RemoteCall::plan`]), the network
/// work runs anywhere ([`RemoteCall::run`]), and the answer is taken back in under the session
/// ([`RemoteCall::finish`]).
#[cfg(not(target_arch = "wasm32"))]
pub struct RemoteCall {
    command: &'static str,
    url: String,
    key: String,
    params: Value,
}

#[cfg(not(target_arch = "wasm32"))]
impl RemoteCall {
    /// `None` when `id` is not one of these commands; otherwise the call, or why it can't be made
    /// (no such server).
    pub fn plan(s: &Session, id: &str, p: &Value) -> Option<Result<RemoteCall>> {
        let command = ["immich.test", "immich.albums", "immich.browse"].into_iter().find(|c| *c == id)?;
        Some(server_of(s, p, command).map(|srv| RemoteCall { command, url: srv.url.clone(), key: srv.api_key.clone(), params: p.clone() }))
    }

    /// The network work, with the command's own answer or refusal.
    pub fn run(&self) -> Result<Value> {
        match self.command {
            "immich.test" => test_network(&self.url, &self.key),
            "immich.albums" => albums_network(&self.url, &self.key),
            _ => browse_network(&self.url, &self.key, &self.params),
        }
    }

    /// Take the answer of [`RemoteCall::run`] in: a passed test marks the server it tested, if
    /// that entry is still the one in the settings.
    pub fn finish(&self, s: &mut Session, answer: Value) -> Result<Value> {
        if self.command == "immich.test" {
            mark_tested(s, &self.url, &self.key)?;
        }
        Ok(answer)
    }
}

/// The most bytes a staged name may use: ext4 allows 255 per path component, and `staged_path`
/// may append a `-999` collision suffix.
#[cfg(not(target_arch = "wasm32"))]
const STAGED_NAME_BUDGET: usize = 255 - "-999".len();

/// Cut `s` to at most `max` bytes without splitting a UTF-8 code point.
#[cfg(not(target_arch = "wasm32"))]
fn utf8_prefix(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// `text` with the characters a file name can't hold (separators, control and reserved characters) replaced.
#[cfg(not(target_arch = "wasm32"))]
fn replace_reserved(text: &str) -> String {
    text.chars().map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c }).collect()
}

/// Strip a server-supplied name down to one safe file name for the staging folder. The component
/// limit of a file system is 255 *bytes*, so the result is bounded by UTF-8 bytes, cut at a char
/// boundary, with room left for `staged_path`'s `-{n}` suffix. A long basename keeps its final
/// extension when the stem can still hold at least one character; an extension too large to fit
/// gets no special treatment.
#[cfg(not(target_arch = "wasm32"))]
fn safe_file_name(given: &str, id: &str) -> String {
    let base = given.rsplit(['/', '\\']).next().unwrap_or(given);
    let mut out = replace_reserved(base);
    let trimmed = out.trim_matches(|c| c == ' ' || c == '.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        // the id is server-supplied like the name: it gets the same cleaning, or a separator in it
        // (`x/../../Startup/a.bat`) would make the staged path leave the staging folder on Windows
        let id = replace_reserved(id);
        // a byte cut here would panic on a multi-byte id
        return format!("immich-{}", utf8_prefix(&id, 160));
    }
    // Windows resolves device names (CON, NUL, COM1…) even with an extension, so prefix those.
    let stem = out.split('.').next().unwrap_or(&out).trim_end_matches(' ').to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0');
    if reserved {
        out.insert(0, '_');
    }
    if out.len() > STAGED_NAME_BUDGET {
        let mut kept = None;
        if let Some((stem, _)) = out.rsplit_once('.') {
            let extension = &out[stem.len()..]; // includes the dot
            if !stem.is_empty()
                && extension.len() < STAGED_NAME_BUDGET
                && let Some(room) = STAGED_NAME_BUDGET.checked_sub(extension.len())
            {
                let stem = utf8_prefix(stem, room);
                if !stem.is_empty() {
                    kept = Some(format!("{stem}{extension}"));
                }
            }
        }
        out = kept.unwrap_or_else(|| utf8_prefix(&out, STAGED_NAME_BUDGET).to_string());
    }
    out
}

/// Whether `path` is `dir` or lies below it, compared as the import pipeline compares paths
/// (links followed, `..` folded, Windows case ignored).
#[cfg(not(target_arch = "wasm32"))]
fn path_within(path: &std::path::Path, dir: &std::path::Path) -> bool {
    crate::import_move::compare_key(path).starts_with(crate::import_move::compare_key(dir))
}

/// `immich.import` only copies. The same destination prerequisite [`crate::import::ImportJob::new`]
/// enforces, checked before a download starts so a run that cannot import never spends bandwidth
/// or staging space. An explicit destination is enough without a library.
#[cfg(not(target_arch = "wasm32"))]
fn ensure_copy_destination(s: &Session, destination: Option<&str>) -> Result<()> {
    match s.library.as_ref() {
        Some(lib) if lib.on_disk => Ok(()),
        Some(_) => {
            Err(EngineError::Other("copying or moving needs a library stored on disk, not one that keeps photos only in its own storage".into()))
        }
        None if destination.is_some() => Ok(()),
        None => Err(EngineError::Other("copying or moving needs a destination folder or an open library".into())),
    }
}

/// The prefix of every staging folder's name; the process id follows it.
#[cfg(not(target_arch = "wasm32"))]
const STAGING_PREFIX: &str = "lightcraft-immich-";

/// Whether the process `pid` still runs. When that cannot be told, it does.
#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    use rustix::io::Errno;
    use rustix::process::{Pid, test_kill_process};
    let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else { return true };
    !matches!(test_kill_process(pid), Err(Errno::SRCH))
}

/// Whether the staging folder `dir`, named for the process `pid`, was left behind by a run that
/// ended without removing it. Where a process cannot be looked up, a folder untouched for a day is
/// one.
#[cfg(not(target_arch = "wasm32"))]
fn staging_is_abandoned(pid: u32, dir: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        let _ = dir;
        !process_is_alive(pid)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        let day = std::time::Duration::from_secs(24 * 60 * 60);
        std::fs::metadata(dir).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > day)
    }
}

/// Remove the staging folders in `root` that a process other than this one left behind, where
/// `abandoned(pid, folder)` says its run is over (a crash, or a quit that did not get to clean up).
/// Only folders of the exact shape [`staging_dir_for`] makes, and never a link. Returns the ones
/// removed.
#[cfg(not(target_arch = "wasm32"))]
fn remove_abandoned_staging(root: &std::path::Path, abandoned: impl Fn(u32, &std::path::Path) -> bool) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else { return Vec::new() };
    let mut removed = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(rest) = name.to_str().and_then(|n| n.strip_prefix(STAGING_PREFIX)) else { continue };
        let mut parts = rest.split('-');
        let (Some(pid), Some(nanos), Some(seq), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else { continue };
        let (Ok(pid), true, true) = (
            pid.parse::<u32>(),
            !nanos.is_empty() && nanos.chars().all(|c| c.is_ascii_hexdigit()),
            !seq.is_empty() && seq.chars().all(|c| c.is_ascii_hexdigit()),
        ) else {
            continue;
        };
        let path = entry.path();
        let is_folder = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir());
        if pid == std::process::id() || !is_folder || !abandoned(pid, &path) {
            continue;
        }
        if std::fs::remove_dir_all(&path).is_ok() {
            removed.push(path);
        }
    }
    removed
}

/// One fresh staging folder per import: a per-process sequence plus the clock make the name
/// unpredictable (a pid alone is guessable), and on Unix the folder is created `0700`, so a
/// neighbour on the same box cannot list it or plant a file in it before the import pipeline
/// reads it. It is removed again when the import ends.
/// Not inside the library or the copy destination — the pipeline never copies a file that
/// already sits inside either (import.rs treats it as added-in-place), and `copy` is the point.
#[cfg(not(target_arch = "wasm32"))]
fn staging_dir_for(library: Option<&std::path::Path>, destination: Option<&std::path::Path>) -> Result<std::path::PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);
    let temp = std::env::temp_dir();
    let avoid = [library, destination];
    let outside = |p: &std::path::Path| avoid.iter().flatten().all(|dir| !path_within(p, dir));
    let root = if outside(&temp) {
        temp
    } else {
        // The temp folder is inside the library or the destination: prefer the per-user cache,
        // then a sibling of the temp folder when both are held by either.
        match crate::config::cache_dir().filter(|p| outside(p)) {
            Some(cache) => cache,
            None => {
                let parent = temp.parent().unwrap_or(&temp).to_path_buf();
                if !outside(&parent) {
                    return Err(EngineError::Other("immich.import: no staging folder is available outside the library and destination".into()));
                }
                parent
            }
        }
    };
    std::fs::create_dir_all(&root).map_err(|e| EngineError::Other(format!("immich.import: could not create the staging folder: {e}")))?;
    // what an earlier run that died left here is private photos nobody will ask for again; it can be
    // gigabytes, so it goes on a thread of its own
    let swept = root.clone();
    let _ = std::thread::Builder::new().name("lc-immich-sweep".into()).spawn(move || {
        remove_abandoned_staging(&swept, staging_is_abandoned);
    });
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let dir = root.join(format!("{STAGING_PREFIX}{}-{nanos:x}-{:x}", std::process::id(), STAGING_SEQ.fetch_add(1, Ordering::Relaxed)));
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dir).map_err(|e| EngineError::Other(format!("immich.import: could not create the staging folder: {e}")))?;
    Ok(dir)
}

#[cfg(not(target_arch = "wasm32"))]
fn staged_path(staging: &std::path::Path, name: &str) -> std::path::PathBuf {
    let stem = name.rsplit_once('.').map(|(s, e)| (s.to_string(), format!(".{e}"))).unwrap_or_else(|| (name.to_string(), String::new()));
    for n in 0..1000u32 {
        let candidate = if n == 0 { staging.join(name) } else { staging.join(format!("{}-{n}{}", stem.0, stem.1)) };
        if !candidate.exists() {
            return candidate;
        }
    }
    staging.join(format!("immich-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)))
}

/// Download the named assets, then run them through the untouched import pipeline (probe,
/// content-hash dedupe, undoable copy). The downloads are staged in the system temp folder, so
/// the import always copies them into the library — "add" (keep the files where they are) would
/// leave the library's photos somewhere the OS can delete.
///
/// `background: true` (the dialog's path) starts the engine's own worker and returns at once;
/// the run then lives in `Session::immich_import`, polled with `poll_immich_import`. Without it
/// (CLI, MCP) the command does the work and waits, like before.
#[cfg(not(target_arch = "wasm32"))]
fn import(s: &mut Session, p: &Value) -> Result<Value> {
    const CID: &str = "immich.import";
    let ids: Vec<String> = match p.get("ids").and_then(Value::as_array) {
        Some(a) if !a.is_empty() => {
            let mut v = Vec::with_capacity(a.len());
            for x in a {
                let Some(x) = x.as_str().filter(|x| !x.is_empty() && x.len() <= 500 && !x.chars().any(char::is_control)) else {
                    return Err(bad(CID, "`ids` must be asset id strings from immich.browse"));
                };
                v.push(x.to_string());
            }
            v
        }
        _ => return Err(bad(CID, "`ids` — asset ids from immich.browse — is required")),
    };
    if ids.len() > 10_000 {
        return Err(bad(CID, "too many ids at once (10 000)"));
    }
    let mode = str_param(p, "mode").unwrap_or("copy");
    if mode != "copy" {
        return Err(bad(
            CID,
            "`mode` is \"copy\" — Immich downloads are staged in the system temp folder, and \"add\" would leave the imported photos somewhere the OS can delete; v1 imports by copy",
        ));
    }
    let srv = server_of(s, p, CID)?;
    let client = std::sync::Arc::new(lightcraft_immich::Client::new(&srv.url, &srv.api_key, Default::default()).map_err(net(CID))?);
    let background = p.get("background").and_then(Value::as_bool).unwrap_or(false);
    // the album the run joins at the end, checked up front so a bad id fails before anything
    // downloads (`library.import` checks it too, but the background completion would only find
    // out after the whole run)
    let requested_album = p.get("album").and_then(Value::as_u64);
    if let Some(a) = requested_album
        && s.catalog.album(lightcraft_catalog::AlbumId(a)).is_none_or(|al| al.folder || al.is_smart())
    {
        return Err(bad(CID, "album must be a regular album"));
    }
    let album_name = str_param(p, "albumName").map(str::trim).filter(|n| !n.is_empty()).map(str::to_string);
    // With no explicit album choice, an import belongs to the regular album on screen when it
    // starts — not to whichever album (or other source) the session shows when it lands.
    let album = requested_album.or_else(|| {
        if album_name.is_some() {
            return None;
        }
        match s.source {
            crate::LibrarySource::Album(a) if s.catalog.album(a).is_some_and(|al| !al.folder && !al.is_smart()) => Some(a.0),
            _ => None,
        }
    });
    // The folder on screen is the destination too: a Local browse takes the files straight into
    // that folder; a library folder keeps the normal date organization inside it. Explicit
    // options win. Everything is settled now, before a background run can outlive the view.
    let explicit_organize = str_param(p, "organize");
    if let Some(o) = explicit_organize {
        // the checks `library.import` makes, before anything is staged or downloaded in either mode
        match crate::import::Organize::parse(o) {
            None => return Err(bad(CID, format!("unknown organize `{o}` (date|month|flat, or a folder template)"))),
            Some(crate::import::Organize::Template(t)) => {
                if let Some(e) = crate::rename::folder_template_error(&t) {
                    return Err(bad(CID, e));
                }
            }
            Some(_) => {}
        }
    }
    let (source_destination, source_organize) = match s.source {
        crate::LibrarySource::Folder => (s.browse.as_ref().map(|b| b.path.clone()), Some("flat".to_string())),
        crate::LibrarySource::LibraryFolder => (s.library_folder.clone(), None),
        _ => (None, None),
    };
    let destination = str_param(p, "destination").map(str::trim).filter(|d| !d.is_empty()).map(str::to_string).or(source_destination);
    let organize = explicit_organize.map(str::to_string).or(source_organize);
    // No staging and no transfer until the import has somewhere durable to put the photos.
    ensure_copy_destination(s, destination.as_deref())?;
    if background {
        if s.immich_import.as_ref().is_some_and(|job| job.finished.is_none()) {
            return Err(EngineError::Other("immich.import: an import is already running".to_string()));
        }
        // one activity-stack row for the whole run (docs/background-tasks.md): the row's ✕,
        // `activity.cancel` and the dialog's Cancel all set the client's cancel flag, which the
        // workers check between files and mid-transfer
        let activity = s.activity.start("import", "Importing from Photo Server", crate::activity::Cancel::Flag(client.cancel_flag()));
        activity.set_unit(crate::activity::Unit::Bytes);
        activity.progress(0, 0);
        let job_id = activity.id();
        let staging = staging_dir_for(s.library.as_ref().map(|l| l.dir.as_path()), destination.as_deref().map(std::path::Path::new))?;
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("lc-immich-import".into())
            .spawn({
                let client = client.clone();
                let staging = staging.clone();
                let ids = ids.clone();
                move || run_download_worker(tx, client, staging, ids)
            })
            .map_err(|e| {
                let _ = std::fs::remove_dir_all(&staging);
                EngineError::Other(format!("{CID}: could not start the import worker: {e}"))
            })?;
        s.immich_import = Some(ImmichImportJob {
            id: job_id,
            total: ids.len(),
            done: 0,
            current_file: String::new(),
            file_done: 0,
            file_total: 0,
            bytes_done: 0,
            bytes_total: 0,
            completed_bytes: 0,
            failed: Vec::new(),
            finished: None,
            cancelled: false,
            rx: Some(rx),
            client,
            staging,
            album,
            album_name,
            destination,
            organize,
            library: s.library_generation(),
            commit: None,
            activity: Some(activity),
        });
        let _ = worker; // the job polls the channel; a worker that dies is caught there (and by the guard)
        return Ok(json!({ "importing": ids.len(), "jobId": job_id }));
    }
    let staging = staging_dir_for(s.library.as_ref().map(|l| l.dir.as_path()), destination.as_deref().map(std::path::Path::new))?;
    let mut paths: Vec<String> = Vec::new();
    let mut failed: Vec<Value> = Vec::new();
    // Same order as the background worker: every id's metadata is known before any original
    // downloads, and an explicit non-image is rejected without fetching its bytes.
    let mut plans: Vec<PlannedAsset> = Vec::new();
    for id in &ids {
        let plan = preflight(client.as_ref(), id);
        if plan.image {
            plans.push(plan)
        } else {
            failed.push(plan.rejection())
        };
    }
    for plan in &plans {
        match download_one(client.as_ref(), &staging, &plan.id, &plan.name, |_, _| {}) {
            Ok((dest, _)) => paths.push(dest.to_string_lossy().into_owned()),
            Err(f) => failed.push(f),
        }
    }
    if paths.is_empty() {
        let _ = std::fs::remove_dir(&staging);
        return Err(EngineError::Other(format!("{CID}: nothing could be downloaded — {failed:?}")));
    }
    let mut params = json!({ "paths": paths, "mode": "copy" });
    if let Some(a) = album {
        params["album"] = json!(a);
    }
    if let Some(name) = &album_name {
        params["albumName"] = json!(name);
    }
    if let Some(dest) = &destination {
        params["destination"] = json!(dest);
    }
    if let Some(org) = &organize {
        params["organize"] = json!(org);
    }
    let imported = super::library::import_params(s, &params).and_then(|mut req| {
        req.opts.temporary_sources = true;
        s.execute_fn("library.import", |s| {
            let commit0 = s.commits();
            let report = crate::import::import_with(s, &req.paths, &req.opts)?;
            let report = super::library::import_batch_done(s, report, req.album, req.album_name.as_deref())?;
            super::library::import_finished(s, commit0, report)
        })
    });
    let report = match imported {
        Ok(r) => r,
        Err(e) => {
            // the bytes did not make it into the library: nothing may stay staged
            for path in &paths {
                let _ = std::fs::remove_file(path);
            }
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    };
    // the bytes are in the library now; the staged copies have no further use
    for path in &paths {
        if let Err(e) = std::fs::remove_file(path) {
            log::warn!("immich: staging cleanup: {path}: {e}");
        }
    }
    let _ = std::fs::remove_dir_all(&staging);
    Ok(json!({ "report": report, "failed": failed }))
}

/// The background worker: look up each id, download its original into `staging`, and report.
/// The client's cancel flag stops it between files and mid-transfer; whatever is staged when it
/// exits still joins the library.
#[cfg(not(target_arch = "wasm32"))]
fn run_download_worker(
    tx: std::sync::mpsc::Sender<ImportMsg>,
    client: std::sync::Arc<lightcraft_immich::Client>,
    staging: std::path::PathBuf,
    ids: Vec<String>,
) {
    let mut paths: Vec<String> = Vec::new();
    let mut failed: Vec<Value> = Vec::new();
    let mut downloaded: u64 = 0;
    // A panic must still produce an outcome: `poll` sees a disconnect too, but the guard can say
    // what happened instead of leaving the session with a generic dead worker.
    let outcome = crate::guard::catch("immich download", || {
        // Preflight every id first: the activity row needs one whole-run byte total before the
        // first download starts, and an explicit non-image is rejected without fetching it.
        let mut plans: Vec<PlannedAsset> = Vec::new();
        for id in &ids {
            if client.cancelled() {
                break;
            }
            let plan = preflight(client.as_ref(), id);
            if plan.image {
                plans.push(plan)
            } else {
                failed.push(plan.rejection())
            };
        }
        let _ = tx.send(ImportMsg::Plan { total: planned_total(&plans) });
        for plan in &plans {
            if client.cancelled() {
                break;
            }
            let _ = tx.send(ImportMsg::Start { name: plan.name.clone(), total: plan.size.unwrap_or(0) });
            // one channel message per megabyte is plenty for a progress bar; FileDone carries the
            // exact final count, so a throttled callback cannot lose the end of the file
            let mut last_mb: u64 = u64::MAX;
            let mut file_bytes = 0;
            match download_one(client.as_ref(), &staging, &plan.id, &plan.name, |done, total| {
                let mb = done / (1024 * 1024);
                if mb != last_mb {
                    last_mb = mb;
                    let _ = tx.send(ImportMsg::Progress { done, total });
                }
            }) {
                Ok((dest, bytes)) => {
                    paths.push(dest.to_string_lossy().into_owned());
                    file_bytes = bytes;
                }
                Err(f) => failed.push(f),
            }
            downloaded = downloaded.saturating_add(file_bytes);
            let _ = tx.send(ImportMsg::FileDone { bytes: file_bytes });
        }
    });
    let sent = match outcome {
        Ok(()) => tx.send(ImportMsg::Done { paths, failed, bytes: downloaded }),
        Err(error) => tx.send(ImportMsg::WorkerFailed { error, failed }),
    };
    if sent.is_err() {
        // the job was abandoned while this worker was finishing: no session will clean up
        let _ = std::fs::remove_dir_all(&staging);
    }
}

#[cfg(test)]
thread_local! {
    /// Test-only: make the next commit worker on this thread fail to start.
    static FAIL_COMMIT_WORKER_SPAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn fail_next_commit_worker_spawn() {
    FAIL_COMMIT_WORKER_SPAWN.with(|f| f.set(true));
}

/// Start the commit worker; a test can make the spawn fail deterministically.
#[cfg(not(target_arch = "wasm32"))]
fn spawn_commit_worker(
    tx: std::sync::mpsc::Sender<CommitMsg>,
    job: crate::import::ImportJob,
    paths: Vec<String>,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    staging: std::path::PathBuf,
) -> std::io::Result<()> {
    #[cfg(test)]
    if FAIL_COMMIT_WORKER_SPAWN.with(std::cell::Cell::take) {
        return Err(std::io::Error::other("injected commit worker spawn failure"));
    }
    std::thread::Builder::new().name("lc-immich-commit".into()).spawn(move || run_commit_worker(tx, job, paths, cancel, staging)).map(|_| ())
}

/// The commit worker: ready the staged files — expand, probe, hash, copy/place, the file-system
/// half any import runs ([`crate::import::ImportJob::prepare_files`]) — and hand the batch back.
/// The flag it checks is a fresh one, not the client's cancel flag: a cancelled download keeps
/// every file that already arrived on its way into the library ("the finished downloads still
/// join"). If the session dropped the run meanwhile, what a Move placed is taken back (copies
/// stay, like the ones of a failed commit).
#[cfg(not(target_arch = "wasm32"))]
fn run_commit_worker(
    tx: std::sync::mpsc::Sender<CommitMsg>,
    mut job: crate::import::ImportJob,
    paths: Vec<String>,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    staging: std::path::PathBuf,
) {
    // one batch: the commit is one undo step, like the synchronous path's
    let r = crate::guard::catch("immich import", move || {
        let files = job.expand(&paths);
        let batch = job.prepare_files(files, &cancel);
        (batch, std::mem::take(&mut job.cache))
    });
    match r {
        Ok((batch, cache)) => {
            if tx.send(CommitMsg::Prepared { batch: Box::new(batch), cache }).is_err() {
                // The session is gone, so its catalog cannot be consulted. Leave the copies:
                // another import may already have cataloged one, and unlinking it would delete
                // that import's photo. The staging folder is ours either way.
                let _ = std::fs::remove_dir_all(&staging);
            }
        }
        Err(e) => {
            if tx.send(CommitMsg::Failed(e)).is_err() {
                let _ = std::fs::remove_dir_all(&staging);
            }
        }
    }
}

/// "50 of 100 KB" / "12.3 of 45.6 MB" — the current file's byte progress, for the activity row's
/// detail line; with no announced total, just the bytes that arrived.
#[cfg(not(target_arch = "wasm32"))]
fn bytes_of(done: u64, total: u64) -> String {
    let one = |n: u64| -> String { if n >= 1024 * 1024 { format!("{:.1} MB", n as f64 / (1024.0 * 1024.0)) } else { format!("{} KB", n / 1024) } };
    if total == 0 { one(done) } else { format!("{} of {}", one(done), one(total)) }
}

pub fn specs() -> Vec<CommandSpec> {
    let mut v = vec![
        cmd!(
            query "immich.servers",
            "Photo Servers",
            [],
            None,
            "{add?: {url, apiKey, name?}, remove?: {name|url}} — the self-hosted Immich servers this user talks to; keys live in the per-user settings file (config folder, 0600) — never in a library — unencrypted, and are never echoed. A new or re-added server starts unverified → {servers: [{name, url, insecure, key, verified}]}",
            always,
            servers
        ),
        cmd!(
            query "immich.verify",
            "Verify Photo Server",
            [],
            None,
            "{server} — record that the server passed a test (the UI tests on a worker thread and calls this with the answer; immich.test marks it itself). No network: the claim is only as good as the test behind it → {servers}",
            always,
            verify
        ),
    ];
    #[cfg(not(target_arch = "wasm32"))]
    {
        v.push(cmd!(
            query "immich.test",
            "Test Photo Server",
            [],
            None,
            "{server?} — is it Immich, and what version → {ok, pong, version}",
            always,
            test
        ));
        v.push(cmd!(
            read "immich.albums",
            "Photo Server Albums",
            [],
            None,
            "{server?} — the server's albums → {albums: [{id, name, assetCount}]}",
            always,
            albums
        ));
        v.push(cmd!(
            read "immich.browse",
            "Browse Photo Server",
            [],
            None,
            "{server?, album? (name or id), isFavorite?, rating? (1-5), createdAfter?/createdBefore? (ISO date or date and time, photo-taken: a date means the start of that day for createdAfter and its end for createdBefore), updatedAfter? (ISO date or date and time), type? (IMAGE|VIDEO; LightCraft imports IMAGE only), page? (1-based), pageSize? (1-1000, default 60)} — one page of image assets on the server → {page, maybeMore, assets: [{id, checksum, fileName, createdAt, isFavorite, rating}]}",
            always,
            browse
        ));
        v.push(cmd!(
            "immich.import",
            "Import from Photo Server",
            [],
            None,
            "{server?, ids: [assetId...], album?|albumName? (a regular album's id — checked when the run starts; the photos join it), background? (true = run on the engine's worker and return at once, for the UI; poll ui.inspect → immichImport for the jobId until finished is set, then it is {report, failed}; the run joins the library it started in — a library switched under it ends it with {failed, error})} — download the assets and run the ordinary import over them (dedupe, undo); the downloads are staged in the system temp folder and always copied into the library, so there is no \"add\" mode → {report, failed: [{id, error}]} (background: {importing, jobId}; synchronous: {report, failed})",
            always,
            import
        ));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("lc-immich-job-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn test_job(
        activity: &crate::activity::Activity,
        staging: std::path::PathBuf,
        library: u64,
    ) -> (ImmichImportJob, std::sync::mpsc::Sender<ImportMsg>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let client = std::sync::Arc::new(lightcraft_immich::Client::new("http://127.0.0.1:1", "k", Default::default()).unwrap());
        let guard = activity.start("import", "test import", crate::activity::Cancel::Flag(client.cancel_flag()));
        let job = ImmichImportJob {
            id: guard.id(),
            total: 1,
            done: 0,
            current_file: String::new(),
            file_done: 0,
            file_total: 0,
            bytes_done: 0,
            bytes_total: 0,
            completed_bytes: 0,
            failed: Vec::new(),
            finished: None,
            cancelled: false,
            rx: Some(rx),
            client,
            staging,
            album: None,
            album_name: None,
            destination: None,
            organize: None,
            library,
            commit: None,
            activity: Some(guard),
        };
        (job, tx)
    }

    fn png(seed: u8) -> Vec<u8> {
        let (w, h) = (48usize, 32usize);
        let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 5) as u8, (i / w * 7) as u8, seed, 255]).collect();
        let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
        lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap()
    }

    /// Ask `browse_network` for `params` of a server that answers an empty page, and give the search body it was sent.
    fn browse_body(params: Value) -> Value {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut got = Vec::new();
            let mut chunk = [0u8; 4096];
            let body = loop {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break Vec::new();
                }
                got.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&got).into_owned();
                if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                    let want = head
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
                        .unwrap_or(0);
                    if rest.len() >= want {
                        break rest.as_bytes()[..want].to_vec();
                    }
                }
            };
            let reply = br#"{"assets":{"total":0,"count":0,"items":[],"nextPage":null}}"#;
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", reply.len());
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(reply);
            body
        });
        browse_network(&base, "k", &params).unwrap();
        serde_json::from_slice(&server.join().unwrap()).unwrap()
    }

    #[test]
    fn date_only_filters_are_sent_as_full_times_that_cover_the_day_they_name() {
        let sent = browse_body(json!({"createdAfter": "2026-01-01", "createdBefore": "2026-01-31", "updatedAfter": "2026-02-01"}));
        assert_eq!(sent["takenAfter"], "2026-01-01T00:00:00.000Z", "{sent}");
        assert_eq!(sent["takenBefore"], "2026-01-31T23:59:59.999Z", "{sent}");
        assert_eq!(sent["updatedAfter"], "2026-02-01T00:00:00.000Z", "{sent}");
        // a date and time is not a day: it goes as it is (a zone-less one is UTC)
        let sent = browse_body(json!({"createdAfter": "2026-01-01T08:30:00+02:00", "createdBefore": "2026-01-31T10:00:00"}));
        assert_eq!(sent["takenAfter"], "2026-01-01T08:30:00+02:00", "{sent}");
        assert_eq!(sent["takenBefore"], "2026-01-31T10:00:00.000Z", "{sent}");
    }

    #[test]
    fn text_that_is_neither_a_date_nor_a_date_and_time_is_refused_before_a_request() {
        for bad_value in ["yesterday", "2026-02-30", "2026-1-1", "01/02/2026", "2026-01-01T25:00:00Z", "2026"] {
            let r = browse_network("http://127.0.0.1:1", "k", &json!({"createdBefore": bad_value}));
            assert!(r.as_ref().is_err_and(|e| e.to_string().contains("ISO 8601")), "{bad_value}: {r:?}");
        }
    }

    #[test]
    fn staging_is_created_outside_a_library_at_or_below_the_temp_folder() {
        let temp = std::env::temp_dir();
        let below = temp.join(format!("lc-immich-library-below-{}", std::process::id()));
        std::fs::create_dir_all(&below).unwrap();
        for library in [temp, below.clone()] {
            let staging = staging_dir_for(Some(&library), None).unwrap();
            let (staging_key, library_key) = (crate::import_move::compare_key(&staging), crate::import_move::compare_key(&library));
            assert!(!staging_key.starts_with(&library_key), "staging {staging:?} must be outside the library {library:?}");
            let _ = std::fs::remove_dir_all(&staging);
        }
        let _ = std::fs::remove_dir_all(&below);
    }

    #[test]
    fn a_download_worker_that_dies_without_a_message_finishes_the_job() {
        let activity = crate::activity::Activity::default();
        let staging = scratch("disconnect");
        let (mut job, tx) = test_job(&activity, staging.clone(), 0);
        drop(tx); // the worker panicked: its sender went away without a Done
        assert!(job.poll().is_none(), "there are no downloaded paths to commit");
        let finished = job.finished.as_ref().expect("a disconnected worker must not hang the job");
        assert!(finished["error"].as_str().is_some_and(|e| e.contains("worker")), "{finished}");
        assert!(activity.list().is_empty(), "the activity row is released: {:?}", activity.list());
        assert!(!staging.exists(), "the dead run's staging folder is removed");
    }

    #[test]
    fn a_failed_commit_setup_removes_the_staging_downloads() {
        let activity = crate::activity::Activity::default();
        let staging = scratch("commit-setup");
        std::fs::write(staging.join("done.jpg"), b"downloaded").unwrap();
        let (mut job, _tx) = test_job(&activity, staging.clone(), 0);
        // a session with no open library cannot prepare a Copy import
        let mut session = Session::new();
        job.start_commit(&mut session, vec![staging.join("done.jpg").to_string_lossy().into_owned()]);
        let finished = job.finished.as_ref().expect("the failed setup ends the run");
        assert!(finished["error"].as_str().is_some_and(|e| e.contains("destination") || e.contains("library")), "{finished}");
        assert!(!staging.exists(), "the staged downloads are not leaked");
    }

    #[test]
    fn a_failed_commit_worker_spawn_removes_the_staging_downloads() {
        let lib = scratch("commit-spawn-lib");
        let staging = scratch("commit-spawn-staging");
        std::fs::write(staging.join("done.jpg"), b"downloaded").unwrap();
        let mut session = Session::new().with_fs();
        session.open_library(&lib, false).unwrap();
        let activity = crate::activity::Activity::default();
        let (mut job, _tx) = test_job(&activity, staging.clone(), session.library_generation());
        fail_next_commit_worker_spawn();
        job.start_commit(&mut session, vec![staging.join("done.jpg").to_string_lossy().into_owned()]);
        let finished = job.finished.as_ref().expect("the failed worker spawn ends the run");
        assert!(finished["error"].as_str().is_some_and(|e| e.contains("could not start the commit worker")), "{finished}");
        assert!(!staging.exists(), "the staged downloads are not leaked");
        let _ = std::fs::remove_dir_all(&lib);
    }

    #[test]
    fn a_library_switch_while_the_commit_worker_prepares_is_rechecked_before_commit() {
        let lib_a = scratch("switch-a");
        let lib_b = scratch("switch-b");
        let staging = scratch("switch-staging");
        let source = staging.join("SWITCH.png");
        std::fs::write(&source, png(21)).unwrap();

        let mut session = Session::new().with_fs();
        session.open_library(&lib_a, false).unwrap();
        let started_in = session.library_generation();
        let mut preparing =
            crate::import::ImportJob::new(&mut session, crate::import::ImportOptions { mode: crate::import::ImportMode::Copy, ..Default::default() })
                .unwrap();
        let batch = preparing.prepare(&[source.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        assert!(!batch.is_empty(), "the commit worker readied the downloaded photo");
        let cache = std::mem::take(&mut preparing.cache);
        let opts = preparing.opts.clone();
        let now = preparing.now().to_string();
        drop(preparing);
        let activity = crate::activity::Activity::default();
        let (mut job, tx) = test_job(&activity, staging, started_in);
        let (ctx, crx) = std::sync::mpsc::channel();
        ctx.send(CommitMsg::Prepared { batch: Box::new(batch), cache }).unwrap();
        job.commit = Some(CommitPhase { rx: crx, opts, now, cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)) });
        session.immich_import = Some(job);

        session.open_library(&lib_b, false).unwrap();
        session.poll_immich_import();
        let finished = session.immich_import.as_ref().and_then(|j| j.finished.clone()).unwrap_or_default();
        assert!(finished["error"].as_str().is_some_and(|e| e.contains("library was switched")), "{finished}");
        assert_eq!(session.catalog.len(), 0, "nothing joined the library opened after the run");
        drop(tx);
        let _ = std::fs::remove_dir_all(&lib_a);
        let _ = std::fs::remove_dir_all(&lib_b);
    }

    #[test]
    fn a_background_batch_rechecks_the_catalog_before_it_commits() {
        let lib = scratch("late-lib");
        let staging = scratch("late-staging");
        let source = staging.join("LATE.png");
        std::fs::write(&source, png(51)).unwrap();
        let mut session = Session::new().with_fs();
        session.open_library(&lib, false).unwrap();
        let mut before = Vec::new();
        files_under(&lib, &mut before);
        let started_in = session.library_generation();

        // The commit worker readies the download, then pauses before the session commits it.
        let mut preparing =
            crate::import::ImportJob::new(&mut session, crate::import::ImportOptions { mode: crate::import::ImportMode::Copy, ..Default::default() })
                .unwrap();
        let batch = preparing.prepare(&[source.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        assert!(!batch.is_empty(), "the commit worker readied the downloaded photo");
        let cache = std::mem::take(&mut preparing.cache);
        let opts = preparing.opts.clone();
        let now = preparing.now().to_string();
        let mut after_prepare = Vec::new();
        files_under(&lib, &mut after_prepare);
        let prepared_copies: Vec<_> = after_prepare.iter().filter(|p| !before.contains(p)).cloned().collect();
        assert_eq!(prepared_copies.len(), 1, "the worker's copy is in the library: {after_prepare:?}");

        // Another import adds the same bytes before the readied batch reaches the catalog.
        let other = session.execute("library.import", &json!({"paths": [source.to_string_lossy()], "mode": "copy"})).unwrap();
        assert_eq!(other["imported"].as_array().map(Vec::len), Some(1), "{other}");
        assert_eq!(session.catalog.len(), 1);

        let activity = crate::activity::Activity::default();
        let (mut job, _tx) = test_job(&activity, staging, started_in);
        let (ctx, crx) = std::sync::mpsc::channel();
        ctx.send(CommitMsg::Prepared { batch: Box::new(batch), cache }).unwrap();
        job.commit = Some(CommitPhase { rx: crx, opts, now, cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)) });
        session.immich_import = Some(job);
        session.poll_immich_import();

        let finished = session.immich_import.as_ref().and_then(|j| j.finished.clone()).unwrap_or_default();
        assert_eq!(session.catalog.len(), 1, "the late duplicate was not added again: {finished}");
        assert_eq!(finished["report"]["duplicates"].as_array().map(Vec::len), Some(1), "{finished}");
        assert!(prepared_copies.iter().all(|p| !p.exists()), "the conflicting prepared copy is removed: {prepared_copies:?}");
        let _ = std::fs::remove_dir_all(&lib);
    }

    #[test]
    fn a_stale_album_is_rejected_before_the_photo_batch_commits() {
        let lib = scratch("stale-album-lib");
        let staging = scratch("stale-album-staging");
        let source = staging.join("ALBUM.png");
        std::fs::write(&source, png(41)).unwrap();
        let mut session = Session::new().with_fs();
        session.open_library(&lib, false).unwrap();
        let album = session.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
        let started_in = session.library_generation();
        let mut before = Vec::new();
        files_under(&lib, &mut before);
        let mut preparing =
            crate::import::ImportJob::new(&mut session, crate::import::ImportOptions { mode: crate::import::ImportMode::Copy, ..Default::default() })
                .unwrap();
        let batch = preparing.prepare(&[source.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        assert!(!batch.is_empty(), "the commit worker readied the downloaded photo");
        let cache = std::mem::take(&mut preparing.cache);
        let opts = preparing.opts.clone();
        let now = preparing.now().to_string();
        let mut after = Vec::new();
        files_under(&lib, &mut after);
        let copied: Vec<_> = after.iter().filter(|p| !before.contains(p)).cloned().collect();
        assert_eq!(copied.len(), 1, "the prepared copy is in the library: {after:?}");

        let activity = crate::activity::Activity::default();
        let (mut job, _tx) = test_job(&activity, staging.clone(), started_in);
        job.album = Some(album);
        let (ctx, crx) = std::sync::mpsc::channel();
        ctx.send(CommitMsg::Prepared { batch: Box::new(batch), cache }).unwrap();
        job.commit = Some(CommitPhase { rx: crx, opts, now, cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)) });
        session.immich_import = Some(job);

        session.execute("album.delete", &json!({"id": album})).unwrap();
        session.poll_immich_import();
        session.finish_import_cleanup();
        let finished = session.immich_import.as_ref().and_then(|j| j.finished.clone()).unwrap_or_default();
        assert!(finished["error"].as_str().is_some_and(|e| e.contains("album")), "{finished}");
        assert!(finished.get("report").is_none(), "no import success is claimed: {finished}");
        assert_eq!(session.catalog.len(), 0, "the photos must not commit before the stale album is noticed");
        assert!(!staging.exists(), "the staging folder is removed");
        for path in copied {
            assert!(!path.exists(), "the uncommitted copy is removed: {path:?}");
        }
        let _ = std::fs::remove_dir_all(&lib);
    }

    #[test]
    fn a_worker_failure_message_finishes_the_job_with_its_error() {
        let activity = crate::activity::Activity::default();
        let staging = scratch("worker-failed");
        let (mut job, tx) = test_job(&activity, staging.clone(), 0);
        tx.send(ImportMsg::WorkerFailed {
            error: "immich download failed unexpectedly: boom".into(),
            failed: vec![json!({"id": "a1", "error": "gone"})],
        })
        .unwrap();
        assert!(job.poll().is_none());
        let finished = job.finished.as_ref().unwrap();
        assert_eq!(finished["error"], "immich download failed unexpectedly: boom");
        assert_eq!(finished["failed"][0]["id"], "a1");
        assert!(!staging.exists());
    }

    #[test]
    fn server_edits_apply_to_the_current_file_not_a_stale_snapshot() {
        let dir = scratch("servers-fresh");
        let store = dir.join("immich.json");
        let mut first = Session::new().with_fs();
        first.immich_store = Some(store.clone());
        first.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:2101", "apiKey": "k1", "name": "Home"}})).unwrap();

        // A second window loads the same file and adds its own server.
        let mut second = Session::new().with_fs();
        second.immich_store = Some(store.clone());
        second.load_immich();
        second.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:2102", "apiKey": "k2", "name": "Work"}})).unwrap();

        // The first window has not seen Work, but its add must extend the file, not replace it.
        first.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:2103", "apiKey": "k3", "name": "Cabin"}})).unwrap();
        let on_disk: ImmichPrefs = serde_json::from_slice(&std::fs::read(&store).unwrap()).unwrap();
        let names: Vec<&str> = on_disk.servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Home", "Work", "Cabin"], "the second window's server survived");
        assert_eq!(first.immich_servers.len(), 3, "the session now holds the current file");

        // Removal also starts from the fresh file, so a stale snapshot cannot resurrect Work.
        first.execute("immich.servers", &json!({"remove": {"name": "Work"}})).unwrap();
        let on_disk: ImmichPrefs = serde_json::from_slice(&std::fs::read(&store).unwrap()).unwrap();
        let names: Vec<&str> = on_disk.servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Home", "Cabin"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupt_store_is_reported_and_never_replaced() {
        let dir = scratch("servers-corrupt");
        let store = dir.join("immich.json");
        std::fs::write(&store, b"{\"servers\": [not json").unwrap();
        let before = std::fs::read(&store).unwrap();
        let mut s = Session::new().with_fs();
        s.immich_store = Some(store.clone());
        let e =
            s.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:2101", "apiKey": "k", "name": "Home"}})).unwrap_err().to_string();
        assert!(e.contains("could not read the settings file"), "{e}");
        assert_eq!(std::fs::read(&store).unwrap(), before, "the damaged file is untouched");
        assert!(s.immich_servers.is_empty(), "the session did not pretend the add succeeded");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_name_that_spells_another_servers_url_does_not_select_it() {
        let dir = scratch("servers-typed");
        let mut s = Session::new().with_fs();
        s.immich_store = Some(dir.join("immich.json"));
        let url_a = "http://127.0.0.1:2101";
        s.execute("immich.servers", &json!({"add": {"url": url_a, "apiKey": "k1", "name": "Home"}})).unwrap();
        s.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:2102", "apiKey": "k2", "name": url_a}})).unwrap();
        // The combined selector matches one entry's URL and another's name: refuse to guess.
        let e = s.execute("immich.verify", &json!({"server": url_a})).unwrap_err().to_string();
        assert!(e.contains("ambiguous"), "{e}");
        // Typed removal knows the caller means the name, so it removes only that entry.
        let r = s.execute("immich.servers", &json!({"remove": {"name": url_a}})).unwrap();
        let names: Vec<&str> = r["servers"].as_array().unwrap().iter().map(|v| v["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["Home"]);
        s.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:2102", "apiKey": "k2", "name": url_a}})).unwrap();
        let r = s.execute("immich.servers", &json!({"remove": {"url": url_a}})).unwrap();
        let names: Vec<&str> = r["servers"].as_array().unwrap().iter().map(|v| v["name"].as_str().unwrap()).collect();
        assert_eq!(names, [url_a], "the URL selector removed only the URL match");
        let e = s.execute("immich.servers", &json!({"remove": {"name": "Home", "url": url_a}})).unwrap_err().to_string();
        assert!(e.contains("not both"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_refuses_a_configuration_replaced_since_the_test() {
        let dir = scratch("verify-stale");
        let store = dir.join("immich.json");
        let mut first = Session::new().with_fs();
        first.immich_store = Some(store.clone());
        first.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:2101", "apiKey": "old", "name": "Home"}})).unwrap();
        let mut second = Session::new().with_fs();
        second.immich_store = Some(store.clone());
        second.load_immich();
        second.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:2101", "apiKey": "new", "name": "Home"}})).unwrap();
        let e = first.execute("immich.verify", &json!({"server": "Home"})).unwrap_err().to_string();
        assert!(e.contains("changed since it was tested"), "{e}");
        assert!(!first.immich_servers[0].verified, "the stale session was not marked");
        let on_disk: ImmichPrefs = serde_json::from_slice(&std::fs::read(&store).unwrap()).unwrap();
        assert!(!on_disk.servers[0].verified, "the replacement was not verified by the old test");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_passed_test_marks_only_the_url_and_key_it_tested() {
        let mut servers = vec![ImmichServer { name: "Home".into(), url: "http://photos.lan:2283".into(), api_key: "old".into(), verified: false }];
        let e = mark_test_passed(&mut servers, "http://photos.lan:2283", "new", "immich.test").unwrap_err().to_string();
        assert!(e.contains("changed"), "{e}");
        assert!(!servers[0].verified);
        mark_test_passed(&mut servers, "http://photos.lan:2283", "old", "immich.test").unwrap();
        assert!(servers[0].verified);
    }

    #[test]
    fn an_import_without_a_disk_library_is_refused_before_staging() {
        let dir = scratch("import-precheck");
        let mut s = Session::new().with_fs();
        s.immich_store = Some(dir.join("immich.json"));
        s.execute("immich.servers", &json!({"add": {"url": "http://127.0.0.1:2101", "apiKey": "k", "name": "Home"}})).unwrap();
        for background in [false, true] {
            let e = s.execute("immich.import", &json!({"ids": ["a1"], "background": background})).unwrap_err().to_string();
            assert!(e.contains("open library") || e.contains("destination"), "{e}");
            assert!(s.immich_import.is_none(), "no worker or staging was started");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn browsing_commands_are_read_only_and_test_is_not() {
        let specs = specs();
        let flag = |id: &str| specs.iter().find(|c| c.id == id).unwrap_or_else(|| panic!("{id}")).read_only;
        assert!(flag("immich.albums"));
        assert!(flag("immich.browse"));
        assert!(!flag("immich.test"), "a passing test persists the verified flag");
        assert!(!flag("immich.servers"));
        assert!(!flag("immich.verify"));
        assert!(!flag("immich.import"));
    }

    fn files_under(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                files_under(&path, out);
            } else {
                out.push(path);
            }
        }
    }

    #[test]
    fn abandoning_during_commit_stops_the_worker_and_removes_its_copies() {
        let lib = scratch("abandon-lib");
        let staging = scratch("abandon-staging");
        let source = staging.join("ABANDON.png");
        std::fs::write(&source, png(31)).unwrap();
        let mut session = Session::new().with_fs();
        session.open_library(&lib, false).unwrap();
        let mut before = Vec::new();
        files_under(&lib, &mut before);

        let mut preparing =
            crate::import::ImportJob::new(&mut session, crate::import::ImportOptions { mode: crate::import::ImportMode::Copy, ..Default::default() })
                .unwrap();
        let batch = preparing.prepare(&[source.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        let cache = std::mem::take(&mut preparing.cache);
        let mut after = Vec::new();
        files_under(&lib, &mut after);
        let copied: Vec<_> = after.iter().filter(|p| !before.contains(p)).cloned().collect();
        assert_eq!(copied.len(), 1, "the commit worker's copy is in the library: {after:?}");

        let activity = crate::activity::Activity::default();
        let (mut job, _tx) = test_job(&activity, staging.clone(), session.library_generation());
        let (tx, rx) = std::sync::mpsc::channel();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        job.commit = Some(CommitPhase { rx, opts: crate::import::ImportOptions::default(), now: String::new(), cancel: cancel.clone() });
        job.abandon(&mut session);
        assert!(cancel.load(std::sync::atomic::Ordering::Relaxed), "the commit worker is told to stop");
        assert!(staging.exists(), "staging is removed only after the worker's batch is handled");
        tx.send(CommitMsg::Prepared { batch: Box::new(batch), cache }).unwrap();
        drop(tx);
        session.poll_immich_import();
        session.finish_import_cleanup();
        assert!(!staging.exists(), "the clean-up removed staging");
        assert!(copied.iter().all(|p| !p.exists()), "the abandoned batch's copies are gone: {copied:?}");
        let _ = std::fs::remove_dir_all(&lib);
    }

    #[test]
    fn quitting_during_the_downloads_removes_the_staging_folder() {
        let activity = crate::activity::Activity::default();
        let staging = scratch("exit-download");
        std::fs::write(staging.join("partial.jpg"), b"downloaded so far").unwrap();
        let (mut job, tx) = test_job(&activity, staging.clone(), 0);
        let client = job.client.clone();
        // the worker reports its end once it is told to stop
        let worker = std::thread::spawn(move || {
            while !client.cancelled() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let _ = tx.send(ImportMsg::Done { paths: Vec::new(), failed: Vec::new(), bytes: 0 });
        });
        let mut session = Session::new();
        job.library = session.library_generation();
        session.immich_import = Some(job);
        session.stop_immich_import_at_exit(std::time::Duration::from_secs(20));
        worker.join().unwrap();
        assert!(!staging.exists(), "the downloads are gone before the process ends");
        assert!(session.immich_import.is_none());
        assert!(activity.list().is_empty(), "the activity row is released: {:?}", activity.list());
    }

    #[test]
    fn quitting_while_the_commit_worker_is_stuck_still_removes_the_staging_folder() {
        let activity = crate::activity::Activity::default();
        let staging = scratch("exit-stuck");
        std::fs::write(staging.join("done.jpg"), b"downloaded").unwrap();
        let mut session = Session::new();
        let (mut job, _tx) = test_job(&activity, staging.clone(), session.library_generation());
        let (_commit_tx, rx) = std::sync::mpsc::channel::<CommitMsg>();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        job.commit = Some(CommitPhase { rx, opts: crate::import::ImportOptions::default(), now: String::new(), cancel: cancel.clone() });
        session.immich_import = Some(job);
        let started = std::time::Instant::now();
        session.stop_immich_import_at_exit(std::time::Duration::from_millis(100));
        assert!(cancel.load(std::sync::atomic::Ordering::Relaxed), "the commit worker is told to stop");
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "the wait is bounded");
        assert!(!staging.exists(), "the staging folder goes even when the worker did not answer");
        assert!(session.retired_immich.is_empty());
    }

    #[test]
    fn quitting_after_the_commit_worker_answered_removes_its_copies_and_the_staging_folder() {
        let lib = scratch("exit-commit-lib");
        let staging = scratch("exit-commit-staging");
        let source = staging.join("EXIT.png");
        std::fs::write(&source, png(33)).unwrap();
        let mut session = Session::new().with_fs();
        session.open_library(&lib, false).unwrap();
        let mut before = Vec::new();
        files_under(&lib, &mut before);
        let mut preparing =
            crate::import::ImportJob::new(&mut session, crate::import::ImportOptions { mode: crate::import::ImportMode::Copy, ..Default::default() })
                .unwrap();
        let batch = preparing.prepare(&[source.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        let cache = std::mem::take(&mut preparing.cache);
        let mut after = Vec::new();
        files_under(&lib, &mut after);
        let copied: Vec<_> = after.iter().filter(|p| !before.contains(p)).cloned().collect();
        assert_eq!(copied.len(), 1, "the commit worker's copy is in the library: {after:?}");

        let activity = crate::activity::Activity::default();
        let (mut job, _tx) = test_job(&activity, staging.clone(), session.library_generation());
        let (tx, rx) = std::sync::mpsc::channel();
        job.commit = Some(CommitPhase {
            rx,
            opts: crate::import::ImportOptions::default(),
            now: String::new(),
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        tx.send(CommitMsg::Prepared { batch: Box::new(batch), cache }).unwrap();
        session.immich_import = Some(job);
        session.stop_immich_import_at_exit(std::time::Duration::from_secs(20));
        assert!(!staging.exists(), "the staging folder is removed");
        assert!(copied.iter().all(|p| !p.exists()), "copies no catalog record joined are removed: {copied:?}");
        let _ = std::fs::remove_dir_all(&lib);
    }

    #[test]
    fn a_new_staging_folder_clears_the_ones_dead_runs_left_but_not_a_live_runs() {
        let root = scratch("sweep");
        let me = std::process::id();
        let make = |name: String| {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("IMG.jpg"), b"photo").unwrap();
            dir
        };
        let dead = make("lightcraft-immich-4000000-1a2b-0".to_string());
        let alive = make("lightcraft-immich-4000001-1a2b-0".to_string());
        let mine = make(format!("lightcraft-immich-{me}-1a2b-0"));
        let other_name = make("lightcraft-immich-notes".to_string());
        let not_a_run = make("lightcraft-immich-4000000-zz-0".to_string());
        let a_file = root.join("lightcraft-immich-4000002-1a2b-0");
        std::fs::write(&a_file, b"x").unwrap();
        let removed = remove_abandoned_staging(&root, |pid, _| pid != 4_000_001);
        assert_eq!(removed, vec![dead.clone()]);
        assert!(!dead.exists(), "the dead run's downloads are gone");
        for kept in [&alive, &mine, &other_name, &not_a_run, &a_file] {
            assert!(kept.exists(), "{kept:?} is not an abandoned staging folder");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_batch_queued_before_abandon_is_cleaned_by_the_session() {
        let lib = scratch("abandon-queued-lib");
        let staging = scratch("abandon-queued-staging");
        let source = staging.join("ABANDON.png");
        std::fs::write(&source, png(32)).unwrap();
        let mut session = Session::new().with_fs();
        session.open_library(&lib, false).unwrap();
        let mut before = Vec::new();
        files_under(&lib, &mut before);

        let mut preparing =
            crate::import::ImportJob::new(&mut session, crate::import::ImportOptions { mode: crate::import::ImportMode::Copy, ..Default::default() })
                .unwrap();
        let batch = preparing.prepare(&[source.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        let cache = std::mem::take(&mut preparing.cache);
        let mut after = Vec::new();
        files_under(&lib, &mut after);
        let copied: Vec<_> = after.iter().filter(|p| !before.contains(p)).cloned().collect();
        assert_eq!(copied.len(), 1, "the commit worker's copy is in the library: {after:?}");

        let activity = crate::activity::Activity::default();
        let (mut job, _tx) = test_job(&activity, staging.clone(), session.library_generation());
        let (tx, rx) = std::sync::mpsc::channel();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        job.commit = Some(CommitPhase { rx, opts: crate::import::ImportOptions::default(), now: String::new(), cancel: cancel.clone() });
        // the worker finished and queued its batch just before the dialog went away
        tx.send(CommitMsg::Prepared { batch: Box::new(batch), cache }).unwrap();
        drop(tx);
        job.abandon(&mut session);

        assert!(cancel.load(std::sync::atomic::Ordering::Relaxed), "the commit worker is told to stop");
        assert!(staging.exists(), "staging is removed when the session drains the queued batch");
        session.poll_immich_import();
        session.finish_import_cleanup();
        assert!(!staging.exists(), "the clean-up removes staging");
        assert!(copied.iter().all(|p| !p.exists()), "the queued batch's copies are removed: {copied:?}");
        let _ = std::fs::remove_dir_all(&lib);
    }

    #[test]
    fn an_abandoned_batch_is_not_cleaned_against_a_different_library() {
        let lib_a = scratch("abandon-switch-a");
        let lib_b = scratch("abandon-switch-b");
        let staging = scratch("abandon-switch-staging");
        let source = staging.join("KEEP.png");
        std::fs::write(&source, png(34)).unwrap();
        let mut session = Session::new().with_fs();
        session.open_library(&lib_a, false).unwrap();
        let started_in = session.library_generation();
        let mut before = Vec::new();
        files_under(&lib_a, &mut before);

        let mut preparing =
            crate::import::ImportJob::new(&mut session, crate::import::ImportOptions { mode: crate::import::ImportMode::Copy, ..Default::default() })
                .unwrap();
        let batch = preparing.prepare(&[source.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        let cache = std::mem::take(&mut preparing.cache);
        let mut after = Vec::new();
        files_under(&lib_a, &mut after);
        let copied: Vec<_> = after.iter().filter(|p| !before.contains(p)).cloned().collect();
        assert_eq!(copied.len(), 1, "the commit worker's copy is in the old library: {after:?}");
        let other = session.execute("library.import", &json!({"paths": [copied[0].to_string_lossy()], "mode": "add"})).unwrap();
        assert_eq!(other["imported"].as_array().map(Vec::len), Some(1), "{other}");

        let activity = crate::activity::Activity::default();
        let (mut job, _tx) = test_job(&activity, staging.clone(), started_in);
        let (tx, rx) = std::sync::mpsc::channel();
        job.commit = Some(CommitPhase {
            rx,
            opts: crate::import::ImportOptions::default(),
            now: String::new(),
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        tx.send(CommitMsg::Prepared { batch: Box::new(batch), cache }).unwrap();
        drop(tx);
        job.abandon(&mut session);

        session.open_library(&lib_b, false).unwrap();
        session.poll_immich_import();
        session.finish_import_cleanup();
        assert!(!staging.exists(), "the abandoned run's staging folder is removed");
        assert!(copied[0].is_file(), "a new library's catalog cannot prove an old library's copy is unreferenced");
        session.open_library(&lib_a, false).unwrap();
        assert_eq!(session.catalog.len(), 1, "the old library's catalog record survives");
        assert!(
            session.catalog.photos().any(|p| matches!(&p.source, lightcraft_catalog::Source::File { path } if path == &copied[0].to_string_lossy()))
        );
        let _ = std::fs::remove_dir_all(&lib_a);
        let _ = std::fs::remove_dir_all(&lib_b);
    }

    #[test]
    fn an_unreferenced_copy_is_cleaned_when_its_original_library_reopens() {
        let lib_a = scratch("abandon-reopen-a");
        let lib_b = scratch("abandon-reopen-b");
        let staging = scratch("abandon-reopen-staging");
        let source = staging.join("ORPHAN.png");
        std::fs::write(&source, png(38)).unwrap();
        let mut session = Session::new().with_fs();
        session.open_library(&lib_a, false).unwrap();
        let started_in = session.library_generation();
        let mut before = Vec::new();
        files_under(&lib_a, &mut before);

        let mut preparing = crate::import::ImportJob::new(
            &mut session,
            crate::import::ImportOptions { mode: crate::import::ImportMode::Copy, temporary_sources: true, ..Default::default() },
        )
        .unwrap();
        let batch = preparing.prepare(&[source.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        let cache = std::mem::take(&mut preparing.cache);
        let mut after = Vec::new();
        files_under(&lib_a, &mut after);
        let copied: Vec<_> = after.iter().filter(|p| !before.contains(p)).cloned().collect();
        assert_eq!(copied.len(), 1, "the commit worker's copy is in library A: {after:?}");

        let activity = crate::activity::Activity::default();
        let (mut job, _tx) = test_job(&activity, staging.clone(), started_in);
        let (tx, rx) = std::sync::mpsc::channel();
        job.commit = Some(CommitPhase {
            rx,
            opts: crate::import::ImportOptions::default(),
            now: String::new(),
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        tx.send(CommitMsg::Prepared { batch: Box::new(batch), cache }).unwrap();
        drop(tx);
        job.abandon(&mut session);

        session.open_library(&lib_b, false).unwrap();
        session.poll_immich_import();
        session.finish_import_cleanup();
        assert!(copied[0].is_file(), "library B cannot prove an unreferenced copy in A is safe to remove");

        session.open_library(&lib_a, false).unwrap();
        session.poll_immich_import();
        session.finish_import_cleanup();
        assert!(!staging.exists(), "the abandoned run's staging folder is removed");
        assert!(!copied[0].exists(), "reopening A retries the deferred cleanup of its unreferenced copy");
        let _ = std::fs::remove_dir_all(&lib_a);
        let _ = std::fs::remove_dir_all(&lib_b);
    }

    #[test]
    fn an_abandoned_batch_keeps_a_copy_another_import_cataloged() {
        let lib = scratch("abandon-cataloged-lib");
        let staging = scratch("abandon-cataloged-staging");
        let source = staging.join("KEEP.png");
        std::fs::write(&source, png(33)).unwrap();
        let mut session = Session::new().with_fs();
        session.open_library(&lib, false).unwrap();
        let mut before = Vec::new();
        files_under(&lib, &mut before);
        let mut preparing =
            crate::import::ImportJob::new(&mut session, crate::import::ImportOptions { mode: crate::import::ImportMode::Copy, ..Default::default() })
                .unwrap();
        let batch = preparing.prepare(&[source.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        let cache = std::mem::take(&mut preparing.cache);
        let mut after = Vec::new();
        files_under(&lib, &mut after);
        let copied: Vec<_> = after.iter().filter(|p| !before.contains(p)).cloned().collect();
        assert_eq!(copied.len(), 1, "the commit worker's copy is in the library: {after:?}");

        // Auto Import can catalog the exact path the background batch just copied.
        let other = session.execute("library.import", &json!({"paths": [copied[0].to_string_lossy()], "mode": "add"})).unwrap();
        assert_eq!(other["imported"].as_array().map(Vec::len), Some(1), "{other}");
        assert_eq!(session.catalog.len(), 1);

        let activity = crate::activity::Activity::default();
        let (mut job, _tx) = test_job(&activity, staging.clone(), session.library_generation());
        let (tx, rx) = std::sync::mpsc::channel();
        job.commit = Some(CommitPhase {
            rx,
            opts: crate::import::ImportOptions::default(),
            now: String::new(),
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        job.abandon(&mut session);
        tx.send(CommitMsg::Prepared { batch: Box::new(batch), cache }).unwrap();
        drop(tx);
        session.poll_immich_import();
        session.finish_import_cleanup();
        assert!(!staging.exists(), "the abandoned run's staging folder is removed");
        assert!(copied[0].is_file(), "abandonment must not delete a file the catalog now points at");
        assert!(
            session.catalog.photos().any(|p| matches!(&p.source, lightcraft_catalog::Source::File { path } if path == &copied[0].to_string_lossy())),
            "the other import's catalog record still points at the file"
        );
        let _ = std::fs::remove_dir_all(&lib);
    }

    #[test]
    fn an_abandoned_batch_keeps_a_copy_a_prepared_add_will_reference() {
        let lib = scratch("abandon-prepared-add-lib");
        let staging = scratch("abandon-prepared-add-staging");
        let source = staging.join("PENDING_ADD.png");
        std::fs::write(&source, png(35)).unwrap();
        let mut session = Session::new().with_fs();
        session.open_library(&lib, false).unwrap();
        let mut before = Vec::new();
        files_under(&lib, &mut before);

        let mut immich =
            crate::import::ImportJob::new(&mut session, crate::import::ImportOptions { mode: crate::import::ImportMode::Copy, ..Default::default() })
                .unwrap();
        let batch = immich.prepare(&[source.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        let cache = std::mem::take(&mut immich.cache);
        let mut after = Vec::new();
        files_under(&lib, &mut after);
        let copied: Vec<_> = after.iter().filter(|p| !before.contains(p)).cloned().collect();
        assert_eq!(copied.len(), 1, "the Immich copy is in the library: {after:?}");

        // Auto Import can ready the same path while the abandoned Immich batch is still waiting
        // to be cleaned. Its batch is prepared, but its catalog commit has not happened yet.
        let mut add =
            crate::import::ImportJob::new(&mut session, crate::import::ImportOptions { mode: crate::import::ImportMode::Add, ..Default::default() })
                .unwrap();
        let add_batch = add.prepare(&[copied[0].to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        assert!(!add_batch.is_empty(), "the Add batch readied the copied file");
        let add_opts = add.opts.clone();
        let add_now = add.now().to_string();

        let activity = crate::activity::Activity::default();
        let (mut job, _tx) = test_job(&activity, staging.clone(), session.library_generation());
        let (tx, rx) = std::sync::mpsc::channel();
        job.commit = Some(CommitPhase {
            rx,
            opts: crate::import::ImportOptions::default(),
            now: String::new(),
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        job.abandon(&mut session);
        tx.send(CommitMsg::Prepared { batch: Box::new(batch), cache }).unwrap();
        drop(tx);
        session.poll_immich_import();
        session.finish_import_cleanup();

        assert!(!staging.exists(), "the abandoned run's staging folder is removed");
        assert!(copied[0].is_file(), "retired cleanup must not delete a file a prepared Add batch will reference");
        let report = crate::import::commit_prepared(&mut session, &add_opts, &add_now, add_batch).unwrap();
        assert_eq!(report.imported.len(), 1, "{report:?}");
        assert!(copied[0].is_file(), "the Add batch's catalog record must reference a file that exists");
        assert!(
            session.catalog.photos().any(|p| matches!(&p.source, lightcraft_catalog::Source::File { path } if path == &copied[0].to_string_lossy())),
            "the Add batch committed the path it prepared"
        );
        let _ = std::fs::remove_dir_all(&lib);
    }

    #[test]
    fn an_abandoned_batch_retries_cleanup_after_a_competing_claim_is_dropped() {
        let lib = scratch("abandon-dropped-claim-lib");
        let staging = scratch("abandon-dropped-claim-staging");
        let source = staging.join("PENDING.png");
        let bytes = png(37);
        std::fs::write(&source, &bytes).unwrap();
        let mut session = Session::new().with_fs();
        session.open_library(&lib, false).unwrap();
        let mut before = Vec::new();
        files_under(&lib, &mut before);

        let mut immich = crate::import::ImportJob::new(
            &mut session,
            crate::import::ImportOptions { mode: crate::import::ImportMode::Copy, temporary_sources: true, ..Default::default() },
        )
        .unwrap();
        let batch = immich.prepare(&[source.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        let cache = std::mem::take(&mut immich.cache);
        let mut after = Vec::new();
        files_under(&lib, &mut after);
        let copied: Vec<_> = after.iter().filter(|p| !before.contains(p)).cloned().collect();
        assert_eq!(copied.len(), 1, "the Immich copy is in the library: {after:?}");

        // Another import catalogs the same bytes elsewhere. The Add batch below therefore finds
        // a content duplicate, but it still claims the Immich copy for as long as it is alive.
        let other = staging.join("OTHER.png");
        std::fs::write(&other, &bytes).unwrap();
        let imported = session.execute("library.import", &json!({"paths": [other.to_string_lossy()], "mode": "copy"})).unwrap();
        assert_eq!(imported["imported"].as_array().map(Vec::len), Some(1), "{imported}");
        let mut add =
            crate::import::ImportJob::new(&mut session, crate::import::ImportOptions { mode: crate::import::ImportMode::Add, ..Default::default() })
                .unwrap();
        let add_batch = add.prepare(&[copied[0].to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        assert!(!add_batch.is_empty(), "the Add batch examined the Immich copy");

        let activity = crate::activity::Activity::default();
        let (mut job, _tx) = test_job(&activity, staging.clone(), session.library_generation());
        let (tx, rx) = std::sync::mpsc::channel();
        job.commit = Some(CommitPhase {
            rx,
            opts: crate::import::ImportOptions::default(),
            now: String::new(),
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        job.abandon(&mut session);
        tx.send(CommitMsg::Prepared { batch: Box::new(batch), cache }).unwrap();
        drop(tx);
        session.poll_immich_import();
        session.finish_import_cleanup();
        assert!(copied[0].is_file(), "the live Add claim keeps the copy during cleanup");

        drop(add_batch);
        session.poll_immich_import();
        session.finish_import_cleanup();

        assert!(!staging.exists(), "the abandoned run's staging folder is removed");
        assert!(!copied[0].exists(), "the last competing claim ended without cataloging the copy, so cleanup retries");
        assert!(session.catalog.photos().any(|p| p.content_hash.is_some()), "the other import's cataloged copy survives");
        let _ = std::fs::remove_dir_all(&lib);
    }

    #[test]
    fn an_abandoned_batch_keeps_a_copy_an_add_claims_during_cleanup() {
        let lib = scratch("abandon-race-lib");
        let staging = scratch("abandon-race-staging");
        let source = staging.join("RACE.png");
        std::fs::write(&source, png(36)).unwrap();
        let mut session = Session::new().with_fs();
        session.open_library(&lib, false).unwrap();
        let mut before = Vec::new();
        files_under(&lib, &mut before);

        let mut immich =
            crate::import::ImportJob::new(&mut session, crate::import::ImportOptions { mode: crate::import::ImportMode::Copy, ..Default::default() })
                .unwrap();
        let batch = immich.prepare(&[source.to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
        let mut after = Vec::new();
        files_under(&lib, &mut after);
        let copied: Vec<_> = after.iter().filter(|p| !before.contains(p)).cloned().collect();
        assert_eq!(copied.len(), 1, "the Immich copy is in the library: {after:?}");

        // Auto Import claims and prepares the copy while the abandoned batch's cleanup is paused
        // before its final claim check. The claim must keep the file the Add batch will reference.
        let mut add =
            crate::import::ImportJob::new(&mut session, crate::import::ImportOptions { mode: crate::import::ImportMode::Add, ..Default::default() })
                .unwrap();
        let add_opts = add.opts.clone();
        let add_now = add.now().to_string();
        let add_path = copied[0].to_string_lossy().into_owned();
        let (start_tx, start_rx) = std::sync::mpsc::channel::<()>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let add_thread = std::thread::spawn(move || {
            start_rx.recv().unwrap();
            let batch = add.prepare_files(vec![add_path], &std::sync::atomic::AtomicBool::new(false));
            done_tx.send(()).unwrap();
            batch
        });
        let done_rx = std::sync::Mutex::new(Some(done_rx));
        let gate_ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let add_finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (gate_ran_in_cleanup, add_finished_in_cleanup) = (gate_ran.clone(), add_finished.clone());
        let claim_during_cleanup = move |_: &std::path::Path| {
            let Some(done) = done_rx.lock().unwrap().take() else { return };
            gate_ran_in_cleanup.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = start_tx.send(());
            let finished = done.recv_timeout(std::time::Duration::from_secs(30)).is_ok();
            add_finished_in_cleanup.store(finished, std::sync::atomic::Ordering::SeqCst);
        };
        let hooks = &crate::import::claims::hooks::CLEANUP_PAUSE;
        crate::import::claims::hooks::with(hooks, claim_during_cleanup, || {
            batch.discard_uncommitted(&mut session);
            session.finish_import_cleanup();
        });
        let add_batch = add_thread.join().unwrap();

        assert!(gate_ran.load(std::sync::atomic::Ordering::SeqCst), "cleanup reached the interleaving point");
        assert!(add_finished.load(std::sync::atomic::Ordering::SeqCst), "the Add preparation finished while cleanup was paused");
        assert!(!add_batch.is_empty(), "the Add batch readied the copied file");
        assert!(copied[0].is_file(), "cleanup must not unlink a path a prepared Add batch will reference");
        let report = crate::import::commit_prepared(&mut session, &add_opts, &add_now, add_batch).unwrap();
        assert_eq!(report.imported.len(), 1, "{report:?}");
        assert!(copied[0].is_file(), "the Add batch's catalog record must reference a file that exists");
        let _ = std::fs::remove_dir_all(&lib);
        let _ = std::fs::remove_dir_all(&staging);
    }

    #[test]
    fn staged_names_stay_safe_and_unique() {
        let dir = std::env::temp_dir().join(format!("lc-immich-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(safe_file_name("../../etc/pa:sswd.jpg", "id1"), "pa_sswd.jpg", "the directory is dropped, not flattened");
        assert_eq!(safe_file_name("", "id123456"), "immich-id123456");
        assert_eq!(safe_file_name("CON.jpg", "id"), "_CON.jpg");
        assert_eq!(safe_file_name("nul.txt", "id"), "_nul.txt");
        assert_eq!(safe_file_name("COM1", "id"), "_COM1");
        assert_eq!(safe_file_name("NUL ", "id"), "_NUL ");
        assert_eq!(safe_file_name("COM1 .jpg", "id"), "_COM1 .jpg");
        let a = staged_path(&dir, "x.jpg");
        std::fs::File::create(&a).unwrap(); // the worker reserves the name before the next lookup
        let b = staged_path(&dir, "x.jpg");
        assert_eq!(a.file_name().unwrap().to_string_lossy(), "x.jpg");
        assert_eq!(b.file_name().unwrap().to_string_lossy(), "x-1.jpg");
        // an extension that is not one stays in the stem
        assert_eq!(staged_path(&dir, "weird.nope.nope").file_name().unwrap().to_string_lossy(), "weird.nope.nope");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fallback_name_built_from_a_hostile_id_is_one_path_component() {
        for id in ["x/../../../../Roaming/Startup/a.bat", "x\\..\\..\\Startup\\a.bat", "..", "a:b*c?d", "x/../€/\u{7}/y"] {
            let name = safe_file_name("", id);
            assert!(name.starts_with("immich-"), "{name}");
            assert!(!name.contains(['/', '\\', ':']), "no separator survives in {name}");
            let path = std::path::Path::new(&name);
            assert_eq!(path.components().count(), 1, "{name} is a single component");
            assert!(matches!(path.components().next(), Some(std::path::Component::Normal(_))), "{name}");
        }
    }

    #[test]
    fn staged_names_keep_a_long_basenames_extension() {
        // ext4 allows 255 bytes per component; staged_path may still append "-999".
        let name = format!("{}.jpg", "a".repeat(199));
        let safe = safe_file_name(&name, "id");
        assert!(safe.ends_with(".jpg"), "the extension survives truncation: {safe}");
        assert!(safe.len() <= 255 - "-999".len(), "{} bytes leaves no room for a collision suffix", safe.len());
        let staged = staged_path(std::path::Path::new("/nonexistent"), &safe);
        assert!(staged.file_name().unwrap().to_string_lossy().ends_with(".jpg"));
    }

    #[test]
    fn staged_names_keep_extensions_at_utf8_boundaries() {
        for name in [format!("{}.jpg", "€".repeat(100)), format!("{}.{}", "b".repeat(240), "€")] {
            let safe = safe_file_name(&name, "id");
            let extension = name.rsplit_once('.').map(|(_, e)| format!(".{e}")).unwrap();
            assert!(safe.ends_with(&extension), "the extension survives truncation: {safe}");
            assert!(safe.len() <= 255 - "-999".len(), "{} bytes leaves no room for a collision suffix", safe.len());
            assert!(safe.is_char_boundary(safe.len()), "a String is always at a char boundary");
        }
    }

    #[test]
    fn staged_names_stay_bounded_for_an_unreasonable_extension() {
        // A 300-byte extension cannot be kept whole inside the component budget; it must not
        // push the name over ext4's limit or split UTF-8, but it does not deserve special casing.
        let name = format!("{}.{}", "d".repeat(40), "x".repeat(300));
        let safe = safe_file_name(&name, "id");
        assert!(safe.len() <= 255 - "-999".len(), "{} bytes leaves no room for a collision suffix", safe.len());
        assert!(safe.starts_with('d'), "the ordinary whole-name fallback still applies: {safe}");
    }

    #[test]
    fn staging_dir_is_fresh_private_and_called_beyond_the_pid() {
        // a fresh 0700 folder per import, named beyond the bare pid so a neighbour cannot guess it
        let staging = staging_dir_for(None, None).unwrap();
        let name = staging.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with(&format!("lightcraft-immich-{}", std::process::id())), "{name}");
        assert!(name.len() > format!("lightcraft-immich-{}", std::process::id()).len(), "the name carries more than the pid: {name}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&staging).unwrap().permissions().mode() & 0o777, 0o700, "private by creation");
        }
        let _ = std::fs::remove_dir_all(&staging);
    }

    #[test]
    fn poll_shares_whole_run_bytes_and_the_current_files_detail() {
        // the activity row has to move while the run goes: the whole-run byte total and the
        // current file's exact bytes (including a final count the throttled callback can miss)
        let (tx, rx) = std::sync::mpsc::channel();
        let client = std::sync::Arc::new(lightcraft_immich::Client::new("http://127.0.0.1:1", "k", Default::default()).unwrap());
        let activity = crate::activity::Activity::default();
        let guard = activity.start("import", "Importing from Photo Server", crate::activity::Cancel::Flag(client.cancel_flag()));
        guard.set_unit(crate::activity::Unit::Bytes);
        let mut job = ImmichImportJob {
            id: guard.id(),
            total: 2,
            done: 0,
            current_file: String::new(),
            file_done: 0,
            file_total: 0,
            bytes_done: 0,
            bytes_total: 0,
            completed_bytes: 0,
            failed: Vec::new(),
            finished: None,
            cancelled: false,
            rx: Some(rx),
            client,
            staging: std::path::PathBuf::from("/nonexistent"),
            album: None,
            album_name: None,
            destination: None,
            organize: None,
            library: 0,
            commit: None,
            activity: Some(guard),
        };
        tx.send(ImportMsg::Plan { total: 200 * 1024 }).unwrap();
        tx.send(ImportMsg::Start { name: "a.jpg".into(), total: 100 * 1024 }).unwrap();
        tx.send(ImportMsg::Progress { done: 50 * 1024, total: 100 * 1024 }).unwrap();
        assert!(job.poll().is_none());
        let row = &activity.list()[0];
        assert_eq!((row.done, row.total, row.unit), (50 * 1024, 200 * 1024, crate::activity::Unit::Bytes), "the row is whole-run bytes");
        assert_eq!(row.detail, "a.jpg · 50 KB of 100 KB", "the row shows the current file and its bytes");
        tx.send(ImportMsg::FileDone { bytes: 100 * 1024 }).unwrap();
        tx.send(ImportMsg::Start { name: "b.jpg".into(), total: 100 * 1024 }).unwrap();
        assert!(job.poll().is_none());
        assert_eq!(job.done, 1, "the first file ended when the next one started");
        assert_eq!(activity.list()[0].done, 100 * 1024, "the finished file's exact bytes are kept");
        tx.send(ImportMsg::Done { paths: vec!["/x/a.jpg".into(), "/x/b.jpg".into()], failed: vec![], bytes: 200 * 1024 }).unwrap();
        assert_eq!(job.poll().expect("the downloads ended"), vec!["/x/a.jpg".to_string(), "/x/b.jpg".to_string()]);
        assert_eq!(job.done, 2, "the run counts every file at the end");
        let row = &activity.list()[0];
        assert_eq!((row.done, row.total), (200 * 1024, 200 * 1024), "the final byte count survives throttling");
        assert_eq!(row.detail, "", "no stale file name while the commit readies them");
    }
}
