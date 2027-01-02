//! What the library's exports wrote (issue #7309): each file's place, the hash of its content, and what it was made from.
//! [`Conflict::Update`](super::Conflict::Update) replaces a file only when this record says that LightCraft wrote it for
//! the same photo, and the file still has the content written then.
//!
//! The record is `exports.jsonl` in the library: one line per export, the last one of a path counts. Losing it costs
//! nothing but that Update leaves the files it named alone. Without a library on disk it lasts as long as the session.
//! Its first line ([`Header`]) says that it is LightCraft's, and which record it is. A file of that name without one is
//! another program's: it stays as it is, and the library's exports are known only as long as the library is open.
//!
//! Whoever adds to the record or shortens it locks [`LOCK_FILE`] meanwhile.
//!
//! Which record is the library's own is in a second file, [`ID_FILE`]. The photos of another library have the same numbers,
//! so its record, restored here by mistake, must not count. (The id isn't in `prefs.json`: an older version drops from that
//! what it doesn't know, and only the window's thread writes it, which shouldn't wait for the disk before an export.)

use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use lightcraft_catalog::{OpenedFolder, PhotoId, safe_file};
use lightcraft_preview::{Hash128, hash_bytes};
use serde::{Deserialize, Serialize};

use super::place::{Disk, fold_key};
use super::prepare::XMP;
use crate::sync::FileStamp;

#[cfg(test)]
pub(super) use tests::inspection_fault;

/// The record's file in the library.
pub const FILE: &str = "exports.jsonl";
/// The file in the library with the [`Header::id`] that its record must have: a [`Header`] too, and nothing else.
const ID_FILE: &str = "exports-id.json";
/// The file in the library that is locked while the record is changed. An export may still run when its library was closed
/// and another process has opened it. (The record itself is replaced when it is shortened, and on Windows a locked file
/// can't be read.)
const LOCK_FILE: &str = "exports.lock";
/// The most exports remembered; the oldest go first. (A few more in memory, so that not every new one looks for the oldest.)
const KEPT: usize = 50_000;
/// A record longer than this, some 200,000 exports, is shortened to what still counts before more is added.
const SHORTEN_AT: u64 = 64 << 20;
/// The most of a record that is read.
const MAX_READ: u64 = 256 << 20;
/// [`Header::lightcraft_exports`] of the records written and read here.
const FORMAT: u32 = 1;
/// The most that is read of a file to find its [`Header`], several times as long as one is.
const MAX_HEADER: u64 = 1024;

/// What an export was made from.
#[derive(Clone, Copy, Debug)]
pub(super) struct MadeFrom {
    /// A hash of everything the files depend on: the edit, the options, the metadata, the original.
    pub hash: Hash128,
    /// The pixels came from the photo's Smart Preview, so the original makes other files.
    pub proxy: bool,
}

impl MadeFrom {
    fn name(self) -> String {
        format!("{}{}", hex(self.hash), if self.proxy { "-smart" } else { "" })
    }
}

/// One export: a file and its sidecars.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Written {
    /// The image, as [`key`] spells it.
    path: String,
    photo: PhotoId,
    /// [`MadeFrom::name`].
    made_from: String,
    /// Each file's name and the hash of its content, the image first.
    files: Vec<(String, String)>,
    /// Sidecars that earlier exports of the photo to this path wrote and this one left as they were: they are still ours,
    /// but no part of this export.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    beside: Vec<(String, String)>,
    /// A surviving sidecar's alternate spelling used to connect it to a missing image. Verify both names before writing.
    #[serde(skip)]
    sidecar_alias: Option<String>,
}

fn hex(hash: Hash128) -> String {
    hash.to_string()
}

fn name_of(path: &str) -> String {
    Path::new(path).file_name().map_or_else(|| path.to_owned(), |n| n.to_string_lossy().into_owned())
}

/// One spelling for a file's path: its folder as the disk names it, so another way to write the folder finds it too.
fn key(path: &str) -> String {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.into());
    let folder = path.parent().and_then(|dir| std::fs::canonicalize(dir).ok());
    match (folder, path.file_name()) {
        (Some(folder), Some(name)) => folder.join(name),
        _ => path,
    }
    .to_string_lossy()
    .into_owned()
}

impl Written {
    /// The record of `files` (path and content, the image first), written for `photo`.
    pub(super) fn new(photo: PhotoId, made_from: MadeFrom, files: &[(&str, &[u8])]) -> Option<Self> {
        let (path, _) = files.first()?;
        let files = files.iter().map(|(path, bytes)| (name_of(path), hex(hash_bytes(bytes)))).collect();
        Some(Self { path: key(path), photo, made_from: made_from.name(), files, beside: Vec::new(), sidecar_alias: None })
    }

    /// The record of an export that failed between its files: `written` are there now, the others as the export `before`
    /// left them. It is of nothing the photo could be made from, so it is out of date.
    pub(super) fn unfinished(photo: PhotoId, written: &[(&str, &[u8])], before: Option<&Self>, disk: Disk<'_>) -> Option<Self> {
        let mut now = Self::new(photo, MadeFrom { hash: Hash128(0), proxy: false }, written)?;
        now.made_from.clear();
        if let Some(before) = before {
            for (path, file) in before.paths().zip(before.ours()).skip(1) {
                if !written.iter().any(|(new, _)| same_path(&key(new), &path, disk)) {
                    if before.files.contains(file) {
                        now.files.push(file.clone());
                    } else {
                        now.beside.push(file.clone());
                    }
                }
            }
        }
        Some(now)
    }

    /// Every file that is ours: those of this export, and the sidecars [`Self::beside`] it.
    fn ours(&self) -> impl Iterator<Item = &(String, String)> {
        self.files.iter().chain(&self.beside)
    }

    /// [`Self::ours`], as [`key`] spells them.
    fn paths(&self) -> impl Iterator<Item = String> {
        let folder = Path::new(&self.path).parent().unwrap_or(Path::new(""));
        self.ours().map(move |(name, _)| folder.join(name).to_string_lossy().into_owned())
    }

    pub(super) fn is_of(&self, photo: PhotoId) -> bool {
        self.photo == photo
    }

    pub(super) fn made_from(&self, made_from: MadeFrom) -> bool {
        self.made_from == made_from.name()
    }

    /// The requested outputs followed by sidecars that still belong to this photo in the resolved record.
    pub(super) fn protected_files(&self, files: &[String]) -> Vec<String> {
        let mut protected = files.to_vec();
        let keys: Vec<_> = files.iter().map(|path| key(path)).collect();
        for sidecar in self.paths().skip(1) {
            if !keys.contains(&sidecar) {
                protected.push(sidecar);
            }
        }
        if let Some(alias) = &self.sidecar_alias
            && !protected.contains(alias)
        {
            protected.push(alias.clone());
        }
        protected
    }

    fn expected(&self, path: &str, disk: Disk<'_>) -> Option<(String, &str)> {
        let path = key(path);
        self.paths()
            .zip(self.ours())
            .filter(|(recorded, _)| same_path(recorded, &path, disk))
            .min_by_key(|(recorded, _)| *recorded != path)
            .map(|(recorded, (_, hash))| (recorded, hash.as_str()))
    }

    /// Whether the file at `path` was written with the content `bytes` and still has it.
    pub(super) fn has(&self, path: &str, bytes: &[u8], disk: Disk<'_>) -> bool {
        let expected = self.expected(path, disk);
        expected.as_ref().is_some_and(|(_, hash)| *hash == hex(hash_bytes(bytes)))
            && CheckedFile::read(Path::new(path), expected).is_some_and(|checked| checked.present() && checked.holds(Path::new(path)))
    }

    /// Verify the content of every existing file, then check that each pathname and handle still agree after the reads.
    /// `None` means a change or inspection failure. Otherwise, whether all requested outputs are present.
    pub(super) fn check(&self, files: &[String], required: usize, disk: Disk<'_>) -> Option<bool> {
        let checked: Vec<_> = files.iter().map(|path| CheckedFile::read(Path::new(path), self.expected(path, disk))).collect::<Option<_>>()?;
        checked
            .iter()
            .zip(files)
            .all(|(file, path)| file.holds(Path::new(path)) && (self.sidecar_alias.as_ref() != Some(path) || file.present()))
            .then(|| checked.iter().take(required).all(CheckedFile::present))
    }

    /// Verify the surviving sidecar before carrying its hash into the next record.
    fn verifies_sidecar(&self, path: &String, disk: Disk<'_>) -> bool {
        if let Some(alias) = &self.sidecar_alias {
            self.check(&[path.clone(), alias.clone()], 2, disk) == Some(true)
        } else {
            self.check(std::slice::from_ref(path), 1, disk) == Some(true)
        }
    }

    /// Whether `files` (path and content) are what was written then.
    pub(super) fn same_content(&self, files: &[(&str, &[u8])], disk: Disk<'_>) -> bool {
        self.files.len() == files.len()
            && self
                .paths()
                .zip(&self.files)
                .zip(files)
                .all(|((recorded, (_, hash)), (path, bytes))| same_path(&recorded, &key(path), disk) && *hash == hex(hash_bytes(bytes)))
    }
}

fn same_path(a: &str, b: &str, disk: Disk<'_>) -> bool {
    a == b || (fold_key(a) == fold_key(b) && (disk.same_file)(a, b))
}

/// The open file that supplied the hash, or a path that was absent when checked.
enum CheckedFile {
    Missing,
    Present { file: File, before: FileState, alias: Option<String> },
}

impl CheckedFile {
    fn read(path: &Path, expected: Option<(String, &str)>) -> Option<Self> {
        #[cfg(test)]
        inspection_fault::check(path, inspection_fault::Step::Inspect).ok()?;
        let Some(mut file) = safe_file::open_regular(path, OpenOptions::new().read(true)).ok()? else {
            return Some(Self::Missing);
        };
        let (recorded, hash) = expected?;
        let before = FileState::read(&file).ok()?;
        #[cfg(test)]
        let now = crate::import_move::hash_open_file_with(&mut file, || inspection_fault::check(path, inspection_fault::Step::HashChunk));
        #[cfg(not(test))]
        let now = crate::import_move::hash_open_file(&mut file);
        if hex(now.ok()?) != hash || before != FileState::read(&file).ok()? {
            return None;
        }
        let alias = (recorded != key(&path.to_string_lossy())).then_some(recorded);
        Some(Self::Present { file, before, alias })
    }

    fn present(&self) -> bool {
        matches!(self, Self::Present { .. })
    }

    fn holds(&self, path: &Path) -> bool {
        match self {
            Self::Missing => std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound),
            Self::Present { file, before, alias } => {
                cfg!(any(unix, windows))
                    && alias.as_ref().is_none_or(|alias| safe_file::names_handle(Path::new(alias), file))
                    && safe_file::names_handle(path, file)
                    && FileState::read(file).is_ok_and(|after| *before == after)
            }
        }
    }
}

#[derive(PartialEq, Eq)]
struct FileState {
    stamp: FileStamp,
    #[cfg(unix)]
    changed: (i64, i64),
    #[cfg(windows)]
    changed: Option<i64>,
}

impl FileState {
    fn read(file: &File) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        Ok(Self {
            stamp: FileStamp::of(&meta)?,
            #[cfg(unix)]
            changed: (meta.ctime(), meta.ctime_nsec()),
            #[cfg(windows)]
            changed: safe_file::open_file_change_time(file),
        })
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The last export of each file, even if its image was written again without it.
#[derive(Debug, Default)]
struct Exports {
    /// In publication order, with the number of exact paths each row still owns.
    all: BTreeMap<u64, (Written, usize)>,
    made: u64,
    /// Whether the retention limit removed any live row.
    discarded: bool,
    /// By [`fold_key`], the last row for each exact spelling. Aliases are resolved on lookup.
    files: HashMap<String, Vec<(String, u64)>>,
}

impl Exports {
    fn add(&mut self, export: Written) {
        self.made += 1;
        let mut count = 0;
        for file in export.paths() {
            let files = self.files.entry(fold_key(&file)).or_default();
            if let Some((_, made)) = files.iter_mut().find(|(path, _)| *path == file) {
                if *made == self.made {
                    continue;
                }
                let previous = std::mem::replace(made, self.made);
                if let Some((_, remaining)) = self.all.get_mut(&previous) {
                    *remaining -= 1;
                    if *remaining == 0 {
                        self.all.remove(&previous);
                    }
                }
            } else {
                files.push((file, self.made));
            }
            count += 1;
        }
        if count != 0 {
            self.all.insert(self.made, (export, count));
        }
        if self.all.len() > KEPT + KEPT / 8 {
            self.shorten(KEPT);
        }
    }

    /// Forget the oldest rows first so a superseded path cannot regain an older owner.
    fn shorten(&mut self, kept: usize) {
        let extra = self.all.len().saturating_sub(kept);
        self.discarded |= extra != 0;
        for _ in 0..extra {
            let Some((made, (old, _))) = self.all.pop_first() else { break };
            for name in old.paths().map(|file| fold_key(&file)) {
                if let Some(files) = self.files.get_mut(&name) {
                    files.retain(|(_, by)| *by != made);
                    if files.is_empty() {
                        self.files.remove(&name);
                    }
                }
            }
        }
    }

    fn in_order(&self) -> impl Iterator<Item = &Written> {
        self.all.values().map(|(written, _)| written)
    }

    fn into_order(self) -> Vec<Written> {
        self.all.into_values().map(|(written, _)| written).collect()
    }

    /// The last row for this file under its exact path or a spelling that names the same file.
    fn latest(&self, path: &str, disk: Disk<'_>) -> Option<(&str, &Written)> {
        let path = key(path);
        let (file, made) = self.files.get(&fold_key(&path))?.iter().filter(|(file, _)| same_path(file, &path, disk)).max_by_key(|(_, made)| *made)?;
        self.all.get(made).map(|(written, _)| (file.as_str(), written))
    }

    fn get(&self, path: &str, disk: Disk<'_>) -> Option<&Written> {
        let (file, written) = self.latest(path, disk)?;
        (file == written.path).then_some(written)
    }

    /// Resolve the same photo's record and the sidecar that can survive when its image is gone. In that case the sidecar's
    /// directory entry can establish the association even when the image has no file identity, or has an older exact row.
    fn for_photo(&self, image: &str, disk: Disk<'_>, photo: PhotoId, written: Option<&Written>, image_exists: bool) -> Option<Written> {
        let mut known = written.filter(|written| written.is_of(photo)).cloned().map(|written| self.with_owned_sidecars(written, disk));
        if image_exists || self.files.is_empty() {
            return known;
        }
        let sidecar = Path::new(image).with_extension(XMP).to_string_lossy().into_owned();
        let Some((file, owner)) = self.latest(&sidecar, disk) else { return known };
        if !owner.is_of(photo) || file == owner.path || fold_key(&key(image)) != fold_key(&owner.path) {
            return known;
        }
        let name = name_of(file);
        let Some(sidecar_hash) = owner.ours().skip(1).find(|(recorded, _)| *recorded == name) else { return known };
        let record = known.get_or_insert_with(|| {
            let mut record = owner.clone();
            record.files.truncate(1);
            record.beside.clear();
            record.made_from.clear();
            record
        });
        if record.expected(&sidecar, disk).is_none() {
            record.beside.push(sidecar_hash.clone());
            let sidecar = key(&sidecar);
            record.sidecar_alias = (file != sidecar).then_some(sidecar);
        }
        known
    }

    /// Retain sidecars still owned by this photo, with the hash from the last export that wrote them.
    fn with_owned_sidecars(&self, mut written: Written, disk: Disk<'_>) -> Written {
        let folder = Path::new(&written.path).parent().unwrap_or(Path::new(""));
        let update = |(name, hash): &mut (String, String)| {
            let Some((file, last)) = self.latest(&folder.join(name.as_str()).to_string_lossy(), disk) else { return false };
            if last.photo != written.photo {
                return false;
            }
            let Some((_, current_hash)) = last.ours().find(|(name, _)| Path::new(file).file_name().is_some_and(|file| file == name.as_str())) else {
                return false;
            };
            hash.clone_from(current_hash);
            true
        };
        let (mut image, mut same_recipe) = (true, true);
        written.files.retain_mut(|file| {
            if std::mem::take(&mut image) {
                return true;
            }
            let before = file.1.clone();
            let owned = update(file);
            same_recipe &= owned && before == file.1;
            owned
        });
        written.beside.retain_mut(update);
        if !same_recipe {
            written.made_from.clear();
        }
        written
    }

    /// Whether the export that last wrote the file at `path` was of another photo than `photo`.
    fn took(&self, path: &str, disk: Disk<'_>, photo: PhotoId) -> bool {
        self.latest(path, disk).is_some_and(|(_, last)| last.photo != photo)
    }
}

/// [`Exports`] and how much of [`FILE`] they are.
#[derive(Debug, Default)]
struct Known {
    exports: Exports,
    read_to: ReadTo,
}

/// The first line of a record.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Header {
    /// [`FORMAT`].
    lightcraft_exports: u32,
    /// The record's own, also once it is shortened.
    id: String,
    /// Another one each time the record is shortened: one who read it before sees by it that they have to read all of it,
    /// also when the same exports stand in the same places again.
    written: String,
}

impl Header {
    fn line(id: &str) -> std::io::Result<Vec<u8>> {
        let mut line = serde_json::to_vec(&Self { lightcraft_exports: FORMAT, id: id.to_owned(), written: unique() })?;
        line.push(b'\n');
        Ok(line)
    }

    /// The [`Self::id`] of the record `file`; `None` when it isn't one.
    fn id_in(file: &mut File) -> std::io::Result<Option<String>> {
        let mut line = Vec::new();
        std::io::BufReader::new(file.take(MAX_HEADER)).read_until(b'\n', &mut line)?;
        let header = line.strip_suffix(b"\n").and_then(|line| serde_json::from_slice::<Self>(line).ok());
        Ok(header.filter(|header| header.lightcraft_exports == FORMAT).map(|header| header.id))
    }
}

/// A library's [`FILE`]: the one with this [`Header::id`], in the folder that the library was opened from. An export may run
/// long after it was prepared, when another library is at that path, or another file.
#[derive(Clone, Debug)]
struct Journal {
    folder: OpenedFolder,
    id: String,
}

impl Journal {
    /// Make the record if there is none. The library's id has to be there still: another library may be at that path now.
    fn make(&self) -> std::io::Result<()> {
        self.folder.check()?;
        let path = self.path();
        if path.try_exists()? {
            return Ok(());
        }
        if id_in_library(self.folder.path())?.as_ref() != Some(&self.id) {
            return Err(replaced(&self.folder.path().join(ID_FILE)));
        }
        // (with its header from the start, and never over a file that came there meanwhile: whoever opens it sees whose it is)
        match safe_file::write_new_group_durable(&[(path.as_path(), Header::line(&self.id)?.as_slice())]) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e),
            _ => Ok(()),
        }
    }

    fn path(&self) -> PathBuf {
        self.folder.path().join(FILE)
    }

    /// Keep every other process from changing the record; `None` where it can't be locked.
    fn hold(&self) -> Option<File> {
        let held = self.folder.check().and_then(|()| {
            let options = &mut OpenOptions::new();
            let (file, _) = safe_file::open_or_create_regular(&self.folder.path().join(LOCK_FILE), options.read(true).write(true))?;
            file.lock().map(|()| file)
        });
        held.inspect_err(|e| log::warn!("{LOCK_FILE}: {e}")).ok()
    }

    /// The record's file, if there is one. What is read from it or added to it is this record's, whatever gets its path
    /// later.
    fn open(&self, options: &OpenOptions) -> std::io::Result<Option<File>> {
        self.folder.check()?;
        let path = self.path();
        let Some(mut file) = safe_file::open_regular(&path, options)? else { return Ok(None) };
        match Header::id_in(&mut file)? {
            Some(found) if found == self.id => Ok(Some(file)),
            Some(_) => Err(replaced(&path)),
            None => {
                let why = "is no record of exports that this version of LightCraft knows, so it stays as it is; move it away to have one kept";
                Err(std::io::Error::other(format!("{} {why}", path.display())))
            }
        }
    }

    /// Put `lines` in the place of the record, if that is still there once they are on the disk. `on_disk` runs right before
    /// that look (a test hook).
    fn replace(&self, lines: &[u8], on_disk: &dyn Fn()) -> std::io::Result<()> {
        safe_file::write_atomic_checked(&self.path(), lines, &mut || {
            on_disk();
            self.open(OpenOptions::new().read(true))?.map(drop).ok_or_else(gone)
        })
    }
}

/// The id in the [`ID_FILE`] of the library in `folder`; `None` when it has none.
fn id_in_library(folder: &Path) -> std::io::Result<Option<String>> {
    let path = folder.join(ID_FILE);
    let Some(mut file) = safe_file::open_regular(&path, OpenOptions::new().read(true))? else { return Ok(None) };
    Header::id_in(&mut file)?.map(Some).ok_or_else(|| std::io::Error::other(format!("{} can't be read", path.display())))
}

/// A new id for the library in `folder`, which had none when it was opened, written to its [`ID_FILE`]. A record that is
/// there without one, or an id that is there now, may be another library's.
fn new_id(folder: &OpenedFolder) -> std::io::Result<String> {
    folder.check()?;
    let foreign = |path: &Path| {
        let why = "isn't known to be this library's, so it stays as it is; move it away to have a record of exports kept";
        std::io::Error::other(format!("{} {why}", path.display()))
    };
    let record = folder.path().join(FILE);
    if record.try_exists()? {
        return Err(foreign(&record));
    }
    let (path, id) = (folder.path().join(ID_FILE), unique());
    match safe_file::write_new_group_durable(&[(path.as_path(), Header::line(&id)?.as_slice())]) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(foreign(&path)),
        written => written.map(|()| id),
    }
}

/// Where the exports of a batch are recorded: the library that was open when it was prepared.
#[derive(Debug)]
struct RecordedIn {
    /// Its folder, or why it can't be used.
    folder: Result<OpenedFolder, String>,
    /// [`ExportRecord::id`].
    id: Arc<Mutex<Option<String>>>,
    /// Its record, or why there is none: looked for once, by the export that first needs it.
    opened: OnceLock<Result<Journal, String>>,
}

impl RecordedIn {
    /// The library's record, found or made now if it wasn't yet. That waits for the disk, so it is for the export's thread.
    fn journal(&self) -> std::io::Result<&Journal> {
        let opened = self.opened.get_or_init(|| {
            let folder = self.folder.clone()?;
            #[cfg(not(target_arch = "wasm32"))]
            lightcraft_catalog::fault::check(folder.path(), lightcraft_catalog::fault::Step::ExportRecord).map_err(|e| e.to_string())?;
            let mut known = lock(&self.id);
            let id = match known.clone() {
                Some(id) => id,
                None => known.insert(new_id(&folder).map_err(|e| e.to_string())?).clone(),
            };
            let journal = Journal { folder, id };
            // (whoever uses it looks whether it is there)
            if let Err(e) = journal.make() {
                log::warn!("{FILE}: {e}");
            }
            Ok(journal)
        });
        opened.as_ref().map_err(|why| std::io::Error::other(why.clone()))
    }
}

fn gone() -> std::io::Error {
    std::io::Error::other("the library's record of exports is gone")
}

fn replaced(path: &Path) -> std::io::Error {
    std::io::Error::other(format!("{} is not the one that the library had when it was open", path.display()))
}

/// The library's exports, as [`Self::refresh`] found them, and where to record new ones.
#[derive(Clone, Debug, Default)]
pub struct KnownExports {
    /// Where [`FILE`] is. A library that isn't on disk has only [`Self::known`], for as long as it is open.
    journal: Option<Arc<RecordedIn>>,
    known: Arc<Mutex<Known>>,
    /// What couldn't be added to [`FILE`]. It counts as long as the library is open, and is added with the next export: else
    /// the photo that had a file before would still count as its owner.
    unsaved: Arc<Mutex<Exports>>,
}

impl KnownExports {
    /// Read what was added to the library's record. The first time that is all of it, which takes a moment: on the export's
    /// own thread. A record that can't be read, or isn't the library's any more, says nothing about any file, so what was
    /// read before doesn't count either.
    pub(super) fn refresh(&self) {
        let Some(journal) = &self.journal else { return };
        let mut known = lock(&self.known);
        let Known { exports, read_to } = &mut *known;
        match journal.journal().and_then(|journal| read_and_shorten(journal, read_to)) {
            Ok(added) => {
                // A discarded row may have superseded a file in the older index.
                if added.anew || added.discarded {
                    *exports = Exports::default();
                }
                added.exports.into_iter().for_each(|written| exports.add(written));
            }
            Err(e) => {
                (*exports, *read_to) = Default::default();
                log::warn!("{FILE}: {e}; Update leaves files alone whose export it can't find there");
            }
        }
        lock(&self.unsaved).in_order().for_each(|written| exports.add(written.clone()));
    }

    /// Resolve the latest image record and check ownership of the incoming names. An existing unknown image is kept
    /// even if another photo owns its sidecar's name. A free group can reuse the name, but still checks its own record.
    pub(super) fn target(&self, files: &[String], disk: Disk<'_>, photo: PhotoId, busy: bool) -> Result<Option<Written>, ()> {
        let Some((image, sidecars)) = files.split_first() else { return Ok(None) };
        let exports = &lock(&self.known).exports;
        let written = exports.get(image, disk);
        if !busy {
            return Ok(exports.for_photo(image, disk, photo, written, false));
        }
        if written.is_some_and(|written| !written.is_of(photo)) || exports.took(image, disk, photo) {
            return Err(());
        }
        let image_exists = (disk.exists)(image);
        if written.is_none() && image_exists {
            return Ok(None);
        }
        if sidecars.iter().any(|sidecar| exports.took(sidecar, disk, photo)) {
            return Err(());
        }
        Ok(exports.for_photo(image, disk, photo, written, image_exists))
    }

    /// Resolve an earlier export before publishing changes to the path or its aliases.
    pub(super) fn before(&self, path: &str, disk: Disk<'_>, photo: PhotoId) -> Option<Written> {
        let exports = &lock(&self.known).exports;
        exports.for_photo(path, disk, photo, exports.get(path, disk), (disk.exists)(path))
    }

    fn get(&self, path: &str, disk: Disk<'_>) -> Option<Written> {
        let exports = &lock(&self.known).exports;
        exports.get(path, disk).cloned().map(|written| exports.with_owned_sidecars(written, disk))
    }

    /// Keep prior hashes for untouched sidecars, verifying each sidecar that Update did not already protect.
    pub(super) fn with_beside(&self, mut export: Written, before: Option<&Written>, disk: Disk<'_>, update: bool) -> Written {
        // A newly created image can make an alternate spelling verifiable for the first time.
        let resolved = if before.is_none() { self.get(&export.path, disk) } else { None };
        let protected = update && before.is_some();
        let Some(before) = before.or(resolved.as_ref()).filter(|before| before.is_of(export.photo)) else { return export };
        let exports = &lock(&self.known).exports;
        for (path, file) in before.paths().zip(before.ours()).skip(1) {
            if !export.paths().any(|new| same_path(&new, &path, disk))
                && !exports.took(&path, disk, export.photo)
                && (protected || before.verifies_sidecar(&path, disk))
            {
                export.beside.push(file.clone());
            }
        }
        export
    }

    /// Record `export` in its library as soon as its files are there: another export may write the same ones next, and the
    /// last of a path counts. That is the library the batch was prepared in, whichever is open by now. Not being able to is
    /// no failure of the export: once the library is opened again, Update then leaves these files alone, and says so.
    pub(super) fn save(&self, export: Written) {
        if let Some(journal) = &self.journal {
            let mut unsaved = lock(&self.unsaved);
            unsaved.add(export.clone());
            match journal.journal().and_then(|journal| append(journal, unsaved.in_order())) {
                Ok(()) => *unsaved = Exports::default(),
                Err(e) => log::warn!("{FILE}: {e}; the files just exported are known only until LightCraft closes"),
            }
        }
        lock(&self.known).exports.add(export);
    }
}

/// What the open library's exports share.
#[derive(Debug, Default)]
pub(crate) struct ExportRecord {
    /// The library ([`crate::Session::library_generation`]).
    library: u64,
    /// The id that the library's record must have, as [`ID_FILE`] said when the library was opened. `None`: it had none, and
    /// its first export makes one.
    id: Arc<Mutex<Option<String>>>,
    /// [`KnownExports::journal`], once files to be published were prepared ([`crate::Session::open_export_record`]).
    journal: Option<Arc<RecordedIn>>,
    /// The exports of a library that isn't on disk, so has no [`FILE`].
    known: Arc<Mutex<Known>>,
    /// [`KnownExports::unsaved`].
    unsaved: Arc<Mutex<Exports>>,
}

/// How much of a record was read.
#[derive(Clone, Debug, Default)]
struct ReadTo {
    /// Up to the end of the last line with an export.
    at: u64,
    /// That line. It isn't there any more when the record was deleted and has grown again.
    line: Vec<u8>,
    /// The record's first line, another one each time it is shortened ([`Header::written`]).
    first: Vec<u8>,
}

impl ReadTo {
    fn is_in(&self, file: &mut File) -> std::io::Result<bool> {
        let mut has = |line: &[u8], at| {
            let mut there = vec![0; line.len()];
            file.seek(SeekFrom::Start(at))?;
            match file.read_exact(&mut there) {
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
                read => read.map(|()| there == line),
            }
        };
        Ok(has(&self.first, 0)? && has(&self.line, self.at.saturating_sub(self.line.len() as u64))?)
    }
}

/// What [`read`] found.
#[derive(Debug, Default)]
struct Added {
    /// The rows that still own a file, in publication order.
    exports: Vec<Written>,
    /// Some rows were dropped at the retention limit, so cached older rows must also be dropped.
    discarded: bool,
    /// How many lines were read.
    lines: usize,
    /// It starts with the record's first line, and isn't only what was added to it.
    anew: bool,
    /// It was read to its end, and doesn't go on after [`MAX_READ`].
    whole: bool,
}

/// The exports in the record `journal` after what was read before, `to`, or all of them when the record was written again
/// since. A line that can't be read (cut off by a crash) is passed over, and a last one without its end is left for later:
/// another process may be writing it.
fn read(journal: &Journal, to: &mut ReadTo) -> std::io::Result<Added> {
    read_all(MAX_READ, journal, to)
}

struct ReadChunk {
    lines: usize,
    anew: bool,
    whole: bool,
}

fn read_up_to(limit: u64, journal: &Journal, to: &mut ReadTo, exports: &mut Exports) -> std::io::Result<ReadChunk> {
    let Some(mut opened) = journal.open(OpenOptions::new().read(true))? else {
        *to = ReadTo::default();
        *exports = Exports::default();
        return Ok(ReadChunk { lines: 0, anew: true, whole: true });
    };
    let anew = to.at == 0 || !to.is_in(&mut opened)?;
    let mut now = if anew {
        *exports = Exports::default();
        ReadTo::default()
    } else {
        to.clone()
    };
    opened.seek(SeekFrom::Start(now.at))?;
    let mut at = now.at;
    let mut reader = std::io::BufReader::new(opened.take(limit));
    let (mut lines, mut line) = (0usize, Vec::new());
    loop {
        line.clear();
        at += reader.read_until(b'\n', &mut line)? as u64;
        if !line.ends_with(b"\n") {
            break;
        }
        lines += 1;
        if now.first.is_empty() {
            now.first.clone_from(&line);
        }
        if let Ok(written) = serde_json::from_slice::<Written>(&line) {
            exports.add(written);
            now.at = at;
            now.line.clone_from(&line);
        }
    }
    let whole = reader.into_inner().limit() > 0;
    *to = now;
    Ok(ReadChunk { lines, anew, whole })
}

fn to_lines<'a>(exports: impl IntoIterator<Item = &'a Written>) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    for written in exports {
        serde_json::to_writer(&mut out, written)?;
        out.push(b'\n');
    }
    Ok(out)
}

/// A name that nothing else has.
fn unique() -> String {
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let now = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!("{now:x}-{:x}-{count:x}", std::process::id())
}

/// Held while the record is changed: an export's thread may shorten it as another export is added. Between processes it is
/// [`Journal::hold`].
static CHANGING: Mutex<()> = Mutex::new(());

/// [`read`], and write the record again without what no longer counts when that is most of it.
fn read_and_shorten(journal: &Journal, to: &mut ReadTo) -> std::io::Result<Added> {
    let write = |_: &Path, lines: &[u8]| journal.replace(lines, &|| {});
    read_and_shorten_with(MAX_READ, journal, to, &write)
}

/// All that is new in the record, read `limit` bytes at a time. When a part can't be read, `to` stays: the next read has all of it.
fn read_all(limit: u64, journal: &Journal, to: &mut ReadTo) -> std::io::Result<Added> {
    let mut now = to.clone();
    let mut exports = Exports::default();
    let mut all = read_up_to(limit, journal, &mut now, &mut exports)?;
    while !all.whole {
        let at = now.at;
        let next = read_up_to(limit, journal, &mut now, &mut exports)?;
        all = if next.anew { next } else { ReadChunk { lines: all.lines + next.lines, anew: all.anew, whole: next.whole } };
        if now.at == at {
            break; // (no export in all of that)
        }
    }
    *to = now;
    exports.shorten(KEPT);
    Ok(Added { discarded: exports.discarded, exports: exports.into_order(), lines: all.lines, anew: all.anew, whole: all.whole })
}

/// [`read_and_shorten`], reading `limit` bytes at a time, with `write` for the shorter record. When it fails, the long one is
/// as good. One that can't be read to its end stays as it is, as the shorter one would lack that; so does one that can't be
/// locked, as another process could add to it meanwhile.
fn read_and_shorten_with(
    limit: u64,
    journal: &Journal,
    to: &mut ReadTo,
    write: &dyn Fn(&Path, &[u8]) -> std::io::Result<()>,
) -> std::io::Result<Added> {
    let _changing = lock(&CHANGING);
    let held = journal.hold();
    let added = read_all(limit, journal, to)?;
    if held.is_none() || !added.anew || !added.whole || added.lines <= 2 * added.exports.len() + 1000 {
        return Ok(added);
    }
    let path = journal.path();
    if let Err(e) = write(&path, &[Header::line(&journal.id)?, to_lines(&added.exports)?].concat()) {
        log::warn!("{}: can't be shortened: {e}", path.display());
        return Ok(added);
    }
    *to = ReadTo::default();
    read(journal, to)
}

/// Add `exports` to the record. One that isn't there any more is made again only for the next batch ([`RecordedIn`]).
fn append<'a>(journal: &Journal, exports: impl IntoIterator<Item = &'a Written>) -> std::io::Result<()> {
    if std::fs::metadata(journal.path()).is_ok_and(|m| m.len() > SHORTEN_AT) {
        read_and_shorten(journal, &mut ReadTo::default())?;
    }
    let _changing = lock(&CHANGING);
    // (where it can't be locked too: one write at the end takes nothing of another's away)
    let _held = journal.hold();
    let mut opened = journal.open(OpenOptions::new().read(true).append(true))?.ok_or_else(gone)?;
    // (a line cut off by a crash ends here, so it spoils no other)
    let mut lines = vec![b'\n'];
    lines.extend(to_lines(exports)?);
    opened.write_all(&lines)
}

impl crate::Session {
    /// Note which record the library that was just opened must have: what is in its folder is its own now. That may no longer
    /// be so when an export runs.
    pub(crate) fn read_export_record_id(&mut self) {
        let Some(library) = self.library.as_ref().filter(|l| l.on_disk) else { return };
        let id = id_in_library(&library.dir).unwrap_or_else(|e| {
            log::warn!("{e}");
            None
        });
        self.export_record().id = Arc::new(Mutex::new(id));
    }

    /// Have the files prepared next recorded in the open library. Its record is opened only when they are exported: this is
    /// the window's thread, and the library's disk may not answer for a while.
    pub(super) fn open_export_record(&mut self) {
        let Some(library) = self.library.as_ref().filter(|l| l.on_disk) else { return };
        let folder = library.folder.clone().map_or_else(|| OpenedFolder::at(&library.dir), Ok).map_err(|e| e.to_string());
        let record = self.export_record();
        record.journal = Some(Arc::new(RecordedIn { folder, id: record.id.clone(), opened: OnceLock::new() }));
    }

    fn export_record(&mut self) -> &mut ExportRecord {
        let library = self.library_generation();
        if self.export_record.library != library {
            self.export_record = ExportRecord { library, ..Default::default() };
        }
        &mut self.export_record
    }

    /// The record of the open library's exports.
    pub(super) fn known_exports(&mut self) -> KnownExports {
        let ExportRecord { journal, known, unsaved, .. } = self.export_record();
        let known = if journal.is_some() { Arc::default() } else { known.clone() };
        KnownExports { journal: journal.clone(), known, unsaved: unsaved.clone() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(path: &str, made_from: u128) -> Written {
        Written::new(PhotoId(1), MadeFrom { hash: Hash128(made_from), proxy: false }, &[(path, b"x")]).unwrap()
    }

    /// As a session has them that has just opened `library`.
    fn known_in(library: &Path) -> KnownExports {
        let folder = OpenedFolder::at(library).map_err(|e| e.to_string());
        let id = Arc::new(Mutex::new(id_in_library(library).unwrap()));
        KnownExports { journal: Some(Arc::new(RecordedIn { folder, id, opened: OnceLock::new() })), ..Default::default() }
    }

    fn journal(library: &Path) -> std::io::Result<Journal> {
        known_in(library).journal.unwrap().journal().cloned()
    }

    /// Another program's file under the record's name keeps every byte, also when it comes there later: nothing is added to
    /// it, and it isn't shortened. The exports are known as long as the library is open.
    #[test]
    fn a_file_that_is_no_record_of_ours_stays_as_it_is() {
        let dir = crate::tests::TestDir::new("export-record-foreign");
        let file = dir.join(FILE);
        let ours = journal(&dir).unwrap();
        let header = std::fs::read(&file).unwrap();
        // (long enough to be shortened)
        let long = b"{}\n".repeat(1100);
        let marked = [b"\xEF\xBB\xBF".as_slice(), header.as_slice()].concat();
        let of_another_library = [Header::line("another").unwrap(), long.clone()].concat();
        let endless = vec![b' '; 1 << 20];
        let cut = &header[..header.len() - 1];
        let all: [&[u8]; 7] = [&long, b"", b"{}", &marked, cut, &endless, &of_another_library];
        for theirs in all {
            std::fs::write(&file, theirs).unwrap();
            assert!(append(&ours, &[written("a.jpg", 1)]).is_err());
            assert!(read_and_shorten(&ours, &mut ReadTo::default()).is_err());
            assert!(std::fs::read(&file).unwrap() == theirs);
        }

        // there before the first export
        std::fs::remove_file(dir.join(ID_FILE)).unwrap();
        std::fs::write(&file, &long).unwrap();
        let known = known_in(&dir);
        known.refresh();
        known.save(written("a.jpg", 1));
        known.refresh();
        assert_eq!(known.get("a.jpg", Disk::native()), Some(written("a.jpg", 1)));
        assert!(std::fs::read(&file).unwrap() == long);
    }

    /// Another library's record comes to the place of a long one while the shorter one is being written: that record stays.
    #[test]
    fn a_record_that_is_replaced_while_it_is_shortened_stays() {
        let dir = crate::tests::TestDir::new("export-record-replaced");
        let journal = journal(&dir).unwrap();
        append(&journal, &vec![written("a.jpg", 1); 1100]).unwrap();
        let theirs = Header::line("another").unwrap();
        let before = safe_file::syncs_on_this_thread();
        let swap = || {
            assert!(safe_file::syncs_on_this_thread() > before, "the shorter one is on the disk by then");
            std::fs::write(dir.join(FILE), &theirs).unwrap();
        };
        let write = |_: &Path, lines: &[u8]| journal.replace(lines, &swap);
        let read = read_and_shorten_with(MAX_READ, &journal, &mut ReadTo::default(), &write).unwrap();
        assert_eq!(read.exports, [written("a.jpg", 1)]);
        assert!(std::fs::read(dir.join(FILE)).unwrap() == theirs);
    }

    /// Another process that has the library by now can't add to the record between the read and the publication of the
    /// shorter one, which would lose what it added.
    #[test]
    fn a_record_is_not_added_to_while_it_is_shortened() {
        let dir = crate::tests::TestDir::new("export-record-locked");
        let journal = journal(&dir).unwrap();
        append(&journal, &vec![written("a.jpg", 1); 1100]).unwrap();
        // (as another process has it: a handle of its own)
        let theirs = || OpenOptions::new().read(true).write(true).open(dir.join(LOCK_FILE)).unwrap();
        let looked = std::cell::Cell::new(false);
        let meanwhile = || {
            assert!(theirs().try_lock().is_err());
            looked.set(true);
        };
        let write = |_: &Path, lines: &[u8]| journal.replace(lines, &meanwhile);
        read_and_shorten_with(MAX_READ, &journal, &mut ReadTo::default(), &write).unwrap();
        assert!(looked.get());

        // and adding waits while another process shortens it
        std::thread::scope(|scope| {
            let held = theirs();
            held.lock().unwrap();
            let (added, done) = std::sync::mpsc::channel();
            scope.spawn(|| {
                let added = added;
                added.send(append(&journal, &[written("b.jpg", 1)]).is_ok())
            });
            assert!(done.recv_timeout(std::time::Duration::from_millis(200)).is_err());
            drop(held);
            assert_eq!(done.recv(), Ok(true));
        });
    }

    /// On a disk that takes `SHOT.xmp` for `shot.xmp`, the names of another photo's export are taken in either spelling.
    #[test]
    fn a_name_in_another_letter_case_is_taken_when_the_disk_says_so() {
        let made_from = MadeFrom { hash: Hash128(1), proxy: false };
        let ours = Written::new(PhotoId(1), made_from, &[("shot.jpg", b"x"), ("shot.xmp", b"y")]).unwrap();
        let known = KnownExports::default();
        known.save(ours);
        let (one, other): (&dyn Fn(&str, &str) -> bool, &dyn Fn(&str, &str) -> bool) = (&|_, _| true, &|_, _| false);
        let taken = |image: &str, exists: bool, same_file, photo| {
            let files = [image.to_owned(), "SHOT.xmp".to_owned()];
            known.target(&files, Disk { publish_new: None, exists: &|_| exists, same_file }, PhotoId(photo), true).is_err()
        };
        assert!(taken("SHOT.png", false, one, 2), "the sidecar's name");
        assert!(taken("SHOT.jpg", true, one, 2), "the image's name");
        assert!(!taken("SHOT.png", false, other, 2), "two files on this disk");
        assert!(!taken("SHOT.png", false, one, 1), "the same photo's");
        assert!(!taken("SHOT.png", true, one, 2), "an image nobody is known to have written");

        // the last export of the file counts, in whichever spelling
        let image = |photo, name| Written::new(PhotoId(photo), made_from, &[(name, b"x")]).unwrap();
        known.save(image(2, "SHOT.jpg"));
        assert!(taken("shot.jpg", true, one, 1), "another photo's since");
        assert!(!taken("shot.jpg", true, other, 1), "two files on this disk");
        known.save(image(1, "shot.jpg"));
        assert!(!taken("shot.jpg", true, one, 1), "ours again");
    }

    /// Two photos' images in one folder have one sidecar: it is the one's that wrote it last.
    #[test]
    fn a_sidecar_is_the_photo_s_that_wrote_it_last() {
        let made_from = MadeFrom { hash: Hash128(1), proxy: false };
        let export = |photo, image| Written::new(PhotoId(photo), made_from, &[(image, b"x".as_slice()), ("shot.xmp", b"y")]).unwrap();
        let disk = Disk { publish_new: None, exists: &|_| true, same_file: &|_, _| false };
        let known = KnownExports::default();
        let taken = |image: &str, photo| known.target(&[image.to_owned(), "shot.xmp".to_owned()], disk, PhotoId(photo), true).is_err();
        known.save(export(1, "shot.jpg"));
        assert!(!taken("shot.jpg", 1));
        known.save(export(2, "shot.png"));
        assert!(taken("shot.jpg", 1), "its image is there as it was, its sidecar is the other's now");
        assert!(!taken("shot.png", 2));
        known.save(export(1, "shot.jpg"));
        assert!(!taken("shot.jpg", 1) && taken("shot.png", 2));
    }

    #[test]
    fn a_sidecar_owner_survives_replay_and_compaction_after_its_image_is_overwritten() {
        let dir = crate::tests::TestDir::new("export-record-sidecar");
        let journal = journal(&dir).unwrap();
        let made_from = MadeFrom { hash: Hash128(1), proxy: false };
        let first = Written::new(PhotoId(1), made_from, &[("shot.jpg", b"a"), ("shot.xmp", b"first")]).unwrap();
        let second = Written::new(PhotoId(2), made_from, &[("shot.png", b"b"), ("shot.xmp", b"second")]).unwrap();
        // These are legacy rows, where the image-only overwrite did not mention the surviving sidecar.
        append(&journal, &[first, second]).unwrap();
        append(&journal, &vec![written("shot.png", 2); 1100]).unwrap();
        let disk = Disk::with_exists(&|_| true);
        let check = |rows: Vec<Written>| {
            let mut exports = Exports::default();
            rows.into_iter().for_each(|row| exports.add(row));
            assert_eq!(exports.get("shot.png", disk), Some(&written("shot.png", 2)));
            let (_, owner) = exports.latest("shot.xmp", disk).unwrap();
            assert_eq!(owner.photo, PhotoId(2));
            assert_eq!(owner.expected("shot.xmp", disk).unwrap().1, hex(hash_bytes(b"second")));
        };
        check(read(&journal, &mut ReadTo::default()).unwrap().exports);
        let write = |_: &Path, lines: &[u8]| journal.replace(lines, &|| {});
        let compacted = read_and_shorten_with(4096, &journal, &mut ReadTo::default(), &write).unwrap();
        assert_eq!(compacted.lines, 4);
        check(compacted.exports);
        check(read(&journal, &mut ReadTo::default()).unwrap().exports);
    }

    #[test]
    fn the_oldest_exports_are_forgotten_first() {
        let mut exports = Exports::default();
        ["a.jpg", "b.jpg", "c.jpg", "a.jpg"].into_iter().for_each(|path| exports.add(written(path, 1)));
        exports.shorten(3);
        assert!(!exports.discarded);
        exports.shorten(2);
        assert!(exports.discarded);
        assert_eq!(exports.in_order().collect::<Vec<_>>(), [&written("c.jpg", 1), &written("a.jpg", 1)]);
        assert_eq!(exports.files.len(), 2);
    }

    /// The record can't be written: the export counts while the library is open, and is in the record after the next one.
    #[test]
    fn an_export_that_could_not_be_recorded_counts_and_is_recorded_later() {
        let dir = crate::tests::TestDir::new("export-record-unsaved");
        let library = dir.join("library");
        let file = library.join(FILE);
        let one = known_in(&library);
        one.save(written("a.jpg", 1));
        assert!(!file.exists());
        let next = KnownExports { known: Arc::default(), ..one };
        next.refresh();
        assert_eq!(next.get("a.jpg", Disk::native()), Some(written("a.jpg", 1)));

        std::fs::create_dir_all(&library).unwrap();
        let next = KnownExports { journal: known_in(&library).journal, ..next };
        next.save(written("b.jpg", 2));
        let reopened = known_in(&library);
        reopened.refresh();
        assert_eq!(
            [reopened.get("a.jpg", Disk::native()), reopened.get("b.jpg", Disk::native())],
            [Some(written("a.jpg", 1)), Some(written("b.jpg", 2))]
        );
        assert!(lock(&next.unsaved).all.is_empty());
    }

    #[test]
    fn the_last_export_of_a_path_counts_and_a_cut_line_spoils_no_other() {
        let dir = crate::tests::TestDir::new("export-record");
        let file = dir.join(FILE);
        let journal = journal(&dir).unwrap();
        let all = || read(&journal, &mut ReadTo::default()).unwrap();
        let cut = |line: &[u8]| OpenOptions::new().append(true).open(&file).unwrap().write_all(line).unwrap();
        append(&journal, &[written("a.jpg", 1), written("b.jpg", 1)]).unwrap();
        cut(b"{\"path\":\"c");
        append(&journal, &[written("a.jpg", 2)]).unwrap();
        assert_eq!(all().exports, [written("b.jpg", 1), written("a.jpg", 2)]);

        // a line another process is still writing is read once it is whole, and nothing is read twice
        let mut to = ReadTo::default();
        read(&journal, &mut to).unwrap();
        let line = to_lines(&[written("c.jpg", 1)]).unwrap();
        cut(&line[..20]);
        assert_eq!(read(&journal, &mut to).unwrap().exports, []);
        cut(&line[20..]);
        assert_eq!(read(&journal, &mut to).unwrap().exports, [written("c.jpg", 1)]);
        assert_eq!(read(&journal, &mut to).unwrap().exports, []);

        // most of a long record no longer counting, it is written again without that
        append(&journal, &vec![written("a.jpg", 3); 1100]).unwrap();
        // a disk without room for the shorter record: what the long one says still counts, and it is read on from there
        let mut long = ReadTo::default();
        let kept = read_and_shorten_with(MAX_READ, &journal, &mut long, &|_, _| Err(std::io::Error::other("disk full"))).unwrap();
        assert_eq!(kept.exports, [written("b.jpg", 1), written("c.jpg", 1), written("a.jpg", 3)]);
        assert!(!read(&journal, &mut long).unwrap().anew);
        // one longer than is read at once keeps its end
        let length = std::fs::metadata(&file).unwrap().len();
        append(&journal, &[written("d.jpg", 1), written("b.jpg", 1)]).unwrap();
        let all_of_it = [written("c.jpg", 1), written("a.jpg", 3), written("d.jpg", 1), written("b.jpg", 1)];
        let write = safe_file::write_atomic;
        assert_eq!(read_and_shorten_with(length, &journal, &mut ReadTo::default(), &write).unwrap().exports, all_of_it);
        assert_eq!((all().exports, all().lines), (all_of_it.to_vec(), 5));
        // and stays as it is when that can't be read
        append(&journal, &vec![written("a.jpg", 3); 1100]).unwrap();
        let length = std::fs::metadata(&file).unwrap().len();
        cut(&vec![b'x'; length as usize + 1]);
        assert!(!read_and_shorten_with(length, &journal, &mut ReadTo::default(), &|_, _| panic!("written")).unwrap().whole);
        std::fs::remove_file(&file).unwrap();
        journal.make().unwrap();
        append(&journal, &[written("b.jpg", 1), written("c.jpg", 1)]).unwrap();
        append(&journal, &vec![written("a.jpg", 3); 1100]).unwrap();
        let shortened = read_and_shorten(&journal, &mut ReadTo::default()).unwrap();
        assert_eq!(shortened.exports, [written("b.jpg", 1), written("c.jpg", 1), written("a.jpg", 3)]);
        assert_eq!((all().exports, all().lines), (shortened.exports, 4), "its first line and the three exports");

        // one who had read more than that reads all of it, also once it is longer again than what they read
        append(&journal, &vec![written("b.jpg", 4); 20]).unwrap();
        assert!(std::fs::metadata(&file).unwrap().len() > to.at);
        let added = read(&journal, &mut to).unwrap();
        assert!(added.anew);
        assert_eq!(added.exports, [written("c.jpg", 1), written("a.jpg", 3), written("b.jpg", 4)]);

        // and when it was shortened again and the last line they read is back in its place
        let before = std::fs::read(&file).unwrap();
        let exports = &before[to.first.len()..];
        std::fs::write(&file, [Header::line(&journal.id).unwrap().as_slice(), exports].concat()).unwrap();
        assert!(read(&journal, &mut to).unwrap().anew);
        assert!(!read(&journal, &mut to).unwrap().anew);
    }

    pub(in crate::export) mod inspection_fault {
        use std::{cell::RefCell, io, path::Path};

        #[derive(PartialEq, Eq)]
        pub(in crate::export) enum Step {
            Inspect,
            HashChunk,
        }

        type Hook = Box<dyn FnMut(&Path, Step) -> io::Result<()>>;
        thread_local! { static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) }; }

        pub(in crate::export) fn with<T>(hook: Hook, check: impl FnOnce() -> T) -> T {
            struct Clear;
            impl Drop for Clear {
                fn drop(&mut self) {
                    HOOK.take();
                }
            }
            HOOK.replace(Some(hook));
            let _clear = Clear;
            check()
        }

        pub(in crate::export::record) fn check(path: &Path, step: Step) -> io::Result<()> {
            HOOK.with_borrow_mut(|hook| hook.as_mut().map_or(Ok(()), |hook| hook(path, step)))
        }
    }
}
