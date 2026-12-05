//! Missing originals: photos whose file is no longer where the library expects it (moved,
//! renamed, on an unplugged drive), and relinking them — one at a time (`photo.relink`) or by
//! searching a folder for files with the same name and size, or the same content
//! (`library.findMissing`).

mod verified;
pub use verified::VerifiedFind;

use std::collections::{HashMap, HashSet};
use std::path::Path;

use lightcraft_catalog::{Catalog, Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::{Result, Session};

/// Every in-scope photo's file ([`Photo::library_file`]: the rule the sidebar count, the Missing
/// Photos view, `library.missing` and Find Missing Photos all use), without touching the disk.
pub fn candidates(cat: &Catalog) -> Vec<String> {
    cat.photos().filter_map(|p| p.library_file().map(str::to_string)).collect()
}

/// [`missing`] with the existence check supplied (tests count the file-system calls).
pub fn missing_with(cat: &Catalog, mut exists: impl FnMut(&str) -> bool) -> Vec<(PhotoId, String)> {
    cat.photos().filter_map(|p| p.library_file().filter(|f| !exists(f)).map(|f| (p.id, f.to_string()))).collect()
}

/// Library photos whose original file can't be found: (id, path).
pub fn missing(s: &Session) -> Vec<(PhotoId, String)> {
    if cfg!(target_arch = "wasm32") {
        return Vec::new();
    }
    let exists = s.media.availability.probe();
    missing_with(&s.catalog, |f| exists(f))
}

/// Every in-scope photo with its file ([`Photo::library_file`]), without touching the disk: what a
/// sweep ([`sweep`]) goes through, so a caller can take the list on its own thread and check
/// the files on another.
pub fn checked(cat: &Catalog) -> Vec<(PhotoId, String)> {
    cat.photos().filter_map(|p| p.library_file().map(|f| (p.id, f.to_string()))).collect()
}

fn fingerprint_of<'a>(entries: impl Iterator<Item = (PhotoId, &'a str)>) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    entries.fold(0u64, |sum, entry| {
        let mut h = DefaultHasher::new();
        entry.hash(&mut h);
        sum.wrapping_add(h.finish())
    })
}

/// What [`checked`] lists, as one number (the photos in scope and the file each one points at,
/// whatever their order), without building the list. A caller that took `checked` and checked its
/// files on another thread compares it with [`fingerprint_of_checked`] to know whether the photos
/// changed meanwhile.
pub fn fingerprint(cat: &Catalog) -> u64 {
    fingerprint_of(cat.photos().filter_map(|p| p.library_file().map(|f| (p.id, f))))
}

/// [`fingerprint`] of the list [`checked`] gave.
pub fn fingerprint_of_checked(files: &[(PhotoId, String)]) -> u64 {
    fingerprint_of(files.iter().map(|(id, f)| (*id, f.as_str())))
}

/// What of `gone` (a sweep's answer, of the catalog as it was) still holds in `cat` as it is now: the
/// photos still in scope that still point at the file that was not found. A photo removed, moved to
/// Recently Deleted or relinked since is not reported as missing; one added since was not checked.
pub fn still_missing(cat: &Catalog, gone: Vec<(PhotoId, String)>) -> Vec<(PhotoId, String)> {
    gone.into_iter().filter(|(id, file)| cat.photo(*id).and_then(|p| p.library_file()) == Some(file.as_str())).collect()
}

/// How many files [`sweep`] checks between two reports of its progress.
const PROGRESS_EVERY: usize = 64;

/// The files among `files` that `exists` doesn't find, in order: [`missing`] for a caller that
/// checks on a thread of its own. `stop` is asked before every check (`None`: it said yes, and
/// the rest was not looked at); `progress` is told how many files are done every few dozen.
pub fn sweep(
    files: Vec<(PhotoId, String)>,
    exists: impl Fn(&str) -> bool,
    stop: impl Fn() -> bool,
    progress: impl Fn(usize),
) -> Option<Vec<(PhotoId, String)>> {
    let mut gone = Vec::new();
    for (done, (id, file)) in files.into_iter().enumerate() {
        if stop() {
            return None;
        }
        if done % PROGRESS_EVERY == 0 {
            progress(done);
        }
        if !exists(&file) {
            gone.push((id, file));
        }
    }
    // (a stop that came during the last check is honoured too)
    (!stop()).then_some(gone)
}

/// `library.missing`'s answer: `[{id, path}]`.
pub fn missing_json(gone: Vec<(PhotoId, String)>) -> Value {
    Value::Array(gone.into_iter().map(|(id, path)| json!({"id": id.0, "path": path})).collect())
}

/// Whether photo `id` is in scope and its file is gone (the Missing Photos view checks only
/// the photos its query already narrowed to). In the app `avail` answers from its cache (files
/// not checked yet count as present until the background check finds them gone).
pub fn is_missing(cat: &Catalog, avail: &crate::availability::Availability, id: PhotoId) -> bool {
    !cfg!(target_arch = "wasm32") && cat.photo(id).and_then(|p| p.library_file()).is_some_and(|f| avail.is_offline(f))
}

pub(crate) fn relink_op(id: PhotoId, path: &str) -> Op {
    let file_name = Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
    Op::Relink { id, file_name, source: Source::File { path: path.to_string() }, format: None }
}

fn relink(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.relink";
    let id = super::photo_id(p, C)?.or(s.active()).ok_or_else(|| bad(C, "no photo (give `id`)"))?;
    let path = str_param(p, "path").ok_or_else(|| bad(C, "missing `path`"))?;
    let abs = std::path::absolute(path).map_err(|e| bad(C, e.to_string()))?;
    if !abs.is_file() {
        return Err(bad(C, format!("{path}: no such file")));
    }
    if !matches!(s.catalog.photo(id).map(|p| &p.source), Some(Source::File { .. })) {
        return Err(bad(C, "only photos from files can be relinked"));
    }
    let abs = abs.to_string_lossy().to_string();
    // the file may differ from the one imported (another export, a raw that decodes now or not):
    // its size, dimensions and preview-only state follow it
    let mut ops = vec![relink_op(id, &abs)];
    if s.media.file_probe.is_some()
        && let (Some(Ok(info)), Some(ph)) = (crate::import::probe_paths(s, std::slice::from_ref(&abs)).pop(), s.catalog.photo(id))
    {
        ops.extend(crate::cmd::convert::content_op(id, ph, info));
    }
    let op = match <[Op; 1]>::try_from(ops) {
        Ok([op]) => op,
        Err(ops) => Op::Batch { ops },
    };
    s.commit("Relink Photo", op)?;
    s.media.forget(id);
    Ok(json!({"id": id.0, "path": abs}))
}

/// The stored content hash of a photo, without the `:dupN` suffix duplicates get.
pub(crate) fn stored_hash(p: &Photo) -> Option<&str> {
    p.content_hash.as_deref().map(|h| h.split(':').next().unwrap_or(h)).filter(|h| !h.is_empty())
}

/// Skip special files before opening them and check the opened handle again
/// because the path may have been replaced. Callers use nonblocking read options on Unix.
fn open_hash_file(path: &str, options: &std::fs::OpenOptions) -> Option<(std::fs::File, std::fs::Metadata)> {
    if !Path::new(path).is_file() {
        return None;
    }
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok().filter(|m| m.is_file())?;
    Some((file, meta))
}

/// The content hash of the file at `path` (as import computes it), if it can be read. Read in
/// pieces: the file is whatever is on the disk, of any size.
pub(crate) fn file_hash(path: &str) -> Option<String> {
    use std::io::Read;
    // the opened file must be regular (a FIFO or device would never end), and no more than its size at open is read
    let (file, meta) = open_hash_file(path, &crate::read_file::read_options())?;
    hash_reader(file.take(meta.len()))
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static HASH_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The content hash of what `r` gives, read in pieces (the hash import computes of the whole).
pub(crate) fn hash_reader(mut r: impl std::io::Read) -> Option<String> {
    #[cfg(test)]
    HASH_READS.set(HASH_READS.get() + 1);
    let mut hasher = lightcraft_preview::Hasher128::new();
    let mut piece = vec![0u8; 1 << 16];
    loop {
        match r.read(&mut piece) {
            Ok(0) => return Some(hasher.finish().to_string()),
            Ok(n) => {
                hasher.update(piece.get(..n)?);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader that gives its bytes a few at a time, and an interruption in between.
    struct Trickle<'a>(&'a [u8], bool);

    impl std::io::Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.1 = !self.1;
            if self.1 {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            let n = self.0.len().min(buf.len()).min(7);
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn a_hash_read_in_pieces_is_the_hash_of_the_whole() {
        // longer than one piece, so the read loop runs more than once
        let bytes: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let whole = lightcraft_preview::hash_bytes(&bytes).to_string();
        assert_eq!(hash_reader(bytes.as_slice()).as_deref(), Some(whole.as_str()));
        assert_eq!(hash_reader(Trickle(&bytes[..1000], false)).as_deref(), Some(lightcraft_preview::hash_bytes(&bytes[..1000]).to_string().as_str()));
        assert_eq!(hash_reader(std::io::empty()).as_deref(), Some(lightcraft_preview::hash_bytes(&[]).to_string().as_str()));
    }

    /// A scratch folder that goes away with the test, however it ends.
    struct Scratch(std::path::PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_file_hash_is_the_import_hash_and_a_missing_file_has_none() {
        let dir = Scratch(std::env::temp_dir().join(format!("lc-file-hash-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).unwrap();
        let f = dir.0.join("a.bin");
        std::fs::write(&f, b"pixels").unwrap();
        assert_eq!(file_hash(f.to_str().unwrap()), Some(lightcraft_preview::hash_bytes(b"pixels").to_string()));
        assert_eq!(file_hash(dir.0.join("nope").to_str().unwrap()), None);
        assert_eq!(file_hash(dir.0.to_str().unwrap()), None, "a folder has no content hash");
        #[cfg(unix)]
        assert_eq!(file_hash("/dev/zero"), None, "a device never ends");
    }
}

/// An in-scope photo ([`Photo::library_file`]) as Find Missing Photos sees it: its file, the size and
/// content hash the library knows (0 / `None` = unknown).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindCandidate {
    pub id: PhotoId,
    /// The original shared by this photo and its virtual copies.
    pub master: PhotoId,
    pub path: String,
    pub size: u64,
    pub hash: Option<String>,
}

/// Every in-scope photo, for [`plan_find_missing`]: the missing ones are looked for, and no
/// photo's file is used for an unrelated photo. No file-system calls: the app takes this snapshot
/// on the UI thread and plans on a worker without holding the session.
pub fn find_candidates(cat: &Catalog) -> Vec<FindCandidate> {
    cat.photos()
        .filter_map(|p| {
            p.library_file().map(|f| FindCandidate {
                id: p.id,
                master: p.copy_of.unwrap_or(p.id),
                path: f.to_string(),
                size: p.file_size,
                hash: stored_hash(p).map(str::to_string),
            })
        })
        .collect()
}

/// A file can belong to one original and its virtual copies. `None` marks a file
/// claimed by unrelated originals: it must not be offered to either family.
#[derive(Default)]
struct FileOwners(HashMap<String, Option<PhotoId>>);

impl FileOwners {
    /// Record a family, keeping conflicts sticky even if that family claims the path again.
    fn claim(&mut self, path: &str, master: PhotoId) {
        if let Some(owner) = self.0.get_mut(path) {
            if *owner != Some(master) {
                *owner = None;
            }
        } else {
            self.0.insert(path.to_string(), Some(master));
        }
    }

    fn unclaimed(&self, path: &str) -> bool {
        !self.0.contains_key(path)
    }

    /// Only unclaimed paths and paths owned exclusively by this family may be used.
    fn available(&self, path: &str, master: PhotoId) -> bool {
        self.0.get(path).is_none_or(|owner| *owner == Some(master))
    }
}

/// How a missing photo's file was recognised.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchBy {
    /// Same name and size (and content, when the library knows its hash).
    Name,
    /// Renamed: same content hash (and size, when the library knows it).
    Content,
    /// A hashless virtual copy shares the file located for its original.
    Original,
}

impl MatchBy {
    /// Stable identifier used by the command result and worker-plan round trip.
    pub fn as_str(self) -> &'static str {
        match self {
            MatchBy::Name => "name",
            MatchBy::Content => "content",
            MatchBy::Original => "original",
        }
    }
}

/// A missing photo and the file found for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundFile {
    pub id: PhotoId,
    pub from: String,
    pub to: String,
    pub by: MatchBy,
    /// Content hash confirmed by the worker for a same-name match, if any.
    pub verified_name_hash: Option<String>,
}

impl FoundFile {
    /// An original-based match follows its original's live location. A hash-based match
    /// must still identify the current file before it can share another family member's path.
    fn can_share(&self, photo: &Photo, hash_of: &mut impl FnMut(&str) -> Option<String>) -> bool {
        if self.by == MatchBy::Original {
            return true;
        }
        let Some(expected) = stored_hash(photo) else { return false };
        if self.by == MatchBy::Name && self.verified_name_hash.as_deref() != Some(expected) {
            return false;
        }
        hash_of(&self.to).as_deref() == Some(expected)
    }
}

/// A missing photo with several look-alike files (same name and size, no hash to tell them
/// apart): skipped, never guessed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AmbiguousFile {
    pub id: PhotoId,
    pub from: String,
    pub candidates: Vec<String>,
}

/// What Find Missing Photos found ([`plan_find_missing`]), before relinking.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FindPlan {
    pub found: Vec<FoundFile>,
    /// In-scope photos that stay missing (the ambiguous ones included).
    pub missing: usize,
    pub ambiguous: Vec<AmbiguousFile>,
}

impl FindPlan {
    /// `{found: [{id, from, to, by, verifiedNameHash?}], missing, ambiguous: [{id, from, candidates}]}` — the
    /// command's result, and what `library.findMissing {found, …}` takes back.
    pub fn to_json(&self) -> Value {
        let found: Vec<Value> = self
            .found
            .iter()
            .map(|f| {
                let mut entry = json!({"id": f.id.0, "from": f.from, "to": f.to, "by": f.by.as_str()});
                if let Some(hash) = &f.verified_name_hash {
                    entry["verifiedNameHash"] = json!(hash);
                }
                entry
            })
            .collect();
        let ambiguous: Vec<Value> = self.ambiguous.iter().map(|a| json!({"id": a.id.0, "from": a.from, "candidates": a.candidates})).collect();
        json!({"found": found, "missing": self.missing, "ambiguous": ambiguous})
    }

    /// The inverse of [`FindPlan::to_json`] (entries it can't read are dropped).
    pub fn from_json(v: &Value) -> FindPlan {
        let list = |k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
        let found = list("found")
            .iter()
            .filter_map(|f| {
                let by = match f.get("by").and_then(Value::as_str) {
                    Some("content") => MatchBy::Content,
                    Some("original") => MatchBy::Original,
                    _ => MatchBy::Name,
                };
                Some(FoundFile {
                    id: PhotoId(f.get("id")?.as_u64()?),
                    from: str_param(f, "from")?.to_string(),
                    to: str_param(f, "to")?.to_string(),
                    verified_name_hash: str_param(f, "verifiedNameHash").map(str::to_owned),
                    by,
                })
            })
            .collect();
        let ambiguous = list("ambiguous")
            .iter()
            .filter_map(|a| {
                let candidates = a.get("candidates")?.as_array()?.iter().filter_map(|c| c.as_str().map(str::to_string)).collect();
                Some(AmbiguousFile { id: PhotoId(a.get("id")?.as_u64()?), from: str_param(a, "from")?.to_string(), candidates })
            })
            .collect();
        let missing = v.get("missing").and_then(Value::as_u64).map_or(0, |n| usize::try_from(n).unwrap_or(usize::MAX));
        FindPlan { found, missing, ambiguous }
    }
}

/// How Find Missing compares file names: the part after the last `/` or `\`, in lower case. A
/// library made on Windows keeps Windows paths, whose `\` isn't a separator to `Path` on macOS or
/// Linux. Files on disk are named by the same rule, so a macOS or Linux file name that holds a
/// `\` (`a\b.jpg`) still meets its photo, and a `b.jpg` beside it makes that match ambiguous
/// rather than a guess. With no `a\b.jpg` there, such a photo may be found as `b.jpg`, if the
/// size on record agrees.
fn name_key(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or_default().to_lowercase()
}

/// The file-system half of Find Missing Photos: which `candidates` are gone, and which file in
/// `folder` (recursively) is each one's. Touches only the disk — never the session — so the app
/// runs it on a worker thread (walking a big folder on a network share and hashing look-alikes
/// takes a while) and relinks the result with `library.findMissing {found, missing, ambiguous}`.
///
/// Matching, per photo:
/// 1. a file with the same name ([`name_key`]: any letter case), the same size and the same
///    content hash;
/// 2. renamed: a file with the same content hash (and the same size, when one is on record; with
///    no size on record every file is read, but the hash alone confirms identity);
/// 3. without a hash to confirm (or the file was edited in place): the one file with the same
///    name and size. Several such files are ambiguous: the photo is skipped and reported in
///    `ambiguous`, never guessed (two cameras' `IMG_0001.CR3` of one size are different photos).
///
/// Files already owned or matched are shared only within an original and its virtual copies,
/// and only when the content hash or the original's located file confirms the match.
/// Originals are matched before hashless copies, which prefer their original's located file over
/// a name-only match. The file must be in the searched folder and its known size must agree.
pub fn plan_find_missing(candidates: &[FindCandidate], folder: &str) -> std::result::Result<FindPlan, String> {
    plan_find_missing_within(candidates, folder, None)
}

/// Limit relink targets to `within`, retaining every candidate for original and ownership context.
/// Filtering the snapshot itself would hide already-located originals and unrelated file owners.
pub fn plan_find_missing_within(candidates: &[FindCandidate], folder: &str, within: Option<&str>) -> std::result::Result<FindPlan, String> {
    if !Path::new(folder).is_dir() {
        return Err(format!("{folder}: not a folder"));
    }
    if cfg!(target_arch = "wasm32") {
        return Ok(FindPlan::default());
    }
    let mut lost: Vec<&FindCandidate> = candidates
        .iter()
        .filter(|c| within.is_none_or(|folder| lightcraft_catalog::query::folder_within(&c.path, folder)))
        .filter(|c| !Path::new(&c.path).exists())
        .collect();
    if lost.is_empty() {
        return Ok(FindPlan::default());
    }
    // Stable order within each group: no hashless copy guesses by name before its original is found.
    lost.sort_by_key(|c| c.id != c.master && c.hash.is_none());
    let mut owners = FileOwners::default();
    for c in candidates {
        owners.claim(&c.path, c.master);
    }
    // Keep already-located files only when a missing member of their family could use them.
    // Otherwise a renamed-file search would stat the entire already-located library again.
    let wanted: HashSet<PhotoId> = lost.iter().map(|c| c.master).collect();
    // file name (lower case) → candidate paths; size → paths (filled lazily)
    let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
    let files: Vec<String> = crate::import::expand(&[folder.to_string()], None)
        .into_iter()
        .filter(|f| owners.0.get(f).is_none_or(|owner| owner.is_some_and(|master| wanted.contains(&master))))
        .collect();
    for f in &files {
        let name = name_key(f);
        if !name.is_empty() {
            by_name.entry(name).or_default().push(f.clone());
        }
    }
    // Only the original is authoritative for a hashless copy; another copy may have been
    // deliberately relinked to a different file. Restrict existing originals to this search.
    let originals: HashMap<PhotoId, &str> =
        candidates.iter().filter(|c| c.id == c.master && wanted.contains(&c.id)).map(|c| (c.id, c.path.as_str())).collect();
    let mut located = HashMap::new();
    for path in &files {
        if let Some(Some(master)) = owners.0.get(path)
            && originals.get(master).is_some_and(|original| *original == path.as_str())
        {
            located.insert(*master, path.clone());
        }
    }
    let mut by_size: Option<HashMap<u64, Vec<String>>> = None;
    let mut hashes: HashMap<String, Option<String>> = HashMap::new();
    let mut hash_of = |f: &str| hashes.entry(f.to_string()).or_insert_with(|| file_hash(f)).clone();
    // Reuse successful and failed stats throughout this search, especially across virtual copies
    // on a network share. Like the content hashes, sizes describe this worker's search snapshot.
    let mut sizes = HashMap::new();
    let mut size_of = |f: &str| {
        if let Some(size) = sizes.get(f) {
            return *size;
        }
        let size = std::fs::metadata(f).map(|m| m.len()).ok();
        sizes.insert(f.to_string(), size);
        size
    };
    let mut plan = FindPlan::default();
    for c in &lost {
        if c.id != c.master
            && c.hash.is_none()
            && let Some(path) = located.get(&c.master)
            && owners.available(path, c.master)
            && (c.size == 0 || size_of(path) == Some(c.size))
        {
            owners.claim(path, c.master);
            plan.found.push(FoundFile { id: c.id, from: c.path.clone(), to: path.clone(), by: MatchBy::Original, verified_name_hash: None });
            continue;
        }
        let name = name_key(&c.path);
        let size = c.size;
        let hash = c.hash.as_deref();
        let named: Vec<&String> = by_name
            .get(&name)
            .map(|v| v.iter().filter(|f| owners.available(f, c.master) && (size == 0 || size_of(f) == Some(size))).collect())
            .unwrap_or_default();
        // 1. same name and size, confirmed by the content hash
        let mut hit: Option<(String, MatchBy)> =
            hash.and_then(|h| named.iter().find(|f| hash_of(f).as_deref() == Some(h))).map(|f| (f.to_string(), MatchBy::Name));
        let verified_name_hash = hit.as_ref().and(hash).map(str::to_owned);
        // 2. renamed: same content, and same size when one is on record
        if hit.is_none()
            && let Some(h) = hash
        {
            if size > 0 {
                let sizes = by_size.get_or_insert_with(|| {
                    let mut m: HashMap<u64, Vec<String>> = HashMap::new();
                    for f in &files {
                        if let Some(n) = size_of(f) {
                            m.entry(n).or_default().push(f.clone());
                        }
                    }
                    m
                });
                hit = sizes
                    .get(&size)
                    .and_then(|v| v.iter().find(|f| owners.available(f, c.master) && hash_of(f).as_deref() == Some(h)))
                    .map(|f| (f.clone(), MatchBy::Content));
            } else {
                hit = files.iter().find(|f| owners.available(f, c.master) && hash_of(f).as_deref() == Some(h)).map(|f| (f.clone(), MatchBy::Content));
            }
        }
        // 3. same name and size only (no hash, or the file was edited in place): one candidate
        //    is taken, several are ambiguous and skipped rather than guessed
        if hit.is_none() {
            // Family ownership allows sharing, but does not prove identity: a sibling may
            // have been deliberately relinked to another image with the same name and size.
            let named: Vec<_> = named.into_iter().filter(|f| owners.unclaimed(f)).collect();
            match named.as_slice() {
                [one] => hit = Some(((*one).clone(), MatchBy::Name)),
                [] => {}
                _ => {
                    plan.ambiguous.push(AmbiguousFile { id: c.id, from: c.path.clone(), candidates: named.iter().map(|f| (*f).clone()).collect() });
                    continue;
                }
            }
        }
        let Some((path, by)) = hit else { continue };
        owners.claim(&path, c.master);
        if originals.contains_key(&c.id) {
            located.insert(c.id, path.clone());
        }
        plan.found.push(FoundFile { id: c.id, from: c.path.clone(), to: path, by, verified_name_hash });
    }
    plan.missing = lost.len() - plan.found.len();
    Ok(plan)
}

/// Relink what [`plan_find_missing`] found, in one undoable step, re-checked against the
/// catalog as it is now (the search may have run on a worker while the library changed): a
/// photo that no longer points at the path it was missing from (relinked, removed) is left
/// alone, and a file now owned by an unrelated original is not used (that photo stays missing).
/// Related originals and copies may share it; duplicate plan entries never relink a photo twice.
/// A copy matched through its original is skipped if that original was moved or removed meanwhile.
/// `missing` is the plan's count, corrected for what changed among the photos the plan names.
fn commit_find(s: &mut Session, mut plan: FindPlan, mut hash_of: impl FnMut(&str) -> Option<String>) -> Result<Value> {
    let still_at = |cat: &Catalog, id: PhotoId, from: &str| cat.photo(id).and_then(|p| p.library_file()) == Some(from);
    let mut owners = FileOwners::default();
    for p in s.catalog.photos() {
        if let Some(path) = p.library_file() {
            owners.claim(path, p.copy_of.unwrap_or(p.id));
        }
    }
    let mut seen = HashSet::new();
    // Submitted worker plans need not retain the planner's order. Validate independent entries
    // first, so an original must pass the same stale-path and ownership checks before its copies.
    plan.found.sort_by_key(|f| matches!(f.by, MatchBy::Original));
    let mut accepted_originals = HashMap::new();
    let mut shared_hashes = HashMap::new();
    let mut shared_hash = |path: &str| shared_hashes.entry(path.to_owned()).or_insert_with(|| hash_of(path)).clone();
    let mut found: Vec<FoundFile> = Vec::new();
    let mut missing = plan.missing;
    for f in plan.found {
        if !still_at(&s.catalog, f.id, &f.from) {
            continue;
        }
        let Some(p) = s.catalog.photo(f.id) else { continue };
        let master = p.copy_of.unwrap_or(p.id);
        if !seen.insert(f.id) {
            continue;
        }
        let original_still_matches = !matches!(f.by, MatchBy::Original)
            || (p.id != master
                && (s.catalog.photo(master).and_then(|original| original.library_file()) == Some(f.to.as_str())
                    || accepted_originals.get(&master) == Some(&f.to)));
        let file_matches =
            std::fs::metadata(&f.to).is_ok_and(|m| m.is_file() && (f.by != MatchBy::Original || p.file_size == 0 || p.file_size == m.len()));
        if !file_matches
            || !original_still_matches
            || !owners.available(&f.to, master)
            || (!owners.unclaimed(&f.to) && !f.can_share(p, &mut shared_hash))
        {
            missing = missing.saturating_add(1);
            continue;
        }
        owners.claim(&f.to, master);
        if p.id == master {
            accepted_originals.insert(master, f.to.clone());
        }
        found.push(f);
    }
    let planned = plan.ambiguous.len();
    let ambiguous: Vec<AmbiguousFile> = plan.ambiguous.into_iter().filter(|a| still_at(&s.catalog, a.id, &a.from)).collect();
    // ambiguous photos relinked meanwhile aren't missing any more
    missing = missing.saturating_sub(planned - ambiguous.len());
    if !found.is_empty() {
        s.commit("Find Missing Photos", Op::Batch { ops: found.iter().map(|f| relink_op(f.id, &f.to)).collect() })?;
        for f in &found {
            s.media.forget(f.id);
        }
    }
    Ok(FindPlan { found, missing, ambiguous }.to_json())
}

/// Search `folder` (recursively) for each missing photo's file ([`plan_find_missing`]) and
/// relink every match in one undoable step. With `found` instead (what a search on a worker
/// thread returned, as `{found, missing, ambiguous}`), only the relinking is done.
fn find_missing(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.findMissing";
    let plan = if p.get("found").is_some_and(Value::is_array) {
        FindPlan::from_json(p)
    } else {
        let folder = str_param(p, "folder").ok_or_else(|| bad(C, "missing `folder`"))?;
        plan_find_missing(&find_candidates(&s.catalog), folder).map_err(|e| bad(C, e))?
    };
    commit_find(s, plan, file_hash)
}

/// Missing-file queries and the undoable locate/find commands shared by every frontend.
pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(query "library.missing", "Missing Photos", [], None, "{} → [{id, path}] — photos whose original file isn't where the library expects it (every file is looked at: on a network share that takes minutes, so the desktop app, asked over its control channel, checks on a worker thread, with a row in the activity stack that can stop it, and answers when it is done)", always, |s, _| {
            Ok(missing_json(missing(s)))
        }),
        cmd!(
            "photo.relink",
            "Locate Photo",
            [],
            None,
            "{id?, path} — point a photo at its file's new location (undo never moves files)",
            always,
            relink
        ),
        cmd!(
            "library.findMissing",
            "Find Missing Photos",
            [],
            None,
            "{folder} — relink every missing photo whose file is somewhere in the folder: same name and size (and content, when the library knows its hash), or — renamed — same size and content; a virtual copy without a hash may use its original's located file when its known size agrees; or {found, missing, ambiguous} — relink what a search already found (the app searches on a worker thread; photos relinked meanwhile and files now used by unrelated photos are skipped; originals and virtual copies may share a file) → {found: [{id, from, to, by: name|content|original}], missing, ambiguous: [{id, from, candidates}] (several same-name candidates and no hash or located original to tell them apart: skipped)}",
            always,
            find_missing
        ),
    ]
}
