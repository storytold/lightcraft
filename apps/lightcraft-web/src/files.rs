//! The library's small files (catalog journal, presets, view state, prefs) on the web.
//!
//! Browser storage is asynchronous on the main thread (OPFS writable streams, IndexedDB), but the
//! catalog [`Store`] is synchronous. So the files are mirrored in memory: they are read once at
//! start-up ([`Files::preload`]), every write changes the mirror immediately and marks the file
//! dirty, and the host flushes dirty files to storage in the background ([`Files::take_dirty`],
//! about once per frame while anything is dirty).
//!
//! Durability: a write is in browser storage a few milliseconds after the command that made it
//! (one flush), not before the command returns as on the desktop. Each flushed file is replaced
//! atomically (OPFS swap file / one IndexedDB transaction), and files are flushed in the order they
//! were last modified, so the journal's recovery rules still hold: e.g. a new `catalog.snap` always
//! lands before the `catalog.log` reset that follows it.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, Mutex};

use lightcraft_engine::catalog::Store;

pub(crate) const RECOVERY_LOCK_REQUIRED: &str = "recovering the damaged catalog log requires this page to hold the browser's library lock";

#[cfg(any(test, target_arch = "wasm32"))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum OpfsCreateRetry {
    Write,
    Committed,
    Collision,
}

/// Decide what to do after OPFS confirms the destination matches the held handle.
#[cfg(any(test, target_arch = "wasm32"))]
pub(crate) async fn opfs_create_retry(
    empty_modified: &mut Option<f64>,
    modified: f64,
    size: f64,
    data: &[u8],
    read: impl AsyncFnOnce() -> Result<Vec<u8>, String>,
) -> Result<OpfsCreateRetry, String> {
    if size == 0.0 && modified == *empty_modified.get_or_insert(modified) {
        return Ok(OpfsCreateRetry::Write);
    }
    // A close may have committed the copy. Read only a plausible match, and compare every byte.
    if empty_modified.is_some() && !data.is_empty() && size == data.len() as f64 && read().await?.as_slice() == data {
        return Ok(OpfsCreateRetry::Committed);
    }
    Ok(OpfsCreateRetry::Collision)
}

/// What has to be written for a dirty file.
#[derive(Clone, Debug, PartialEq)]
pub enum FlushOp {
    /// Create a file, failing if the name is taken.
    Create { name: String, data: Vec<u8> },
    /// Replace the whole file.
    Write { name: String, data: Vec<u8> },
    /// Bytes appended since the last flush, starting at `offset` (the stored file's length).
    Append { name: String, offset: usize, data: Vec<u8> },
}

impl FlushOp {
    pub fn name(&self) -> &str {
        match self {
            FlushOp::Create { name, .. } | FlushOp::Write { name, .. } | FlushOp::Append { name, .. } => name,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Dirty {
    Create,
    Rewrite,
    /// Only appended since the last flush; the stored file has `from` bytes.
    Append {
        from: usize,
    },
}

#[derive(Default)]
struct Mirror {
    files: BTreeMap<String, Vec<u8>>,
    /// Folders start-up found beside the files (not files themselves: never dirty, never
    /// flushed), e.g. a `segments` folder the catalog store's `has_folder` check asks about.
    folders: std::collections::BTreeSet<String>,
    /// Dirty files in write order. A create keeps its place until it reaches storage.
    dirty: Vec<(String, Dirty)>,
    /// Why the last flush to browser storage failed (quota, eviction…), until one succeeds.
    error: Option<String>,
    /// Names of kept files that exist in storage but weren't read (see [`Files::hold`]).
    held: BTreeSet<String>,
    /// Persistent recovery requires a lock held for this page's lifetime.
    recovery_blocked: bool,
}

impl Mirror {
    fn mark(&mut self, name: &str, d: Dirty) {
        let prev = if let Some(i) = self.dirty.iter().position(|(n, _)| n == name) {
            // A recovery copy must be created before the writes queued behind it.
            if self.dirty[i].1 == Dirty::Create {
                return;
            }
            Some(self.dirty.remove(i).1)
        } else {
            None
        };
        let d = match (prev, d) {
            // appends after appends keep the original offset; anything else needs a rewrite
            (Some(Dirty::Append { from }), Dirty::Append { .. }) => Dirty::Append { from },
            (Some(Dirty::Rewrite), _) => Dirty::Rewrite,
            (_, d) => d,
        };
        self.dirty.push((name.to_string(), d));
    }
}

/// Shared in-memory mirror of the library files (cheap to clone).
#[derive(Clone, Default)]
pub struct Files(Arc<Mutex<Mirror>>);

impl Files {
    #[cfg(any(test, target_arch = "wasm32"))]
    pub(crate) fn for_browser_storage(tab_lock_held: bool) -> Self {
        Self(Arc::new(Mutex::new(Mirror { recovery_blocked: !tab_lock_held, ..Mirror::default() })))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Mirror> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Set a file's stored content (start-up; not dirty).
    pub fn preload(&self, name: &str, data: Vec<u8>) {
        self.lock().files.insert(name.to_string(), data);
    }

    /// Note that a file exists in storage without reading it: [`Files::create`] never makes a file
    /// of that name.
    pub fn hold(&self, name: &str) {
        self.lock().held.insert(name.to_string());
    }

    /// Make a file that isn't there yet: `false` (nothing written) when the name is taken, read
    /// or [held](Files::hold). The check and the write are one step.
    pub fn create(&self, name: &str, data: &[u8]) -> bool {
        let mut m = self.lock();
        if m.files.contains_key(name) || m.held.contains(name) {
            return false;
        }
        m.files.insert(name.to_string(), data.to_vec());
        m.mark(name, Dirty::Create);
        true
    }

    pub fn get(&self, name: &str) -> Option<Vec<u8>> {
        self.lock().files.get(name).cloned()
    }

    /// Note a folder start-up found in browser storage beside the library files (not a file:
    /// it is never flushed back). The catalog's unknown-layout check (#3962) asks the store
    /// about it through [`Store::has_folder`].
    pub fn preload_folder(&self, name: &str) {
        self.lock().folders.insert(name.to_string());
    }

    /// Is there a folder called `name` among the stored library entries? A folder start-up
    /// noted with [`Files::preload_folder`], or a stored entry under `name/` (the mirror's
    /// way of holding a folder's files, like `MemStore`).
    pub fn has_folder(&self, name: &str) -> bool {
        let m = self.lock();
        m.folders.contains(name) || m.files.keys().any(|k| k.starts_with(&format!("{name}/")))
    }

    /// Replace a file.
    pub fn write(&self, name: &str, data: &[u8]) {
        let mut m = self.lock();
        m.files.insert(name.to_string(), data.to_vec());
        m.mark(name, Dirty::Rewrite);
    }

    pub fn append(&self, name: &str, data: &[u8]) {
        let mut m = self.lock();
        let f = m.files.entry(name.to_string()).or_default();
        let from = f.len();
        f.extend_from_slice(data);
        m.mark(name, Dirty::Append { from });
    }

    pub fn truncate(&self, name: &str, len: usize) {
        let mut m = self.lock();
        if let Some(f) = m.files.get_mut(name) {
            f.truncate(len);
            m.mark(name, Dirty::Rewrite);
        }
    }

    pub fn is_dirty(&self) -> bool {
        !self.lock().dirty.is_empty()
    }

    /// Everything to write, in modification order; the files count as clean afterwards (call
    /// [`Files::failed`] for ops that couldn't be written).
    pub fn take_dirty(&self) -> Vec<FlushOp> {
        let mut m = self.lock();
        let dirty = std::mem::take(&mut m.dirty);
        dirty
            .into_iter()
            .map(|(name, d)| {
                let data = m.files.get(&name).cloned().unwrap_or_default();
                match d {
                    Dirty::Create => FlushOp::Create { name, data },
                    Dirty::Append { from } if from <= data.len() => FlushOp::Append { offset: from, data: data[from..].to_vec(), name },
                    _ => FlushOp::Write { name, data },
                }
            })
            .collect()
    }

    /// Retry unwritten files in full. Creates stay ahead of the writes they protect.
    pub fn failed(&self, ops: &[FlushOp]) {
        let mut m = self.lock();
        for op in ops.iter().rev() {
            let pending = m.dirty.iter().position(|(n, _)| n == op.name());
            if matches!(op, FlushOp::Create { .. }) {
                if let Some(i) = pending {
                    m.dirty.remove(i);
                }
                m.dirty.insert(0, (op.name().to_string(), Dirty::Create));
            } else if let Some(i) = pending {
                if m.dirty[i].1 != Dirty::Create {
                    m.dirty[i].1 = Dirty::Rewrite;
                }
            } else {
                m.dirty.insert(0, (op.name().to_string(), Dirty::Rewrite));
            }
        }
    }

    /// Flush in order, leaving a failed operation and everything behind it queued for retry.
    #[cfg(any(test, target_arch = "wasm32"))]
    pub(crate) async fn flush_pending(&self, mut apply: impl AsyncFnMut(&FlushOp) -> Result<(), String>) -> Result<(), String> {
        loop {
            let ops = self.take_dirty();
            if ops.is_empty() {
                return Ok(());
            }
            for (i, op) in ops.iter().enumerate() {
                if let Err(e) = apply(op).await {
                    self.failed(&ops[i..]);
                    return Err(format!("saving {} failed: {e}", op.name()));
                }
            }
        }
    }

    /// Record the outcome of a flush to browser storage: `Some(why)` when it failed, `None` once
    /// one succeeds. While a flush is failing, the catalog [`Store`] refuses new writes, so the
    /// engine keeps the changes queued and reports them unsaved (`library.info` → `unsavedOps`,
    /// the top bar's warning) instead of pretending they were saved.
    pub fn set_error(&self, e: Option<String>) {
        self.lock().error = e;
    }

    pub fn error(&self) -> Option<String> {
        self.lock().error.clone()
    }

    /// A catalog [`Store`] over these files.
    pub fn store(&self) -> FilesStore {
        FilesStore(self.clone())
    }
}

/// [`Store`] implementation over [`Files`].
pub struct FilesStore(Files);

impl FilesStore {
    /// Writes fail while browser storage does (see [`Files::set_error`]).
    fn writable(&self) -> io::Result<()> {
        match self.0.error() {
            Some(e) => Err(io::Error::other(format!("browser storage: {e}"))),
            None => Ok(()),
        }
    }

    fn can_keep_recovery_copy(&self) -> io::Result<()> {
        if self.0.lock().recovery_blocked {
            return Err(io::Error::other(RECOVERY_LOCK_REQUIRED));
        }
        self.writable()
    }
}

impl Store for FilesStore {
    fn read(&mut self, name: &str) -> io::Result<Option<Vec<u8>>> {
        Ok(self.0.get(name))
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        self.writable()?;
        self.0.write(name, data);
        Ok(())
    }
    fn write_new_with(&mut self, name: &str, fill: &mut dyn FnMut(&mut dyn io::Write) -> io::Result<()>) -> io::Result<u64> {
        self.can_keep_recovery_copy()?;
        let mut data = Vec::new();
        fill(&mut data)?;
        if self.0.create(name, &data) {
            Ok(data.len() as u64)
        } else {
            Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{name} already exists")))
        }
    }
    fn sync(&mut self) -> io::Result<()> {
        // The catalog also calls this before recovery that reuses an identical copy.
        self.can_keep_recovery_copy()
    }
    fn append(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        self.writable()?;
        self.0.append(name, data);
        Ok(())
    }
    fn truncate(&mut self, name: &str, len: u64) -> io::Result<()> {
        self.writable()?;
        self.0.truncate(name, len as usize);
        Ok(())
    }
    /// The browser always runs the newest build, and its storage is small.
    fn keeps_replaced_formats(&self) -> bool {
        false
    }
    fn describe(&self) -> String {
        "browser storage".into()
    }
    /// The backend writes an append at its offset: IndexedDB reads the file's value and puts it back whole, OPFS's
    /// `keepExistingData` writable copies the file first (`Backend::write_at`), so a save costs the log's length.
    fn appends_in_place(&self) -> bool {
        false
    }
    /// The mirror knows the folders start-up found in browser storage (#3962): without this
    /// the trait default (`false`) would let a `segments` library open and be overwritten.
    fn has_folder(&mut self, name: &str) -> io::Result<bool> {
        Ok(self.0.has_folder(name))
    }
}

/// Names of the library files read at start-up.
pub const LIBRARY_FILES: [&str; 7] =
    ["catalog.snap", "catalog.log", "presets.json", "view.json", "prefs.json", "ui.json", lightcraft_engine::import::templates::FILE];

/// How many kept damaged logs start-up tries to read, and how many bytes it may read in total.
/// Copies beyond either limit are held by name.
pub const MAX_DAMAGED_READS: usize = 32;
pub const MAX_DAMAGED_BYTES: usize = 32 << 20;

/// The kept copies of damaged logs (`catalog.log.damaged-<seq>`, `-<n>`; see the catalog's
/// journal) among the `listed` names of a library folder. Start-up knows them too: the catalog
/// [`Store`] sees only what is preloaded, so a copy left by an earlier page load would look like
/// a free name and be replaced by the next one.
pub fn damaged_logs(listed: Vec<String>) -> Vec<String> {
    // the two shapes the catalog gives a copy: `-<seq>` and `-<seq>-<n>`
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let kept = |n: &String| n.strip_prefix("catalog.log.damaged-").is_some_and(|rest| rest.split('-').count() <= 2 && rest.split('-').all(digits));
    listed.into_iter().filter(kept).collect()
}

/// Read the library into `files` at start-up: the files of [`LIBRARY_FILES`] and the kept damaged
/// logs among the `listed` names. A folder listing error or a read error for a file in
/// [`LIBRARY_FILES`] stops start-up. Reads of kept copies are bounded by [`MAX_DAMAGED_READS`] and
/// [`MAX_DAMAGED_BYTES`]. The reader receives `None` for active files and the remaining byte
/// budget for each kept copy, which it must check before reading the bytes. Any listed copy
/// whose bytes weren't obtained is held by name ([`Files::hold`]) to prevent replacement. The
/// reads and the `segments` probe are then passed to [`preload_start_up`].
pub async fn read_start_up<R, F>(files: &Files, listed: Result<Vec<String>, String>, read: R, segments: Result<bool, String>) -> Result<(), String>
where
    R: FnMut(String, Option<usize>) -> F,
    F: Future<Output = Result<Option<Vec<u8>>, String>>,
{
    let reads = read_start_up_within(files, listed, read, MAX_DAMAGED_READS, MAX_DAMAGED_BYTES).await?;
    preload_start_up(files, reads, segments)
}

/// The reads of [`read_start_up`], within `reads_left` copies and `bytes_left` bytes of them.
async fn read_start_up_within<R, F>(
    files: &Files,
    listed: Result<Vec<String>, String>,
    mut read: R,
    mut reads_left: usize,
    mut bytes_left: usize,
) -> Result<Vec<(String, Result<Option<Vec<u8>>, String>)>, String>
where
    R: FnMut(String, Option<usize>) -> F,
    F: Future<Output = Result<Option<Vec<u8>>, String>>,
{
    let listed = listed.map_err(|e| format!("couldn't list the library in browser storage ({e})"))?;
    let mut reads = Vec::new();
    for name in LIBRARY_FILES {
        reads.push((name.to_string(), read(name.to_string(), None).await));
    }
    for name in damaged_logs(listed) {
        if reads_left == 0 || bytes_left == 0 {
            files.hold(&name);
            continue;
        }
        reads_left -= 1;
        if let Ok(Some(data)) = read(name.clone(), Some(bytes_left)).await
            && data.len() <= bytes_left
        {
            bytes_left -= data.len();
            reads.push((name, Ok(Some(data))));
        } else {
            files.hold(&name);
        }
    }
    Ok(reads)
}

/// Is a browser storage error, by its `DOMException` name, "the entry doesn't exist"? Only
/// `NotFoundError` is; anything else (security, type mismatch, an unreadable store) is a failure.
pub fn is_not_found(dom_exception_name: Option<&str>) -> bool {
    dom_exception_name == Some("NotFoundError")
}

/// Does an OPFS failure to open `path` as a directory, by its `DOMException` name, mean "no folder
/// there"? `NotFoundError` (nothing at the path) and `TypeMismatchError` (a regular file of that
/// name, which is not a folder) do. Anything else (security, an unreadable or evicted store) says
/// nothing about the folder: the probe is an error, never "absent" (#1507, #3962).
pub fn means_no_folder(dom_exception_name: Option<&str>) -> bool {
    is_not_found(dom_exception_name) || dom_exception_name == Some("TypeMismatchError")
}

/// The exclusive upper bound of an IndexedDB key range holding every key that starts with
/// `prefix`, and no other: `prefix` with its last character bumped to the next one (`segments/`
/// → `segments0`). IndexedDB orders string keys by UTF-16 code units, and a key that extends
/// `prefix` sorts below that bound whatever follows the prefix; `prefix` + `\u{ffff}` instead
/// would miss a key such as `segments/\u{ffff}part`, which starts with the prefix but sorts after
/// it. An empty `prefix`, or one ending in a character with no next `char`, is returned unchanged
/// (no folder probe asks for one: theirs end in `/`).
pub fn key_range_end(prefix: &str) -> String {
    let mut end = prefix.to_string();
    if let Some(last) = end.pop() {
        end.push(char::from_u32(u32::from(last) + 1).unwrap_or(last));
    }
    end
}

/// Take start-up's answer to "is there a `segments` folder beside the library files?" (#3962):
/// a folder is noted on the mirror, so the catalog store's `has_folder` check refuses the library
/// before anything is written; no folder (a regular file of that name included) changes nothing;
/// a probe that failed stops start-up with the reason, like an unreadable library file (#1507),
/// rather than risk overwriting a library it couldn't see.
pub fn note_segments_probe(files: &Files, probe: Result<bool, String>) -> Result<(), String> {
    match probe {
        Ok(true) => {
            files.preload_folder("segments");
            Ok(())
        }
        Ok(false) => Ok(()),
        Err(e) => Err(format!("couldn't check browser storage for a segments folder beside the library ({e})")),
    }
}

/// What start-up read about the library, taken in the order it is checked: the library files
/// ([`preload_library`]), then the `segments` probe ([`note_segments_probe`]). `Err`: start-up
/// stops with the reason, and the web host doesn't open the library (`load_error`), so nothing
/// in browser storage changes. The reads run at the same time; only their outcomes are ordered.
pub fn preload_start_up<N: AsRef<str>>(
    files: &Files,
    reads: Vec<(N, Result<Option<Vec<u8>>, String>)>,
    segments: Result<bool, String>,
) -> Result<(), String> {
    preload_library(files, reads)?;
    note_segments_probe(files, segments)
}

/// Preload the library files read at start-up (`None`: the file doesn't exist yet). A file that
/// exists but couldn't be read stops start-up instead (#1507): opening the library without it
/// would show an incomplete catalog and then save over the stored copy.
pub fn preload_library<N: AsRef<str>>(files: &Files, reads: Vec<(N, Result<Option<Vec<u8>>, String>)>) -> Result<(), String> {
    let mut failed = Vec::new();
    for (name, read) in reads {
        let name = name.as_ref();
        match read {
            Ok(Some(data)) => files.preload(name, data),
            Ok(None) => {}
            Err(e) => failed.push(format!("{name}: {e}")),
        }
    }
    if failed.is_empty() { Ok(()) } else { Err(format!("couldn't read the library from browser storage ({})", failed.join("; "))) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_engine::Session;
    use lightcraft_engine::library::LibraryStores;
    use serde_json::json;

    /// Apply a flush op to a "disk" map, as the backend would.
    fn apply_to_disk(op: &FlushOp, disk: &mut BTreeMap<String, Vec<u8>>) -> Result<(), String> {
        match op {
            FlushOp::Create { name, data } => {
                if disk.contains_key(name) {
                    return Err(format!("{name} already exists"));
                }
                disk.insert(name.clone(), data.clone());
            }
            FlushOp::Write { name, data } => {
                disk.insert(name.clone(), data.clone());
            }
            FlushOp::Append { name, offset, data } => {
                let f = disk.entry(name.clone()).or_default();
                assert_eq!(f.len(), *offset, "append offset matches the stored length");
                f.extend_from_slice(data);
            }
        }
        Ok(())
    }

    fn flush(files: &Files, disk: &mut BTreeMap<String, Vec<u8>>) {
        block_on(files.flush_pending(async |op| apply_to_disk(op, disk))).unwrap();
    }

    #[test]
    fn appends_coalesce_and_rewrites_win() {
        let f = Files::default();
        f.preload("log", b"ab".to_vec());
        f.append("log", b"c");
        f.append("log", b"d");
        assert_eq!(f.take_dirty(), vec![FlushOp::Append { name: "log".into(), offset: 2, data: b"cd".to_vec() }]);
        assert!(!f.is_dirty());
        f.write("snap", b"S");
        f.truncate("log", 1);
        f.append("log", b"x");
        let ops = f.take_dirty();
        assert_eq!(
            ops,
            vec![FlushOp::Write { name: "snap".into(), data: b"S".to_vec() }, FlushOp::Write { name: "log".into(), data: b"ax".to_vec() }]
        );
        f.failed(&ops);
        assert_eq!(f.take_dirty().len(), 2);
    }

    /// The browser's store rewrites a log on every append, so the journal must compact by the log's length alone
    /// (`snapshot_share` 0), not by a share of the snapshot; opening a library over it picks that policy.
    #[test]
    fn the_browser_store_compacts_by_the_logs_length_alone() {
        let files = Files::default();
        let mut s = Session::new();
        let stores = LibraryStores { dir: "browser".into(), catalog: Box::new(files.store()), files: Box::new(files.store()), on_disk: false };
        s.open_library_in(stores, true).unwrap();
        assert_eq!(s.library.as_ref().unwrap().journal().policy.snapshot_share, 0);
    }

    /// Over the browser's store a long log is compacted into a new snapshot by its length alone: after enough
    /// commands the stored `catalog.snap` is replaced and `catalog.log` is shorter than the threshold, and
    /// opening again from the stored files has the last edit. (The journal's policy can't be lowered from
    /// here, so this runs more commands than the browser policy's `max_records`.)
    #[test]
    fn a_long_log_is_compacted_into_the_stored_snapshot() {
        let mut disk = BTreeMap::new();
        let files = Files::default();
        let mut s = Session::new();
        let stores = LibraryStores { dir: "browser".into(), catalog: Box::new(files.store()), files: Box::new(files.store()), on_disk: false };
        s.open_library_in(stores, true).unwrap();
        let max_records = s.library.as_ref().unwrap().journal().policy.max_records;
        let id = s.selection.active.unwrap();
        flush(&files, &mut disk);
        let before = disk.get("catalog.snap").cloned().expect("the new library's snapshot is stored");
        let records = |disk: &BTreeMap<String, Vec<u8>>| disk.get("catalog.log").map_or(0, |l| l.iter().filter(|b| **b == b'\n').count() as u64);
        let mut rating = 0;
        for i in 0..max_records + 100 {
            rating = i % 5 + 1;
            s.execute("photo.rate", &json!({"rating": rating})).unwrap();
            if i % 100 == 99 {
                flush(&files, &mut disk);
                if disk.get("catalog.snap") != Some(&before) {
                    break;
                }
            }
        }
        s.persist().unwrap();
        flush(&files, &mut disk);
        assert_ne!(disk.get("catalog.snap"), Some(&before), "the long log was compacted into a new snapshot");
        assert!(records(&disk) < max_records, "the stored log is shorter than the threshold: {} records", records(&disk));
        let files2 = Files::default();
        for (k, v) in &disk {
            files2.preload(k, v.clone());
        }
        let mut s2 = Session::new();
        let stores = LibraryStores { dir: "browser".into(), catalog: Box::new(files2.store()), files: Box::new(files2.store()), on_disk: false };
        s2.open_library_in(stores, true).unwrap();
        assert_eq!(u64::from(s2.catalog.photo(id).unwrap().rating), rating, "the last edit survived");
    }

    #[test]
    fn modification_order_puts_snapshot_before_log_reset() {
        let f = Files::default();
        f.append("catalog.log", b"1\n");
        f.write("catalog.snap", b"snap");
        f.write("catalog.log", b"");
        let names: Vec<_> = f.take_dirty().iter().map(|o| o.name().to_string()).collect();
        assert_eq!(names, ["catalog.snap", "catalog.log"]);
    }

    #[test]
    fn a_create_stays_ahead_of_later_writes_when_coalesced_and_retried() {
        let f = Files::default();
        assert!(f.create("copy", b"a"));
        f.write("snap", b"recovered");
        f.write("log", b"");
        f.append("copy", b"b");
        let ops = f.take_dirty();
        assert_eq!(ops[0], FlushOp::Create { name: "copy".into(), data: b"ab".to_vec() });
        f.write("copy", b"abc");
        f.failed(&ops);
        let retry = f.take_dirty();
        assert_eq!(retry[0], FlushOp::Create { name: "copy".into(), data: b"abc".to_vec() });
        assert_eq!(retry[1..], ops[1..]);
    }

    /// A failing flush (quota exceeded, storage evicted) is not silent: commands report the change
    /// as unsaved and the engine keeps it queued; once storage works again it is written.
    #[test]
    fn flush_failures_show_as_unsaved_and_are_retried() {
        let mut disk = BTreeMap::new();
        let files = Files::default();
        let mut s = Session::new();
        let stores = LibraryStores { dir: "browser".into(), catalog: Box::new(files.store()), files: Box::new(files.store()), on_disk: false };
        s.open_library_in(stores, true).unwrap();
        flush(&files, &mut disk);
        files.set_error(Some("QuotaExceededError".into()));
        let r = s.execute("photo.rate", &json!({"rating": 5}));
        assert!(matches!(r, Err(lightcraft_engine::EngineError::NotSaved(_))), "{r:?}");
        let (ops, why) = s.unsaved().unwrap();
        assert!(ops > 0 && why.contains("QuotaExceeded"), "{why}");
        files.set_error(None);
        s.persist_if_dirty();
        s.persist().unwrap();
        assert!(s.unsaved().is_none(), "written once storage works again");
        flush(&files, &mut disk);
        let id = s.selection.active.unwrap();
        let files2 = Files::default();
        for (k, v) in &disk {
            files2.preload(k, v.clone());
        }
        let mut s2 = Session::new();
        let stores = LibraryStores { dir: "browser".into(), catalog: Box::new(files2.store()), files: Box::new(files2.store()), on_disk: false };
        s2.open_library_in(stores, true).unwrap();
        assert_eq!(s2.catalog.photo(id).unwrap().rating, 5, "the rating survived");
    }

    /// A backup copies the stored library files, so while a save is failing it would miss the
    /// queued changes: it is refused with the reason until they are written (#1508).
    #[test]
    fn backup_is_refused_while_changes_are_unsaved() {
        let files = Files::default();
        let mut s = Session::new();
        let stores = LibraryStores { dir: "browser".into(), catalog: Box::new(files.store()), files: Box::new(files.store()), on_disk: false };
        s.open_library_in(stores, true).unwrap();
        assert_eq!(crate::backup::unsaved_refusal(s.unsaved()), None, "everything saved: the backup may start");
        files.set_error(Some("QuotaExceededError".into()));
        let _ = s.execute("photo.rate", &json!({"rating": 5}));
        let refusal = crate::backup::unsaved_refusal(s.unsaved()).expect("refused while the rating is unsaved");
        assert!(refusal.contains("could not be saved") && refusal.contains("QuotaExceeded"), "{refusal}");
        files.set_error(None);
        s.persist_if_dirty();
        s.persist().unwrap();
        assert_eq!(crate::backup::unsaved_refusal(s.unsaved()), None, "allowed again once the change is written");
    }

    #[test]
    fn unsaved_refusal_counts_changes() {
        use crate::backup::unsaved_refusal;
        assert!(unsaved_refusal(Some((1, "quota"))).unwrap().contains("1 change could not"));
        assert!(unsaved_refusal(Some((3, "quota"))).unwrap().contains("3 changes could not"));
    }

    /// Start-up only treats a missing file as absent: a stored file that couldn't be read stops
    /// it, naming the file, instead of opening an incomplete library (#1507).
    #[test]
    fn unreadable_library_file_stops_start_up() {
        let files = Files::default();
        let reads = vec![
            ("catalog.snap", Ok(Some(b"snap".to_vec()))),
            ("catalog.log", Err("NotReadableError: the file could not be read".to_string())),
            ("presets.json", Ok(None)),
        ];
        let e = preload_library(&files, reads).unwrap_err();
        assert!(e.contains("catalog.log") && e.contains("NotReadableError"), "{e}");
    }

    /// A new library (nothing stored yet) still starts.
    #[test]
    fn missing_library_files_are_a_new_library() {
        let files = Files::default();
        let reads = LIBRARY_FILES.iter().map(|n| (*n, Ok(None))).collect();
        preload_library(&files, reads).unwrap();
        assert!(files.get("catalog.snap").is_none());
        let reads = vec![("catalog.snap", Ok(Some(b"snap".to_vec()))), ("catalog.log", Ok(None))];
        preload_library(&files, reads).unwrap();
        assert_eq!(files.get("catalog.snap").as_deref(), Some(&b"snap"[..]));
    }

    /// A `segments` folder in browser storage is a layout this version doesn't read (#3962):
    /// opening through [`FilesStore`] refuses it untouched, like the native and memory
    /// stores — before the fix `FilesStore` reported no folders, so the stored snapshot
    /// would have been replaced by a partial catalog and its log reset.
    #[test]
    fn segments_folder_in_browser_storage_is_refused_untouched() {
        // a saved library, copied the way a reload would read it back
        let mut disk = BTreeMap::new();
        let files = Files::default();
        let mut s = Session::new();
        let stores = LibraryStores { dir: "browser".into(), catalog: Box::new(files.store()), files: Box::new(files.store()), on_disk: false };
        s.open_library_in(stores, true).unwrap();
        flush(&files, &mut disk);
        let snap_before = disk.get("catalog.snap").cloned().unwrap();
        let log_before = disk.get("catalog.log").cloned().unwrap();

        // the same files, with a `segments` folder beside them in browser storage
        let files2 = Files::default();
        for (k, v) in &disk {
            files2.preload(k, v.clone());
        }
        files2.preload_folder("segments");
        let mut store = files2.store();
        assert!(store.has_folder("segments").unwrap());
        assert!(!store.has_folder("originals").unwrap());
        let mut s2 = Session::new();
        let stores = LibraryStores { dir: "browser".into(), catalog: Box::new(files2.store()), files: Box::new(files2.store()), on_disk: false };
        let Err(e) = s2.open_library_in(stores, true) else { panic!("refused") };
        let msg = e.to_string();
        assert!(msg.contains("segments") && msg.contains("layout isn't one this version reads"), "{msg}");
        assert_eq!(files2.get("catalog.snap").as_deref(), Some(&snap_before[..]), "snapshot untouched");
        assert_eq!(files2.get("catalog.log").as_deref(), Some(&log_before[..]), "log untouched");
        assert!(!files2.is_dirty(), "nothing was written");
    }

    /// The other way a folder shows up in browser storage: a file key under it
    /// (`segments/…`) without an explicit folder entry. `has_folder` sees the key,
    /// and the open is refused the same way.
    #[test]
    fn segments_file_key_in_browser_storage_is_refused_untouched() {
        let mut disk = BTreeMap::new();
        let files = Files::default();
        let mut s = Session::new();
        let stores = LibraryStores { dir: "browser".into(), catalog: Box::new(files.store()), files: Box::new(files.store()), on_disk: false };
        s.open_library_in(stores, true).unwrap();
        flush(&files, &mut disk);
        let snap_before = disk.get("catalog.snap").cloned().unwrap();

        let files2 = Files::default();
        for (k, v) in &disk {
            files2.preload(k, v.clone());
        }
        files2.preload("segments/0001.seg", b"segment".to_vec());
        let mut store = files2.store();
        assert!(store.has_folder("segments").unwrap());
        let mut s2 = Session::new();
        let stores = LibraryStores { dir: "browser".into(), catalog: Box::new(files2.store()), files: Box::new(files2.store()), on_disk: false };
        let Err(e) = s2.open_library_in(stores, true) else { panic!("refused") };
        assert!(e.to_string().contains("segments"), "{e}");
        assert_eq!(files2.get("catalog.snap").as_deref(), Some(&snap_before[..]), "snapshot untouched");
        assert!(!files2.is_dirty(), "nothing was written");
    }

    /// A saved library as a reload reads it back: its files in a fresh mirror.
    fn saved_library() -> (Files, BTreeMap<String, Vec<u8>>) {
        let mut disk = BTreeMap::new();
        let files = Files::default();
        let mut s = Session::new();
        let stores = LibraryStores { dir: "browser".into(), catalog: Box::new(files.store()), files: Box::new(files.store()), on_disk: false };
        s.open_library_in(stores, true).unwrap();
        flush(&files, &mut disk);
        let files2 = Files::default();
        for (k, v) in &disk {
            files2.preload(k, v.clone());
        }
        (files2, disk)
    }

    fn open(files: &Files) -> Result<(), String> {
        let mut s = Session::new();
        let stores = LibraryStores { dir: "browser".into(), catalog: Box::new(files.store()), files: Box::new(files.store()), on_disk: false };
        s.open_library_in(stores, true).map(|_| ()).map_err(|e| e.to_string())
    }

    /// Control for #3962: a stored *file* named `segments` (no `segments/…` key, no folder noted)
    /// is not a folder in browser storage, so the library opens and the file keeps its bytes.
    #[test]
    fn lone_segments_file_in_browser_storage_is_no_folder() {
        let (files, _) = saved_library();
        files.preload("segments", b"not a folder".to_vec());
        assert!(!files.store().has_folder("segments").unwrap());
        open(&files).unwrap();
        assert_eq!(files.get("segments").as_deref(), Some(&b"not a folder"[..]));
    }

    /// A `segments` folder in browser storage with no library files beside it is refused too
    /// (#3962), with the layout message, and no `catalog.snap` or `catalog.log` is created: a new
    /// library would otherwise be written beside the folder.
    #[test]
    fn segments_folder_without_a_snapshot_in_browser_storage_is_refused() {
        for noted in [true, false] {
            let files = Files::default();
            if noted {
                files.preload_folder("segments");
            } else {
                files.preload("segments/0001.seg", b"segment".to_vec());
            }
            let e = open(&files).unwrap_err();
            assert!(e.contains("\"segments\" folder") && e.contains("layout isn't one this version reads"), "noted {noted}: {e}");
            assert_eq!(files.get("catalog.snap"), None, "noted {noted}: no snapshot created");
            assert_eq!(files.get("catalog.log"), None, "noted {noted}: no log created");
            assert!(!files.is_dirty(), "noted {noted}: nothing to flush");
        }
    }

    /// OPFS folder probe: a missing entry and a regular file of the name (`TypeMismatchError`
    /// when opened as a directory) are "no folder"; any other failure is an error (#1507, #3962).
    #[test]
    fn only_not_found_and_type_mismatch_mean_no_folder() {
        assert!(means_no_folder(Some("NotFoundError")));
        assert!(means_no_folder(Some("TypeMismatchError")));
        for name in [Some("SecurityError"), Some("NotReadableError"), Some("InvalidStateError"), Some("UnknownError"), Some(""), None] {
            assert!(!means_no_folder(name), "{name:?}");
        }
    }

    /// IndexedDB folder probe: the key range `[prefix, key_range_end(prefix))`, compared the way
    /// IndexedDB compares string keys (UTF-16 code units), holds every key under `segments/` and
    /// nothing else — not the lone `segments` file key, nor neighbours that sort next to it.
    #[test]
    fn key_range_end_bounds_exactly_the_keys_under_the_prefix() {
        let prefix = "segments/";
        let end = key_range_end(prefix);
        assert_eq!(end, "segments0");
        let in_range = |k: &str| k.encode_utf16().ge(prefix.encode_utf16()) && k.encode_utf16().lt(end.encode_utf16());
        for k in ["segments/", "segments/0001.seg", "segments/a/b", "segments/\u{ffff}part", "segments/\u{10ffff}", "segments/~"] {
            assert!(in_range(k), "{k:?} is under the prefix");
        }
        for k in ["segments", "segments.bak", "segments0", "segments00", "segmentsA", "segment", "catalog.snap", "thumbs/x.jpg"] {
            assert!(!in_range(k), "{k:?} is not under the prefix");
        }
        assert_eq!(key_range_end(""), "");
    }

    /// Start-up as the web host runs it (#3962): the library files are taken first, then the
    /// `segments` probe. A folder is noted and the open refused untouched; no folder opens; a
    /// probe that failed stops start-up with its reason (the host then opens nothing); and an
    /// unreadable library file still stops it first, naming the file.
    #[test]
    fn segments_probe_at_start_up() {
        let (_, disk) = saved_library();
        let reads = || disk.iter().map(|(k, v)| (k.as_str(), Ok::<_, String>(Some(v.clone())))).collect::<Vec<_>>();

        let files = Files::default();
        preload_start_up(&files, reads(), Ok(true)).unwrap();
        assert!(files.has_folder("segments"));
        let e = open(&files).unwrap_err();
        assert!(e.contains("layout isn't one this version reads"), "{e}");
        assert_eq!(files.get("catalog.snap"), disk.get("catalog.snap").cloned(), "snapshot untouched");
        assert!(!files.is_dirty(), "nothing written");

        let files = Files::default();
        preload_start_up(&files, reads(), Ok(false)).unwrap();
        assert!(!files.has_folder("segments"));
        open(&files).unwrap();

        let files = Files::default();
        let e = preload_start_up(&files, reads(), Err("UnknownError: the storage backend didn't answer".into())).unwrap_err();
        assert!(e.contains("segments folder") && e.contains("UnknownError"), "{e}");
        assert!(!files.has_folder("segments") && !files.is_dirty());

        let files = Files::default();
        let mut bad = reads();
        bad.push(("prefs.json", Err("NotReadableError: no".into())));
        let e = preload_start_up(&files, bad, Err("UnknownError".into())).unwrap_err();
        assert!(e.contains("prefs.json") && e.contains("NotReadableError"), "{e}");
    }

    #[test]
    fn only_the_names_of_kept_damaged_logs_are_read() {
        let listed = [
            "catalog.log.damaged-7",
            "catalog.log.damaged-7-2",
            "catalog.log.damaged-",
            "catalog.log.damaged-7-2-3",
            "catalog.log.damaged-x",
            "catalog.log",
            "catalog.log.damaged-7.tmp",
        ];
        assert_eq!(damaged_logs(listed.iter().map(|n| n.to_string()).collect()), ["catalog.log.damaged-7", "catalog.log.damaged-7-2"]);
    }

    /// Run a future whose awaits are all ready (the reads of a test are).
    fn block_on<T>(f: impl Future<Output = T>) -> T {
        let mut f = std::pin::pin!(f);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        loop {
            if let std::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return v;
            }
        }
    }

    /// What browser storage holds, as the start-up reads it: the names it lists and the files it
    /// gives. Returns the names whose bytes were read, in order.
    fn start_up(files: &Files, disk: &BTreeMap<String, Vec<u8>>, reads_left: usize, bytes_left: usize) -> Result<Vec<String>, String> {
        let mut read_names = Vec::new();
        let read = |name: String, max_bytes: Option<usize>| {
            let data = disk.get(&name).filter(|data| max_bytes.is_none_or(|limit| data.len() <= limit)).cloned();
            if data.is_some() {
                read_names.push(name);
            }
            async move { Ok(data) }
        };
        let listed = Ok(disk.keys().cloned().collect());
        let reads = block_on(read_start_up_within(files, listed, read, reads_left, bytes_left))?;
        preload_library(files, reads)?;
        Ok(read_names)
    }

    /// Start-up lists the library folder: when that fails, it stops without reading anything.
    #[test]
    fn a_folder_that_cannot_be_listed_stops_start_up() {
        let files = Files::default();
        let read = |_: String, _| async { panic!("nothing is read when the folder can't be listed") };
        let e = block_on(read_start_up(&files, Err("NotAllowedError".to_string()), read, Ok(false))).unwrap_err();
        assert!(e.contains("couldn't list the library") && e.contains("NotAllowedError"), "{e}");
    }

    #[test]
    fn start_up_holds_an_unreadable_damaged_log_by_name() {
        let files = Files::default();
        let unreadable = "catalog.log.damaged-7";
        let readable = "catalog.log.damaged-7-2";
        let listed = Ok(vec![unreadable.to_string(), readable.to_string()]);
        let read = |name: String, _| async move {
            match name.as_str() {
                "catalog.log" => Ok(Some(b"current log".to_vec())),
                name if name == unreadable => Err("NotReadableError".to_string()),
                name if name == readable => Ok(Some(b"kept log".to_vec())),
                _ => Ok(None),
            }
        };
        block_on(read_start_up(&files, listed, read, Ok(false))).unwrap();
        assert_eq!(files.get("catalog.log").as_deref(), Some(&b"current log"[..]));
        assert_eq!(files.get(readable).as_deref(), Some(&b"kept log"[..]));
        assert!(!files.create(unreadable, b"new copy"));
    }

    /// Only the library files and the first copies, within the byte limit, are read; every other
    /// copy is held by name.
    #[test]
    fn start_up_reads_a_bounded_number_of_damaged_logs() {
        let mut disk: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        disk.insert("catalog.log".into(), b"current catalog log".to_vec());
        for n in 1..=50 {
            disk.insert(format!("catalog.log.damaged-{n}"), vec![0u8; 10]);
        }
        let damaged_read = |names: &[String]| names.iter().filter(|n| n.starts_with("catalog.log.damaged-")).count();

        let files = Files::default();
        let names = start_up(&files, &disk, 32, usize::MAX).unwrap();
        assert_eq!(damaged_read(&names), 32, "{names:?}");
        let held = (1..=50).filter(|n| files.get(&format!("catalog.log.damaged-{n}")).is_none()).count();
        assert_eq!(held, 18, "the copies past the limit aren't read");
        assert!(!files.create("catalog.log.damaged-50", b"new"), "a copy that wasn't read is still taken");
        assert!(!files.create("catalog.log.damaged-1", b"new"), "so is one that was");
        assert!(files.create("catalog.log.damaged-51", b"new"));

        // Only two 10-byte copies fit in 25 bytes.
        let files = Files::default();
        let names = start_up(&files, &disk, usize::MAX, 25).unwrap();
        assert_eq!(damaged_read(&names), 2, "{names:?}");
        assert!(!files.create("catalog.log.damaged-50", b"new"));

        // Skip an oversized first copy and still read a later one that fits exactly.
        let files = Files::default();
        let first = "catalog.log.damaged-1";
        disk.insert(first.into(), vec![0; 11]);
        let names = start_up(&files, &disk, usize::MAX, 10).unwrap();
        assert_eq!(names, ["catalog.log", "catalog.log.damaged-10"]);
        assert!(files.get(first).is_none());
        assert!(!files.create(first, b"new"));
    }

    fn recovery_fixture() -> BTreeMap<String, Vec<u8>> {
        use lightcraft_engine::catalog::{Journal, Op};

        let files = Files::default();
        let (mut j, _, _) = Journal::open(Box::new(files.store())).unwrap();
        for _ in 0..6 {
            j.append(&[Op::Batch { ops: vec![] }]).unwrap();
        }
        drop(j);
        let mut disk = BTreeMap::new();
        flush(&files, &mut disk);
        disk
    }

    fn damage_log(clean: &[u8], mark: &str) -> Vec<u8> {
        let text = std::str::from_utf8(clean).unwrap();
        let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
        lines[2] = lines[2].replacen("\"op\":{\"op\":\"", &format!("\"op\":{{\"op\":\"{mark}"), 1);
        format!("{}\n", lines.join("\n")).into_bytes()
    }

    /// A damaged log kept in an earlier page load is known at start-up, so the next one kept at the
    /// same change goes under another name instead of replacing it: whether that copy was read or
    /// is only held by name.
    #[test]
    fn a_damaged_log_kept_in_an_earlier_page_load_is_not_replaced() {
        use lightcraft_engine::catalog::Journal;

        let page_load = |disk: &mut BTreeMap<String, Vec<u8>>, reads_left: usize| {
            let files = Files::default();
            start_up(&files, disk, reads_left, usize::MAX).unwrap();
            let (_, _, report) = Journal::open(Box::new(files.store())).unwrap();
            flush(&files, disk);
            report.damaged
        };
        let disk = recovery_fixture();
        let clean = &disk["catalog.log"];

        for reads_left in [usize::MAX, 0] {
            let mut disk = disk.clone();
            let first = damage_log(clean, "x");
            disk.insert("catalog.log".to_string(), first.clone());
            let name1 = page_load(&mut disk, reads_left).expect("damage reported");
            assert_eq!(disk.get(&name1), Some(&first));

            // another page load, the log damaged again at the same change
            let second = damage_log(clean, "y");
            disk.insert("catalog.log".to_string(), second.clone());
            let name2 = page_load(&mut disk, reads_left).expect("damage reported again");
            assert_eq!(name2, format!("{name1}-2"), "(copies read: {reads_left})");
            assert_eq!(disk.get(&name1), Some(&first), "the first copy is untouched");
            assert_eq!(disk.get(&name2), Some(&second));
        }
    }

    /// A copy kept by an open whose snapshot then failed is read at the next start-up (the size
    /// limit is checked against the bytes, as the IndexedDB backend does), so the retried open
    /// reuses it instead of keeping the same log again under the next name. A copy over the byte
    /// limit is only held, and the retry then needs another name.
    #[test]
    fn a_retried_open_reuses_the_copy_it_kept() {
        use lightcraft_engine::catalog::Journal;

        let fixture = recovery_fixture();
        let bad = damage_log(&fixture["catalog.log"], "x");
        let mut disk = fixture.clone();
        disk.insert("catalog.log".into(), bad.clone());
        let files = Files::default();
        start_up(&files, &disk, usize::MAX, usize::MAX).unwrap();
        let (_, _, report) = Journal::open(Box::new(files.store())).unwrap();
        let name = report.damaged.expect("damage reported");
        flush(&files, &mut disk);
        assert_eq!(disk.get(&name), Some(&bad));

        for (bytes_left, reused) in [(bad.len(), true), (bad.len() - 1, false)] {
            // the copy landed, but the snapshot and log reset did not
            let mut disk = disk.clone();
            disk.insert("catalog.snap".into(), fixture["catalog.snap"].clone());
            disk.insert("catalog.log".into(), bad.clone());
            let files = Files::default();
            start_up(&files, &disk, usize::MAX, bytes_left).unwrap();
            let (_, _, report) = Journal::open(Box::new(files.store())).unwrap();
            flush(&files, &mut disk);
            let again = report.damaged.expect("damage reported again");
            if reused {
                assert_eq!(again, name);
                assert!(!disk.contains_key(&format!("{name}-2")), "no second copy of the same bytes");
            } else {
                assert_eq!(again, format!("{name}-2"));
            }
            assert_eq!(disk.get(&name), Some(&bad), "the first copy is untouched");
        }
    }

    #[test]
    fn a_late_recovery_copy_collision_leaves_the_catalog_unchanged_on_retry() {
        use lightcraft_engine::catalog::Journal;

        let mut disk = recovery_fixture();
        let bad = damage_log(&disk["catalog.log"], "x");
        disk.insert("catalog.log".into(), bad.clone());
        let files = Files::for_browser_storage(true);
        start_up(&files, &disk, usize::MAX, usize::MAX).unwrap();
        let (_, _, report) = Journal::open(Box::new(files.store())).unwrap();
        let copy = report.damaged.unwrap();
        disk.insert(copy.clone(), b"another recovery copy".to_vec());
        let before = disk.clone();
        for _ in 0..2 {
            let e = block_on(files.flush_pending(async |op| apply_to_disk(op, &mut disk))).unwrap_err();
            assert!(e.contains("already exists"), "{e}");
            assert_eq!(disk, before, "the copy, snapshot and log all stay in place");
        }

        disk.remove(&copy);
        let mut names = Vec::new();
        block_on(files.flush_pending(async |op| {
            names.push(op.name().to_string());
            apply_to_disk(op, &mut disk)
        }))
        .unwrap();
        assert_eq!(names, [copy.as_str(), "catalog.snap", "catalog.log"]);
        assert_eq!(disk[&copy], bad);
        assert!(disk["catalog.log"].is_empty());
    }

    #[test]
    fn opfs_retries_an_unchanged_empty_destination_and_recognizes_a_committed_copy() {
        let data = b"damaged journal";
        let original = 1.0;
        let mut empty_modified = Some(original);
        let changed = 2.0;
        let size = data.len() as f64;
        let skip_read = async || Err("unexpected read".to_string());
        assert_eq!(block_on(opfs_create_retry(&mut empty_modified, original, 0.0, data, skip_read)).unwrap(), OpfsCreateRetry::Write);
        assert_eq!(block_on(opfs_create_retry(&mut empty_modified, changed, 0.0, data, skip_read)).unwrap(), OpfsCreateRetry::Collision);
        assert_eq!(block_on(opfs_create_retry(&mut empty_modified, changed, size + 1.0, data, skip_read)).unwrap(), OpfsCreateRetry::Collision);
        assert_eq!(
            block_on(opfs_create_retry(&mut empty_modified, changed, size, data, async || Ok(data.to_vec()))).unwrap(),
            OpfsCreateRetry::Committed
        );
        assert_eq!(
            block_on(opfs_create_retry(&mut empty_modified, changed, size, data, async || Ok(vec![0; data.len()]))).unwrap(),
            OpfsCreateRetry::Collision
        );
    }

    #[test]
    fn opfs_retry_after_missing_metadata_records_the_empty_timestamp() {
        let data = b"damaged journal";
        let mut empty_modified = None;
        let skip_read = async || Err("unexpected read".to_string());

        assert_eq!(block_on(opfs_create_retry(&mut empty_modified, 2.0, 0.0, data, skip_read)).unwrap(), OpfsCreateRetry::Write);
        assert_eq!(block_on(opfs_create_retry(&mut empty_modified, 3.0, 0.0, data, skip_read)).unwrap(), OpfsCreateRetry::Collision);
        assert_eq!(block_on(opfs_create_retry(&mut None, 1.0, data.len() as f64, data, skip_read)).unwrap(), OpfsCreateRetry::Collision);
    }

    #[test]
    fn opening_without_the_tab_lock_allows_a_healthy_library_but_refuses_recovery() {
        use lightcraft_engine::catalog::{Journal, Op};

        let mut disk = recovery_fixture();
        let files = Files::for_browser_storage(false);
        start_up(&files, &disk, usize::MAX, usize::MAX).unwrap();
        let (mut j, _, report) = Journal::open(Box::new(files.store())).unwrap();
        assert!(report.damaged.is_none());
        j.append(&[Op::Batch { ops: vec![] }]).unwrap();
        flush(&files, &mut disk);

        let bad = damage_log(&disk["catalog.log"], "x");
        disk.insert("catalog.log".into(), bad.clone());
        let locked = Files::for_browser_storage(true);
        start_up(&locked, &disk, usize::MAX, usize::MAX).unwrap();
        let (_, _, report) = Journal::open(Box::new(locked.store())).unwrap();
        let copy = report.damaged.unwrap();
        for already_kept in [false, true] {
            if already_kept {
                disk.insert(copy.clone(), bad.clone());
            }
            let files = Files::for_browser_storage(false);
            start_up(&files, &disk, usize::MAX, usize::MAX).unwrap();
            let Err(e) = Journal::open(Box::new(files.store())) else {
                panic!("damaged recovery opened without the tab lock");
            };
            assert!(e.to_string().contains("library lock"), "{e}");
            assert!(!files.is_dirty());
        }
    }

    #[test]
    fn only_not_found_errors_mean_absent() {
        assert!(is_not_found(Some("NotFoundError")));
        for name in [Some("SecurityError"), Some("TypeMismatchError"), Some("NotReadableError"), Some("InvalidStateError"), None] {
            assert!(!is_not_found(name), "{name:?}");
        }
    }

    #[test]
    fn library_survives_reload_through_flushes() {
        let mut disk = BTreeMap::new();
        let open = |disk: &BTreeMap<String, Vec<u8>>| {
            let files = Files::default();
            for (k, v) in disk {
                files.preload(k, v.clone());
            }
            let mut s = Session::new();
            let stores = LibraryStores { dir: "browser".into(), catalog: Box::new(files.store()), files: Box::new(files.store()), on_disk: false };
            s.open_library_in(stores, true).unwrap();
            (s, files)
        };
        let (mut s, files) = open(&disk);
        assert!(!s.catalog.is_empty(), "seeded with the demo photos");
        flush(&files, &mut disk);
        let id = s.selection.active.unwrap();
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.25})).unwrap();
        s.execute("photo.rate", &json!({"rating": 4})).unwrap();
        s.save_view();
        flush(&files, &mut disk);
        let (s2, _) = open(&disk);
        let p = s2.catalog.photo(id).unwrap();
        assert_eq!(p.rating, 4);
        assert_eq!(p.develop.light.exposure, 1.25);
        assert_eq!(s2.catalog.len(), s.catalog.len(), "not seeded twice");
        assert_eq!(s2.selection.active, s.selection.active);
    }
}
