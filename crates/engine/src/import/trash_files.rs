//! The files of the photos in Recently Deleted, for a Move that imports as new: it must not take one away, as Undo can
//! bring its photo back. A photo may have reached its file through a link of another name, so the disk is asked. That
//! happens on the thread that prepares the files. The commit, for which the window waits, has it checked again on another
//! thread and doesn't wait long: a deleted photo's drive may have stopped answering. While it can't be told whether a
//! file belongs to a deleted photo, the file stays.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use web_time::Instant;

use super::{HashMap, Path, PathBuf, PhotoId};

/// How long a commit waits for the deleted photos' links and folders to be looked at again, on another thread.
const ANSWER_WITHIN: Duration = Duration::from_secs(2);

/// Looked up once per import and kept for all of its batches: a photo that one of them replaced is no longer in the
/// library for the next.
#[derive(Debug, Default)]
pub(super) struct TrashFiles {
    /// The paths of the photos that were in Recently Deleted when the import began.
    paths: Arc<HashSet<String>>,
    /// The photos this import has added since: files of their own, not links.
    added: Mutex<HashSet<PhotoId>>,
    /// The paths of the photos its batches have replaced so far.
    replaced: Mutex<HashSet<String>>,
    found: Found,
    /// They did not answer in time at a commit, so they are not asked again.
    silent: AtomicBool,
    /// A test's drive that doesn't answer at the next commit, and how long that waits.
    #[cfg(test)]
    stall: Mutex<Option<(Duration, mpsc::Receiver<()>)>>,
}

#[derive(Debug, Default)]
struct Found {
    /// The files, by [`key`], each with the path that led to it.
    by_file: HashMap<String, Vec<(PathBuf, String)>>,
    /// Why any other file may belong to one of the photos too.
    unchecked: Option<String>,
    /// The links that lead to the photos' files, and where each led: a photo's own path, or its folder's when that goes
    /// through one.
    links: Arc<Vec<(PathBuf, Option<PathBuf>)>>,
}

/// What a batch's commit needs to know of them.
#[derive(Debug)]
pub(super) struct TrashCheck {
    pub(super) files: Arc<TrashFiles>,
    /// The batch's moved files that belong to deleted photos, with the paths of those.
    pub(super) at: HashMap<String, Vec<String>>,
}

impl TrashFiles {
    pub(super) fn find(paths: HashSet<String>, cancel: &AtomicBool) -> Self {
        Self::find_with(paths, cancel, super::STALL_AFTER, look_up)
    }

    /// `look_up` runs on a thread of its own, left behind when it makes no progress for `stall`: a call to a drive that
    /// doesn't answer can't be interrupted.
    fn find_with(
        paths: HashSet<String>,
        cancel: &AtomicBool,
        stall: Duration,
        look_up: impl FnOnce(&HashSet<String>, &dyn Fn() -> bool) -> Found + Send + 'static,
    ) -> Self {
        let paths = Arc::new(paths);
        if paths.is_empty() {
            return Self { paths, ..Default::default() };
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let (asked, stopped) = (paths.clone(), stop.clone());
        let thread = std::thread::Builder::new().name("import-trash".into()).spawn(move || {
            let step = || {
                let _ = tx.send(None);
                stopped.load(Relaxed)
            };
            let found = look_up(&asked, &step);
            let _ = tx.send(Some(found));
        });
        let mut found = None;
        let mut heard = Instant::now();
        while thread.is_ok() && !cancel.load(Relaxed) && heard.elapsed() < stall {
            match rx.recv_timeout(Duration::from_millis(100).min(stall)) {
                Ok(None) => heard = Instant::now(),
                Ok(all) => {
                    found = all;
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        stop.store(true, Relaxed);
        let found = found.unwrap_or_else(|| {
            log::warn!("import: the files of the photos in Recently Deleted could not be looked up");
            Found {
                unchecked: Some("a drive with files of deleted photos does not answer, and one of them may use this file".into()),
                ..Default::default()
            }
        });
        Self { paths, found, ..Default::default() }
    }

    /// The paths of the deleted photos whose file is `source`; `None` when it belongs to none. Empty when it may belong to
    /// one, which could not be told.
    pub(super) fn of(&self, source: &str) -> Option<Vec<String>> {
        self.found.of(source)
    }

    /// A batch of this import added these.
    pub(super) fn add(&self, photos: impl IntoIterator<Item = PhotoId>) {
        self.added.lock().unwrap_or_else(PoisonError::into_inner).extend(photos);
    }

    /// A batch of this import replaces the photos at these paths.
    pub(super) fn replace(&self, paths: impl IntoIterator<Item = String>) {
        self.replaced.lock().unwrap_or_else(PoisonError::into_inner).extend(paths);
    }

    /// Why every moved file may belong to a deleted photo: one could not be checked, or was deleted since, as `deleted`
    /// has them now.
    pub(super) fn unchecked<'a>(&self, mut deleted: impl Iterator<Item = (PhotoId, &'a str)>) -> Option<String> {
        self.found.unchecked.clone().or_else(|| {
            let added = self.added.lock().unwrap_or_else(PoisonError::into_inner);
            let (_, path) = deleted.find(|(id, path)| !added.contains(id) && !self.paths.contains(*path))?;
            Some(format!("the photo at {path} was deleted while this import ran, and may use this file"))
        })
    }

    /// Those of `sources` that a deleted photo uses by now, as its file or folder became a link since, also when this
    /// import replaced it. An error says why any of them may belong to one: a link led elsewhere when the import began, or
    /// leads nowhere now. Asked right before the originals go.
    pub(super) fn relinked(&self, sources: Vec<String>) -> Result<HashSet<String>, String> {
        #[cfg(test)]
        {
            let stall = self.stall.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some((wait, silence)) = stall {
                return self.relinked_with(sources, wait, move |link| {
                    let _ = silence.recv_timeout(Duration::from_secs(60));
                    std::fs::canonicalize(link).ok()
                });
            }
        }
        self.relinked_with(sources, ANSWER_WITHIN, |link| std::fs::canonicalize(link).ok())
    }

    /// The next commit's look at a link gets no answer until the sender goes, and is waited for only for `wait`.
    #[cfg(test)]
    pub(super) fn stall(&self, wait: Duration) -> mpsc::Sender<()> {
        let (answer, silence) = mpsc::channel();
        *self.stall.lock().unwrap_or_else(PoisonError::into_inner) = Some((wait, silence));
        answer
    }

    fn relinked_with(
        &self,
        sources: Vec<String>,
        wait: Duration,
        follow: impl Fn(&Path) -> Option<PathBuf> + Send + 'static,
    ) -> Result<HashSet<String>, String> {
        let mut paths = self.replaced.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if self.paths.is_empty() && self.found.links.is_empty() && paths.is_empty() {
            return Ok(HashSet::new());
        }
        let (tx, rx) = mpsc::channel();
        let (links, known) = (self.found.links.clone(), self.paths.clone());
        let ask = move || {
            let _ = tx.send(match links.iter().find(|(link, file)| follow(link) != *file) {
                Some((link, _)) => {
                    let link = link.display();
                    Err(format!("the link at {link} changed while this import ran, and a deleted photo may use this file through it"))
                }
                None => {
                    paths.extend(known.iter().cloned());
                    let now = look_up(&paths, &|| false);
                    match &now.unchecked {
                        Some(why) => Err(why.clone()),
                        None => Ok(sources.into_iter().filter(|source| now.of(source).is_some()).collect()),
                    }
                }
            });
        };
        let asked = !self.silent.load(Relaxed) && std::thread::Builder::new().name("import-trash".into()).spawn(ask).is_ok();
        asked.then(|| rx.recv_timeout(wait).ok()).flatten().unwrap_or_else(|| {
            self.silent.store(true, Relaxed);
            Err("the folder of a deleted photo does not answer, and the photo may use this file".into())
        })
    }
}

/// Calls `step` before each folder, and ends early when it says so. A photo whose file, folder or drive simply isn't there
/// uses none of the other files. Behind a link that leads nowhere, it may be any of them.
fn look_up(paths: &HashSet<String>, step: &dyn Fn() -> bool) -> Found {
    let mut found = Found::default();
    let mut links = Vec::new();
    let mut followed = HashSet::new();
    for (path, (), file) in crate::originals::follow_symlinks(paths.iter().map(|p| (Path::new(p), ())), step) {
        let gone = file.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        // (said also of a plain name that isn't in a folder with links)
        if gone && !crate::import_move::is_symlink(path) {
            continue;
        }
        links.push((path.to_path_buf(), file.as_ref().ok().cloned()));
        match file {
            Ok(file) => {
                followed.insert(path);
                found.add(file, path);
            }
            Err(e) => {
                followed.insert(path);
                let path = path.display();
                log::warn!("import: {path}, a deleted photo's file, could not be checked: {e}");
                found.unchecked = Some(if gone {
                    format!("the deleted photo at {path} is a link to a file that can't be found, which may be this one")
                } else {
                    format!("the deleted photo at {path} may be a link to this file, which could not be checked")
                });
            }
        }
    }
    let mut folders: HashMap<&Path, PathBuf> = HashMap::new();
    for path in paths.iter().map(Path::new).filter(|p| !followed.contains(p)) {
        let (folder, Some(name)) = (crate::originals::folder_of(path), path.file_name()) else { continue };
        let real = folders.entry(folder).or_insert_with(|| {
            step();
            let real = std::fs::canonicalize(folder).ok();
            if real.is_none() && through_broken_link(folder) {
                let path = path.display();
                log::warn!("import: {path}, a deleted photo's file, is behind a link that leads nowhere");
                found.unchecked = Some(format!("the deleted photo at {path} is behind a link that leads nowhere, and may use this file"));
            }
            if real.as_ref().is_some_and(|real| through_link(folder, real)) {
                links.push((folder.to_path_buf(), real.clone()));
            }
            real.unwrap_or_else(|| folder.into())
        });
        // (a short 8.3 name on Windows, as `IMG_12~1.JPG`, stands for the file's own)
        let full = (cfg!(windows) && name.to_string_lossy().contains('~')).then(|| std::fs::canonicalize(path).ok()).flatten();
        found.add(full.unwrap_or_else(|| real.join(name)), path);
    }
    found.links = Arc::new(links);
    found
}

/// Whether `folder` leads to `real` by more than its drive, which has another name there on Windows.
fn through_link(folder: &Path, real: &Path) -> bool {
    let root = folder.ancestors().last().unwrap_or(folder);
    let (Ok(drive), Ok(rest)) = (std::fs::canonicalize(root), folder.strip_prefix(root)) else { return true };
    // (a short 8.3 name on Windows, as `RUNNER~1`, is no link)
    let short = cfg!(windows) && rest.to_string_lossy().contains('~');
    key(&drive.join(rest)) != key(real) && (!short || folder.ancestors().any(crate::import_move::is_symlink))
}

/// Whether a link on the way to `folder` can't be followed. Asked from the drive down, so that a drive that isn't there is
/// asked only once.
fn through_broken_link(folder: &Path) -> bool {
    let way: Vec<&Path> = folder.ancestors().filter(|at| !at.as_os_str().is_empty()).collect();
    for at in way.into_iter().rev() {
        match std::fs::symlink_metadata(at) {
            Ok(m) if m.file_type().is_symlink() && std::fs::metadata(at).is_err() => return true,
            // (the root of a share may be closed, and a folder in it open)
            Err(e) if e.kind() != std::io::ErrorKind::PermissionDenied => return false,
            _ => {}
        }
    }
    false
}

impl Found {
    /// [`TrashFiles::of`]
    fn of(&self, source: &str) -> Option<Vec<String>> {
        let file = std::fs::canonicalize(source).unwrap_or_else(|_| source.into());
        let mut paths = None;
        for (at, path) in self.by_file.get(&key(&file))? {
            // (the key folds letter case, which can tell two files apart)
            match if *at == file { Ok(true) } else { lightcraft_catalog::safe_file::same_file_strict(at, &file) } {
                Ok(true) => paths.get_or_insert_with(Vec::new).push(path.clone()),
                Ok(false) => {}
                Err(_) => paths = Some(paths.unwrap_or_default()),
            }
        }
        paths
    }

    fn add(&mut self, file: PathBuf, path: &Path) {
        self.by_file.entry(key(&file)).or_default().push((file, path.to_string_lossy().into_owned()));
    }
}

/// One file has one key, however the letter case and the accents of its path are written.
fn key(file: &Path) -> String {
    crate::export::fold_key(&file.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drive_that_does_not_answer_leaves_every_file_unchecked() {
        let (answer, wait) = mpsc::channel::<()>();
        let paths = HashSet::from(["/share/a.jpg".to_owned()]);
        let files = TrashFiles::find_with(paths, &AtomicBool::new(false), Duration::from_millis(20), move |_, step| {
            step();
            let _ = wait.recv();
            Found::default()
        });
        assert!(files.unchecked(std::iter::empty()).is_some());
        drop(answer);
    }

    #[test]
    fn a_link_that_changed_or_does_not_answer_leaves_every_file_unchecked() {
        let (link, there) = (PathBuf::from("/photos"), Some(PathBuf::from("/one")));
        let found = Found { links: Arc::new(vec![(link, there.clone())]), ..Default::default() };
        let files = TrashFiles { found, ..Default::default() };
        let wait = Duration::from_secs(60);
        assert_eq!(files.relinked_with(Vec::new(), wait, move |_| there.clone()), Ok(HashSet::new()));
        assert!(files.relinked_with(Vec::new(), wait, |_| Some("/two".into())).is_err());
        assert!(files.relinked_with(Vec::new(), wait, |_| None).is_err());
        let (answer, silence) = mpsc::channel::<()>();
        let silence = Mutex::new(silence);
        let stuck = move |_: &Path| {
            let _ = silence.lock().unwrap().recv();
            None
        };
        assert!(files.relinked_with(Vec::new(), Duration::from_millis(20), stuck).is_err());
        drop(answer);
    }

    /// (the tests run in the crate's folder)
    #[test]
    fn a_bare_file_name_is_in_the_current_folder() {
        let files = TrashFiles::find(HashSet::from(["Cargo.toml".to_owned()]), &AtomicBool::new(false));
        for source in ["Cargo.toml", "./Cargo.toml"] {
            assert_eq!(files.of(source), Some(vec!["Cargo.toml".to_owned()]), "{source}");
        }
    }
}
