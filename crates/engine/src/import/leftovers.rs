//! Removes what an import wrote when it will never reach the catalog.
//!
//! Finding out that a file is still the import's own means reading it and its original in full, so a worker does that
//! and resolves the catalog's paths. The session's thread takes the answers in, a short while per frame: it checks each
//! file against the claims of other imports and the catalog as they are at that moment, and only then removes it.

use super::claims::ImportLibrary;
#[cfg(test)]
use super::claims::hooks;
use super::{HashMap, Path, PathBuf, Photo, Session, Source};
use crate::import_move::{FileId, Spare, Written, compare_key, compare_key_in, find_spare};
use lightcraft_catalog::Aspects;
use std::collections::{HashSet, VecDeque};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long one poll may take files off the disk.
const POLL_TIME: Duration = Duration::from_millis(8);

/// How many answers the worker may be ahead of the session. Each keeps the file's original open.
const AHEAD: usize = 8;

/// A file an import put on disk that no catalog record will point at.
#[derive(Clone, Debug)]
pub(super) enum Leftover {
    /// A Copy's photo or a backup copy.
    Written(Written),
    /// What a Move placed at `dst`. It counts only while it holds the bytes of `src`.
    Placed { src: PathBuf, dst: PathBuf, made: FileId, temporary: bool },
}

impl Leftover {
    fn path(&self) -> &Path {
        match self {
            Leftover::Written(w) => &w.path,
            Leftover::Placed { dst, .. } => dst,
        }
    }

    /// Read the file and its original: `None` when it is not known to be a spare copy, so it stays.
    fn check(&self) -> Option<Spare> {
        match self {
            Leftover::Written(w) => find_spare(w),
            Leftover::Placed { src, dst, made, temporary } => {
                find_spare(&Written::placed(src, dst, made.clone())?.with_temporary_original(*temporary))
            }
        }
    }
}

/// A file to remove once `library` is open and no other prepared import references it.
#[derive(Debug)]
struct Waiting {
    library: ImportLibrary,
    /// The claim of the import that wrote it, which doesn't protect it.
    owner: Option<u64>,
    file: Leftover,
    /// The key the claims know it by, once the worker resolved it.
    key: Option<PathBuf>,
}

/// The catalog's file paths, resolved to compare by.
#[derive(Debug, Default)]
struct CatalogPaths {
    seen: HashSet<String>,
    keys: HashSet<PathBuf>,
    parents: HashMap<PathBuf, PathBuf>,
}

impl CatalogPaths {
    fn add(&mut self, path: &str) {
        if !self.seen.contains(path) {
            self.keys.insert(compare_key_in(Path::new(path), &mut self.parents));
            self.seen.insert(path.to_string());
        }
    }
}

#[derive(Debug)]
enum Answer {
    /// Sent once, before any file.
    Catalog(CatalogPaths),
    /// The next file, in the order they were given. Without a `spare` it stays.
    File { key: PathBuf, spare: Option<Spare> },
}

#[derive(Debug)]
struct Worker {
    library: ImportLibrary,
    /// The files it has not answered for yet.
    files: VecDeque<Waiting>,
    catalog: CatalogPaths,
    /// The catalog ([`catalog_state`]) `catalog` was read from.
    read_at: (u64, u64),
    answers: Receiver<Answer>,
    thread: JoinHandle<()>,
}

#[derive(Debug, Default)]
pub(crate) struct ImportLeftovers {
    waiting: Vec<Waiting>,
    worker: Option<Worker>,
    /// Workers told to stop, which may still have a file of `folders` open.
    stopped: Vec<JoinHandle<()>>,
    /// Staging folders to remove once the files made from them were looked at.
    folders: Vec<PathBuf>,
    removing: Option<JoinHandle<()>>,
}

impl ImportLeftovers {
    /// Remove `files`, which an import that will never be committed wrote into `library`: each only while it is still
    /// the file written, no catalog record points at it, and no live prepared import but `owner` references it.
    pub(super) fn add(&mut self, library: &ImportLibrary, owner: Option<u64>, files: impl Iterator<Item = Leftover>) {
        self.waiting.extend(files.map(|file| Waiting { library: library.clone(), owner, file, key: None }));
    }

    /// Remove the downloads in `folder`, after the files already added.
    pub(crate) fn remove_folder(&mut self, folder: PathBuf) {
        self.folders.push(folder);
    }

    /// Whether work is under way. Files that wait for their library or for another import don't count.
    pub(crate) fn busy(&self) -> bool {
        self.worker.is_some() || self.removing.is_some() || !self.folders.is_empty()
    }

    fn poll(&mut self, s: &Session) {
        self.take_answers(s);
        if self.removing.as_ref().is_some_and(JoinHandle::is_finished) {
            self.removing = None;
        }
        // (not beside the removal of a folder: a copy compared with a download that goes meanwhile would stay for good)
        if self.worker.is_none() && self.removing.is_none() {
            self.start(s);
        }
        if self.worker.is_none() && self.removing.is_none() && !self.folders.is_empty() {
            self.remove_folders();
        }
    }

    /// Start a worker on the files that can go now.
    fn start(&mut self, s: &Session) {
        if self.waiting.is_empty() {
            return;
        }
        let library = ImportLibrary::current(s);
        let claimed = s.import_claims.lock();
        let ready = |w: &Waiting| w.library.same_as(&library) && !w.key.as_ref().is_some_and(|k| claimed.by_another(k, w.owner));
        let (files, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.waiting).into_iter().partition(ready);
        drop(claimed);
        self.waiting = later;
        if files.is_empty() {
            return;
        }
        let read_at = catalog_state(s);
        let paths: Vec<String> = catalog_files(s).map(str::to_string).collect();
        let checks: Vec<Leftover> = files.iter().map(|w| w.file.clone()).collect();
        let (tx, answers) = sync_channel(AHEAD);
        match std::thread::Builder::new().name("import-cleanup".into()).spawn(move || check_all(&paths, &checks, &tx)) {
            Ok(thread) => self.worker = Some(Worker { library, files: files.into(), catalog: CatalogPaths::default(), read_at, answers, thread }),
            Err(e) => {
                log::warn!("import: the clean-up could not start: {e}");
                self.waiting.extend(files);
            }
        }
    }

    /// Remove the files the worker has checked, for [`POLL_TIME`] at most.
    fn take_answers(&mut self, s: &Session) {
        let Some(mut worker) = self.worker.take() else { return };
        // (the files of a library that isn't open can't be checked against its catalog: they wait for it)
        if !worker.library.same_as(&ImportLibrary::current(s)) {
            return self.stop(worker);
        }
        let started = Instant::now();
        while started.elapsed() < POLL_TIME {
            match worker.answers.try_recv() {
                Ok(Answer::Catalog(catalog)) => worker.catalog = catalog,
                Ok(Answer::File { key, spare }) => {
                    let Some(file) = worker.files.pop_front() else { break };
                    let Some(spare) = spare else { continue };
                    // (photos can have joined since the worker started)
                    let now = catalog_state(s);
                    let then = std::mem::replace(&mut worker.read_at, now);
                    if then != now {
                        match s.catalog.photos_changed_since(then.1, Aspects::ALL).filter(|_| then.0 == now.0) {
                            Some(ids) => ids.iter().filter_map(|id| file_of(s.catalog.photo(*id)?)).for_each(|p| worker.catalog.add(p)),
                            None => catalog_files(s).for_each(|p| worker.catalog.add(p)),
                        }
                    }
                    self.waiting.extend(settle(s, file, key, &spare, &worker.catalog));
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // done, unless the worker died on a file: that one stays on disk, and the others are tried again
                    if let Some(file) = worker.files.pop_front() {
                        log::warn!("import: {} could not be checked: left in place", file.file.path().display());
                    }
                    return self.stop(worker);
                }
            }
        }
        self.worker = Some(worker);
    }

    /// Let `worker` go; the files it didn't answer for wait for the next one.
    fn stop(&mut self, worker: Worker) {
        self.waiting.extend(worker.files);
        // (without a receiver it ends at its next answer)
        drop(worker.answers);
        self.stopped.push(worker.thread);
    }

    fn remove_folders(&mut self) {
        let (folders, stopped) = (std::mem::take(&mut self.folders), std::mem::take(&mut self.stopped));
        let again = folders.clone();
        let remove = move || {
            for worker in stopped {
                let _ = worker.join();
            }
            remove_all(&folders);
        };
        match std::thread::Builder::new().name("import-cleanup".into()).spawn(remove) {
            Ok(thread) => self.removing = Some(thread),
            Err(_) => remove_all(&again),
        }
    }
}

impl Session {
    /// Go on removing what dropped imports left. Cheap when there is nothing to do.
    pub(crate) fn poll_import_cleanup(&mut self) {
        let mut leftovers = std::mem::take(&mut self.import_leftovers);
        leftovers.poll(self);
        self.import_leftovers = leftovers;
    }

    /// Remove everything dropped imports left that can go now, and wait for it.
    pub(crate) fn finish_import_cleanup(&mut self) {
        loop {
            self.poll_import_cleanup();
            if !self.import_leftovers.busy() {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Which catalog the session has, and which of its changes: another value may mean other files.
fn catalog_state(s: &Session) -> (u64, u64) {
    (s.library_generation(), s.catalog.revision)
}

fn catalog_files(s: &Session) -> impl Iterator<Item = &str> {
    #[cfg(test)]
    hooks::CATALOG_PATH_SCANS.with(|n| n.set(n.get() + 1));
    s.catalog.photos().filter_map(|p| file_of(p))
}

fn file_of(photo: &Photo) -> Option<&str> {
    if let Source::File { path } = &photo.source { Some(path) } else { None }
}

/// The worker: resolve the catalog's `paths`, then read each file the catalog doesn't have. It ends when nobody listens.
fn check_all(paths: &[String], files: &[Leftover], answers: &SyncSender<Answer>) {
    let mut catalog = CatalogPaths::default();
    paths.iter().for_each(|p| catalog.add(p));
    // (these needn't be read)
    let cataloged: Vec<bool> = files
        .iter()
        .map(|f| {
            let key = compare_key_in(f.path(), &mut catalog.parents);
            catalog.keys.contains(&key)
        })
        .collect();
    if answers.send(Answer::Catalog(catalog)).is_err() {
        return;
    }
    for (file, cataloged) in files.iter().zip(cataloged) {
        // (resolved when it is the file's turn: reading the others takes long enough for a link to lead elsewhere)
        let key = compare_key(file.path());
        let spare = if cataloged { None } else { file.check() };
        if answers.send(Answer::File { key, spare }).is_err() {
            return;
        }
    }
}

/// Remove a checked file unless the catalog has it. It is given back to wait when another prepared import references it.
/// The claim check, the catalog check and the removal are one step under the claims lock: a preparation cannot register
/// its claim in between and be left pointing at a file this cleanup just removed.
fn settle(s: &Session, file: Waiting, key: PathBuf, spare: &Spare, catalog: &CatalogPaths) -> Option<Waiting> {
    #[cfg(test)]
    hooks::run(&hooks::CLEANUP_PAUSE, file.file.path());
    let claimed = s.import_claims.lock();
    if claimed.by_another(&key, file.owner) {
        return Some(Waiting { key: Some(key), ..file });
    }
    if !catalog.keys.contains(&key) {
        #[cfg(test)]
        hooks::run(&hooks::BEFORE_UNLINK, file.file.path());
        spare.remove();
    }
    None
}

fn remove_all(folders: &[PathBuf]) {
    for folder in folders {
        let _ = std::fs::remove_dir_all(folder);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{ImportJob, ImportMode, ImportOptions, Prepared};
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::atomic::AtomicBool;

    /// A session with a new library, and an import of three downloads that was readied and then dropped.
    fn dropped_import(tag: &str) -> (PathBuf, Session, Prepared, Vec<PathBuf>) {
        let base = std::env::temp_dir().join(format!("lc-import-leftovers-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("staging")).unwrap();
        for i in 0..3u8 {
            let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[i * 40, 90, 10, 255]; 64] };
            let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default());
            std::fs::write(base.join("staging").join(format!("{i}.png")), png.unwrap()).unwrap();
        }
        let mut s = Session::new().with_fs();
        s.open_library(base.join("lib"), false).unwrap();
        let opts = ImportOptions { mode: ImportMode::Copy, temporary_sources: true, ..Default::default() };
        let mut job = ImportJob::new(&mut s, opts).unwrap();
        let batch = job.prepare(&[base.join("staging").to_string_lossy().into_owned()], &AtomicBool::new(false));
        let copies: Vec<PathBuf> = batch.readied_copies().map(Path::to_path_buf).collect();
        assert_eq!(copies.len(), 3);
        assert!(copies.iter().all(|c| c.is_file()));
        (base, s, batch, copies)
    }

    #[test]
    fn a_dropped_imports_files_are_not_read_on_the_sessions_thread() {
        let (base, mut s, batch, copies) = dropped_import("thread");
        let read_here = Rc::new(Cell::new(false));
        let seen = read_here.clone();
        crate::import_move::COMPARED.set(Some(Box::new(move |_| seen.set(true))));
        batch.discard_uncommitted(&mut s);
        s.import_leftovers.remove_folder(base.join("staging"));
        drop(batch);
        s.finish_import_cleanup();
        crate::import_move::COMPARED.set(None);
        assert!(copies.iter().all(|c| !c.exists()), "the copies are removed");
        assert!(!base.join("staging").exists(), "and so are the downloads");
        assert!(!read_here.get(), "reading them would hold up the window");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_photo_that_joins_the_catalog_while_the_files_are_read_keeps_its_file() {
        let (base, mut s, batch, copies) = dropped_import("joined");
        batch.discard_uncommitted(&mut s);
        drop(batch);
        // the worker starts with the catalog as it is now
        s.poll_import_cleanup();
        assert!(s.import_leftovers.busy());
        let added = s.execute("library.import", &serde_json::json!({"paths": [copies[1].to_string_lossy()], "mode": "add"})).unwrap();
        assert_eq!(added["imported"].as_array().map(Vec::len), Some(1), "{added}");
        s.finish_import_cleanup();
        assert_eq!(copies.iter().map(|c| c.is_file()).collect::<Vec<_>>(), [false, true, false], "only the catalog's file stays");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_library_switch_while_the_files_are_read_leaves_them_until_it_is_open_again() {
        let (base, mut s, batch, copies) = dropped_import("switched");
        batch.discard_uncommitted(&mut s);
        drop(batch);
        s.poll_import_cleanup();
        assert!(s.import_leftovers.busy());
        s.open_library(base.join("other"), false).unwrap();
        s.finish_import_cleanup();
        assert!(copies.iter().all(|c| c.is_file()), "another library's catalog says nothing about them");
        s.open_library(base.join("lib"), false).unwrap();
        s.finish_import_cleanup();
        assert!(copies.iter().all(|c| !c.exists()), "they go once their own library is open");
        let _ = std::fs::remove_dir_all(&base);
    }
}
