//! Import from a camera or phone that doesn't mount as a disk (PTP/MTP, read through
//! `lightcraft-cameras`): Lightroom's Import from Device for cameras that only talk PTP (issue #1005).
//!
//! The import review and the copy/move pipeline work on files, so a camera's photos are first
//! **fetched** into a staging folder (`<temp>/lightcraft-camera-import/<camera>/`), mirroring the
//! card's folders; the review then opens on them with Move checked, so each one leaves the staging
//! folder once it is verified and catalogued (`import_move`). The folder is outside the library on
//! purpose: a file already inside the library is added where it is, never moved (a library can be
//! a whole drive, so "next to it" isn't always possible). A staged file is the exception: Copy and
//! Move always take it out, also when the destination or the library holds the temp folder (a
//! home folder on Windows does), which the system clears. Only what the library doesn't have yet
//! is fetched:
//!
//! - **Already in the library:** a photo with the same file name (any case), the same byte size and
//!   a capture time within [`SAME_SHOT`] of the camera's date for the file is skipped without
//!   reading it. Cameras date a file when it is written, which can be a couple of seconds after
//!   the EXIF capture time (an X100T: 09:17:10 for a shot captured at 09:17:08). Files the camera
//!   doesn't date are fetched, and the review's content check marks any duplicate among them.
//!   A photo has another name or size in the library when the import renamed it or converted it to
//!   DNG, or when it was renamed since. The staging folder's record ([`MANIFEST`]) also holds a hash
//!   of each file's content, so a file it lists (this camera, path, size and date) is skipped too
//!   while the library has a photo of that content. The path is the one the camera gives: two of its names can be one
//!   name in the staging folder.
//! - **Already staged** (an earlier fetch that was cancelled, or a review that was closed): reused
//!   when the staging folder's record ([`MANIFEST`]) says it came from this camera, at this path,
//!   with the size and date the camera reports for it now, so a second try doesn't read the card
//!   again. Without such a record (no date from the camera, another camera with the same name, a
//!   different shot under the same name and size) it is read again, and so is one that library
//!   photos use only under another path than this one (through a link, say): the import knows a
//!   photo's own file by its stored path alone, and Move would take it away. Anything else in the
//!   staging folder (files no longer on the camera, or now in the library) is removed, except a
//!   file a library photo still uses: that file is its original. (Add in place is refused for
//!   staged files, [`holds_staged`], but a library may already have one, or reach one through a
//!   link that doesn't name the staging folder.)
//! - **Two files for one path** (a camera with two card slots): a file with the same name, size and
//!   date as one already taken is its backup copy, read only when the camera fails to give the
//!   first (a damaged card) and staged in its place; a different one is staged under
//!   a numbered folder (`2/DCIM/100XXX/NAME`), so it keeps its name. Paths are compared ignoring
//!   case, and a file a library photo uses counts as taken unless it is this very file.
//!
//! Every file is written as `<name>.part`, flushed to disk, checked against the size the camera
//! reported, and only then renamed; a failed file leaves nothing behind and the others carry on.
//! Names and folders come from the device, so they are made safe path components first. The
//! staging folders must be real folders of the user's own that no other user can write to (the
//! temp folder can be shared), and nothing is written or removed through a link. Nothing on the camera is ever changed (the
//! session is read-only).

use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use lightcraft_cameras::{CameraFile, Error};
use serde::Serialize;

/// The most a camera's date for a file may differ from the photo's capture time for the two to
/// count as one shot (with the same name and size): cameras date files when they are written.
pub const SAME_SHOT: i64 = 120;

/// The staging folders' parent, in the system's temp folder.
pub const STAGING: &str = "lightcraft-camera-import";

/// Why a staged file is not added in place.
pub const ADD_REFUSED: &str =
    "a camera's staged file is in the temporary folder, which the system clears, so it can't be added in place: use copy or move";

/// Folders a staged file can be below its camera's folder: the card's, and a numbered one.
const STAGED_DEPTH: usize = lightcraft_cameras::MAX_DEPTH + 1;

/// In each staging folder: one JSON line per staged file, written once the file is complete
/// (`{"camera", "path", "card", "size", "created", "hash"}`), so a later fetch reuses only what it can tell is the
/// same file from the same camera. The line stays after the staged file is gone, whichever library is open, and tells
/// whether a library has the camera's file ([`Known::imported`]).
pub const MANIFEST: &str = ".lightcraft-staged";

/// A record larger than this is not read (it would take a card of millions of files).
const MANIFEST_MAX: u64 = 64 << 20;

/// How much of it the lines of files that are gone may take: the rest is for the staged ones.
const HISTORY_MAX: usize = (MANIFEST_MAX / 2) as usize;

/// What the record says about one staged file.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, Serialize)]
struct StagedFile {
    camera: String,
    /// The file's path in the staging folder, `/`-joined.
    path: String,
    /// Its folder and name as the camera gives them; `path` has them made safe and cut, maybe below a numbered folder
    /// (older records have none, and their files are read again).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    card: Option<(String, String)>,
    size: u64,
    created: String,
    /// The hash of its content, as the library keeps one for each photo (older records have none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hash: Option<String>,
    /// True once the staged file is no longer verified on disk (kept only so the library's content
    /// hash still recognises renamed or DNG-converted camera files without claiming the staged path).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    history: bool,
}

/// A camera file as the record tells it from others: its folder and name on the card, size and date.
type CardFile = ((String, String), u64, String);

/// `f` as the record tells it from others, when the camera dates it.
fn card_file(f: &CameraFile) -> Option<CardFile> {
    Some(((f.folder.clone(), f.name.clone()), f.size?, f.created.clone()?))
}

impl StagedFile {
    /// Both are the same file of the same camera at the same staged path, whether its content is known or not.
    fn is(&self, other: &StagedFile) -> bool {
        self.camera == other.camera && self.path == other.path && self.card.is_some() && self.card_file() == other.card_file()
    }

    /// The camera file it was read from (`None` in an older record).
    fn card_file(&self) -> Option<CardFile> {
        Some((self.card.clone()?, self.size, self.created.clone()))
    }
}

/// The lines of `record` that no longer stand for a staged file (those of `on_disk` do), for [`Known::imported`]: each
/// camera file and content once, in the order written, and the newest ones when all would take more than `max` bytes.
/// They are kept whether the open library has the photos or not: another one may, or this one again after a restore.
fn history(record: &[StagedFile], on_disk: &[&StagedFile], max: usize) -> Vec<StagedFile> {
    let content = |e: &StagedFile| Some((e.camera.clone(), e.card_file()?, e.hash.clone()?));
    let mut seen: HashSet<_> = on_disk.iter().filter_map(|e| content(e)).collect();
    let mut size = 0;
    let mut kept: Vec<StagedFile> = record
        .iter()
        .rev()
        .filter(|e| content(e).is_some_and(|c| seen.insert(c)))
        .map(|e| StagedFile { history: true, ..e.clone() })
        .take_while(|e| {
            size += serde_json::to_string(e).map_or(0, |line| line.len() + 1);
            size <= max
        })
        .collect();
    kept.reverse();
    kept
}

/// `path` relative to `dir`, `/`-joined (`None` outside it).
fn rel(dir: &Path, path: &Path) -> Option<String> {
    let r = path.strip_prefix(dir).ok()?;
    let parts: Vec<String> = r.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// The staging folder's record, in the order written: of two lines for one path, the later one is about the file that is
/// there (unreadable or damaged lines are skipped: those files are read again).
fn read_manifest(dir: &Path) -> Vec<StagedFile> {
    let path = dir.join(MANIFEST);
    if std::fs::metadata(&path).map_or(true, |m| !m.is_file() || m.len() > MANIFEST_MAX) {
        return Default::default();
    }
    let Ok(text) = std::fs::read_to_string(&path) else { return Default::default() };
    text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// Rewrite the record with just `entries` (written next to it, then renamed over it). Nothing is written when the
/// staging folder or its parent has become a link ([`real_folders`]).
fn write_manifest(dir: &Path, entries: &[&StagedFile]) {
    if !real_folders(dir) {
        return;
    }
    let mut text = String::new();
    for e in entries {
        if let Ok(line) = serde_json::to_string(e) {
            text.push_str(&line);
            text.push('\n');
        }
    }
    let tmp = dir.join(format!("{MANIFEST}.tmp"));
    // a leftover is removed, and the new one made afresh: never written through a link
    let _ = std::fs::remove_file(&tmp);
    let written = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).and_then(|mut f| f.write_all(text.as_bytes()));
    if written.is_ok() {
        let _ = std::fs::rename(&tmp, dir.join(MANIFEST));
    }
}

/// Add one complete file to the record (best effort: without it the file is only read again).
fn record(dir: &Path, e: &StagedFile) {
    let Ok(line) = serde_json::to_string(e) else { return };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(MANIFEST)) {
        let _ = writeln!(f, "{line}").and_then(|_| f.sync_data());
    }
}

/// The record for `f` staged at `path` from `camera`, when the camera dates the file (without a
/// date a different shot of the same name and size can't be told apart).
fn identity(camera: &str, dir: &Path, f: &CameraFile, path: &Path) -> Option<StagedFile> {
    let (card, size, created) = card_file(f)?;
    Some(StagedFile { camera: camera.to_string(), path: rel(dir, path)?, card: Some(card), size, created, hash: None, history: false })
}

/// What a camera can do for an import: [`lightcraft_cameras::Session`], or a fake in tests.
pub trait Source {
    fn files(&self, cancel: &AtomicBool, found: &mut dyn FnMut(usize)) -> Result<Vec<CameraFile>, Error>;
    fn copy_to(&self, file: &CameraFile, out: &mut dyn Write, cancel: &AtomicBool, progress: &mut dyn FnMut(u64)) -> Result<u64, Error>;
}

impl Source for lightcraft_cameras::Session {
    fn files(&self, cancel: &AtomicBool, found: &mut dyn FnMut(usize)) -> Result<Vec<CameraFile>, Error> {
        lightcraft_cameras::Session::files(self, cancel, found)
    }
    fn copy_to(&self, file: &CameraFile, out: &mut dyn Write, cancel: &AtomicBool, progress: &mut dyn FnMut(u64)) -> Result<u64, Error> {
        lightcraft_cameras::Session::copy_to(self, file, out, cancel, progress)
    }
}

/// The library's photos as (file name in lower case, byte size, capture time in seconds), for
/// [`Known::has`]. Photos in Recently Deleted and browsed (Local) photos don't count: importing
/// their file again is how a deleted photo is restored.
#[derive(Default)]
pub struct Known {
    photos: HashSet<(String, u64)>,
    times: std::collections::HashMap<(String, u64), Vec<i64>>,
    /// The content hashes of those photos, and of the raws that the DNGs among them were made from.
    contents: HashSet<String>,
    /// Staging-folder files that library photos use as their originals: never cleaned away. As
    /// stored and, when they exist, with links resolved (macOS's temp folder is under `/var`, a
    /// link to `/private/var`), each as a [`path_key`].
    in_use: HashSet<String>,
    /// The stored paths of those photos, spelled as they are: what an import matches a file by.
    stored: HashSet<String>,
    /// The other library photos, whose files may be staged ones reached through a link, and those of `in_use` whose
    /// stored paths couldn't be resolved.
    linked: Linked,
}

/// Library photos whose stored paths don't name a staging folder, or name one but couldn't be resolved
/// ([`Known::uses`]). Such a path can still lead to a staged file, through a link to its folder or
/// above the staging folder. The disk is asked only about photos with the file
/// name of a staged file that is there, and remembered ([`Known::ask_again`]): a library can hold
/// thousands of photos on a network share. (A link to the file itself under another name isn't
/// noticed.)
#[derive(Default)]
struct Linked {
    /// The stored paths, by file name in lower case.
    paths: HashMap<String, Vec<String>>,
    found: RefCell<Found>,
}

/// What the disk said so far about [`Linked`] photos.
#[derive(Default)]
struct Found {
    /// By file name in lower case: where the photos of that name really are, each as a [`path_key`].
    files: HashMap<String, HashSet<String>>,
    /// Whether a photo's folder can be reached: one on a drive that is away is asked about once,
    /// not once per photo.
    folders: HashMap<PathBuf, bool>,
    /// Where photos were before the disk was asked again ([`Known::ask_again`]): a file one of them had stays theirs.
    before: HashSet<String>,
}

impl Linked {
    fn add(&mut self, path: &str) {
        if let Some(name) = Path::new(path).file_name() {
            self.paths.entry(path_key(Path::new(name))).or_default().push(path.to_string());
        }
    }

    /// One of the photos is the file that really is at `real`. When `cancel` is set before every photo of that name was
    /// asked about, it may be: `true`, and nothing is remembered.
    fn reaches(&self, real: &Path, cancel: &AtomicBool) -> bool {
        let Some(name) = real.file_name().map(|n| path_key(Path::new(n))) else { return false };
        let Some(paths) = self.paths.get(&name) else { return false };
        let Found { files, folders, before } = &mut *self.found.borrow_mut();
        if before.contains(&path_key(real)) {
            return true;
        }
        if let Some(places) = files.get(&name) {
            return places.contains(&path_key(real));
        }
        let mut places = HashSet::new();
        for path in paths.iter().map(Path::new) {
            if cancel.load(Ordering::Relaxed) {
                return true;
            }
            let folder = path.parent().unwrap_or(path);
            if !*folders.entry(folder.to_path_buf()).or_insert_with(|| folder.is_dir()) {
                continue;
            }
            if cancel.load(Ordering::Relaxed) {
                return true;
            }
            if let Ok(place) = path.canonicalize() {
                places.insert(path_key(&place));
            }
        }
        let used = places.contains(&path_key(real));
        files.insert(name, places);
        used
    }
}

impl Known {
    pub fn of(catalog: &lightcraft_catalog::Catalog) -> Known {
        let mut k = Known::default();
        for p in catalog.photos() {
            if !p.deleted && !p.local {
                k.add(&p.file_name, p.file_size, p.captured.as_deref());
                k.contents.extend(p.content_hash.as_deref().into_iter().chain(p.imported_raw_hash()).map(str::to_string));
            }
            // every photo that has its file in a staging folder, also in Recently Deleted (restoring
            // it needs the file) and browsed ones
            if let lightcraft_catalog::Source::File { path } = &p.source {
                if Path::new(path).components().any(|c| c.as_os_str().eq_ignore_ascii_case(STAGING)) {
                    k.uses(Path::new(path));
                } else {
                    k.linked.add(path);
                }
            }
        }
        k
    }

    /// A library photo uses the file at `path` as its original.
    pub fn uses(&mut self, path: &Path) {
        match path.canonicalize() {
            Ok(real) => {
                self.in_use.insert(path_key(&real));
            }
            // it may go through a link that is away now, also one above the staging folder: asked about again with the
            // linked photos
            Err(_) => self.linked.add(&path.to_string_lossy()),
        }
        self.in_use.insert(path_key(path));
        self.stored.insert(path.to_string_lossy().into_owned());
    }

    /// A library photo's stored path is `path`, spelled the same: only then does an import of `path` know the file for
    /// that photo's own, and leave it where it is.
    fn stored_as(&self, path: &Path) -> bool {
        self.stored.contains(path.to_string_lossy().as_ref())
    }

    /// A library photo uses the file at `path` (as given or with links resolved, on either side), or may use it when
    /// `cancel` ended the search.
    fn in_use(&self, path: &Path, cancel: &AtomicBool) -> bool {
        #[cfg(test)]
        tests::looked_up(cancel);
        self.in_use.contains(&path_key(path))
            || path.canonicalize().is_ok_and(|real| self.in_use.contains(&path_key(&real)) || self.linked.reaches(&real, cancel))
    }

    /// Ask the disk again about photos reached through a link: a folder that was away may be back. A file found to be a
    /// photo's stays one, also when its folder is away by now.
    fn ask_again(&self) {
        let found = &mut *self.linked.found.borrow_mut();
        found.folders.clear();
        found.before.extend(found.files.drain().flat_map(|(_, places)| places));
    }

    pub fn add(&mut self, file_name: &str, size: u64, captured: Option<&str>) {
        let key = (file_name.to_lowercase(), size);
        if let Some(t) = captured.and_then(lightcraft_cameras::local_seconds) {
            self.times.entry(key.clone()).or_default().push(t);
        }
        self.photos.insert(key);
    }

    /// The library has this camera file: same name and size, and a capture time within
    /// [`SAME_SHOT`] of the camera's date. Without a size or a date on either side, it doesn't
    /// (the file is fetched, and the review's content check decides).
    pub fn has(&self, f: &CameraFile) -> bool {
        let (Some(size), Some(when)) = (f.size, f.created.as_deref().and_then(lightcraft_cameras::local_seconds)) else {
            return false;
        };
        let key = (f.name.to_lowercase(), size);
        self.photos.contains(&key) && self.times.get(&key).is_some_and(|ts| ts.iter().any(|t| t.abs_diff(when) <= SAME_SHOT as u64))
    }

    /// The library has a photo with the content of the recorded file `e`, under whatever name.
    fn imported(&self, e: &StagedFile) -> bool {
        e.hash.as_ref().is_some_and(|hash| self.contents.contains(hash))
    }
}

/// A fetch in progress, for its activity row (read from another thread).
#[derive(Default)]
pub struct Progress {
    pub cancel: Arc<AtomicBool>,
    /// Files listed on the camera so far.
    pub listed: AtomicU64,
    /// Bytes to fetch and fetched (the reused and skipped files aren't counted).
    pub bytes_total: AtomicU64,
    pub bytes_done: AtomicU64,
    /// Files to fetch and fetched.
    pub files_total: AtomicU64,
    pub files_done: AtomicU64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Failure {
    pub name: String,
    pub error: String,
    /// The copy couldn't be written to the staging folder (a full disk, no permission), as opposed
    /// to the camera not giving the file. Not part of the automation result: `error` says it.
    #[serde(skip)]
    pub write: bool,
}

/// What a fetch did.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Fetched {
    /// The staged files to review, in the camera's order (fetched now, or reused).
    pub staged: Vec<String>,
    pub fetched: usize,
    pub reused: usize,
    /// Skipped: the library already has them.
    pub known: usize,
    /// Skipped: not a photo or video LightCraft imports (the camera's database files, …).
    pub unsupported: usize,
    /// Backup copies of a shot already taken (the other card slot): no staged file of their own,
    /// read only when the camera fails to give that shot.
    pub copies: usize,
    pub failed: Vec<Failure>,
    /// Bytes read from the camera.
    pub bytes: u64,
    /// The staging folder.
    pub folder: String,
}

/// The system's temp folder. `None` on the web, where asking for it panics.
fn temp_dir() -> Option<PathBuf> {
    (!cfg!(target_arch = "wasm32")).then(std::env::temp_dir)
}

/// Where a camera's photos are staged: `<temp>/lightcraft-camera-import/<camera>`.
pub fn staging_dir(camera: &str) -> Result<PathBuf, Error> {
    temp_dir().map(|t| t.join(STAGING).join(safe_component(camera))).ok_or(Error::Unsupported)
}

/// `path` is in a camera's staging folder ([`staging_dir`]): a Copy or Move import takes it out
/// even when the destination or the library holds the temp folder, which the system clears.
/// Judged by where the file really is (`..` and links resolved): a path that only passes through
/// the staging folder is not staged, and neither is one that can't be resolved.
pub(crate) fn is_staged(path: &Path) -> bool {
    let Some(temp) = temp_dir() else { return false };
    match (path.canonicalize(), temp.join(STAGING).canonicalize()) {
        (Ok(file), Ok(staging)) => file.starts_with(staging),
        _ => false,
    }
}

/// [`is_staged`], asking the disk only about a path that names the staging folder: an import can
/// list thousands of files on a network share.
pub fn holds_staged(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str().eq_ignore_ascii_case(STAGING)) && is_staged(path)
}

/// A device-supplied name as one safe file name: no separators, no characters Windows forbids, no
/// control characters, no trailing dots or spaces, not `.`/`..` or a reserved device name, at most
/// 120 characters. Never empty. For a folder name; a file name goes through [`safe_file_name`].
pub fn safe_component(name: &str) -> String {
    clean(name, false)
}

/// [`safe_component`] for a file name: one longer than 120 characters is cut in its stem, so a
/// short extension (up to 16 characters) stays and the file is still known as the kind it is.
pub fn safe_file_name(name: &str) -> String {
    clean(name, true)
}

fn clean(name: &str, keep_extension: bool) -> String {
    const MAX: usize = 120;
    const MAX_EXTENSION: usize = 16;
    let mut chars: Vec<char> =
        name.chars().map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') { '_' } else { c }).collect();
    if chars.len() > MAX {
        let dot = chars.iter().rposition(|&c| c == '.').filter(|&at| keep_extension && at > 0 && chars.len() - at - 1 <= MAX_EXTENSION);
        match dot {
            Some(at) => {
                let ext = chars.split_off(at);
                chars.truncate(MAX - ext.len());
                chars.extend(ext);
            }
            None => chars.truncate(MAX),
        }
    }
    let mut s: String = chars.into_iter().collect();
    while s.ends_with(['.', ' ']) {
        s.pop();
    }
    let s = s.trim_start().to_string();
    let stem = s.split('.').next().unwrap_or_default().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes().get(3).is_some_and(u8::is_ascii_digit));
    if s.is_empty() || s == "." || s == ".." {
        "_".into()
    } else if reserved {
        format!("_{s}")
    } else {
        s
    }
}

/// Where camera file `f` is staged under `dir`: its folders (each made safe, at most
/// [`lightcraft_cameras::MAX_DEPTH`]) and name.
pub fn staged_path(dir: &Path, f: &CameraFile) -> PathBuf {
    let mut p = dir.to_path_buf();
    for part in f.folder.split(['/', '\\']).filter(|s| !s.is_empty()).take(lightcraft_cameras::MAX_DEPTH) {
        p.push(safe_component(part));
    }
    p.push(safe_file_name(&f.name));
    p
}

/// A staged path as compared with another: ignoring case, as some file systems do.
fn path_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// The record's `/`-joined `rel` below `dir`.
fn joined(dir: &Path, rel: &str) -> PathBuf {
    rel.split('/').fold(dir.to_path_buf(), |p, part| p.join(part))
}

/// A camera file to stage.
struct Wanted {
    file: CameraFile,
    path: PathBuf,
    /// The same shot listed again (the other card slot).
    backups: Vec<CameraFile>,
}

/// The first place under `dir` for camera file `f` that is neither `taken` nor a file a library photo uses: its folders on
/// the card, else those in a numbered folder. `next` is the number to try for a path, so a listing of one name isn't
/// quadratic. (Once `cancel` is set the library is no longer asked, and nothing may be written there.)
fn free_place(dir: &Path, f: &CameraFile, taken: &HashSet<String>, known: &Known, next: &mut HashMap<String, u32>, cancel: &AtomicBool) -> PathBuf {
    let mut path = staged_path(dir, f);
    let base_key = path_key(&path);
    while taken.contains(&path_key(&path)) || !cancel.load(Ordering::Relaxed) && known.in_use(&path, cancel) {
        let n = next.entry(base_key.clone()).or_insert(2);
        path = staged_path(&dir.join(n.to_string()), f);
        *n += 1;
    }
    path
}

/// Where each of camera `files` is staged under `dir` (see the module docs), and how many of them
/// are backup copies. `used` are the records of the staged files library photos use.
fn place(dir: &Path, camera: &str, files: Vec<CameraFile>, known: &Known, used: &[&StagedFile], cancel: &AtomicBool) -> (Vec<Wanted>, usize) {
    // this camera's used files, by the card's path, size and date. Only one a photo stores
    // under this very path, not one it reaches through a link (also one above the staging folder): the import knows a
    // staged file for a photo's own by its stored path, and would move this one away from it. That shot is read again,
    // into a place of its own.
    let mut originals: HashMap<CardFile, PathBuf> = HashMap::new();
    for e in used.iter().filter(|e| e.camera == camera) {
        // (the caller asks too, and drops what there is)
        if cancel.load(Ordering::Relaxed) {
            return (Vec::new(), 0);
        }
        #[cfg(test)]
        tests::looked_up(cancel);
        if !known.stored_as(&joined(dir, &e.path)) {
            continue;
        }
        originals.extend(e.card_file().map(|file| (file, joined(dir, &e.path))));
    }
    let mut wanted: Vec<Wanted> = Vec::new();
    let mut copies = 0;
    let mut taken = HashSet::new();
    // each shot's place in `wanted`
    let mut shots: HashMap<_, usize> = HashMap::new();
    let mut next: HashMap<String, u32> = HashMap::new();
    for f in files {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let shot = f.size.zip(f.created.clone()).map(|(size, created)| (f.folder.to_lowercase(), f.name.to_lowercase(), size, created));
        if let Some(shot) = shot {
            match shots.entry(shot) {
                Entry::Occupied(first) => {
                    if let Some(w) = wanted.get_mut(*first.get()) {
                        w.backups.push(f);
                    }
                    copies += 1;
                    continue;
                }
                Entry::Vacant(e) => {
                    e.insert(wanted.len());
                }
            }
        }
        let original = card_file(&f).and_then(|file| originals.get(&file)).filter(|p| !taken.contains(&path_key(p)) && already_staged(&f, p));
        let path = match original {
            Some(p) => p.clone(),
            None => free_place(dir, &f, &taken, known, &mut next, cancel),
        };
        taken.insert(path_key(&path));
        wanted.push(Wanted { file: f, path, backups: Vec::new() });
    }
    (wanted, copies)
}

/// Fetch what the library doesn't have from `source` (camera `camera`) into `dir` (see the module
/// docs).
pub fn fetch(source: &dyn Source, camera: &str, known: &Known, dir: &Path, progress: &Progress) -> Result<Fetched, Error> {
    let cancel = progress.cancel.clone();
    let go_on = || if cancel.load(Ordering::Relaxed) { Err(Error::Cancelled) } else { Ok(()) };
    own_staging(dir)?;
    let files = source.files(&cancel, &mut |n| progress.listed.store(n as u64, Ordering::Relaxed))?;
    // a ✕ that came as the listing ended: nothing is cleaned away
    go_on()?;
    let mut out = Fetched { folder: dir.to_string_lossy().to_string(), ..Default::default() };
    let record_lines = read_manifest(dir);
    let manifest: HashMap<&str, &StagedFile> = record_lines.iter().filter(|e| !e.history).map(|e| (e.path.as_str(), e)).collect();
    let in_library: HashSet<CardFile> =
        record_lines.iter().filter(|e| e.camera == camera && known.imported(e)).filter_map(StagedFile::card_file).collect();
    let mut new = Vec::new();
    for f in files {
        if !crate::import::is_supported(Path::new(&f.name)) {
            out.unsupported += 1;
        } else if known.has(&f) || card_file(&f).is_some_and(|file| in_library.contains(&file)) {
            out.known += 1;
        } else {
            new.push(f);
        }
    }
    let used: Vec<&StagedFile> =
        manifest.values().copied().take_while(|_| go_on().is_ok()).filter(|e| known.in_use(&joined(dir, &e.path), &cancel)).collect();
    go_on()?;
    let (mut wanted, copies) = place(dir, camera, new, known, &used, &cancel);
    out.copies = copies;
    // a ✕ while a slow drive was asked about the library's photos: not every answer is in
    go_on()?;
    clean_staging(dir, &wanted.iter().map(|w| w.path.clone()).collect(), known, &cancel);
    // what can be reused: staged, complete, and recorded as this very file from this camera; not one that photos use only
    // under another path, also one that turns out to now that the cleanup asked the disk again (see `place`)
    let reusable: Vec<bool> = wanted
        .iter()
        .map(|w| {
            go_on()?;
            Ok(identity(camera, dir, &w.file, &w.path).is_some_and(|id| manifest.get(id.path.as_str()).is_some_and(|e| e.is(&id)))
                && already_staged(&w.file, &w.path)
                && (known.stored_as(&w.path) || !known.in_use(&w.path, &cancel)))
        })
        .collect::<Result<_, Error>>()?;
    // a place that turns out to hold a library photo's file is not written over either
    let mut taken: HashSet<String> = wanted.iter().map(|w| path_key(&w.path)).collect();
    let mut next = HashMap::new();
    for (w, _) in wanted.iter_mut().zip(&reusable).filter(|(_, reuse)| !**reuse) {
        go_on()?;
        if known.in_use(&w.path, &cancel) {
            w.path = free_place(dir, &w.file, &taken, known, &mut next, &cancel);
            taken.insert(path_key(&w.path));
        }
    }
    if dir.is_dir() {
        // keep the record to what is still staged and reusable, and to the files library photos use
        // (wanted now or not: once such a photo is deleted, a fetch finds its file again)
        let staged: Vec<&StagedFile> =
            wanted.iter().zip(&reusable).filter(|(_, r)| **r).filter_map(|(w, _)| manifest.get(rel(dir, &w.path)?.as_str()).copied()).collect();
        let listed: HashSet<&str> = staged.iter().map(|e| e.path.as_str()).collect();
        // (asked again: a photo reached through a link may have turned up since the places were chosen)
        let others: Vec<&StagedFile> = manifest
            .values()
            .copied()
            .take_while(|_| go_on().is_ok())
            .filter(|e| !listed.contains(e.path.as_str()) && known.in_use(&joined(dir, &e.path), &cancel))
            .collect();
        go_on()?;
        // and, before those (another file may be staged at the same path by now), what was read earlier
        let on_disk: Vec<&StagedFile> = staged.into_iter().chain(others).collect();
        let history = history(&record_lines, &on_disk, HISTORY_MAX);
        let keep: Vec<&StagedFile> = history.iter().chain(on_disk).collect();
        write_manifest(dir, &keep);
    }
    let to_fetch: Vec<&Wanted> = wanted.iter().zip(&reusable).filter(|(_, r)| !**r).map(|(w, _)| w).collect();
    progress.files_total.store(to_fetch.len() as u64, Ordering::Relaxed);
    progress.bytes_total.store(to_fetch.iter().filter_map(|w| w.file.size).fold(0u64, u64::saturating_add), Ordering::Relaxed);
    for (w, reuse) in wanted.iter().zip(reusable) {
        let (f, path) = (&w.file, &w.path);
        go_on()?;
        if reuse {
            out.reused += 1;
            out.staged.push(path.to_string_lossy().to_string());
            continue;
        }
        let before = progress.bytes_done.load(Ordering::Relaxed);
        match fetch_shot(source, w, dir, &cancel, &mut |n| progress.bytes_done.store(before.saturating_add(n), Ordering::Relaxed)) {
            Ok((n, hash)) => {
                if let Some(id) = identity(camera, dir, f, path) {
                    record(dir, &StagedFile { hash: Some(hash), ..id });
                }
                out.fetched += 1;
                out.bytes = out.bytes.saturating_add(n);
                out.staged.push(path.to_string_lossy().to_string());
            }
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(e) => out.failed.push(Failure { name: f.name.clone(), error: e.to_string(), write: matches!(e, Error::Write(_)) }),
        }
        progress.bytes_done.store(before.saturating_add(f.size.unwrap_or(0)), Ordering::Relaxed);
        progress.files_done.fetch_add(1, Ordering::Relaxed);
    }
    Ok(out)
}

/// [`fetch_one`] of the wanted file, or, when the camera fails to give it, of its backup copies in
/// turn; the first failure when none can be read.
fn fetch_shot(source: &dyn Source, w: &Wanted, dir: &Path, cancel: &AtomicBool, progress: &mut dyn FnMut(u64)) -> Result<(u64, String), Error> {
    let mut first = None;
    for f in std::iter::once(&w.file).chain(&w.backups) {
        match fetch_one(source, f, dir, &w.path, cancel, progress) {
            Err(Error::Device(m)) => {
                first.get_or_insert(m);
            }
            r => return r,
        }
    }
    Err(Error::Device(first.unwrap_or_default()))
}

/// A complete earlier copy is staged at `path` (its size is the camera's).
fn already_staged(f: &CameraFile, path: &Path) -> bool {
    f.size.is_some_and(|size| std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == size))
}

/// Make sure `dir` and its parent (`lightcraft-camera-import`) are real folders, made when missing,
/// that belong to the user and no other user can write to (on Unix new ones are the user's alone):
/// the temp folder can be shared, and a link or folder someone else put there must not have the
/// fetch write or delete through it.
fn own_staging(dir: &Path) -> Result<(), Error> {
    for d in [dir.parent(), Some(dir)].into_iter().flatten() {
        match std::fs::symlink_metadata(d) {
            Ok(m) if !m.file_type().is_dir() => return Err(Error::Write(format!("{}: not a folder", d.display()))),
            Ok(m) => {
                #[cfg(unix)]
                if std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o022 != 0 {
                    return Err(Error::Write(format!("{}: other users can write to it", d.display())));
                }
                let _ = m;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut b = std::fs::DirBuilder::new();
                b.recursive(true);
                #[cfg(unix)]
                std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
                b.create(d).map_err(|e| Error::Write(e.to_string()))?;
            }
            Err(e) => return Err(Error::Write(e.to_string())),
        }
        #[cfg(unix)]
        if !owned(d) {
            return Err(Error::Write(format!("{}: the folder belongs to another user", d.display())));
        }
    }
    Ok(())
}

/// Folder `d` belongs to the user running this: a file made in it has the folder's owner. (No
/// safe std call gives the process's own user, but a new file carries it. A folder the user can't
/// write in doesn't count as theirs.)
#[cfg(unix)]
fn owned(d: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let probe = d.join(format!(".lightcraft-owner-{}", std::process::id()));
    let Ok(file) = std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) else { return false };
    let mine = file.metadata().map(|m| m.uid());
    drop(file);
    let _ = std::fs::remove_file(&probe);
    let theirs = std::fs::symlink_metadata(d).map(|m| m.uid());
    matches!((mine, theirs), (Ok(a), Ok(b)) if a == b)
}

/// `dir` and its parent are real folders, not links.
fn real_folders(dir: &Path) -> bool {
    [dir.parent(), Some(dir)].into_iter().all(|d| d.is_some_and(|d| d.symlink_metadata().is_ok_and(|m| m.file_type().is_dir())))
}

/// Every folder between `dir` and `folder` that exists already is a real folder, not a link: a
/// file made below it stays in `dir`. Missing folders are fine (they are made as real folders).
fn no_links_below(dir: &Path, folder: &Path) -> bool {
    let Ok(folders) = folder.strip_prefix(dir) else { return false };
    let mut at = dir.to_path_buf();
    for c in folders.components() {
        at.push(c);
        match at.symlink_metadata() {
            Ok(m) if m.file_type().is_dir() => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            _ => return false,
        }
    }
    true
}

/// Hashes what is written to `out`.
struct Hashed<W> {
    out: W,
    hash: lightcraft_preview::Hasher128,
}

impl<W: Write> Write for Hashed<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let n = self.out.write(bytes)?;
        self.hash.update(bytes.get(..n).unwrap_or(bytes));
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

/// Copy one file to `path` in staging folder `dir`: into `<path>.part`, synced, size-checked, then
/// renamed into place. Returns its size and the hash of its content.
fn fetch_one(
    source: &dyn Source,
    f: &CameraFile,
    dir: &Path,
    path: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<(u64, String), Error> {
    let write = |e: std::io::Error| Error::Write(e.to_string());
    if let Some(parent) = path.parent() {
        if !no_links_below(dir, parent) {
            return Err(Error::Write(format!("{}: a link where a folder should be", parent.display())));
        }
        std::fs::create_dir_all(parent).map_err(write)?;
    }
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let r = (|| {
        // a leftover is removed, and the new one made afresh: never written through a link
        let _ = std::fs::remove_file(&part);
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&part).map_err(write)?;
        let (n, hash) = {
            let buf = std::io::BufWriter::with_capacity(1 << 20, &mut file);
            let mut buf = Hashed { out: buf, hash: Default::default() };
            let n = source.copy_to(f, &mut buf, cancel, progress)?;
            buf.flush().map_err(write)?;
            (n, buf.hash.finish().to_string())
        };
        file.sync_all().map_err(write)?;
        if let Some(size) = f.size
            && n != size
        {
            return Err(Error::Device(format!("read {n} of {size} bytes")));
        }
        drop(file);
        std::fs::rename(&part, path).map_err(write)?;
        Ok((n, hash))
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    r
}

/// Remove what an earlier fetch left in `dir` that isn't wanted now (leftover `.part` files, files
/// no longer on the camera or now in the library), then empty folders. Only regular files inside
/// `dir` are touched, and only when `dir` is a staging folder of ours
/// (`lightcraft-camera-import/<camera>`): never a folder someone pointed it at by mistake. A file a
/// library photo uses (added in place) stays. All of them are looked at first: when `cancel` is set meanwhile, nothing
/// is removed.
fn clean_staging(dir: &Path, keep: &HashSet<PathBuf>, known: &Known, cancel: &AtomicBool) {
    let ours = dir.parent().and_then(|p| p.file_name()).is_some_and(|n| n == STAGING);
    if !ours || !real_folders(dir) {
        return;
    }
    let files = crate::import::expand_within(&[dir.to_string_lossy().to_string()], None, crate::walk::Limits::default()).0;
    let parts = walk_parts(dir);
    known.ask_again();
    let unused: Vec<PathBuf> = files
        .into_iter()
        .map(PathBuf::from)
        .chain(parts)
        // (each file can mean asking a slow drive)
        .take_while(|_| !cancel.load(Ordering::Relaxed))
        .filter(|f| f.starts_with(dir) && reached_without_links(dir, f) && !keep.contains(f) && !known.in_use(f, cancel))
        .collect();
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    remove_unused(dir, &unused);
}

/// Remove the `unused` files chosen in staging folder `dir`, then its empty folders. Choosing them can take long (a slow
/// drive), so the folders are looked at again here: nothing is removed through a link that has taken a folder's place.
fn remove_unused(dir: &Path, unused: &[PathBuf]) {
    for f in unused {
        if real_folders(dir) && reached_without_links(dir, f) && f.symlink_metadata().is_ok_and(|m| m.is_file()) {
            let _ = std::fs::remove_file(f);
        }
    }
    if real_folders(dir) {
        remove_empty_dirs(dir, 0);
    }
}

/// Every folder between `dir` and `file` is a real folder, not a link (which could lead out of it).
fn reached_without_links(dir: &Path, file: &Path) -> bool {
    let Some(folders) = file.strip_prefix(dir).ok().and_then(Path::parent) else { return false };
    let mut at = dir.to_path_buf();
    folders.components().all(|c| {
        at.push(c);
        at.symlink_metadata().is_ok_and(|m| m.file_type().is_dir())
    })
}

/// `.part` files under `dir` (the photo walk skips them: not a supported extension).
fn walk_parts(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((d, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() && depth < STAGED_DEPTH {
                stack.push((p, depth + 1));
            } else if t.is_file() && p.extension().is_some_and(|x| x == "part") {
                out.push(p);
            }
        }
    }
    out
}

fn remove_empty_dirs(dir: &Path, depth: usize) {
    if depth > STAGED_DEPTH {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            let p = e.path();
            remove_empty_dirs(&p, depth + 1);
            let _ = std::fs::remove_dir(&p); // only succeeds when empty
        }
    }
}

/// Open camera `id` and fetch from it (see [`fetch`]); the session lives on this thread.
pub fn fetch_camera(id: &str, known: &Known, dir: &Path, progress: &Progress) -> Result<Fetched, Error> {
    // ✕ also ends the wait for a locked iPhone or iPad
    let session = lightcraft_cameras::Session::open_unless(id, &progress.cancel)?;
    fetch(&session, id, known, dir, progress)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Nobody cancels.
    static GO: AtomicBool = AtomicBool::new(false);

    /// A camera in memory: files and their bytes; `fail` is the name or object of a file whose read
    /// breaks off.
    struct Fake {
        files: Vec<(CameraFile, Vec<u8>)>,
        fail: Option<String>,
        reads: Mutex<Vec<String>>,
        cancel_after: Option<usize>,
    }

    fn file(folder: &str, name: &str, bytes: usize, created: Option<&str>) -> (CameraFile, Vec<u8>) {
        let data: Vec<u8> = (0..bytes).map(|i| (i * 7 + name.len()) as u8).collect();
        (
            CameraFile {
                object: format!("o-{folder}-{name}"),
                name: name.into(),
                folder: folder.into(),
                size: Some(bytes as u64),
                created: created.map(str::to_string),
            },
            data,
        )
    }

    fn fake(files: Vec<(CameraFile, Vec<u8>)>) -> Fake {
        Fake { files, fail: None, reads: Mutex::new(Vec::new()), cancel_after: None }
    }

    impl Source for Fake {
        fn files(&self, _: &AtomicBool, found: &mut dyn FnMut(usize)) -> Result<Vec<CameraFile>, Error> {
            found(self.files.len());
            Ok(self.files.iter().map(|(f, _)| f.clone()).collect())
        }
        fn copy_to(&self, f: &CameraFile, out: &mut dyn Write, cancel: &AtomicBool, progress: &mut dyn FnMut(u64)) -> Result<u64, Error> {
            let mut reads = self.reads.lock().unwrap();
            reads.push(f.name.clone());
            if self.cancel_after.is_some_and(|n| reads.len() > n) {
                cancel.store(true, Ordering::Relaxed);
                return Err(Error::Cancelled);
            }
            let data = &self.files.iter().find(|(x, _)| x.object == f.object).unwrap().1;
            let take = if self.fail.as_ref().is_some_and(|x| *x == f.name || *x == f.object) { data.len() / 2 } else { data.len() };
            out.write_all(&data[..take]).map_err(|e| Error::Write(e.to_string()))?;
            progress(take as u64);
            Ok(take as u64)
        }
    }

    /// A test's staging folder, removed when the test ends, also when an assertion fails.
    struct Temp(PathBuf);

    impl std::ops::Deref for Temp {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl AsRef<Path> for Temp {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = self.0.parent().and_then(Path::parent).map(std::fs::remove_dir_all);
        }
    }

    fn temp(tag: &str) -> Temp {
        let d = std::env::temp_dir().join(format!("lc-camimport-{tag}-{}", std::process::id())).join(STAGING).join("X100T");
        let _ = std::fs::remove_dir_all(d.parent().unwrap().parent().unwrap());
        Temp(d)
    }

    #[test]
    fn fetches_new_photos_mirroring_the_cards_folders() {
        let dir = temp("new");
        let cam = fake(vec![
            file("DCIM/123_FUJI", "DSCF3340.RAF", 3000, Some("2026-10-11T09:17:04")),
            file("DCIM/123_FUJI", "DSCF3341.JPG", 1000, Some("2026-10-11T09:17:06")),
            file("DCIM/124_FUJI", "DSCF3340.RAF", 2000, None), // same name, other folder
            file("DCIM", "INDEX.DAT", 10, None),
        ]);
        let p = Progress::default();
        let r = fetch(&cam, "cam-1", &Known::default(), &dir, &p).unwrap();
        assert_eq!((r.fetched, r.reused, r.known, r.unsupported, r.failed.len()), (3, 0, 0, 1, 0), "{r:?}");
        assert_eq!(r.staged.len(), 3);
        for (f, data) in cam.files.iter().take(3) {
            let path = staged_path(&dir, f);
            assert_eq!(std::fs::read(&path).unwrap(), *data, "{path:?}");
        }
        assert_eq!(p.files_done.load(Ordering::Relaxed), 3);
        assert_eq!(p.bytes_done.load(Ordering::Relaxed), 6000);
        assert_eq!(p.bytes_total.load(Ordering::Relaxed), 6000);
    }

    /// A review set to Add (in place) catalogs the staged file itself. Fetching the camera again
    /// skips that photo (the library has it), and the cleanup must not take its original away.
    #[test]
    fn staged_originals_a_library_photo_uses_are_kept() {
        let dir = temp("inplace");
        let cam = fake(vec![file("DCIM/100", "A.JPG", 16, Some("2026-10-11T09:17:08")), file("DCIM/100", "B.JPG", 16, Some("2026-10-11T09:17:09"))]);
        let r = fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        let (a, b) = (PathBuf::from(&r.staged[0]), PathBuf::from(&r.staged[1]));
        let mut known = Known::default();
        known.add("A.JPG", 16, Some("2026-10-11T09:17:08"));
        known.add("B.JPG", 16, Some("2026-10-11T09:17:09"));
        known.uses(&a);
        let r = fetch(&cam, "cam-1", &known, &dir, &Progress::default()).unwrap();
        assert_eq!((r.known, r.fetched), (2, 0), "{r:?}");
        assert!(a.is_file(), "the library's original stays");
        assert!(!b.exists(), "a staged copy the library doesn't use is still cleaned away");
    }

    /// CodeRabbit on #1635: a different shot under the name of a staged file a library photo uses
    /// is staged elsewhere, never copied over that photo's original.
    #[test]
    fn a_staged_original_is_never_replaced() {
        let dir = temp("replace");
        let r =
            fetch(&fake(vec![file("DCIM/100", "A.JPG", 16, Some("2026-10-11T09:17:08"))]), "cam-1", &Known::default(), &dir, &Progress::default())
                .unwrap();
        let a = PathBuf::from(&r.staged[0]);
        let before = std::fs::read(&a).unwrap();
        let mut known = Known::default();
        known.add("A.JPG", 16, Some("2026-10-11T09:17:08"));
        known.uses(&a);
        // the camera's counter started over: another A.JPG, of another size and time
        let cam = fake(vec![file("DCIM/100", "A.JPG", 24, Some("2026-10-20T10:00:00"))]);
        let r = fetch(&cam, "cam-1", &known, &dir, &Progress::default()).unwrap();
        assert_eq!((r.fetched, r.staged.len(), r.failed.len()), (1, 1, 0), "{r:?}");
        let other = PathBuf::from(&r.staged[0]);
        assert_eq!(other, staged_path(&dir.join("2"), &cam.files[0].0));
        assert_eq!(std::fs::read(&other).unwrap(), cam.files[0].1);
        assert_eq!(std::fs::read(&a).unwrap(), before, "the library's original is unchanged");
    }

    /// A photo in Recently Deleted whose original is staged comes back by fetching again: its file
    /// is reused, also after a fetch that skipped it as known.
    #[test]
    fn the_very_file_a_library_photo_uses_is_reused() {
        let dir = temp("reuse");
        let cam = fake(vec![file("DCIM/100", "A.JPG", 16, Some("2026-10-11T09:17:08"))]);
        let r = fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        let a = PathBuf::from(&r.staged[0]);
        let mut known = Known::default();
        known.uses(&a);
        known.add("A.JPG", 16, Some("2026-10-11T09:17:08"));
        let r = fetch(&cam, "cam-1", &known, &dir, &Progress::default()).unwrap();
        assert_eq!(r.known, 1, "{r:?}");
        let mut deleted = Known::default();
        deleted.uses(&a);
        cam.reads.lock().unwrap().clear();
        let r = fetch(&cam, "cam-1", &deleted, &dir, &Progress::default()).unwrap();
        assert_eq!((r.fetched, r.reused), (0, 1), "{r:?}");
        assert_eq!(r.staged, [a.to_string_lossy().to_string()]);
        assert!(cam.reads.lock().unwrap().is_empty());
    }

    /// Every staged file has its camera file's bytes and name.
    fn assert_staged(cam: &Fake, r: &Fetched) {
        assert_eq!(r.staged.len(), cam.files.len(), "{r:?}");
        for ((f, data), path) in cam.files.iter().zip(&r.staged) {
            assert_eq!(std::fs::read(path).unwrap(), *data, "{path}");
            assert_eq!(Path::new(path).file_name().and_then(|n| n.to_str()), Some(safe_file_name(&f.name).as_str()));
        }
    }

    #[test]
    fn different_shots_of_one_name_on_two_cards_are_both_staged() {
        let dir = temp("twocards");
        let first = file("DCIM/100", "A.JPG", 16, Some("2026-10-11T09:00:00"));
        let mut second = file("DCIM/100", "A.JPG", 24, Some("2026-10-11T10:00:00"));
        second.0.object = "o-card2".into();
        let cam = fake(vec![first, second]);
        let r = fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        assert_eq!((r.fetched, r.copies, r.failed.len()), (2, 0, 0), "{r:?}");
        assert_staged(&cam, &r);
        cam.reads.lock().unwrap().clear();
        let again = fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        assert_eq!((again.fetched, again.reused), (0, 2), "{again:?}");
        assert_eq!(again.staged, r.staged);
        assert!(cam.reads.lock().unwrap().is_empty());
    }

    #[test]
    fn a_backup_copy_on_the_other_card_is_left_out() {
        let dir = temp("backup");
        let first = file("DCIM/100", "A.JPG", 16, Some("2026-10-11T09:00:00"));
        let mut second = first.clone();
        second.0.object = "o-card2".into();
        let cam = fake(vec![first, second]);
        let r = fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        assert_eq!((r.fetched, r.copies, r.staged.len(), r.failed.len()), (1, 1, 1, 0), "{r:?}");
        assert_eq!(*cam.reads.lock().unwrap(), ["A.JPG"]);
    }

    #[test]
    fn a_damaged_cards_shot_is_read_from_its_backup() {
        let dir = temp("damaged");
        let first = file("DCIM/100", "A.JPG", 16, Some("2026-10-11T09:00:00"));
        let mut second = first.clone();
        second.0.object = "o-card2".into();
        second.1.reverse();
        let mut cam = fake(vec![first, second]);
        cam.fail = Some(cam.files[0].0.object.clone());
        let progress = Progress::default();
        let r = fetch(&cam, "cam-1", &Known::default(), &dir, &progress).unwrap();
        assert_eq!((r.fetched, r.copies, r.staged.len(), r.failed.len()), (1, 1, 1, 0), "{r:?}");
        assert_eq!(std::fs::read(&r.staged[0]).unwrap(), cam.files[1].1);
        assert_eq!(progress.bytes_done.load(Ordering::Relaxed), progress.bytes_total.load(Ordering::Relaxed));
    }

    #[test]
    fn names_differing_only_in_case_both_survive() {
        let dir = temp("case");
        let cam = fake(vec![file("DCIM/100", "A.JPG", 16, Some("2026-10-11T09:00:00")), file("DCIM/100", "a.jpg", 24, Some("2026-10-11T10:00:00"))]);
        let r = fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        assert_eq!((r.fetched, r.copies, r.failed.len()), (2, 0, 0), "{r:?}");
        assert_staged(&cam, &r);
    }

    /// CodeRabbit on #1635: the temp folder can be shared, so the fetch never writes or deletes
    /// through a link someone put where its folders go, or into a folder others can write to.
    #[cfg(unix)]
    #[test]
    fn the_fetch_writes_and_deletes_only_in_folders_of_its_own() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = temp("links");
        let victim = dir.parent().unwrap().parent().unwrap().join("victim");
        std::fs::create_dir_all(victim.join("X100T")).unwrap();
        std::fs::write(victim.join("old.jpg"), b"keep").unwrap();
        std::fs::write(victim.join("X100T/old.jpg"), b"keep").unwrap();
        let cam = fake(vec![file("DCIM/100", "A.JPG", 16, Some("2026-10-11T09:17:08"))]);
        let fetch_into = |d: &Path| fetch(&cam, "cam-1", &Known::default(), d, &Progress::default());
        // the camera's folder is a link
        std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
        symlink(&victim, &dir).unwrap();
        assert!(matches!(fetch_into(&dir), Err(Error::Write(_))));
        std::fs::remove_file(&dir).unwrap();
        // `lightcraft-camera-import` is a link
        std::fs::remove_dir(dir.parent().unwrap()).unwrap();
        symlink(&victim, dir.parent().unwrap()).unwrap();
        assert!(matches!(fetch_into(&dir), Err(Error::Write(_))));
        std::fs::remove_file(dir.parent().unwrap()).unwrap();
        // a folder others can write to
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(matches!(fetch_into(&dir), Err(Error::Write(_))));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        // a folder the user can't write in can't be told to be theirs
        // (root writes anywhere, so the case only exists where the mode refuses a plain write)
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let probe = dir.join(".mode-probe");
        if std::fs::File::create(&probe).is_err() {
            assert!(matches!(fetch_into(&dir), Err(Error::Write(_))));
        } else {
            let _ = std::fs::remove_file(&probe);
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        // a link inside the folder: cleaning up doesn't follow it, and no copy is written through it
        symlink(&victim, dir.join("DCIM")).unwrap();
        let r = fetch(&fake(Vec::new()), "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        assert!(r.staged.is_empty());
        let r = fetch_into(&dir).unwrap();
        assert_eq!((r.fetched, r.failed.len()), (0, 1), "{r:?}");
        std::fs::remove_file(dir.join("DCIM")).unwrap();
        // a leftover record's `.tmp` that is a link: the record is written afresh, not through it
        symlink(victim.join("old.jpg"), dir.join(format!("{MANIFEST}.tmp"))).unwrap();
        // a leftover `.part` that is a link: the file is written afresh, not through it
        std::fs::create_dir_all(dir.join("DCIM/100")).unwrap();
        symlink(victim.join("old.jpg"), dir.join("DCIM/100/A.JPG.part")).unwrap();
        let r = fetch_into(&dir).unwrap();
        assert_eq!(r.fetched, 1, "{r:?}");
        assert!(dir.join("DCIM/100/A.JPG").symlink_metadata().unwrap().is_file(), "a file of its own, not the link");
        assert_eq!(std::fs::read(victim.join("old.jpg")).unwrap(), b"keep");
        assert_eq!(std::fs::read(victim.join("X100T/old.jpg")).unwrap(), b"keep");
        assert_eq!(std::fs::read_dir(&victim).unwrap().count(), 2, "nothing written there");
    }

    /// `Known::of` finds the staged files the catalog uses, also through a link to the temp
    /// folder, and also for a photo in Recently Deleted.
    #[test]
    fn the_catalog_tells_which_staged_files_are_in_use() {
        use lightcraft_catalog::{Op, Photo, PhotoId, Source};
        let dir = temp("catalog");
        std::fs::create_dir_all(dir.join("DCIM")).unwrap();
        let (a, b) = (dir.join("DCIM/A.JPG"), dir.join("DCIM/B.JPG"));
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let mut c = lightcraft_catalog::Catalog::default();
        let elsewhere = dir.parent().unwrap().parent().unwrap().join("elsewhere/A.JPG");
        for (id, path, deleted) in [(1, &a, false), (2, &b, true), (3, &elsewhere, false)] {
            let mut p =
                Photo::new(PhotoId(id), Source::File { path: path.to_string_lossy().into_owned() }, "A.JPG", "JPEG", 8, 8, "2026-10-11T09:17:08");
            p.deleted = deleted;
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        let k = Known::of(&c);
        assert!(k.in_use(&a, &GO) && k.in_use(&b, &GO));
        assert!(k.in_use(&a.canonicalize().unwrap(), &GO), "found with links resolved");
        assert!(!k.in_use(&elsewhere, &GO), "a photo of that name in another folder");
    }

    /// A library photo added through a link to its folder doesn't name the staging folder (#7088):
    /// its file is neither cleaned away nor replaced by another shot of that name.
    #[test]
    fn a_staged_original_reached_through_a_link_is_kept() {
        use lightcraft_catalog::{Op, Photo, PhotoId, Source};
        let dir = temp("behind-a-link");
        let first =
            fake(vec![file("DCIM/100", "A.JPG", 16, Some("2026-10-11T09:17:08")), file("DCIM/100", "B.JPG", 16, Some("2026-10-11T09:17:09"))]);
        let r = fetch(&first, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        let (a, b) = (PathBuf::from(&r.staged[0]), PathBuf::from(&r.staged[1]));
        let base = dir.parent().unwrap().parent().unwrap().to_path_buf();
        let link = base.join("shortcut");
        link_folder(a.parent().unwrap(), &link);
        let mut c = lightcraft_catalog::Catalog::default();
        for (id, folder, name) in [(1, link.clone(), "A.JPG"), (2, base.join("not-there"), "B.JPG")] {
            let path = folder.join(name).to_string_lossy().into_owned();
            let p = Photo::new(PhotoId(id), Source::File { path }, name, "JPEG", 8, 8, "2026-10-11T09:17:08");
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        let before = std::fs::read(&a).unwrap();
        // the camera's counter started over: another A.JPG, of another size and time
        let cam = fake(vec![file("DCIM/100", "A.JPG", 24, Some("2026-10-20T10:00:00"))]);
        let r = fetch(&cam, "cam-1", &Known::of(&c), &dir, &Progress::default()).unwrap();
        assert_eq!(std::fs::read(&a).unwrap(), before, "the library's original is unchanged");
        assert_staged(&cam, &r);
        assert!(!b.exists(), "a staged file no photo leads to is still cleaned away");
        // the link was away when it was first asked about, and is back before anything is removed or written
        let back = || {
            let known = Known::of(&c);
            let away = base.join("away");
            std::fs::rename(&link, &away).unwrap();
            assert!(!known.in_use(&a, &GO), "nothing leads to it now");
            std::fs::rename(&away, &link).unwrap();
            known
        };
        // yet another A.JPG doesn't take the original's place, and nothing on the camera leaves it too
        let cam = fake(vec![file("DCIM/100", "A.JPG", 40, Some("2026-10-30T10:00:00"))]);
        let r = fetch(&cam, "cam-1", &back(), &dir, &Progress::default()).unwrap();
        assert_eq!(std::fs::read(&a).unwrap(), before, "the library's original is unchanged");
        assert_staged(&cam, &r);
        assert!(read_manifest(&dir).iter().any(|e| !e.history && Some(&e.path) == rel(&dir, &a).as_ref()), "and still on record as the shot it is");
        // the very same shot is not handed out from there: a Move would take it away from the photo
        for known in [Known::of(&c), back()] {
            let r = fetch(&first, "cam-1", &known, &dir, &Progress::default()).unwrap();
            assert_eq!(r.staged.len(), 2);
            assert!(!r.staged.contains(&a.to_string_lossy().into_owned()));
            assert_staged(&first, &r);
        }
        let r = fetch(&first, "cam-1", &Known::of(&c), &dir, &Progress::default()).unwrap();
        fetch(&fake(Vec::new()), "cam-1", &back(), &dir, &Progress::default()).unwrap();
        assert!(a.is_file(), "the library's original stays");
        assert!(!Path::new(&r.staged[0]).exists());
        // the link is there when it is first asked about, and away before anything is removed
        let known = Known::of(&c);
        assert!(known.in_use(&a, &GO));
        std::fs::remove_dir(&link).or_else(|_| std::fs::remove_file(&link)).unwrap();
        fetch(&fake(Vec::new()), "cam-1", &known, &dir, &Progress::default()).unwrap();
        assert!(a.is_file(), "the library's original stays");
    }

    fn link_folder(target: &Path, link: &Path) {
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(target, link).is_ok();
        // a junction: a symbolic link needs a permission most Windows users don't have
        #[cfg(windows)]
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(target).output().unwrap().status.success();
        assert!(made, "can't link {link:?}");
    }

    /// A link above the staging folder leaves its name in the stored path. The import doesn't know the file by that
    /// path, so it is not handed out again: a Move would take it away from the photo.
    #[test]
    fn a_staged_original_stored_through_a_link_above_the_staging_folder_is_not_handed_out() {
        use lightcraft_catalog::{Op, Photo, PhotoId, Source};
        let dir = temp("link-above");
        let cam = fake(vec![file("DCIM/100", "A.JPG", 16, Some("2026-10-11T09:17:08"))]);
        let r = fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        let a = PathBuf::from(&r.staged[0]);
        let base = dir.parent().unwrap().parent().unwrap();
        let link = base.join("shortcut");
        link_folder(base, &link);
        let path = link.join(a.strip_prefix(base).unwrap()).to_string_lossy().into_owned();
        let mut c = lightcraft_catalog::Catalog::default();
        let p = Photo::new(PhotoId(1), Source::File { path }, "A.JPG", "JPEG", 8, 8, "2026-10-11T09:17:08");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        // (the second time, the copy read the first time is reused)
        for reused in [0, 1] {
            let r = fetch(&cam, "cam-1", &Known::of(&c), &dir, &Progress::default()).unwrap();
            assert_ne!(Path::new(&r.staged[0]), a);
            assert_eq!(r.reused, reused);
            assert_staged(&cam, &r);
            assert!(a.is_file(), "the library's original stays");
        }
    }

    /// Also when that link is away as the library is read, and back before the cleanup: the stored path is resolved
    /// again, so the file is neither handed out nor cleaned away.
    #[test]
    fn a_staged_original_is_kept_when_the_link_above_the_staging_folder_comes_back() {
        use lightcraft_catalog::{Op, Photo, PhotoId, Source};
        let dir = temp("link-above-back");
        let cam = fake(vec![file("DCIM/100", "A.JPG", 16, Some("2026-10-11T09:17:08"))]);
        let r = fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        let a = PathBuf::from(&r.staged[0]);
        let base = dir.parent().unwrap().parent().unwrap();
        let link = base.join("shortcut");
        link_folder(base, &link);
        let path = link.join(a.strip_prefix(base).unwrap()).to_string_lossy().into_owned();
        let mut c = lightcraft_catalog::Catalog::default();
        let p = Photo::new(PhotoId(1), Source::File { path }, "A.JPG", "JPEG", 8, 8, "2026-10-11T09:17:08");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let back = || {
            std::fs::remove_dir(&link).or_else(|_| std::fs::remove_file(&link)).unwrap();
            let known = Known::of(&c);
            assert!(!known.in_use(&a, &GO), "nothing leads to it now");
            link_folder(base, &link);
            known
        };
        // the very same shot is not handed out from there
        let r = fetch(&cam, "cam-1", &back(), &dir, &Progress::default()).unwrap();
        assert_ne!(Path::new(&r.staged[0]), a);
        assert_staged(&cam, &r);
        // and with nothing on the camera, the cleanup leaves it
        fetch(&fake(Vec::new()), "cam-1", &back(), &dir, &Progress::default()).unwrap();
        assert!(a.is_file(), "the library's original stays");
    }

    /// Cancel ends the search for photos reached through a link: a file that wasn't asked about counts as used, and only
    /// until it is asked about. Nothing is cleaned away then, not even what no photo could lead to.
    #[test]
    fn a_cancelled_search_takes_no_staged_file_for_unused() {
        use lightcraft_catalog::{Op, Photo, PhotoId, Source};
        let dir = temp("cancelled-search");
        std::fs::create_dir_all(&dir).unwrap();
        let staged = dir.join("A.JPG");
        std::fs::write(&staged, b"a").unwrap();
        let path = dir.join("not-there/A.JPG").to_string_lossy().replace(STAGING, "elsewhere");
        let mut c = lightcraft_catalog::Catalog::default();
        let p = Photo::new(PhotoId(1), Source::File { path }, "A.JPG", "JPEG", 8, 8, "2026-10-11T09:17:08");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let known = Known::of(&c);
        assert!(known.in_use(&staged, &AtomicBool::new(true)));
        let other = dir.join("B.JPG");
        std::fs::write(&other, b"b").unwrap();
        clean_staging(&dir, &HashSet::new(), &known, &AtomicBool::new(true));
        assert!(staged.is_file() && other.is_file());
        assert!(!known.in_use(&staged, &GO));
        clean_staging(&dir, &HashSet::new(), &known, &GO);
        assert!(!staged.exists() && !other.exists());
    }

    /// The staging folder is found whatever its case: some file systems ignore it.
    #[test]
    fn a_staging_folder_in_another_case_is_in_use() {
        use lightcraft_catalog::{Op, Photo, PhotoId, Source};
        let path = std::env::temp_dir().join("Lightcraft-Camera-Import").join("X100T").join("A.JPG");
        let mut c = lightcraft_catalog::Catalog::default();
        let p = Photo::new(PhotoId(1), Source::File { path: path.to_string_lossy().into_owned() }, "A.JPG", "JPEG", 8, 8, "2026-10-11T09:17:08");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        assert!(Known::of(&c).in_use(&path, &GO));
    }

    /// File sizes come from the camera: their sum saturates instead of overflowing.
    #[test]
    fn hostile_file_sizes_do_not_overflow_the_total() {
        let dir = temp("huge");
        let mut cam = fake(vec![file("DCIM", "A.JPG", 4, Some("2026-10-11T09:17:08")), file("DCIM", "B.JPG", 4, Some("2026-10-11T09:17:09"))]);
        for (f, _) in &mut cam.files {
            f.size = Some(u64::MAX);
        }
        let progress = Progress::default();
        assert!(fetch(&cam, "cam-1", &Known::default(), &dir, &progress).is_ok());
        assert_eq!(progress.bytes_total.load(Ordering::Relaxed), u64::MAX);
    }

    #[test]
    fn photos_already_in_the_library_are_not_read() {
        let dir = temp("known");
        let cam = fake(vec![
            file("DCIM/123_FUJI", "DSCF3345.RAF", 500, Some("2026-10-11T09:17:10")),
            file("DCIM/123_FUJI", "DSCF3346.RAF", 500, Some("2026-10-11T09:20:00")),
        ]);
        let mut known = Known::default();
        // the camera dates the file 2 s after the EXIF capture time; any case of the name
        known.add("dscf3345.raf", 500, Some("2026-10-11T09:17:08"));
        let r = fetch(&cam, "cam-1", &known, &dir, &Progress::default()).unwrap();
        assert_eq!((r.fetched, r.known), (1, 1), "{r:?}");
        assert_eq!(*cam.reads.lock().unwrap(), ["DSCF3346.RAF"]);
    }

    /// Issue #7731: Move takes the staged file away, and the library has the photo under the name the import gave it, or as
    /// a DNG of another size. The camera's file is known by what was read from it, until the photo is deleted.
    #[test]
    fn photos_with_a_new_name_in_the_library_are_not_read_again() {
        let dir = temp("renamed");
        let when = Some("2026-10-11T09:17:10");
        let mut cam = fake(vec![file("DCIM/100NIKON", "DSC_0001.NEF", 500, when), file("DCIM/100NIKON", "DSC_0002.NEF", 600, when)]);
        let fetch = |cam: &Fake, known: &Known| {
            cam.reads.lock().unwrap().clear();
            let r = fetch(cam, "cam-1", known, &dir, &Progress::default()).unwrap();
            (r.known, r.reused, cam.reads.lock().unwrap().clone())
        };
        let none = Vec::<String>::new();
        assert_eq!(fetch(&cam, &Known::default()), (0, 0, vec!["DSC_0001.NEF".into(), "DSC_0002.NEF".into()]));

        let mut s = crate::Session::new();
        for (i, (f, data)) in cam.files.iter().enumerate() {
            let hash = lightcraft_preview::hash_bytes(data).to_string();
            let (id, source) = (lightcraft_catalog::PhotoId(i as u64 + 1), lightcraft_catalog::Source::File { path: format!("lib/trip-{i}.dng") });
            let mut p = lightcraft_catalog::Photo::new(id, source, &format!("trip-{i}.dng"), "dng", 32, 24, "2026-10-11T09:17:08");
            p.content_hash = Some(if i == 0 { hash.clone() } else { "dng".into() });
            p.dng_origin = (i == 1).then(|| Box::new((hash, "dng".to_string())));
            s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
            std::fs::remove_file(staged_path(&dir, f)).unwrap();
        }
        // another shot of the same size and time
        let mut new = file("DCIM/100NIKON", "DSC_0003.NEF", 500, when);
        new.1.reverse();
        cam.files.push(new);
        assert_eq!(fetch(&cam, &Known::of(&s.catalog)), (2, 0, vec!["DSC_0003.NEF".into()]));
        assert_eq!(fetch(&cam, &Known::of(&s.catalog)), (2, 1, none), "the record is kept");
        // a deleted photo comes back by importing it again
        assert_eq!(fetch(&cam, &Known::default()), (0, 1, vec!["DSC_0001.NEF".into(), "DSC_0002.NEF".into()]));
    }

    /// A library with one photo of this content, under a name of its own.
    fn library_with(data: &[u8]) -> crate::Session {
        let mut s = crate::Session::new();
        let source = lightcraft_catalog::Source::File { path: "lib/trip.nef".into() };
        let mut p = lightcraft_catalog::Photo::new(lightcraft_catalog::PhotoId(1), source, "trip.nef", "nef", 32, 24, "2026-10-11T09:17:08");
        p.content_hash = Some(lightcraft_preview::hash_bytes(data).to_string());
        s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
        s
    }

    /// Two camera files that get one path in the staging folder, or whose paths differ by a folder that looks like one of
    /// its numbered ones, are two photos, also with the same size and time.
    #[test]
    fn a_photo_whose_staged_path_was_another_photos_is_read() {
        let when = Some("2026-10-11T09:17:10");
        let card = "DCIM/100NIKON";
        for (first, second) in [
            ((card, "DSC?0001.NEF"), (card, "DSC*0001.NEF")),
            (("DCIM/100?", "DSC_0001.NEF"), ("DCIM/100*", "DSC_0001.NEF")),
            (("2/DCIM/100NIKON", "DSC_0001.NEF"), (card, "DSC_0001.NEF")),
        ] {
            let dir = temp("same-staged-path");
            let mut cam = fake(vec![file(first.0, first.1, 500, when)]);
            fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
            let s = library_with(&cam.files[0].1);
            std::fs::remove_file(staged_path(&dir, &cam.files[0].0)).unwrap();

            let mut new = file(second.0, second.1, 500, when);
            new.1.reverse();
            let data = new.1.clone();
            cam.files.push(new);
            let r = fetch(&cam, "cam-1", &Known::of(&s.catalog), &dir, &Progress::default()).unwrap();
            assert_eq!((r.known, r.fetched, r.staged.len()), (1, 1, 1), "{second:?}: {r:?}");
            assert_eq!(std::fs::read(&r.staged[0]).unwrap(), data, "{second:?}");
            // one listing with both, and a library with neither: neither is the other's backup copy or staged file
            let r = fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
            assert_eq!((r.known, r.copies, r.staged.len()), (0, 0, 2), "{first:?}: {r:?}");
            for (path, (_, data)) in r.staged.iter().zip(&cam.files) {
                assert_eq!(&std::fs::read(path).unwrap(), data, "{path}");
            }
        }
    }

    #[test]
    fn a_fetch_into_another_library_keeps_what_the_first_one_has() {
        let dir = temp("two-libraries");
        let when = Some("2026-10-11T09:17:10");
        let cam = fake(vec![file("DCIM/100NIKON", "DSC_0001.NEF", 500, when)]);
        fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        let a = library_with(&cam.files[0].1);
        std::fs::remove_file(staged_path(&dir, &cam.files[0].0)).unwrap();

        let other_card = fake(vec![file("DCIM/100NIKON", "DSC_0002.NEF", 600, when)]);
        for _ in 0..2 {
            fetch(&other_card, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        }
        cam.reads.lock().unwrap().clear();
        let r = fetch(&cam, "cam-1", &Known::of(&a.catalog), &dir, &Progress::default()).unwrap();
        assert_eq!((r.known, r.fetched), (1, 0), "{r:?}");
        assert!(cam.reads.lock().unwrap().is_empty());
    }

    #[test]
    fn a_long_history_loses_its_oldest_lines() {
        let line = |n: usize| StagedFile {
            camera: "cam-1".into(),
            path: format!("DSC_{n}.NEF"),
            card: Some((String::new(), format!("DSC_{n}.NEF"))),
            size: 500,
            created: "2026-10-11T09:17:10".into(),
            hash: Some(n.to_string()),
            history: false,
        };
        let names = |lines: &[StagedFile]| lines.iter().map(|e| e.path.clone()).collect::<Vec<_>>();
        // 1 was read again after 2, and 4 is still staged
        let record = [line(1), line(2), line(1), line(3), line(4)];
        let staged = line(4);
        let all = history(&record, &[&staged], usize::MAX);
        assert_eq!(names(&all), ["DSC_2.NEF", "DSC_1.NEF", "DSC_3.NEF"]);
        let bytes: usize = all.iter().map(|e| serde_json::to_string(e).unwrap().len() + 1).sum();
        assert_eq!(names(&history(&record, &[&staged], bytes - 1)), ["DSC_1.NEF", "DSC_3.NEF"]);
    }

    #[test]
    fn history_manifest_lines_never_falsely_reuse_overwritten_staged_files() {
        let dir = temp("renamed-overwritten");
        let (shot1, data1) = file("DCIM/100NIKON", "DSC_0001.NEF", 500, Some("2026-10-11T09:17:10"));
        let mut shot2_pair = file("DCIM/100NIKON", "DSC_0001.NEF", 500, Some("2026-10-12T09:17:10"));
        shot2_pair.1.reverse();
        let (shot2, data2) = shot2_pair;
        let card1 = fake(vec![(shot1.clone(), data1.clone())]);
        let card2 = fake(vec![(shot2.clone(), data2.clone())]);

        let mut s = crate::Session::new();
        fetch(&card1, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        let mut p1 = lightcraft_catalog::Photo::new(
            lightcraft_catalog::PhotoId(1),
            lightcraft_catalog::Source::File { path: "lib/shot-1.nef".into() },
            "shot-1.nef",
            "nef",
            32,
            24,
            "2026-10-11T09:17:10",
        );
        p1.content_hash = Some(lightcraft_preview::hash_bytes(&data1).to_string());
        s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p1) }).unwrap();
        std::fs::remove_file(staged_path(&dir, &shot1)).unwrap();

        // Shot 2 overwrites the same staged path and is imported by Copy (its staged bytes remain on disk).
        fetch(&card2, "cam-1", &Known::of(&s.catalog), &dir, &Progress::default()).unwrap();
        let mut p2 = lightcraft_catalog::Photo::new(
            lightcraft_catalog::PhotoId(2),
            lightcraft_catalog::Source::File { path: "lib/shot-2.nef".into() },
            "shot-2.nef",
            "nef",
            32,
            24,
            "2026-10-12T09:17:10",
        );
        p2.content_hash = Some(lightcraft_preview::hash_bytes(&data2).to_string());
        s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p2) }).unwrap();

        // Deleting shot 1 and inserting card 1 must fetch shot 1 from the camera, not reuse shot 2's staged file.
        s.execute("photo.delete", &serde_json::json!({"ids": [1]})).unwrap();
        card1.reads.lock().unwrap().clear();
        let r = fetch(&card1, "cam-1", &Known::of(&s.catalog), &dir, &Progress::default()).unwrap();
        assert_eq!((r.known, r.reused, r.fetched), (0, 0, 1), "{r:?}");
        assert_eq!(*card1.reads.lock().unwrap(), ["DSC_0001.NEF"]);
        assert_eq!(std::fs::read(staged_path(&dir, &shot1)).unwrap(), data1);

        // Undated shot overwriting the same staged path after an earlier imported shot left a history line.
        let dir_u = temp("renamed-undated");
        let (mut u_file, u_data) = file("DCIM/100NIKON", "DSC_0001.NEF", 500, None);
        u_file.created = None;
        let card_u = fake(vec![(u_file, u_data)]);
        let mut su = crate::Session::new();
        fetch(&card1, "cam-1", &Known::default(), &dir_u, &Progress::default()).unwrap();
        let mut pu = lightcraft_catalog::Photo::new(
            lightcraft_catalog::PhotoId(1),
            lightcraft_catalog::Source::File { path: "lib/u-1.nef".into() },
            "u-1.nef",
            "nef",
            32,
            24,
            "2026-10-11T09:17:10",
        );
        pu.content_hash = Some(lightcraft_preview::hash_bytes(&data1).to_string());
        su.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(pu) }).unwrap();
        std::fs::remove_file(staged_path(&dir_u, &shot1)).unwrap();

        fetch(&card_u, "cam-1", &Known::of(&su.catalog), &dir_u, &Progress::default()).unwrap();
        su.execute("photo.delete", &serde_json::json!({"ids": [1]})).unwrap();
        card1.reads.lock().unwrap().clear();
        let ru = fetch(&card1, "cam-1", &Known::of(&su.catalog), &dir_u, &Progress::default()).unwrap();
        assert_eq!((ru.known, ru.reused, ru.fetched), (0, 0, 1), "{ru:?}");
        assert_eq!(*card1.reads.lock().unwrap(), ["DSC_0001.NEF"]);
        assert_eq!(std::fs::read(staged_path(&dir_u, &shot1)).unwrap(), data1);
    }

    #[test]
    fn a_same_name_photo_that_differs_is_fetched() {
        let mut known = Known::default();
        known.add("DSCF0001.RAF", 500, Some("2024-01-01T10:00:00"));
        let (f, _) = file("DCIM", "DSCF0001.RAF", 500, Some("2024-01-01T10:02:01"));
        assert!(!known.has(&f), "a different shot with a reused frame number (121 s apart)");
        let (f, _) = file("DCIM", "DSCF0001.RAF", 501, Some("2024-01-01T10:00:00"));
        assert!(!known.has(&f), "a different size");
        let (f, _) = file("DCIM", "DSCF0001.RAF", 500, None);
        assert!(!known.has(&f), "no camera date: let the review's content check decide");
        let mut no_time = Known::default();
        no_time.add("DSCF0001.RAF", 500, None);
        let (f, _) = file("DCIM", "DSCF0001.RAF", 500, Some("2024-01-01T10:00:00"));
        assert!(!no_time.has(&f), "no capture time in the library");
        let (f, _) = file("DCIM", "DSCF0001.RAF", 500, Some("2024-01-01T09:58:00"));
        assert!(known.has(&f), "within two minutes either way");
    }

    #[test]
    fn a_broken_read_leaves_nothing_and_the_rest_carry_on() {
        let dir = temp("broken");
        let mut cam = fake(vec![
            file("DCIM/100", "A.RAF", 1000, Some("2026-10-11T09:00:00")),
            file("DCIM/100", "B.RAF", 1000, Some("2026-10-11T09:00:01")),
            file("DCIM/100", "C.RAF", 1000, Some("2026-10-11T09:00:02")),
        ]);
        cam.fail = Some("B.RAF".into());
        let r = fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        assert_eq!(r.fetched, 2);
        assert_eq!(r.failed, [Failure { name: "B.RAF".into(), error: "camera: read 500 of 1000 bytes".into(), write: false }]);
        let b = staged_path(&dir, &cam.files[1].0);
        assert!(!b.exists());
        let mut part = b.into_os_string();
        part.push(".part");
        assert!(!PathBuf::from(part).exists(), "no partial file left");
    }

    /// A disk that fills up while a copy is written is told apart from a camera that can't be read:
    /// the files fail one by one, each marked as a write failure.
    #[test]
    fn a_copy_that_cant_be_written_is_marked_as_such() {
        struct Full(Fake);
        impl Source for Full {
            fn files(&self, cancel: &AtomicBool, found: &mut dyn FnMut(usize)) -> Result<Vec<CameraFile>, Error> {
                self.0.files(cancel, found)
            }
            fn copy_to(&self, _: &CameraFile, _: &mut dyn Write, _: &AtomicBool, _: &mut dyn FnMut(u64)) -> Result<u64, Error> {
                Err(Error::Write("No space left on device".into()))
            }
        }
        let dir = temp("full");
        let cam = Full(fake(vec![
            file("DCIM/100", "A.RAF", 1000, Some("2026-10-11T09:00:00")),
            file("DCIM/100", "B.RAF", 1000, Some("2026-10-11T09:00:01")),
        ]));
        let r = fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        assert_eq!((r.fetched, r.failed.len()), (0, 2), "{r:?}");
        assert!(r.failed.iter().all(|f| f.write && f.error.contains("No space left on device")), "{r:?}");
        let v = serde_json::to_value(&r.failed[0]).unwrap();
        assert!(v.get("write").is_none(), "the automation result keeps {{name, error}}: {v}");
    }

    thread_local! {
        /// How often it was asked whether a library photo uses a file ([`Known::in_use`], and [`Known::stored_as`] in
        /// [`place`]), and the time it is to set `cancel` at.
        static LOOKUPS: std::cell::Cell<(usize, Option<usize>)> = const { std::cell::Cell::new((0, None)) };
    }

    pub(super) fn looked_up(cancel: &AtomicBool) {
        let (n, cancel_at) = LOOKUPS.get();
        LOOKUPS.set((n + 1, cancel_at));
        if cancel_at == Some(n + 1) {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Each question whether a library photo uses a file can wait for a slow drive.
    #[test]
    fn a_cancel_before_the_reading_asks_about_no_further_file() {
        let dir = temp("cancel-lookups");
        let shot = |name: &str| file("DCIM/100", name, 1000, Some("2026-10-11T09:00:00"));
        fetch(&fake(vec![shot("A.RAF"), shot("B.RAF"), shot("C.RAF")]), "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        // A was deleted from the staging folder: its record is one the rebuild asks about
        std::fs::remove_file(staged_path(&dir, &shot("A.RAF").0)).unwrap();
        let cam = fake(vec![shot("B.RAF"), shot("C.RAF"), shot("D.RAF"), shot("E.RAF")]);
        // (also with B and C library photos' files by now: their records are then asked about by the stored paths too)
        let mut used = Known::default();
        ["B.RAF", "C.RAF"].iter().for_each(|n| used.uses(&staged_path(&dir, &shot(n).0)));
        for (known, passes) in [(Known::default(), 10), (used, 5)] {
            let mut at = 1;
            loop {
                LOOKUPS.set((0, Some(at)));
                let r = fetch(&cam, "cam-1", &known, &dir, &Progress::default());
                let (asked, _) = LOOKUPS.replace((0, None));
                if asked < at {
                    r.unwrap();
                    break;
                }
                assert_eq!(r, Err(Error::Cancelled));
                assert_eq!(asked, at, "asked on after the cancel");
                assert!(cam.reads.lock().unwrap().is_empty());
                at += 1;
            }
            assert!(at > passes, "every pass was cancelled in: {at}");
            cam.reads.lock().unwrap().clear();
        }
    }

    #[test]
    fn a_cancelled_fetch_resumes_without_reading_again() {
        let dir = temp("resume");
        let mut cam = fake(vec![
            file("DCIM/100", "A.RAF", 1000, Some("2026-10-11T09:00:00")),
            file("DCIM/100", "B.RAF", 1000, Some("2026-10-11T09:00:01")),
            file("DCIM/100", "C.RAF", 1000, Some("2026-10-11T09:00:02")),
        ]);
        cam.cancel_after = Some(1);
        assert_eq!(fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()), Err(Error::Cancelled));
        assert!(staged_path(&dir, &cam.files[0].0).is_file(), "the finished file stays staged");
        cam.cancel_after = None;
        cam.reads.lock().unwrap().clear();
        let r = fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        assert_eq!((r.fetched, r.reused), (2, 1), "{r:?}");
        assert_eq!(*cam.reads.lock().unwrap(), ["B.RAF", "C.RAF"]);
        assert_eq!(r.staged.len(), 3);
    }

    /// Review finding P2 on #1169: a staged file of the same folder, name and size as a different
    /// shot now on the camera (a review was closed, the card reformatted, a new shot took the
    /// number) must not stand in for it.
    #[test]
    fn a_different_shot_with_the_same_name_and_size_is_read_again() {
        let dir = temp("identity");
        let (mut first, a) = file("DCIM/100", "A.JPG", 16, Some("2026-10-11T09:00:00"));
        let cam = fake(vec![(first.clone(), a.clone())]);
        fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        // the new shot: same folder, name and size, another object, a later date, other bytes
        first.object = "o-new".into();
        first.created = Some("2026-10-20T15:30:00".into());
        let b: Vec<u8> = a.iter().map(|x| x ^ 0xff).collect();
        let cam = fake(vec![(first.clone(), b.clone())]);
        let r = fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        assert_eq!((r.fetched, r.reused), (1, 0), "{r:?}");
        assert_eq!(std::fs::read(staged_path(&dir, &first)).unwrap(), b, "the new shot's bytes");
        // and once staged with its record, the same shot is reused
        let r = fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        assert_eq!((r.fetched, r.reused), (0, 1), "{r:?}");
    }

    /// Two cameras with the same name share a staging folder: one's files never stand in for the
    /// other's.
    #[test]
    fn another_camera_with_the_same_name_reads_its_own_files() {
        let dir = temp("othercam");
        let cam = fake(vec![file("DCIM/100", "A.JPG", 16, Some("2026-10-11T09:00:00"))]);
        fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        cam.reads.lock().unwrap().clear();
        let r = fetch(&cam, "cam-2", &Known::default(), &dir, &Progress::default()).unwrap();
        assert_eq!((r.fetched, r.reused), (1, 0), "{r:?}");
        assert_eq!(*cam.reads.lock().unwrap(), ["A.JPG"]);
    }

    /// Without a date from the camera, or with a damaged record, nothing is reused; a damaged
    /// record is no error.
    #[test]
    fn files_that_cant_be_identified_are_read_again() {
        let dir = temp("noid");
        let cam = fake(vec![file("DCIM/100", "A.JPG", 16, None), file("DCIM/100", "B.JPG", 16, Some("2026-10-11T09:00:00"))]);
        fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        std::fs::write(dir.join(MANIFEST), "{not json\n\u{0}\u{fffd}\n{\"camera\": 1}\n").unwrap();
        cam.reads.lock().unwrap().clear();
        let r = fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        assert_eq!((r.fetched, r.reused), (2, 0), "{r:?}");
        // the record is rebuilt: the dated file is reused next time, the undated one never
        cam.reads.lock().unwrap().clear();
        let r = fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        assert_eq!((r.fetched, r.reused), (1, 1), "{r:?}");
        assert_eq!(*cam.reads.lock().unwrap(), ["A.JPG"]);
    }

    #[test]
    fn staging_leftovers_are_removed_but_nothing_outside_it() {
        let dir = temp("clean");
        std::fs::create_dir_all(dir.join("DCIM/099_OLD")).unwrap();
        std::fs::write(dir.join("DCIM/099_OLD/GONE.RAF"), b"x").unwrap();
        std::fs::write(dir.join("DCIM/099_OLD/HALF.RAF.part"), b"x").unwrap();
        let outside = dir.parent().unwrap().parent().unwrap().join("Originals");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("KEEP.RAF"), b"x").unwrap();
        let cam = fake(vec![file("DCIM/100", "A.RAF", 10, Some("2026-10-11T09:00:00"))]);
        let r = fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        assert_eq!(r.fetched, 1);
        assert!(!dir.join("DCIM/099_OLD").exists(), "stale files and their empty folder are gone");
        assert!(outside.join("KEEP.RAF").is_file());
        // a folder that isn't a staging folder is never cleaned
        let other = std::env::temp_dir().join(format!("lc-camimport-notours-{}", std::process::id()));
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("MINE.RAF"), b"x").unwrap();
        clean_staging(&other, &HashSet::new(), &Known::default(), &GO);
        assert!(other.join("MINE.RAF").is_file());
        let _ = std::fs::remove_dir_all(&other);
        // a folder that became a link after its files were chosen: nothing is removed or written through it
        let chosen = dir.join("DCIM/100/A.RAF");
        std::fs::create_dir_all(dir.join("DCIM/EMPTY")).unwrap();
        let away = dir.parent().unwrap().parent().unwrap().join("away");
        for folder in [dir.join("DCIM"), dir.to_path_buf(), dir.parent().unwrap().to_path_buf()] {
            std::fs::rename(&folder, &away).unwrap();
            link_folder(&away, &folder);
            remove_unused(&dir, std::slice::from_ref(&chosen));
            assert!(chosen.is_file() && dir.join("DCIM/EMPTY").is_dir(), "{folder:?}");
            // (with a link inside the staging folder, the record beside it is still the folder's own)
            if dir.starts_with(&folder) {
                write_manifest(&dir, &[]);
                assert!(!read_manifest(&dir).is_empty(), "{folder:?}");
            }
            std::fs::remove_dir(&folder).or_else(|_| std::fs::remove_file(&folder)).unwrap();
            std::fs::rename(&away, &folder).unwrap();
        }
    }

    #[test]
    fn hostile_device_names_stay_inside_the_staging_folder() {
        let dir = PathBuf::from("staging");
        for (folder, name) in [
            ("../../Windows", "evil.RAF"),
            ("DCIM/..", ".."),
            ("C:\\Users", "a:b*c?.JPG"),
            ("/abs/path", "CON.RAF"),
            ("DCIM", "name. . ."),
            ("DCIM", "\u{0}\u{1}x.RAF"),
            ("", ""),
        ] {
            let (mut f, _) = file(folder, name, 1, None);
            f.name = name.into();
            let p = staged_path(&dir, &f);
            assert!(p.starts_with(&dir), "{p:?}");
            for c in p.strip_prefix(&dir).unwrap().components() {
                let std::path::Component::Normal(s) = c else { panic!("{p:?} has {c:?}") };
                let s = s.to_string_lossy();
                assert!(!s.is_empty() && s != "." && s != ".." && !s.ends_with(['.', ' ']), "{p:?}");
                assert!(!s.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*']) && !s.chars().any(char::is_control), "{p:?}");
            }
        }
        assert_eq!(safe_component("CON.RAF"), "_CON.RAF");
        assert_eq!(safe_component("com1"), "_com1");
        assert_eq!(safe_component("COMPANY.JPG"), "COMPANY.JPG");
        assert_eq!(safe_component(&"x".repeat(500)).len(), 120);
        // a long file name keeps its extension, so it is still a supported file
        let long = format!("{}.RAF", "x".repeat(500));
        assert_eq!(safe_file_name(&long), format!("{}.RAF", "x".repeat(116)));
        assert!(crate::import::is_supported(Path::new(&safe_file_name(&long))));
        assert_eq!(safe_file_name(&format!("{}.{}", "x".repeat(200), "y".repeat(40))).chars().count(), 120);
        assert_eq!(safe_file_name("A.JPG"), "A.JPG");
    }

    #[test]
    fn two_names_that_sanitize_alike_are_not_mixed_up() {
        let dir = temp("collide");
        let cam = fake(vec![file("DCIM", "A?.JPG", 10, None), file("DCIM", "A*.JPG", 20, None)]);
        let r = fetch(&cam, "cam-1", &Known::default(), &dir, &Progress::default()).unwrap();
        assert_eq!((r.fetched, r.copies, r.failed.len()), (2, 0, 0), "{r:?}");
        assert_staged(&cam, &r);
        assert_ne!(r.staged[0], r.staged[1]);
    }

    #[test]
    fn staging_lives_in_temp_outside_any_library() {
        assert_eq!(staging_dir("X100T").unwrap(), std::env::temp_dir().join(STAGING).join("X100T"));
        assert_eq!(staging_dir("../x").unwrap(), std::env::temp_dir().join(STAGING).join(".._x"));
    }
}
