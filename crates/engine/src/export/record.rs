//! What the library's exports wrote (issue #7309): each file's place, the hash of its content, and what it was made from.
//! [`Conflict::Update`](super::Conflict::Update) replaces a file only when this record says that LightCraft wrote it for
//! the same photo, and the file still has the content written then.
//!
//! The record is `exports.jsonl` in the library: one line per export, the last one of a path counts. Losing it costs
//! nothing but that Update leaves the files it named alone. Without a library on disk it lasts as long as the session.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lightcraft_catalog::PhotoId;
use lightcraft_preview::{Hash128, hash_bytes};
use serde::{Deserialize, Serialize};

use super::place::{Disk, fold_key};

/// The record's file in the library.
pub const FILE: &str = "exports.jsonl";
/// The most exports remembered; the oldest go first. (A few more in memory, so that not every new one looks for the oldest.)
const KEPT: usize = 50_000;
/// A record longer than this, some 200,000 exports, is shortened to what still counts before more is added.
const SHORTEN_AT: u64 = 64 << 20;
/// The most of a record that is read.
const MAX_READ: u64 = 256 << 20;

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
        Some(Self { path: key(path), photo, made_from: made_from.name(), files, beside: Vec::new() })
    }

    /// The record of an export that failed between its files: `written` are there now, the others as the export `before`
    /// left them. It is of nothing the photo could be made from, so it is out of date.
    pub(super) fn unfinished(photo: PhotoId, written: &[(&str, &[u8])], before: Option<&Self>) -> Option<Self> {
        let mut now = Self::new(photo, MadeFrom { hash: Hash128(0), proxy: false }, written)?;
        now.made_from.clear();
        let others = before.into_iter().flat_map(|before| &before.files).filter(|(name, _)| now.files.iter().all(|(new, _)| new != name));
        let others: Vec<_> = others.cloned().collect();
        now.files.extend(others);
        now.beside = before.map(|before| before.beside.clone()).unwrap_or_default();
        now.beside.retain(|(name, _)| now.files.iter().all(|(new, _)| new != name));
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

    /// Whether the file at `path` has the content written then. An export writes files: a link someone put in its place is
    /// theirs, whatever it leads to.
    fn holds(&self, path: &Path) -> bool {
        if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
            return false;
        }
        let name = path.file_name().map(|n| n.to_string_lossy());
        self.ours()
            .find(|(file, _)| name.as_deref() == Some(file.as_str()))
            .is_some_and(|(_, hash)| crate::import_move::hash_file(path).is_ok_and(|now| hex(now) == *hash))
    }

    /// Whether the file at `path` was written with the content `bytes` and still has it.
    pub(super) fn has(&self, path: &str, bytes: &[u8]) -> bool {
        let (name, hash) = (name_of(path), hex(hash_bytes(bytes)));
        self.ours().any(|(file, written)| *file == name && *written == hash) && self.holds(Path::new(path))
    }

    /// Whether nothing else has written any of `files` that are there.
    pub(super) fn untouched(&self, files: &[String]) -> bool {
        files.iter().map(Path::new).all(|path| std::fs::symlink_metadata(path).is_err() || self.holds(path))
    }

    /// Whether every file beside `main` is there as it was written.
    pub(super) fn complete(&self, main: &str) -> bool {
        let folder = Path::new(main).parent().unwrap_or(Path::new(""));
        self.files.iter().all(|(name, _)| self.holds(&folder.join(name)))
    }

    /// Whether `files` (path and content) are what was written then.
    pub(super) fn same_content(&self, files: &[(&str, &[u8])]) -> bool {
        self.files.len() == files.len()
            && self.files.iter().zip(files).all(|((name, hash), (path, bytes))| *name == name_of(path) && *hash == hex(hash_bytes(bytes)))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The last export of each path.
#[derive(Debug, Default)]
struct Exports {
    /// By [`Written::path`], each with its number in the order they were made.
    all: HashMap<String, (u64, Written)>,
    made: u64,
    /// The files of [`Self::all`] by [`fold_key`]: the path, and the number and photo of an export that wrote it. Two photos'
    /// exports may have one sidecar.
    files: HashMap<String, Vec<(String, u64, PhotoId)>>,
}

impl Exports {
    fn add(&mut self, export: Written) {
        self.remove(&export.path);
        self.made += 1;
        for file in export.paths() {
            self.files.entry(fold_key(&file)).or_default().push((file, self.made, export.photo));
        }
        self.all.insert(export.path.clone(), (self.made, export));
        if self.all.len() > KEPT + KEPT / 8 {
            self.shorten(KEPT);
        }
    }

    fn remove(&mut self, path: &str) {
        let Some((made, old)) = self.all.remove(path) else { return };
        for name in old.paths().map(|file| fold_key(&file)) {
            if let Some(files) = self.files.get_mut(&name) {
                files.retain(|(_, by, _)| *by != made);
                if files.is_empty() {
                    self.files.remove(&name);
                }
            }
        }
    }

    /// Forget the oldest but `kept`.
    fn shorten(&mut self, kept: usize) {
        let extra = self.all.len().saturating_sub(kept);
        let oldest: Vec<_> = self.in_order().take(extra).map(|written| written.path.clone()).collect();
        oldest.iter().for_each(|path| self.remove(path));
    }

    fn in_order(&self) -> impl Iterator<Item = &Written> {
        let mut all: Vec<_> = self.all.values().collect();
        all.sort_unstable_by_key(|(made, _)| *made);
        all.into_iter().map(|(_, written)| written)
    }

    /// Whether the export that last wrote the file at `path` was of another photo than `photo`, also under a name in another
    /// letter case or Unicode form that the disk takes for the same.
    fn took(&self, path: &str, disk: Disk<'_>, photo: PhotoId) -> bool {
        let path = key(path);
        let files = self.files.get(&fold_key(&path)).into_iter().flatten();
        let last = files.filter(|(file, ..)| *file == path || (disk.same_file)(file, &path)).max_by_key(|(_, made, _)| *made);
        last.is_some_and(|(_, _, of)| *of != photo)
    }
}

/// [`Exports`] and how much of [`FILE`] they are.
#[derive(Debug, Default)]
struct Known {
    exports: Exports,
    read_to: ReadTo,
}

/// The library's exports, as [`Self::refresh`] found them, and where to record new ones.
#[derive(Clone, Debug, Default)]
pub struct KnownExports {
    /// [`FILE`]. A library that isn't on disk has only [`Self::known`], for as long as it is open.
    file: Option<PathBuf>,
    known: Arc<Mutex<Known>>,
    /// What couldn't be added to [`FILE`]. It counts as long as the library is open, and is added with the next export: else
    /// the photo that had a file before would still count as its owner.
    unsaved: Arc<Mutex<Exports>>,
}

impl KnownExports {
    /// Read what was added to the library's record. The first time that is all of it, which takes a moment: on the export's
    /// own thread.
    pub(super) fn refresh(&self) {
        let Some(file) = &self.file else { return };
        let mut known = lock(&self.known);
        let Known { exports, read_to } = &mut *known;
        match read_and_shorten(file, read_to) {
            Ok(added) => {
                if added.anew {
                    *exports = Exports::default();
                }
                added.exports.into_iter().for_each(|written| exports.add(written));
            }
            Err(e) => log::warn!("{}: {e}; Update leaves files alone whose export it can't find there", file.display()),
        }
        lock(&self.unsaved).in_order().for_each(|written| exports.add(written.clone()));
    }

    /// The last export of `path`.
    pub(super) fn get(&self, path: &str) -> Option<Written> {
        lock(&self.known).exports.all.get(&key(path)).map(|(_, written)| written.clone())
    }

    /// Whether `files` (the image and its sidecars) have a name that an export of another photo than `photo` took: the
    /// image's, or that of a sidecar unless the image is there and no export is known to have written it.
    pub(super) fn of_another(&self, files: &[String], disk: Disk<'_>, photo: PhotoId) -> bool {
        let Some((image, sidecars)) = files.split_first() else { return false };
        let ours = match self.get(image) {
            Some(written) if !written.is_of(photo) => return true,
            written => written.is_some(),
        };
        let exports = &lock(&self.known).exports;
        if (disk.exists)(image) {
            // (also when we wrote it: another photo's export may have since, under another spelling of the name)
            if exports.took(image, disk, photo) {
                return true;
            }
            if !ours {
                return false;
            }
        }
        sidecars.iter().any(|sidecar| exports.took(sidecar, disk, photo))
    }

    /// `export`, with the sidecars that the photo's exports to its path wrote before and that it left there as they were.
    pub(super) fn with_beside(&self, mut export: Written, disk: Disk<'_>) -> Written {
        self.refresh();
        let exports = &lock(&self.known).exports;
        let Some((_, before)) = exports.all.get(&export.path).filter(|(_, before)| before.is_of(export.photo)) else { return export };
        let folder = Path::new(&export.path).parent().unwrap_or(Path::new("")).to_owned();
        for file in before.ours() {
            let path = folder.join(&file.0);
            let new = export.ours().any(|(name, _)| *name == file.0);
            if !new && before.holds(&path) && !exports.took(&path.to_string_lossy(), disk, export.photo) {
                export.beside.push(file.clone());
            }
        }
        export
    }

    /// Record `export` in its library as soon as its files are there: another export may write the same ones next, and the
    /// last of a path counts. That is the library the batch was prepared in, whichever is open by now. Not being able to is
    /// no failure of the export: once the library is opened again, Update then leaves these files alone, and says so.
    pub(super) fn save(&self, export: Written) {
        if let Some(file) = &self.file {
            let mut unsaved = lock(&self.unsaved);
            unsaved.add(export.clone());
            match append(file, unsaved.in_order()) {
                Ok(()) => *unsaved = Exports::default(),
                Err(e) => log::warn!("{}: {e}; the files just exported are known only until LightCraft closes", file.display()),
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
    /// The record's first line, another one each time it is shortened ([`shortened_now`]).
    first: Vec<u8>,
}

impl ReadTo {
    fn is_in(&self, file: &mut std::fs::File) -> std::io::Result<bool> {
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
    /// The last export of each path, in the order they were made.
    exports: Vec<Written>,
    /// How many lines were read.
    lines: usize,
    /// It starts with the record's first line, and isn't only what was added to it.
    anew: bool,
    /// It was read to its end, and doesn't go on after [`MAX_READ`].
    whole: bool,
}

/// The exports in the record at `file` after what was read before, `to`, or all of them when the record was written again
/// since. A line that can't be read (cut off by a crash) is passed over, and a last one without its end is left for later:
/// another process may be writing it.
fn read(file: &Path, to: &mut ReadTo) -> std::io::Result<Added> {
    read_up_to(MAX_READ, file, to)
}

fn read_up_to(limit: u64, file: &Path, to: &mut ReadTo) -> std::io::Result<Added> {
    let mut opened = match std::fs::File::open(file) {
        Ok(opened) => opened,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            *to = ReadTo::default();
            return Ok(Added { anew: true, ..Added::default() });
        }
        Err(e) => return Err(e),
    };
    let anew = to.at == 0 || !to.is_in(&mut opened)?;
    let mut now = if anew { ReadTo::default() } else { to.clone() };
    opened.seek(SeekFrom::Start(now.at))?;
    let mut at = now.at;
    let mut reader = std::io::BufReader::new(opened.take(limit));
    let (mut order, mut lines, mut line) = (HashMap::new(), 0usize, Vec::new());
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
            order.insert(written.path.clone(), (lines, written));
            now.at = at;
            now.line.clone_from(&line);
        }
    }
    let whole = reader.into_inner().limit() > 0;
    *to = now;
    let mut all: Vec<_> = order.into_values().collect();
    all.sort_unstable_by_key(|(line, _)| *line);
    let extra = all.len().saturating_sub(KEPT);
    Ok(Added { exports: all.into_iter().skip(extra).map(|(_, written)| written).collect(), lines, anew, whole })
}

fn to_lines<'a>(exports: impl IntoIterator<Item = &'a Written>) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    for written in exports {
        serde_json::to_writer(&mut out, written)?;
        out.push(b'\n');
    }
    Ok(out)
}

/// The first line of a record that is shortened now, which no other has: one who read the record before sees by it that they
/// have to read all of it, also when the same exports stand in the same places again.
fn shortened_now() -> Vec<u8> {
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let now = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!("{{\"shortened\":\"{now:x}-{:x}-{count:x}\"}}\n", std::process::id()).into_bytes()
}

/// Held while the record is changed: an export's thread may shorten it as another export is added.
static CHANGING: Mutex<()> = Mutex::new(());

/// [`read`], and write the record again without what no longer counts when that is most of it.
fn read_and_shorten(file: &Path, to: &mut ReadTo) -> std::io::Result<Added> {
    read_and_shorten_with(MAX_READ, file, to, &lightcraft_catalog::safe_file::write_atomic)
}

/// All that is new in the record, read `limit` bytes at a time. When a part can't be read, `to` stays: the next read has all of it.
fn read_all(limit: u64, file: &Path, to: &mut ReadTo) -> std::io::Result<Added> {
    let mut now = to.clone();
    let mut all = read_up_to(limit, file, &mut now)?;
    while !all.whole {
        let at = now.at;
        let mut next = read_up_to(limit, file, &mut now)?;
        if !next.anew {
            let again: HashSet<&str> = next.exports.iter().map(|written| written.path.as_str()).collect();
            all.exports.retain(|written| !again.contains(written.path.as_str()));
            all.exports.append(&mut next.exports);
            let extra = all.exports.len().saturating_sub(KEPT);
            next = Added { exports: all.exports.split_off(extra), lines: all.lines + next.lines, anew: all.anew, ..next };
        }
        all = next;
        if now.at == at {
            break; // (no export in all of that)
        }
    }
    *to = now;
    Ok(all)
}

/// [`read_and_shorten`], reading `limit` bytes at a time, with `write` for the shorter record. When it fails, the long one is
/// as good. One that can't be read to its end stays as it is, as the shorter one would lack that.
fn read_and_shorten_with(limit: u64, file: &Path, to: &mut ReadTo, write: &dyn Fn(&Path, &[u8]) -> std::io::Result<()>) -> std::io::Result<Added> {
    let _changing = lock(&CHANGING);
    let added = read_all(limit, file, to)?;
    if !added.anew || !added.whole || added.lines <= 2 * added.exports.len() + 1000 {
        return Ok(added);
    }
    if let Err(e) = write(file, &[shortened_now(), to_lines(&added.exports)?].concat()) {
        log::warn!("{}: can't be shortened: {e}", file.display());
        return Ok(added);
    }
    *to = ReadTo::default();
    read(file, to)
}

fn append<'a>(file: &Path, exports: impl IntoIterator<Item = &'a Written>) -> std::io::Result<()> {
    if std::fs::metadata(file).is_ok_and(|m| m.len() > SHORTEN_AT) {
        read_and_shorten(file, &mut ReadTo::default())?;
    }
    let _changing = lock(&CHANGING);
    let mut opened = std::fs::OpenOptions::new().create(true).append(true).open(file)?;
    // (a line cut off by a crash ends here, so it spoils no other)
    let mut lines = vec![b'\n'];
    lines.extend(to_lines(exports)?);
    opened.write_all(&lines)
}

impl crate::Session {
    /// The record of the open library's exports.
    pub(super) fn known_exports(&mut self) -> KnownExports {
        let library = self.library_generation();
        if self.export_record.library != library {
            self.export_record = ExportRecord { library, ..Default::default() };
        }
        let ExportRecord { known, unsaved, .. } = &self.export_record;
        let file = self.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join(FILE));
        let known = if file.is_some() { Arc::default() } else { known.clone() };
        KnownExports { file, known, unsaved: unsaved.clone() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(path: &str, made_from: u128) -> Written {
        Written::new(PhotoId(1), MadeFrom { hash: Hash128(made_from), proxy: false }, &[(path, b"x")]).unwrap()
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
            known.of_another(&files, Disk { publish_new: None, exists: &|_| exists, same_file }, PhotoId(photo))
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
        let taken = |image: &str, photo| known.of_another(&[image.to_owned(), "shot.xmp".to_owned()], disk, PhotoId(photo));
        known.save(export(1, "shot.jpg"));
        assert!(!taken("shot.jpg", 1));
        known.save(export(2, "shot.png"));
        assert!(taken("shot.jpg", 1), "its image is there as it was, its sidecar is the other's now");
        assert!(!taken("shot.png", 2));
        known.save(export(1, "shot.jpg"));
        assert!(!taken("shot.jpg", 1) && taken("shot.png", 2));
    }

    #[test]
    fn the_oldest_exports_are_forgotten_first() {
        let mut exports = Exports::default();
        ["a.jpg", "b.jpg", "c.jpg", "a.jpg"].into_iter().for_each(|path| exports.add(written(path, 1)));
        exports.shorten(2);
        assert_eq!(exports.in_order().collect::<Vec<_>>(), [&written("c.jpg", 1), &written("a.jpg", 1)]);
        assert_eq!(exports.files.len(), 2);
    }

    /// The record can't be written: the export counts while the library is open, and is in the record after the next one.
    #[test]
    fn an_export_that_could_not_be_recorded_counts_and_is_recorded_later() {
        let dir = crate::tests::TestDir::new("export-record-unsaved");
        let file = dir.join("library").join(FILE);
        let one = KnownExports { file: Some(file.clone()), ..Default::default() };
        one.save(written("a.jpg", 1));
        assert!(!file.exists());
        let next = KnownExports { known: Arc::default(), ..one };
        next.refresh();
        assert_eq!(next.get("a.jpg"), Some(written("a.jpg", 1)));

        std::fs::create_dir_all(dir.join("library")).unwrap();
        next.save(written("b.jpg", 2));
        let reopened = KnownExports { file: Some(file), ..Default::default() };
        reopened.refresh();
        assert_eq!([reopened.get("a.jpg"), reopened.get("b.jpg")], [Some(written("a.jpg", 1)), Some(written("b.jpg", 2))]);
        assert!(lock(&next.unsaved).all.is_empty());
    }

    #[test]
    fn the_last_export_of_a_path_counts_and_a_cut_line_spoils_no_other() {
        let dir = crate::tests::TestDir::new("export-record");
        let file = dir.join(FILE);
        let all = || read(&file, &mut ReadTo::default()).unwrap();
        let cut = |line: &[u8]| std::fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(line).unwrap();
        append(&file, &[written("a.jpg", 1), written("b.jpg", 1)]).unwrap();
        cut(b"{\"path\":\"c");
        append(&file, &[written("a.jpg", 2)]).unwrap();
        assert_eq!(all().exports, [written("b.jpg", 1), written("a.jpg", 2)]);

        // a line another process is still writing is read once it is whole, and nothing is read twice
        let mut to = ReadTo::default();
        read(&file, &mut to).unwrap();
        let line = to_lines(&[written("c.jpg", 1)]).unwrap();
        cut(&line[..20]);
        assert_eq!(read(&file, &mut to).unwrap().exports, []);
        cut(&line[20..]);
        assert_eq!(read(&file, &mut to).unwrap().exports, [written("c.jpg", 1)]);
        assert_eq!(read(&file, &mut to).unwrap().exports, []);

        // most of a long record no longer counting, it is written again without that
        append(&file, &vec![written("a.jpg", 3); 1100]).unwrap();
        // a disk without room for the shorter record: what the long one says still counts, and it is read on from there
        let mut long = ReadTo::default();
        let kept = read_and_shorten_with(MAX_READ, &file, &mut long, &|_, _| Err(std::io::Error::other("disk full"))).unwrap();
        assert_eq!(kept.exports, [written("b.jpg", 1), written("c.jpg", 1), written("a.jpg", 3)]);
        assert!(!read(&file, &mut long).unwrap().anew);
        // one longer than is read at once keeps its end
        let length = std::fs::metadata(&file).unwrap().len();
        append(&file, &[written("d.jpg", 1), written("b.jpg", 1)]).unwrap();
        let all_of_it = [written("c.jpg", 1), written("a.jpg", 3), written("d.jpg", 1), written("b.jpg", 1)];
        let write = lightcraft_catalog::safe_file::write_atomic;
        assert_eq!(read_and_shorten_with(length, &file, &mut ReadTo::default(), &write).unwrap().exports, all_of_it);
        assert_eq!((all().exports, all().lines), (all_of_it.to_vec(), 5));
        // and stays as it is when that can't be read
        append(&file, &vec![written("a.jpg", 3); 1100]).unwrap();
        let length = std::fs::metadata(&file).unwrap().len();
        cut(&vec![b'x'; length as usize + 1]);
        assert!(!read_and_shorten_with(length, &file, &mut ReadTo::default(), &|_, _| panic!("written")).unwrap().whole);
        std::fs::remove_file(&file).unwrap();
        append(&file, &[written("b.jpg", 1), written("c.jpg", 1)]).unwrap();
        append(&file, &vec![written("a.jpg", 3); 1100]).unwrap();
        let shortened = read_and_shorten(&file, &mut ReadTo::default()).unwrap();
        assert_eq!(shortened.exports, [written("b.jpg", 1), written("c.jpg", 1), written("a.jpg", 3)]);
        assert_eq!((all().exports, all().lines), (shortened.exports, 4), "its first line and the three exports");

        // one who had read more than that reads all of it, also once it is longer again than what they read
        append(&file, &vec![written("b.jpg", 4); 20]).unwrap();
        assert!(std::fs::metadata(&file).unwrap().len() > to.at);
        let added = read(&file, &mut to).unwrap();
        assert!(added.anew);
        assert_eq!(added.exports, [written("c.jpg", 1), written("a.jpg", 3), written("b.jpg", 4)]);

        // and when it was shortened again and the last line they read is back in its place
        let before = std::fs::read(&file).unwrap();
        let exports = &before[to.first.len()..];
        std::fs::write(&file, [shortened_now().as_slice(), exports].concat()).unwrap();
        assert!(read(&file, &mut to).unwrap().anew);
        assert!(!read(&file, &mut to).unwrap().anew);
    }
}
