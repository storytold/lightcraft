//! Removes what an import wrote when it will never reach the catalog.
//!
//! Finding out that a file is still the import's own means reading it and its original in full, so a worker does that
//! and resolves the paths of the catalog and of the library's folder. It doesn't read a file another prepared import
//! references: that one waits. The session's thread takes the answers in, a short while per frame: it checks each file
//! against the claims of other imports and the catalog as they are at that moment, and only then removes it.

#[cfg(test)]
use super::claims::hooks;
use super::claims::{ImportClaims, ImportLibrary};
use super::{HashMap, Path, PathBuf, Photo, Session, Source};
use crate::import_move::{FileId, Spare, Written, compare_key, compare_key_in, find_spare};
use lightcraft_catalog::Aspects;
use std::collections::{HashSet, VecDeque};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long one poll may take files off the disk.
const POLL_TIME: Duration = Duration::from_millis(8);

/// How long a library's folder that couldn't be resolved is left before it is asked for again, and how long after a
/// thread didn't start the next poll is asked for.
const ASK_AGAIN: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 5 });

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

/// The catalog's files, by the keys they compare by.
#[derive(Debug, Default)]
struct CatalogPaths {
    keys: HashSet<PathBuf>,
}

impl CatalogPaths {
    /// Add the files `paths` lead to now, and return where their folders do. Where a folder led at an earlier call says
    /// nothing: a link can be made to lead elsewhere before the catalog changes.
    fn add(&mut self, paths: &[String]) -> HashMap<PathBuf, PathBuf> {
        let mut parents = HashMap::new();
        // (virtual copies share a file)
        let files: HashSet<&String> = paths.iter().collect();
        self.keys.extend(files.into_iter().map(|p| compare_key_in(Path::new(p), &mut parents)));
        parents
    }
}

#[derive(Debug)]
enum Answer {
    /// Sent once, before any file.
    Catalog(CatalogPaths),
    /// The next file, in the order they were given. Without a `spare` it stays.
    File { key: PathBuf, spare: Option<Spare> },
    /// The next file was not read, as another prepared import references it: it waits.
    Claimed { key: PathBuf },
}

#[derive(Debug)]
struct Worker {
    /// The files it has not answered for yet.
    files: VecDeque<Waiting>,
    /// A file it found to be a spare copy, not settled yet.
    held: Option<(Waiting, PathBuf, Spare)>,
    catalog: CatalogPaths,
    /// The catalog ([`catalog_state`]) `catalog` was read from.
    read_at: (u64, u64),
    /// `catalog`, while a thread adds the photos that joined or lead to another file.
    adding: Option<Receiver<CatalogPaths>>,
    answers: Receiver<Answer>,
    thread: JoinHandle<()>,
}

impl Worker {
    /// Whether `catalog` has every file of the session's catalog. If photos joined or were given another file, a thread
    /// goes on to add theirs, also where the path is one it had: it can lead to another file by now.
    fn knows_the_catalog(&mut self, s: &Session, threads: &Threads) -> bool {
        let now = catalog_state(s);
        let then = std::mem::replace(&mut self.read_at, now);
        if then == now {
            return true;
        }
        let files = Aspects::FILE.with(Aspects::PRESENCE);
        let joined: Vec<String> = match s.catalog.photos_changed_since(then.1, files).filter(|_| then.0 == now.0) {
            Some(ids) => ids.iter().filter_map(|id| file_of(s.catalog.photo(*id)?)).map(str::to_string).collect(),
            None => catalog_files(s).map(str::to_string).collect(),
        };
        if joined.is_empty() {
            return true;
        }
        let mut catalog = std::mem::take(&mut self.catalog);
        let (tx, rx) = sync_channel(1);
        self.adding = Some(rx);
        let started = threads.start(move || {
            catalog.add(&joined);
            let _ = tx.send(catalog);
        });
        if let Err(e) = started {
            // (nothing is sent: the files wait for the next worker)
            log::warn!("import: the clean-up could not go on: {e}");
        }
        false
    }
}

/// The library that is open, by the session's generation of it.
#[derive(Debug)]
struct OpenLibrary {
    generation: u64,
    is: Identity,
}

#[derive(Debug)]
enum Identity {
    /// A thread resolves its folder.
    Asked(Receiver<ImportLibrary>),
    /// `unresolved`: when its folder was found not to resolve. It goes by the path as given until it does.
    Known { library: ImportLibrary, unresolved: Option<Instant> },
}

/// Starts the clean-up's threads.
#[derive(Clone, Debug, Default)]
struct Threads {
    /// While a test holds this, they wait before they do anything, as on a disk that doesn't answer.
    #[cfg(test)]
    stalled: std::sync::Arc<std::sync::Mutex<()>>,
    /// While a test sets this, none starts.
    #[cfg(test)]
    refused: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Threads {
    /// Spawn an import-cleanup worker thread under the calling thread's active automation roots.
    fn start(&self, work: impl FnOnce() + Send + 'static) -> std::io::Result<JoinHandle<()>> {
        let roots = crate::file_access::handoff();
        let work = move || roots.run(work);
        #[cfg(test)]
        let work = {
            let stalled = self.stalled.clone();
            move || {
                drop(stalled.lock());
                work();
            }
        };
        #[cfg(test)]
        if self.refused.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(std::io::Error::other("no thread for the test"));
        }
        std::thread::Builder::new().name("import-cleanup".into()).spawn(work)
    }
}

#[derive(Debug, Default)]
pub(crate) struct ImportLeftovers {
    waiting: Vec<Waiting>,
    /// Asked for once there are files to go by it.
    library: Option<OpenLibrary>,
    worker: Option<Worker>,
    /// Workers told to stop, which may still have a file of `folders` open.
    stopped: Vec<JoinHandle<()>>,
    /// Staging folders to remove once the files made from them were looked at.
    folders: Vec<PathBuf>,
    removing: Option<JoinHandle<()>>,
    /// When a thread the files need did not start: nothing under way asks for the poll that tries again.
    not_started: Option<Instant>,
    threads: Threads,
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
        self.worker.is_some() || self.removing.is_some() || !self.folders.is_empty() || self.asks_for_the_library()
    }

    fn asks_for_the_library(&self) -> bool {
        self.library.as_ref().is_some_and(|l| matches!(l.is, Identity::Asked(_)))
    }

    /// How long until files that wait are to be polled again: when a thread they need did not start, or the open
    /// library's folder, which they wait to know, didn't resolve. `None`: there is no such reason.
    pub(crate) fn asks_again_in(&self) -> Option<Duration> {
        if self.waiting.is_empty() {
            return None;
        }
        let away = match &self.library {
            Some(OpenLibrary { is: Identity::Known { unresolved, .. }, .. }) => *unresolved,
            _ => None,
        };
        self.not_started.or(away).map(|since| ASK_AGAIN.saturating_sub(since.elapsed()))
    }

    /// The library that is open, once a thread looked its folder up. `None`: not yet.
    fn open_library(&mut self, s: &Session) -> Option<ImportLibrary> {
        let generation = s.library_generation();
        let ask = |l: &OpenLibrary| {
            l.generation != generation || matches!(l.is, Identity::Known { unresolved: Some(since), .. } if since.elapsed() >= ASK_AGAIN)
        };
        if self.library.as_ref().is_none_or(ask) {
            let library = ImportLibrary::unresolved(s);
            let (tx, rx) = sync_channel(1);
            let work = move || {
                let _ = tx.send(library.resolve());
            };
            match self.threads.start(work) {
                Ok(_) => self.library = Some(OpenLibrary { generation, is: Identity::Asked(rx) }),
                Err(e) => {
                    log::warn!("import: the clean-up could not start: {e}");
                    self.library = None;
                    self.not_started = Some(Instant::now());
                }
            }
        }
        let open = self.library.as_mut()?;
        if let Identity::Asked(answer) = &open.is {
            match answer.try_recv() {
                Ok(library) => open.is = Identity::Known { unresolved: library.is_away().then(Instant::now), library },
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    self.library = None;
                    return None;
                }
            }
        }
        if let Identity::Known { library, .. } = &open.is { Some(library.clone()) } else { None }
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
        if self.worker.is_none() && self.removing.is_none() && !self.asks_for_the_library() && !self.folders.is_empty() {
            self.remove_folders();
        }
    }

    /// Start a worker on the files that can go now.
    fn start(&mut self, s: &Session) {
        self.not_started = None;
        if self.waiting.is_empty() {
            return;
        }
        let Some(library) = self.open_library(s) else { return };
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
        let checks: Vec<(Leftover, Option<u64>)> = files.iter().map(|w| (w.file.clone(), w.owner)).collect();
        let claims = s.import_claims.clone();
        let (tx, answers) = sync_channel(AHEAD);
        match self.threads.start(move || check_all(&paths, &checks, &claims, &tx)) {
            Ok(thread) => {
                let (files, catalog) = (files.into(), CatalogPaths::default());
                self.worker = Some(Worker { files, held: None, catalog, read_at, adding: None, answers, thread });
            }
            Err(e) => {
                log::warn!("import: the clean-up could not start: {e}");
                self.waiting.extend(files);
                self.not_started = Some(Instant::now());
            }
        }
    }

    /// Remove the files the worker has checked, for [`POLL_TIME`] at most.
    fn take_answers(&mut self, s: &Session) {
        let Some(mut worker) = self.worker.take() else { return };
        // (the files of a library that isn't open can't be checked against its catalog: they wait for it)
        if worker.read_at.0 != s.library_generation() {
            return self.stop(worker);
        }
        let started = Instant::now();
        while started.elapsed() < POLL_TIME {
            if let Some(adding) = &worker.adding {
                match adding.try_recv() {
                    Ok(catalog) => (worker.catalog, worker.adding) = (catalog, None),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return self.stop(worker),
                }
            }
            if let Some((file, key, spare)) = worker.held.take() {
                // (photos can have joined since the worker started)
                if worker.knows_the_catalog(s, &self.threads) {
                    self.waiting.extend(settle(s, file, key, &spare, &worker.catalog));
                } else {
                    worker.held = Some((file, key, spare));
                }
                continue;
            }
            match worker.answers.try_recv() {
                Ok(Answer::Catalog(catalog)) => worker.catalog = catalog,
                Ok(Answer::File { key, spare }) => {
                    let Some(file) = worker.files.pop_front() else { break };
                    worker.held = spare.map(|spare| (file, key, spare));
                }
                Ok(Answer::Claimed { key }) => {
                    let Some(file) = worker.files.pop_front() else { break };
                    self.waiting.push(Waiting { key: Some(key), ..file });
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
        self.waiting.extend(worker.held.map(|(file, ..)| file).into_iter().chain(worker.files));
        // (without a receiver it ends at its next answer)
        drop(worker.answers);
        // (one that has ended has no file open: nothing is left to wait for)
        self.stopped.retain(|thread| !thread.is_finished());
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
        match self.threads.start(remove) {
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

/// The worker: resolve the catalog's `paths`, then read each file the catalog doesn't have and no other prepared import
/// references. `files` come with the claim of the import that wrote them. It ends when nobody listens.
fn check_all(paths: &[String], files: &[(Leftover, Option<u64>)], claims: &ImportClaims, answers: &SyncSender<Answer>) {
    let mut catalog = CatalogPaths::default();
    let mut parents = catalog.add(paths);
    // (these needn't be read: the key of each file the catalog has)
    let cataloged: Vec<Option<PathBuf>> =
        files.iter().map(|(f, _)| Some(compare_key_in(f.path(), &mut parents)).filter(|key| catalog.keys.contains(key))).collect();
    if answers.send(Answer::Catalog(catalog)).is_err() {
        return;
    }
    for ((file, owner), cataloged) in files.iter().zip(cataloged) {
        // (resolved when it is the file's turn: reading the others takes long enough for a link to lead elsewhere)
        let key = compare_key(file.path());
        // (if it leads elsewhere by now, what was found above says nothing about it: the session asks the catalog)
        let answer = if cataloged.as_ref() == Some(&key) {
            Answer::File { key, spare: None }
        } else if claims.lock().by_another(&key, *owner) {
            Answer::Claimed { key }
        } else {
            Answer::File { key, spare: file.check() }
        };
        if answers.send(answer).is_err() {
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
    use crate::import::claims::ImportClaim;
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

    fn until_the_worker_starts(s: &mut Session) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while s.import_leftovers.worker.is_none() {
            assert!(Instant::now() < deadline);
            s.poll_import_cleanup();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// An import is set up on the window's thread, which must not wait for the library's disk. The thread that prepares
    /// the files looks the folder up, so its leftovers are known when the library is opened by another path.
    #[test]
    fn setting_an_import_up_does_not_ask_the_librarys_disk() {
        let base = std::env::temp_dir().join(format!("lc-import-leftovers-setup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let mut s = Session::new().with_fs();
        s.open_library(base.join("lib"), false).unwrap();
        for mode in [ImportMode::Add, ImportMode::Copy] {
            let before = crate::import_move::RESOLVED.with(Cell::get);
            let mut job = ImportJob::new(&mut s, ImportOptions { mode, ..Default::default() }).unwrap();
            assert_eq!(crate::import_move::RESOLVED.with(Cell::get), before, "{mode:?}");
            let batch = job.prepare_files(Vec::new(), &AtomicBool::new(false));
            assert!(batch.library.is_some_and(|l| !l.is_away()), "{mode:?}: resolved with the files");
        }
        drop(s);
        let _ = std::fs::remove_dir_all(&base);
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

    /// The disk of the library or of a photo can take long to say where a path leads: the polls don't ask it, neither
    /// for the open library, nor for the catalog's files, nor for a photo that joins it meanwhile.
    #[test]
    fn a_disk_that_does_not_answer_holds_up_no_poll() {
        let (base, mut s, batch, copies) = dropped_import("stalled");
        batch.discard_uncommitted(&mut s);
        s.import_leftovers.remove_folder(base.join("staging"));
        drop(batch);
        let asked = || crate::import_move::RESOLVED.with(Cell::get);
        let poll = |s: &mut Session| {
            let before = asked();
            s.poll_import_cleanup();
            assert_eq!(asked(), before, "a poll resolved a path");
            std::thread::sleep(Duration::from_millis(2));
        };
        let stalled = s.import_leftovers.threads.stalled.clone();
        let held = stalled.lock().unwrap();
        for _ in 0..10 {
            poll(&mut s);
            assert!(s.import_leftovers.busy());
        }
        assert!(copies.iter().all(|c| c.is_file()) && base.join("staging").exists(), "nothing goes before it is known whose it is");
        drop(held);
        let deadline = Instant::now() + Duration::from_secs(60);
        while s.import_leftovers.worker.is_none() {
            assert!(Instant::now() < deadline);
            poll(&mut s);
        }
        s.execute("library.import", &serde_json::json!({"paths": [copies[1].to_string_lossy()], "mode": "add"})).unwrap();
        while s.import_leftovers.busy() {
            assert!(Instant::now() < deadline);
            poll(&mut s);
        }
        assert_eq!(copies.iter().map(|c| c.is_file()).collect::<Vec<_>>(), [false, true, false], "only the catalog's file stays");
        assert!(!base.join("staging").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// While the files are read, a link in the path of the catalog's photos is made to lead to the copies' folder, and a
    /// photo is relinked to a copy through it: that copy is the photo's file now.
    #[test]
    fn a_photo_relinked_through_a_link_that_leads_elsewhere_now_keeps_its_file() {
        let (base, mut s, batch, copies) = dropped_import("retargeted");
        let (before, link) = (base.join("before"), base.join("link"));
        std::fs::create_dir_all(&before).unwrap();
        for name in ["other.png", "moved.png"] {
            std::fs::copy(&copies[0], before.join(name)).unwrap();
        }
        // (other bytes than the copies': they must not be known by their content)
        for (name, byte) in [("other.png", 1u8), ("moved.png", 2)] {
            use std::io::Write as _;
            std::fs::OpenOptions::new().append(true).open(before.join(name)).unwrap().write_all(&[byte]).unwrap();
        }
        if let Err(e) = link_folder(&before, &link) {
            lightcraft_testkit::skip!(System, "can't make a folder link here: {e}");
        } else {
            let paths = ["other.png", "moved.png"].map(|n| link.join(n).to_string_lossy().into_owned());
            let added = s.execute("library.import", &serde_json::json!({"paths": paths, "mode": "add"})).unwrap();
            let id = added["imported"][1].as_u64().unwrap_or_else(|| panic!("{added}"));
            batch.discard_uncommitted(&mut s);
            drop(batch);
            until_the_worker_starts(&mut s);
            let deadline = Instant::now() + Duration::from_secs(60);
            while s.import_leftovers.worker.as_ref().is_some_and(|w| w.held.is_none() && w.catalog.keys.is_empty()) {
                assert!(Instant::now() < deadline);
                // (only the catalog's answer is taken in: the files are settled below)
                if let Some(w) = &mut s.import_leftovers.worker
                    && let Ok(Answer::Catalog(catalog)) = w.answers.try_recv()
                {
                    w.catalog = catalog;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            unlink_folder(&link).unwrap();
            link_folder(copies[1].parent().unwrap(), &link).unwrap();
            let through = link.join(copies[1].file_name().unwrap());
            s.execute("photo.relink", &serde_json::json!({"id": id, "path": through.to_string_lossy()})).unwrap();
            s.finish_import_cleanup();
            assert_eq!(copies.iter().map(|c| c.is_file()).collect::<Vec<_>>(), [false, true, false], "only the photo's file stays");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_photo_that_joins_the_catalog_while_the_files_are_read_keeps_its_file() {
        let (base, mut s, batch, copies) = dropped_import("joined");
        batch.discard_uncommitted(&mut s);
        drop(batch);
        // the worker starts with the catalog as it is now
        until_the_worker_starts(&mut s);
        let added = s.execute("library.import", &serde_json::json!({"paths": [copies[1].to_string_lossy()], "mode": "add"})).unwrap();
        assert_eq!(added["imported"].as_array().map(Vec::len), Some(1), "{added}");
        s.finish_import_cleanup();
        assert_eq!(copies.iter().map(|c| c.is_file()).collect::<Vec<_>>(), [false, true, false], "only the catalog's file stays");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A library whose disk is away when its folder is looked up isn't known by the unresolved path for good: once the
    /// folder is there, it is looked up again.
    #[test]
    fn a_library_folder_that_was_away_is_looked_up_again() {
        let base = std::env::temp_dir().join(format!("lc-import-leftovers-away-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let away = base.join("away");
        let mut s = Session::new().with_fs();
        s.open_library(base.join("lib"), false).unwrap();
        s.library.as_mut().unwrap().dir = away.clone();
        let mut leftovers = ImportLeftovers::default();
        let mut resolves = |s: &Session| {
            let deadline = Instant::now() + Duration::from_secs(60);
            while leftovers.open_library(s).is_none() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(2));
            }
            matches!(leftovers.library.as_ref().unwrap().is, Identity::Known { unresolved: None, .. })
        };
        assert!(!resolves(&s), "it isn't there");
        std::fs::create_dir_all(&away).unwrap();
        assert!(resolves(&s), "it is there now");
        drop(s);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Files that wait for a library opened by another path, whose disk was away when it was looked up, ask for another
    /// poll themselves: nothing else may happen in the window by then.
    #[test]
    fn files_that_wait_for_a_folder_that_was_away_ask_to_be_polled_again() {
        let (base, mut s, batch, copies) = dropped_import("away-again");
        s.open_library(base.join("other"), false).unwrap();
        s.open_library(base.join("lib"), false).unwrap();
        let link = base.join("link");
        s.library.as_mut().unwrap().dir = link.clone();
        batch.discard_uncommitted(&mut s);
        drop(batch);
        s.finish_import_cleanup();
        assert!(copies.iter().all(|c| c.is_file()), "it isn't known yet that they are this library's");
        assert!(s.import_cleanup_due().is_some());
        if let Err(e) = link_folder(&base.join("lib"), &link) {
            lightcraft_testkit::skip!(System, "can't make a folder link here: {e}");
        } else {
            let deadline = Instant::now() + Duration::from_secs(60);
            while let Some(due) = s.import_cleanup_due() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(due.min(Duration::from_millis(2)));
                s.poll_import_cleanup();
            }
            assert!(copies.iter().all(|c| !c.exists()), "they go once its folder is there");
        }
        drop(s);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Another import has readied one of the copies' paths: that copy isn't read while it has, and goes once it is gone.
    #[test]
    fn a_file_another_import_references_is_not_read_until_that_import_is_gone() {
        let (base, mut s, batch, copies) = dropped_import("claimed");
        let other = ImportClaim::new(s.import_claims.clone());
        other.add(&copies[1]);
        batch.discard_uncommitted(&mut s);
        drop(batch);
        // the worker's part on this thread, to see what it reads
        let files: Vec<_> = s.import_leftovers.waiting.iter().map(|w| (w.file.clone(), w.owner)).collect();
        let read = Rc::new(Cell::new(0));
        let seen = read.clone();
        crate::import_move::COMPARED.set(Some(Box::new(move |_| seen.set(seen.get() + 1))));
        let (tx, _answers) = sync_channel(files.len() + 1);
        check_all(&[], &files, &s.import_claims, &tx);
        crate::import_move::COMPARED.set(None);
        assert_eq!(read.get(), files.len() - 1, "all but the other import's");
        s.finish_import_cleanup();
        assert_eq!(copies.iter().map(|c| c.is_file()).collect::<Vec<_>>(), [false, true, false], "the other import's stays");
        drop(other);
        s.finish_import_cleanup();
        assert!(copies.iter().all(|c| !c.exists()), "it goes once that import is gone");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A copy's path led to a catalog photo's file when the worker first looked, and no longer does at its turn.
    #[test]
    fn a_copy_a_link_led_to_the_catalog_for_a_moment_is_still_read() {
        let base = std::env::temp_dir().join(format!("lc-import-leftovers-moment-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (cataloged, copies, link) = (base.join("cataloged"), base.join("copies"), base.join("link"));
        std::fs::create_dir_all(&cataloged).unwrap();
        std::fs::create_dir_all(&copies).unwrap();
        let original = base.join("original.jpg");
        for path in [original.clone(), cataloged.join("x.jpg"), copies.join("x.jpg"), copies.join("first.jpg")] {
            std::fs::write(path, b"copy").unwrap();
        }
        if let Err(e) = link_folder(&copies, &link) {
            lightcraft_testkit::skip!(System, "can't make a folder link here: {e}");
        } else {
            let files = [copies.join("first.jpg"), link.join("x.jpg")]
                .map(|path| (Leftover::Written(Written::copy_of(&original, &path, None).unwrap()), None));
            unlink_folder(&link).unwrap();
            link_folder(&cataloged, &link).unwrap();
            let paths = vec![cataloged.join("x.jpg").to_string_lossy().into_owned()];
            // (no room: the worker gets to the second file only once the first one's answer is taken)
            let (tx, answers) = sync_channel(0);
            let worker = std::thread::spawn(move || check_all(&paths, &files, &ImportClaims::default(), &tx));
            assert!(matches!(answers.recv(), Ok(Answer::Catalog(_))));
            unlink_folder(&link).unwrap();
            link_folder(&copies, &link).unwrap();
            assert!(matches!(answers.recv(), Ok(Answer::File { spare: Some(_), .. })));
            assert!(matches!(answers.recv(), Ok(Answer::File { spare: Some(_), .. })), "it is not the catalog's file");
            worker.join().unwrap();
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn files_whose_clean_up_could_not_start_ask_to_be_polled_again() {
        let (base, mut s, batch, copies) = dropped_import("no-thread");
        batch.discard_uncommitted(&mut s);
        drop(batch);
        let refused = s.import_leftovers.threads.refused.clone();
        refused.store(true, std::sync::atomic::Ordering::Relaxed);
        s.finish_import_cleanup();
        assert!(copies.iter().all(|c| c.is_file()));
        assert!(s.import_cleanup_due().is_some());
        refused.store(false, std::sync::atomic::Ordering::Relaxed);
        s.finish_import_cleanup();
        assert!(copies.iter().all(|c| !c.exists()));
        assert_eq!(s.import_cleanup_due(), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    fn unlink_folder(at: &Path) -> std::io::Result<()> {
        if cfg!(windows) { std::fs::remove_dir(at) } else { std::fs::remove_file(at) }
    }

    /// A link to the folder `to`, at `at`.
    fn link_folder(to: &Path, at: &Path) -> std::io::Result<()> {
        #[cfg(unix)]
        return std::os::unix::fs::symlink(to, at);
        #[cfg(windows)]
        return std::os::windows::fs::symlink_dir(to, at);
    }

    /// An import began while the library's disk was away. The path the library was opened by leads elsewhere once the
    /// disk is back (a link here, a mapped network drive), and it is the same library all the same.
    #[test]
    fn a_library_that_was_away_when_the_import_began_is_known_once_it_is_back() {
        let base = std::env::temp_dir().join(format!("lc-import-leftovers-back-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("disk")).unwrap();
        let folder = base.join("lib");
        let began = ImportLibrary::at(Some(folder.clone()), 1);
        if let Err(e) = link_folder(&base.join("disk"), &folder) {
            lightcraft_testkit::skip!(System, "can't make a folder link here: {e}");
        } else {
            let back = ImportLibrary::at(Some(folder), 2);
            assert!(began.is_away() && !back.is_away());
            assert!(began.same_as(&back) && back.same_as(&began));
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_library_switch_while_the_files_are_read_leaves_them_until_it_is_open_again() {
        let (base, mut s, batch, copies) = dropped_import("switched");
        batch.discard_uncommitted(&mut s);
        drop(batch);
        until_the_worker_starts(&mut s);
        s.open_library(base.join("other"), false).unwrap();
        s.finish_import_cleanup();
        assert!(copies.iter().all(|c| c.is_file()), "another library's catalog says nothing about them");
        s.open_library(base.join("lib"), false).unwrap();
        s.finish_import_cleanup();
        assert!(copies.iter().all(|c| !c.exists()), "they go once their own library is open");
        let _ = std::fs::remove_dir_all(&base);
    }
}
