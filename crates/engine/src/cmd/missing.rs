//! Missing originals: photos whose file is no longer where the library expects it (moved,
//! renamed, on an unplugged drive), and relinking them — one at a time (`photo.relink`) or by
//! searching a folder for files with the same name and size, or the same content
//! (`library.findMissing`).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use lightcraft_catalog::{Aspects, Catalog, Op, Photo, PhotoId, Source};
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
    Op::Relink { id, file_name, source: Source::File { path: path.to_string() }, format: None, kind: None }
}

/// The name a relink gives a photo: the file's, unless it has none, or the file is the same content and the
/// catalog already has one (which may be the person's correction).
fn source_name<'a>(file: &'a str, catalog: &'a str, same_content: bool) -> &'a str {
    if file.is_empty() || (same_content && !catalog.is_empty()) { catalog } else { file }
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
    let mut confirmed = false;
    if s.media.file_probe.is_some()
        && let (Some(Ok(info)), Some(ph)) = (crate::import::probe_paths(s, std::slice::from_ref(&abs)).pop(), s.catalog.photo(id))
    {
        confirmed = info.content_hash.is_some() && !crate::cmd::convert::file_changed(ph, &info);
        let known_type = !info.format.is_empty();
        if known_type && let Some(Op::Relink { format, kind, .. }) = ops.first_mut() {
            *format = Some(info.format.clone());
            *kind = (ph.kind != info.kind).then_some(info.kind);
        }
        let format = if known_type { &info.format } else { &ph.format };
        ops.extend(crate::cmd::convert::content_facts_op(id, ph, format, &info));
        // the same bytes at a new place keep the person's corrected names (only empty fields are filled);
        // a replacement is another file, and its facts win
        let same_content = confirmed;
        let camera = source_name(&info.meta.camera, &ph.meta.camera, same_content);
        let make = source_name(&info.meta.make, &ph.meta.make, same_content);
        let lens = source_name(&info.meta.lens, &ph.meta.lens, same_content);
        let lens_make = source_name(&info.meta.lens_make, &ph.meta.lens_make, same_content);
        if camera != ph.meta.camera || make != ph.meta.make || lens != ph.meta.lens || lens_make != ph.meta.lens_make {
            let mut meta = ph.meta.clone();
            meta.camera = camera.to_string();
            meta.make = make.to_string();
            meta.lens = lens.to_string();
            meta.lens_make = lens_make.to_string();
            ops.push(Op::SetMeta { id, meta: Box::new(meta) });
        }
        let same_path = matches!(&ph.source, Source::File { path } if *path == abs);
        ops.extend(crate::cmd::convert::reload_wb_op(ph, &info, camera, same_path));
        confirmed &= !ops.iter().any(|op| matches!(op, Op::SetMeta { .. }));
        // a profile the user chose stays whatever the file says (as in Reload)
        let chosen = ph.embedded_lens.as_ref().is_some_and(|l| l.source == lightcraft_develop::LensSource::Chosen);
        let lens_differs = !chosen && info.embedded_lens.as_ref() != ph.embedded_lens.as_deref();
        confirmed &= !lens_differs;
        if lens_differs {
            ops.push(Op::SetEmbeddedLens { id, lens: info.embedded_lens.map(Box::new) });
        }
    }
    // a lens lookup remembered against the old file ([`lightcraft_catalog::Photo::lens_checked`]) says
    // nothing about the replacement: a later sweep reads it. Only a successful probe that finds the same
    // content hash (the usual moved-file relink) keeps the stamp; a replacement that could not be read, or
    // whose content is unknown, has not been shown to match, so its stamp goes too. The photos that refer to
    // the same file (the original and its copies) were looked up against it as one, so theirs go with it.
    if !confirmed {
        ops.extend(crate::cmd::convert::clear_lens_stamps(&s.catalog, [id]));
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

/// The content hash of the file at `path` (as import computes it), if it can be read. Read in
/// pieces: the file is whatever is on the disk, of any size.
pub(crate) fn file_hash(path: &str) -> Option<String> {
    use std::io::Read;
    // the opened file must be regular (a FIFO or device would never end), and no more than its size at open is read
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok().filter(|m| m.is_file())?;
    hash_reader(file.take(meta.len()))
}

/// The content hash of what `r` gives, read in pieces (the hash import computes of the whole).
pub(crate) fn hash_reader(mut r: impl std::io::Read) -> Option<String> {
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

    /// Issue #5329: a camera's file counter wraps, so an old photo with no size or hash on record and a
    /// newer one with both can share a file name. The newer photo's file is found by its content; the
    /// old photo, earlier in the catalog, must not take that file by its name alone first.
    #[test]
    fn a_content_match_takes_its_file_before_a_name_only_match() {
        let dir = Scratch(std::env::temp_dir().join(format!("lc-find-verified-first-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(dir.0.join("moved")).unwrap();
        let bytes = b"the newer photo's pixels";
        std::fs::write(dir.0.join("moved").join("DSC09354.png"), bytes).unwrap();
        let at = |sub: &str| dir.0.join(sub).join("DSC09354.png").to_string_lossy().into_owned();
        let old = FindCandidate { id: PhotoId(1), path: at("2025"), size: 0, hash: None };
        let new = FindCandidate {
            id: PhotoId(2),
            path: at("2026"),
            size: bytes.len() as u64,
            hash: Some(lightcraft_preview::hash_bytes(bytes).to_string()),
        };
        let plan =
            plan_find_missing(&FindSnapshot { library: 0, revision: 0, photos: vec![old, new] }, dir.0.join("moved").to_str().unwrap()).unwrap();
        let found: Vec<(PhotoId, bool)> = plan.found.iter().map(|f| (f.id, f.verified)).collect();
        assert_eq!(found, vec![(PhotoId(2), true)], "{plan:?}");
        assert_eq!(plan.missing, 1, "the old photo stays missing: {plan:?}");
    }
}

/// An in-scope photo ([`Photo::library_file`]) as Find Missing Photos sees it: its file, the size and
/// content hash the library knows (0 / `None` = unknown).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindCandidate {
    pub id: PhotoId,
    pub path: String,
    pub size: u64,
    pub hash: Option<String>,
}

/// The photos and catalog revision at the start of one search. Even photos
/// that are present then can become missing before the plan is applied.
pub struct FindSnapshot {
    library: u64,
    revision: u64,
    photos: Vec<FindCandidate>,
}

impl FindSnapshot {
    /// Restrict the search to a folder without losing the snapshot revision.
    pub fn retain(&mut self, keep: impl FnMut(&FindCandidate) -> bool) {
        self.photos.retain(keep);
    }

    /// The photos (for the Missing Photos window, which checks paths it is given rather than searching).
    pub fn photos(&self) -> &[FindCandidate] {
        &self.photos
    }

    pub fn into_photos(self) -> Vec<FindCandidate> {
        self.photos
    }
}

/// Every in-scope photo, for [`plan_find_missing`]: the missing ones are looked for, and no
/// photo's file is used for another. No file-system calls, so the app takes this snapshot on the
/// UI thread and plans on a worker without holding the session.
pub fn find_candidates(s: &Session) -> FindSnapshot {
    let photos = s
        .catalog
        .photos()
        .filter_map(|p| {
            p.library_file().map(|f| FindCandidate { id: p.id, path: f.to_string(), size: p.file_size, hash: stored_hash(p).map(str::to_string) })
        })
        .collect();
    FindSnapshot { library: s.library_generation(), revision: s.catalog.revision, photos }
}

/// How a missing photo's file was recognised.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchBy {
    /// Same name and size (and content, when the library knows its hash).
    Name,
    /// Renamed: same content hash (and size, when the library knows it).
    Content,
    /// The path the person gave in the Missing Photos window ([`check_relinks`]).
    Chosen,
}

impl MatchBy {
    pub fn as_str(self) -> &'static str {
        match self {
            MatchBy::Name => "name",
            MatchBy::Content => "content",
            MatchBy::Chosen => "chosen",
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
    /// The file's content hash was read and is the one the library recorded. Without it (same name and size
    /// only) the file is not known to be the same, and relinking it drops the photo's remembered lens miss.
    pub verified: bool,
    // Only a pending worker match needs the value it actually checked.
    verified_hash: Option<String>,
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
    /// Only worker plans carry a revision. Command results and explicit
    /// relink lists from older callers have none.
    pub snapshot_revision: Option<u64>,
    snapshot_library: Option<u64>,
    pub found: Vec<FoundFile>,
    /// In-scope photos that stay missing (the ambiguous ones included).
    pub missing: usize,
    pub ambiguous: Vec<AmbiguousFile>,
}

impl FindPlan {
    /// `{found: [{id, from, to, by, verified}], missing, ambiguous: [{id, from, candidates}]}` — the
    /// command's result. Snapshot fields and verified hashes travel only
    /// from a worker to the commit, never in a public command result.
    pub fn to_json(&self) -> Value {
        let found: Vec<Value> = self
            .found
            .iter()
            .map(|f| {
                let mut hit = json!({"id": f.id.0, "from": f.from, "to": f.to, "by": f.by.as_str(), "verified": f.verified});
                if self.snapshot_revision.is_some()
                    && let Some(hash) = &f.verified_hash
                {
                    hit["verifiedHash"] = json!(hash);
                }
                hit
            })
            .collect();
        let ambiguous: Vec<Value> = self.ambiguous.iter().map(|a| json!({"id": a.id.0, "from": a.from, "candidates": a.candidates})).collect();
        let mut result = json!({"found": found, "missing": self.missing, "ambiguous": ambiguous});
        if let Some(revision) = self.snapshot_revision {
            result["snapshotRevision"] = json!(revision);
            if let Some(library) = self.snapshot_library {
                result["snapshotLibrary"] = json!(library);
            }
        }
        result
    }

    /// The inverse of [`FindPlan::to_json`] (entries it can't read are dropped).
    pub fn from_json(v: &Value) -> FindPlan {
        let list = |k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
        let found = list("found")
            .iter()
            .filter_map(|f| {
                let by = match f.get("by").and_then(Value::as_str) {
                    Some("content") => MatchBy::Content,
                    Some("chosen") => MatchBy::Chosen,
                    _ => MatchBy::Name,
                };
                Some(FoundFile {
                    id: PhotoId(f.get("id")?.as_u64()?),
                    from: str_param(f, "from")?.to_string(),
                    to: str_param(f, "to")?.to_string(),
                    by,
                    // (not said: not known to be the same file)
                    verified: f.get("verified").and_then(Value::as_bool).unwrap_or(false),
                    verified_hash: str_param(f, "verifiedHash").map(str::to_owned),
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
        FindPlan {
            snapshot_library: v.get("snapshotLibrary").and_then(Value::as_u64),
            snapshot_revision: v.get("snapshotRevision").and_then(Value::as_u64),
            found,
            missing,
            ambiguous,
        }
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
/// Rules 1 and 2 run for every photo before rule 3: a file a photo's content confirms is that
/// photo's, even when another photo with the same name and no size or hash on record comes first
/// (camera file counters wrap, so an old and a new photo can share a name). Files that are already
/// some photo's original, or that another photo was just matched with, are not used.
pub fn plan_find_missing(snapshot: &FindSnapshot, folder: &str) -> std::result::Result<FindPlan, String> {
    if !Path::new(folder).is_dir() {
        return Err(format!("{folder}: not a folder"));
    }
    if cfg!(target_arch = "wasm32") {
        return Ok(FindPlan::default());
    }
    let candidates = &snapshot.photos;
    let mut plan = FindPlan { snapshot_library: Some(snapshot.library), snapshot_revision: Some(snapshot.revision), ..FindPlan::default() };
    let lost: Vec<&FindCandidate> = candidates.iter().filter(|c| !Path::new(&c.path).exists()).collect();
    if lost.is_empty() {
        return Ok(plan);
    }
    let in_use: HashSet<&str> = candidates.iter().map(|c| c.path.as_str()).collect();
    // file name (lower case) → candidate paths; size → paths (filled lazily)
    let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
    let files: Vec<String> = crate::import::expand(&[folder.to_string()], None).into_iter().filter(|f| !in_use.contains(f.as_str())).collect();
    for f in &files {
        let name = name_key(f);
        if !name.is_empty() {
            by_name.entry(name).or_default().push(f.clone());
        }
    }
    let mut by_size: Option<HashMap<u64, Vec<String>>> = None;
    let mut hashes: HashMap<String, Option<String>> = HashMap::new();
    let mut hash_of = |f: &str| hashes.entry(f.to_string()).or_insert_with(|| file_hash(f)).clone();
    let size_of = |f: &str| std::fs::metadata(f).map(|m| m.len()).ok();
    let mut used: HashSet<String> = HashSet::new();
    // 1 and 2 read the file's content and find the library's: they run for every photo before 3, so a
    // file that one photo's content confirms is never taken first by another photo's name alone (a
    // camera's file counter wraps, and an older photo of the same name may have no size or hash)
    let mut confirmed: Vec<Option<(String, MatchBy)>> = vec![None; lost.len()];
    for (c, slot) in lost.iter().zip(confirmed.iter_mut()) {
        let Some(h) = c.hash.as_deref() else { continue };
        let size = c.size;
        // 1. same name and size, confirmed by the content hash
        let mut hit: Option<(String, MatchBy)> = by_name
            .get(&name_key(&c.path))
            .and_then(|v| v.iter().find(|f| !used.contains(*f) && (size == 0 || size_of(f) == Some(size)) && hash_of(f).as_deref() == Some(h)))
            .map(|f| (f.clone(), MatchBy::Name));
        // 2. renamed: same content, and same size when one is on record
        if hit.is_none() {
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
                    .and_then(|v| v.iter().find(|f| !used.contains(*f) && hash_of(f).as_deref() == Some(h)))
                    .map(|f| (f.clone(), MatchBy::Content));
            } else {
                hit = files.iter().find(|f| !used.contains(*f) && hash_of(f).as_deref() == Some(h)).map(|f| (f.clone(), MatchBy::Content));
            }
        }
        if let Some((path, _)) = &hit {
            used.insert(path.clone());
        }
        *slot = hit;
    }
    for (c, confirmed) in lost.iter().zip(confirmed) {
        // (1 and 2 read the file's content and found the library's)
        let verified = confirmed.is_some();
        let mut hit = confirmed;
        // 3. same name and size only (no hash, or the file was edited in place): one candidate
        //    is taken, several are ambiguous and skipped rather than guessed
        if hit.is_none() {
            let size = c.size;
            let named: Vec<&String> = by_name
                .get(&name_key(&c.path))
                .map(|v| v.iter().filter(|f| !used.contains(*f) && (size == 0 || size_of(f) == Some(size))).collect())
                .unwrap_or_default();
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
        used.insert(path.clone());
        plan.found.push(FoundFile {
            id: c.id,
            from: c.path.clone(),
            to: path,
            by,
            verified,
            verified_hash: if verified { c.hash.clone() } else { None },
        });
    }
    plan.missing = lost.len() - plan.found.len();
    Ok(plan)
}

/// Relink what [`plan_find_missing`] found, in one undoable step, re-checked against the
/// catalog as it is now (the search may have run on a worker while the library changed): a
/// photo that no longer points at the path it was missing from (relinked, removed) is left
/// alone, and a file that is now some photo's original — or that the plan names twice — is not
/// used (that photo stays missing). `missing` is the plan's count, corrected for what changed
/// among the photos the plan names.
fn commit_find(s: &mut Session, plan: FindPlan) -> Result<Value> {
    if plan.snapshot_library.is_some_and(|library| library != s.library_generation()) {
        return Err(bad("library.findMissing", "another library was opened before the search ended"));
    }
    let still_at = |cat: &Catalog, id: PhotoId, from: &str| cat.photo(id).and_then(|p| p.library_file()) == Some(from);
    // A fallback depends on *every* missing photo having had first pick by
    // content. Undo can restore another photo's missing path without changing
    // either endpoint of this match. If that pass may be stale, leave the
    // fallback for a new search. Never re-read files on the session thread.
    let stale = plan.snapshot_revision.is_some_and(|revision| {
        revision != s.catalog.revision
            // Only photo changes matter. Album edits and browsing a Local
            // folder invalidate catalog-wide tallies but leave these claims intact.
            && s.catalog.photos_changed_since(revision, Aspects::FILE.with(Aspects::PRESENCE)).is_none_or(|ids| !ids.is_empty())
    });
    // (in any spelling: on Windows `c:/photos/B.JPG` is another photo's `C:\Photos\b.jpg`)
    let mut in_use: HashSet<String> = candidates(&s.catalog).iter().map(|c| path_key(c)).collect();
    let mut found = Vec::new();
    let mut missing = plan.missing;
    for f in plan.found {
        if !still_at(&s.catalog, f.id, &f.from) {
            continue;
        }
        // Reload or Undo may have changed even the recorded hash at the
        // same path. The worker verified that previous value only.
        let still_verified =
            || f.verified && f.verified_hash.as_deref().is_some_and(|hash| s.catalog.photo(f.id).and_then(|photo| stored_hash(photo)) == Some(hash));
        if (stale && !still_verified()) || in_use.contains(&path_key(&f.to)) {
            missing = missing.saturating_add(1);
            continue;
        }
        in_use.insert(path_key(&f.to));
        found.push(f);
    }
    let planned = plan.ambiguous.len();
    let ambiguous: Vec<AmbiguousFile> = plan.ambiguous.into_iter().filter(|a| still_at(&s.catalog, a.id, &a.from)).collect();
    // ambiguous photos relinked meanwhile aren't missing any more
    missing = missing.saturating_sub(planned - ambiguous.len());
    if !found.is_empty() {
        let mut ops: Vec<Op> = found.iter().map(|f| relink_op(f.id, &f.to)).collect();
        // a file found by name and size alone is not known to be the one a lens lookup remembered finding nothing
        // in ([`lightcraft_catalog::Photo::lens_checked`]): the photos that refer to it are looked up again
        ops.extend(crate::cmd::convert::clear_lens_stamps(&s.catalog, found.iter().filter(|f| !f.verified).map(|f| f.id)));
        s.commit("Find Missing Photos", Op::Batch { ops })?;
        for f in &found {
            s.media.forget(f.id);
        }
    }
    Ok(FindPlan { found, missing, ambiguous, ..FindPlan::default() }.to_json())
}

/// Search `folder` (recursively) for each missing photo's file ([`plan_find_missing`]) and
/// relink every match in one undoable step. With `found` instead (what a search on a worker
/// thread returned, as `{found, missing, ambiguous}`), only the relinking is done.
fn find_missing(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.findMissing";
    if p.get("found").is_some_and(Value::is_array) {
        // An explicit list without a stamp is supported. A damaged worker
        // stamp must never silently downgrade to such a list.
        let plan = FindPlan::from_json(p);
        if (p.get("snapshotRevision").is_some() || p.get("snapshotLibrary").is_some())
            && (plan.snapshot_revision.is_none() || plan.snapshot_library.is_none())
        {
            return Err(bad(C, "invalid search snapshot"));
        }
        return commit_find(s, plan);
    }
    let folder = str_param(p, "folder").ok_or_else(|| bad(C, "missing `folder`"))?;
    let plan = plan_find_missing(&find_candidates(s), folder).map_err(|e| bad(C, e))?;
    commit_find(s, plan)
}

/// Whether `path` starts with a Windows drive (`D:\`, `d:/`).
fn windows_drive(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b.len() == 2 || b[2] == b'\\' || b[2] == b'/')
}

/// Whether `path` is written the Windows way (a drive, or a share `\\server\…`): there `\` and `/` both separate
/// folders and letter case doesn't tell files apart. Anywhere else `\` is part of a name and case matters.
pub fn windows_path(path: &str) -> bool {
    windows_drive(path) || path.starts_with(r"\\")
}

/// The key two spellings of one file share: a Windows path (`E:/Photos/a.ARW`, `e:\photos\a.arw`) in one case
/// with `\`; any other path as it is.
pub fn path_key(path: &str) -> String {
    if windows_path(path) { path.replace('/', "\\").to_lowercase() } else { path.to_string() }
}

/// Whether `c` separates folders in a path written the Windows way (`windows`: `\` and `/`) or any other way (`/`
/// only: elsewhere a `\` is part of a name).
pub fn is_separator(c: char, windows: bool) -> bool {
    c == '/' || (windows && c == '\\')
}

/// `path` with its beginning `from` replaced by `to` (the Missing Photos window's Replace), or `None` when it
/// doesn't begin with `from`. `from` is matched at a folder boundary (`D:\Photos` doesn't match
/// `D:\Photos 2020\a.jpg`); the root `/` is a folder too. A Windows path ([`windows_path`]) matches in any letter
/// case, beyond ASCII too (`d:\été` matches `D:\Été`), and with either separator, and what follows takes the
/// separator `to` uses, so `D:\Photos` → `/media/john/Photos` gives a path this computer can open. Any other path
/// matches exactly, and only its `/` separate folders: a `\` in a macOS or Linux file name stays part of the name.
pub fn replace_prefix(path: &str, from: &str, to: &str) -> Option<String> {
    let win = windows_path(path);
    let is_sep = |c: char| is_separator(c, win);
    if from.is_empty() {
        return None;
    }
    // a folder's trailing separator is left out; only separators is the root, which every absolute path begins with
    let folder = from.trim_end_matches(is_sep);
    let end = if folder.is_empty() {
        if !path.starts_with(is_sep) {
            return None;
        }
        0
    } else {
        prefix_end(path, folder, win)?
    };
    let rest = &path[end..];
    if !(rest.is_empty() || rest.starts_with(is_sep)) {
        return None;
    }
    let to = to.trim_end_matches(['\\', '/']);
    let sep = if windows_path(to) || (to.contains('\\') && !to.contains('/')) { '\\' } else { '/' };
    let rest: String = rest.chars().map(|c| if is_sep(c) { sep } else { c }).collect();
    Some(format!("{to}{rest}"))
}

/// Where in `path` its beginning `prefix` ends, compared character by character: on a Windows path (`windows`) in
/// any letter case and with either separator, elsewhere exactly; `None` when `path` doesn't begin with it. The
/// position is `path`'s own, so what follows is cut from `path` as it is written, whatever the case.
fn prefix_end(path: &str, prefix: &str, windows: bool) -> Option<usize> {
    let mut chars = path.char_indices();
    for p in prefix.chars() {
        let (_, c) = chars.next()?;
        let same = c == p || (windows && ((is_separator(c, true) && is_separator(p, true)) || c.to_lowercase().eq(p.to_lowercase())));
        if !same {
            return None;
        }
    }
    Some(chars.next().map_or(path.len(), |(i, _)| i))
}

/// How a path proposed for a missing photo compares with what the library recorded ([`check_relinks`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelinkStatus {
    /// A file is there, of the size on record (or the library knows no size): it can be relinked.
    Found,
    /// No file there.
    Absent,
    /// A file of another size than the library recorded: not the file it knew (relinked only on request).
    OtherSize,
    /// The file is already another photo's original.
    InUse,
    /// The photo's own file is back where the library expects it: nothing to relink.
    NotMissing,
}

impl RelinkStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            RelinkStatus::Found => "found",
            RelinkStatus::Absent => "absent",
            RelinkStatus::OtherSize => "otherSize",
            RelinkStatus::InUse => "inUse",
            RelinkStatus::NotMissing => "notMissing",
        }
    }
}

/// A missing photo with the path proposed for it and what is there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelinkCheck {
    pub id: PhotoId,
    pub from: String,
    pub to: String,
    pub status: RelinkStatus,
}

/// What [`check_relinks`] asks of the disk (a pretend disk in tests).
pub struct RelinkIo<'a> {
    pub is_file: &'a dyn Fn(&str) -> bool,
    pub size: &'a dyn Fn(&str) -> Option<u64>,
}

/// The disk as it is.
pub fn real_relink_io() -> RelinkIo<'static> {
    RelinkIo { is_file: &|f| Path::new(f).is_file(), size: &|f| std::fs::metadata(f).ok().map(|m| m.len()) }
}

/// The Missing Photos window's check: for each proposed `(photo, path)`, whether that path holds the photo's file
/// as far as the library can tell (its size), is another photo's original (in any spelling, [`path_key`]), or
/// holds nothing. Photos unknown to
/// `candidates` are left out. Touches only the disk, so the app runs it on a worker thread; relinking what is
/// chosen is `library.findMissing {found: [{id, from, to, by: "chosen"}]}`, one undo step.
pub fn check_relinks(candidates: &[FindCandidate], proposed: &[(PhotoId, String)], io: &RelinkIo<'_>) -> Vec<RelinkCheck> {
    let by_id: HashMap<PhotoId, &FindCandidate> = candidates.iter().map(|c| (c.id, c)).collect();
    let in_use: HashSet<String> = candidates.iter().map(|c| path_key(&c.path)).collect();
    proposed
        .iter()
        .filter_map(|(id, to)| {
            let c = by_id.get(id)?;
            let status = if (io.is_file)(&c.path) {
                RelinkStatus::NotMissing
            } else if in_use.contains(&path_key(to)) {
                RelinkStatus::InUse
            } else if !(io.is_file)(to) {
                RelinkStatus::Absent
            } else if c.size > 0 && (io.size)(to) != Some(c.size) {
                RelinkStatus::OtherSize
            } else {
                RelinkStatus::Found
            };
            Some(RelinkCheck { id: c.id, from: c.path.clone(), to: to.clone(), status })
        })
        .collect()
}

/// What a `library.checkRelinks` request asks to check: given paths, or every missing photo's path with its
/// beginning replaced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelinkRequest {
    /// `{relinks: [{id, to}]}`
    Given(Vec<(PhotoId, String)>),
    /// `{from, to}`: [`replace_prefix`] on every missing photo's path.
    Replace { from: String, to: String },
}

impl RelinkRequest {
    /// The request in `p`, or why it isn't one.
    pub fn parse(p: &Value) -> Result<RelinkRequest> {
        const C: &str = "library.checkRelinks";
        match (p.get("relinks"), str_param(p, "from"), str_param(p, "to")) {
            (Some(list), None, None) => list
                .as_array()
                .ok_or_else(|| bad(C, "`relinks` must be a list of {id, to}"))?
                .iter()
                .map(|r| match (r.get("id").and_then(Value::as_u64), str_param(r, "to")) {
                    (Some(id), Some(to)) => Ok((PhotoId(id), to.to_string())),
                    _ => Err(bad(C, "each relink is {id, to}")),
                })
                .collect::<Result<_>>()
                .map(RelinkRequest::Given),
            (None, Some(from), Some(to)) => Ok(RelinkRequest::Replace { from: from.to_string(), to: to.to_string() }),
            _ => Err(bad(C, "give {from, to} or {relinks: [{id, to}]}")),
        }
    }

    /// The paths proposed and what is at each ([`check_relinks`]). Touches only the disk (the `{from, to}` form
    /// first looks at every photo's file, to take the missing ones): the desktop app runs it on a worker thread.
    pub fn check(&self, candidates: &[FindCandidate], io: &RelinkIo<'_>) -> Vec<RelinkCheck> {
        let replaced: Vec<(PhotoId, String)>;
        let proposed = match self {
            RelinkRequest::Given(list) => list.as_slice(),
            RelinkRequest::Replace { from, to } => {
                replaced = candidates
                    .iter()
                    .filter(|c| !(io.is_file)(&c.path))
                    .filter_map(|c| replace_prefix(&c.path, from, to).map(|new| (c.id, new)))
                    .collect();
                replaced.as_slice()
            }
        };
        check_relinks(candidates, proposed, io)
    }
}

/// `library.checkRelinks`'s answer: `[{id, from, to, status}]`.
pub fn relink_checks_json(checks: &[RelinkCheck]) -> Value {
    Value::Array(checks.iter().map(|r| json!({"id": r.id.0, "from": r.from, "to": r.to, "status": r.status.as_str()})).collect())
}

/// `library.checkRelinks {from?, to?, relinks?: [{id, to}]}`: [`check_relinks`] for the given paths, or for every
/// missing photo whose path begins with `from`, with that beginning replaced by `to` ([`replace_prefix`]). Here it
/// looks at the files on the session's thread; the desktop app answers the request from its control channel on a
/// worker thread instead.
fn check_relinks_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let request = RelinkRequest::parse(p)?;
    let snapshot = find_candidates(s);
    Ok(relink_checks_json(&request.check(snapshot.photos(), &real_relink_io())))
}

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
            "{id?, path} — point a photo at its file's new location; the file's kind and type, white balance and lens profile follow it, and camera and lens names too when it is another file (undo never moves files, and restores the earlier facts)",
            always,
            relink
        ),
        cmd!(
            "library.findMissing",
            "Find Missing Photos",
            [],
            None,
            "{folder} — relink every missing photo whose file is somewhere in the folder: same name and size (and content, when the library knows its hash), or — renamed — same size and content; or {found, missing, ambiguous} — relink what a search already found (the app searches on a worker thread; photos relinked meanwhile and files now in use are skipped) → {found: [{id, from, to, by: name|content, verified: the content hash matched}], missing, ambiguous: [{id, from, candidates}] (several same-name candidates and no hash to tell them apart: skipped)}",
            always,
            find_missing
        ),
        cmd!(
            query "library.checkRelinks",
            "Check Missing Photos' New Paths",
            [],
            None,
            "{from, to} — every missing photo whose path begins with `from`, with that beginning replaced by `to` (a Windows path in any case and with either separator; what follows takes `to`'s separator), or {relinks: [{id, to}]} — the given paths → [{id, from, to, status: found|absent|otherSize|inUse|notMissing}]; relink the found ones with library.findMissing {found: [{id, from, to, by: \"chosen\"}]} (one undo step). Looks at the files: the desktop app, asked over its control channel, checks on a worker thread and answers when it is done",
            always,
            check_relinks_cmd
        ),
    ]
}

#[cfg(test)]
mod relink_tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn a_beginning_is_replaced_at_a_folder_boundary() {
        // another drive letter, in any case and with either separator
        assert_eq!(replace_prefix(r"D:\Photos\2020\a.ARW", r"d:/photos", r"E:\Photos").as_deref(), Some(r"E:\Photos\2020\a.ARW"));
        assert_eq!(replace_prefix(r"D:\Photos\a.ARW", r"D:\", r"E:\").as_deref(), Some(r"E:\Photos\a.ARW"));
        // a Windows library opened on Linux: what follows takes the new separator
        assert_eq!(replace_prefix(r"D:\Photos\2020\a.ARW", r"D:\Photos", "/media/john/Photos").as_deref(), Some("/media/john/Photos/2020/a.ARW"));
        assert_eq!(replace_prefix("/Volumes/Disk/a.jpg", "/Volumes/Disk/", "/media/john/Disk/").as_deref(), Some("/media/john/Disk/a.jpg"));
        // not at a folder boundary, another case off Windows, or nothing to replace: no proposal
        assert_eq!(replace_prefix(r"D:\Photos 2020\a.jpg", r"D:\Photos", r"E:\Photos"), None);
        assert_eq!(replace_prefix("/media/john/photos/a.jpg", "/media/john/Photos", "/mnt/Photos"), None);
        assert_eq!(replace_prefix("/a/b.jpg", "", "/c"), None);
        assert_eq!(replace_prefix(r"C:\a.jpg", r"D:\", r"E:\"), None);
        // a Windows share, in any case
        assert_eq!(replace_prefix(r"\\nas\Photos\a.jpg", r"\\NAS\photos", r"E:\Photos").as_deref(), Some(r"E:\Photos\a.jpg"));
        // off Windows a `\` is part of a file name: it stays one, and doesn't end a folder
        assert_eq!(replace_prefix(r"/old/a\b.jpg", "/old", "/new").as_deref(), Some(r"/new/a\b.jpg"));
        assert_eq!(replace_prefix(r"/old\x/a.jpg", "/old", "/new"), None);
        // the root is a folder: every path moves under the new one
        assert_eq!(replace_prefix("/old/a.jpg", "/", "/mnt/disk").as_deref(), Some("/mnt/disk/old/a.jpg"));
        assert_eq!(replace_prefix(r"D:\Photos\a.jpg", "/", "/mnt/disk"), None);
        // a Windows folder in another case beyond ASCII; what follows keeps its own spelling
        assert_eq!(replace_prefix(r"D:\Été\Ölands\a.jpg", r"d:\été", r"E:\Été").as_deref(), Some(r"E:\Été\Ölands\a.jpg"));
        assert_eq!(replace_prefix("/Été/a.jpg", "/été", "/new"), None, "exact off Windows");
    }

    #[test]
    fn another_photos_windows_original_in_another_spelling_is_in_use() {
        let photo = |id, path: &str| FindCandidate { id: PhotoId(id), path: path.to_string(), size: 100, hash: None };
        let photos = [photo(1, r"D:\Photos\a.jpg"), photo(2, r"E:\Photos\b.jpg"), photo(3, "/old/c.jpg"), photo(4, "/new/C.jpg")];
        let io = RelinkIo { is_file: &|f| !f.starts_with(r"D:") && f != "/old/c.jpg", size: &|_| Some(100) };
        let proposed = [(PhotoId(1), "e:/photos/B.JPG".to_string()), (PhotoId(3), "/new/c.jpg".to_string())];
        let status: Vec<RelinkStatus> = check_relinks(&photos, &proposed, &io).iter().map(|c| c.status).collect();
        // on Windows the same file; elsewhere `c.jpg` and `C.jpg` are two
        assert_eq!(status, [RelinkStatus::InUse, RelinkStatus::Found]);
    }

    #[test]
    fn each_proposed_path_says_what_is_there() {
        let photo = |id, path: &str, size| FindCandidate { id: PhotoId(id), path: path.to_string(), size, hash: None };
        let photos = [
            photo(1, "/old/a.jpg", 100),
            photo(2, "/old/b.jpg", 100),
            photo(3, "/old/c.jpg", 100),
            photo(4, "/old/d.jpg", 100),
            photo(5, "/old/e.jpg", 0),
            photo(6, "/back/f.jpg", 100),
            photo(7, "/new/taken.jpg", 100),
        ];
        let disk: HashMap<&str, u64> =
            HashMap::from([("/new/a.jpg", 100), ("/new/b.jpg", 101), ("/new/e.jpg", 5), ("/back/f.jpg", 100), ("/new/taken.jpg", 100)]);
        let io = RelinkIo { is_file: &|f| disk.contains_key(f), size: &|f| disk.get(f).copied() };
        let proposed: Vec<(PhotoId, String)> = [
            (1, "/new/a.jpg"),
            (2, "/new/b.jpg"),
            (3, "/new/c.jpg"),
            (4, "/new/taken.jpg"),
            (5, "/new/e.jpg"),
            (6, "/new/f.jpg"),
            (99, "/new/x.jpg"),
        ]
        .iter()
        .map(|(id, to)| (PhotoId(*id), to.to_string()))
        .collect();
        let got: Vec<(u64, RelinkStatus)> = check_relinks(&photos, &proposed, &io).iter().map(|r| (r.id.0, r.status)).collect();
        assert_eq!(
            got,
            [
                (1, RelinkStatus::Found),
                (2, RelinkStatus::OtherSize),
                (3, RelinkStatus::Absent),
                (4, RelinkStatus::InUse),
                // no size on record: any size will do
                (5, RelinkStatus::Found),
                (6, RelinkStatus::NotMissing),
            ],
            "a photo the library doesn't have is left out"
        );
    }
}
