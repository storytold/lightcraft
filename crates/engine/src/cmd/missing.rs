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

    /// Whether the disk under `dir` keeps two spellings of one name apart (Linux does; APFS doesn't).
    /// Leaves no file behind.
    fn keeps_spellings_apart(dir: &Path) -> bool {
        let probe = dir.join("Scho\u{308}nau-probe");
        let _ = std::fs::write(&probe, b"");
        let apart = !dir.join("Sch\u{f6}nau-probe").exists();
        let _ = std::fs::remove_file(&probe);
        apart
    }

    /// A Lightroom catalog that passed through macOS spells `ö` decomposed (`o` and U+0308); the
    /// file on a Linux disk is named with the composed `ö`. Locate must still find it by name.
    #[test]
    fn a_decomposed_name_finds_its_composed_file() {
        let dir = Scratch(std::env::temp_dir().join(format!("lc-find-nfc-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(dir.0.join("found")).unwrap();
        std::fs::write(dir.0.join("found").join("20180720-Sch\u{f6}nau-0009.DNG"), b"raw").unwrap();
        let lost = FindCandidate { id: PhotoId(1), path: "D:/Pictures/Scho\u{308}nau/20180720-Scho\u{308}nau-0009.DNG".into(), size: 0, hash: None };
        let plan = plan_find_missing(&FindSnapshot { library: 0, revision: 0, photos: vec![lost] }, dir.0.join("found").to_str().unwrap()).unwrap();
        assert_eq!(plan.found.iter().map(|f| f.id).collect::<Vec<_>>(), vec![PhotoId(1)], "{plan:?}");
    }

    /// Names that differ in letter case still meet when lower-casing changes how a name composes:
    /// there is no capital J with caron, so `J` and U+030C only compose once lower-cased (`ǰ`).
    #[test]
    fn a_name_in_other_case_finds_its_file_whatever_its_form() {
        let dir = Scratch(std::env::temp_dir().join(format!("lc-find-nfc-case-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(dir.0.join("found")).unwrap();
        std::fs::write(dir.0.join("found").join("\u{1f0}.dng"), b"raw").unwrap();
        let lost = FindCandidate { id: PhotoId(1), path: "D:/Pictures/J\u{30c}.DNG".into(), size: 0, hash: None };
        let plan = plan_find_missing(&FindSnapshot { library: 0, revision: 0, photos: vec![lost] }, dir.0.join("found").to_str().unwrap()).unwrap();
        assert_eq!(plan.found.iter().map(|f| f.id).collect::<Vec<_>>(), vec![PhotoId(1)], "{plan:?}");
    }

    /// A file that a photo uses under the other spelling of its name (macOS lists a decomposed name
    /// composed) is that photo's, and a lost photo whose name composes alike does not take it.
    #[cfg(unix)]
    #[test]
    fn a_file_in_use_under_another_spelling_is_not_taken() {
        let dir = Scratch(std::env::temp_dir().join(format!("lc-find-nfc-in-use-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(dir.0.join("found")).unwrap();
        // one file under both spellings: a disk that composes names (APFS) gives that already, and
        // elsewhere a hard link does
        std::fs::write(dir.0.join("found").join("Scho\u{308}nau.DNG"), b"raw").unwrap();
        if !dir.0.join("found").join("Sch\u{f6}nau.DNG").exists() {
            std::fs::hard_link(dir.0.join("found").join("Scho\u{308}nau.DNG"), dir.0.join("found").join("Sch\u{f6}nau.DNG")).unwrap();
        }
        let present = FindCandidate {
            id: PhotoId(1),
            path: dir.0.join("found").join("Scho\u{308}nau.DNG").to_string_lossy().into_owned(),
            size: 0,
            hash: None,
        };
        let lost = FindCandidate { id: PhotoId(2), path: "D:/Pictures/Sch\u{f6}nau.DNG".into(), size: 0, hash: None };
        let plan =
            plan_find_missing(&FindSnapshot { library: 0, revision: 0, photos: vec![present, lost] }, dir.0.join("found").to_str().unwrap()).unwrap();
        assert!(plan.found.is_empty(), "{plan:?}");
    }

    /// A missing photo's recorded path holds no file: the file beside it whose name is the other
    /// spelling of the same name is found for it.
    #[test]
    fn a_missing_path_does_not_hold_its_other_spelling() {
        let dir = Scratch(std::env::temp_dir().join(format!("lc-find-nfc-own-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(dir.0.join("found")).unwrap();
        if !keeps_spellings_apart(&dir.0.join("found")) {
            lightcraft_testkit::skip!(System, "the temporary folder's disk takes both spellings of a name for one file");
            return;
        }
        std::fs::write(dir.0.join("found").join("Sch\u{f6}nau.DNG"), b"raw").unwrap();
        let lost = FindCandidate {
            id: PhotoId(1),
            path: dir.0.join("found").join("Scho\u{308}nau.DNG").to_string_lossy().into_owned(),
            size: 0,
            hash: None,
        };
        let plan = plan_find_missing(&FindSnapshot { library: 0, revision: 0, photos: vec![lost] }, dir.0.join("found").to_str().unwrap()).unwrap();
        assert_eq!(plan.found.iter().map(|f| f.id).collect::<Vec<_>>(), vec![PhotoId(1)], "{plan:?}");
    }

    /// When the name matches only once composed, a file spelled as the photo's name wins: among
    /// several files for one photo, and among several photos for one file.
    #[test]
    fn a_name_spelled_alike_comes_before_one_that_composes_alike() {
        let dir = Scratch(std::env::temp_dir().join(format!("lc-find-nfc-alike-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(dir.0.join("both")).unwrap();
        std::fs::create_dir_all(dir.0.join("one")).unwrap();
        if !keeps_spellings_apart(&dir.0.join("both")) {
            lightcraft_testkit::skip!(System, "the temporary folder's disk takes both spellings of a name for one file");
            return;
        }
        std::fs::write(dir.0.join("both").join("Scho\u{308}nau.DNG"), b"raw").unwrap();
        std::fs::write(dir.0.join("both").join("Sch\u{f6}nau.DNG"), b"raw").unwrap();
        std::fs::write(dir.0.join("one").join("Sch\u{f6}nau.DNG"), b"raw").unwrap();
        let decomposed = FindCandidate { id: PhotoId(1), path: "D:/a/Scho\u{308}nau.DNG".into(), size: 0, hash: None };
        let composed = FindCandidate { id: PhotoId(2), path: "D:/b/Sch\u{f6}nau.DNG".into(), size: 0, hash: None };
        let both =
            plan_find_missing(&FindSnapshot { library: 0, revision: 0, photos: vec![decomposed] }, dir.0.join("both").to_str().unwrap()).unwrap();
        let to: Vec<&str> = both.found.iter().map(|f| file_name(&f.to)).collect();
        assert_eq!(to, vec!["Scho\u{308}nau.DNG"], "{both:?}");
        let decomposed = FindCandidate { id: PhotoId(1), path: "D:/a/Scho\u{308}nau.DNG".into(), size: 0, hash: None };
        let one =
            plan_find_missing(&FindSnapshot { library: 0, revision: 0, photos: vec![decomposed, composed] }, dir.0.join("one").to_str().unwrap())
                .unwrap();
        assert_eq!(one.found.iter().map(|f| f.id).collect::<Vec<_>>(), vec![PhotoId(2)], "{one:?}");
    }

    /// A CJK compatibility ideograph is a different name from its unified form, though NFC makes
    /// them one.
    #[test]
    fn a_compatibility_ideograph_does_not_meet_its_unified_form() {
        let dir = Scratch(std::env::temp_dir().join(format!("lc-find-nfc-cjk-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(dir.0.join("found")).unwrap();
        std::fs::write(dir.0.join("found").join("\u{585a}.jpg"), b"raw").unwrap();
        let lost = FindCandidate { id: PhotoId(1), path: "D:/Pictures/\u{fa10}.jpg".into(), size: 0, hash: None };
        let plan = plan_find_missing(&FindSnapshot { library: 0, revision: 0, photos: vec![lost] }, dir.0.join("found").to_str().unwrap()).unwrap();
        assert!(plan.found.is_empty(), "{plan:?}");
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
}

impl MatchBy {
    pub fn as_str(self) -> &'static str {
        match self {
            MatchBy::Name => "name",
            MatchBy::Content => "content",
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
                let by = if f.get("by").and_then(Value::as_str) == Some("content") { MatchBy::Content } else { MatchBy::Name };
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
/// size on record agrees. Names are compared composed (NFC): a catalog that passed through macOS
/// spells `ö` as `o` and a combining mark, while the same file copied to another disk is often
/// named with the single `ö`, and both name one file. The name is composed again once lower-cased:
/// lower-casing can make a name compose further (there is no capital J with caron, but `ǰ`). CJK
/// compatibility ideographs are kept as they are ([`crate::text::compose`]): NFC would make them
/// their unified forms, and so make visibly different names one.
fn name_key(path: &str) -> String {
    crate::text::compose(&crate::text::compose(file_name(path)).to_lowercase())
}

/// The part of `path` after the last `/` or `\`.
fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or_default()
}

/// Whether two paths that compose alike ([`crate::text::compose`]) are one file: the same device
/// and inode. A disk that composes names (macOS) lists a file a photo records decomposed under the
/// composed name, and both are that one file; on Linux the two spellings can be two files. Windows
/// keeps the spellings apart too, so there only the exact path is one file.
fn same_file(a: &str, b: &str) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(a), std::fs::metadata(b)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        a == b
    }
}

/// Of the files that match a photo by [`name_key`], the one whose name is spelled as the photo's
/// (in any letter case), if there is exactly one.
fn spelled_alike<'a>(recorded: &str, named: &[&'a String]) -> Option<&'a String> {
    let want = file_name(recorded).to_lowercase();
    let mut alike = named.iter().copied().filter(|f| file_name(f).to_lowercase() == want);
    match (alike.next(), alike.next()) {
        (Some(f), None) => Some(f),
        _ => None,
    }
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
    // a present photo's file under another spelling of its path is that photo's too ([`same_file`]);
    // a missing photo's recorded path names no file, so it holds none
    let lost_ids: HashSet<PhotoId> = lost.iter().map(|c| c.id).collect();
    let mut present_alike: HashMap<String, Vec<&str>> = HashMap::new();
    for c in candidates.iter().filter(|c| !lost_ids.contains(&c.id)) {
        present_alike.entry(crate::text::compose(&c.path)).or_default().push(&c.path);
    }
    let taken =
        |f: &str| in_use.contains(f) || present_alike.get(&crate::text::compose(f)).is_some_and(|ps| ps.iter().any(|p| *p != f && same_file(p, f)));
    // file name (lower case) → candidate paths; size → paths (filled lazily)
    let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
    let files: Vec<String> = crate::import::expand(&[folder.to_string()], None).into_iter().filter(|f| !taken(f)).collect();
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
    // (1 and 2 read the file's content and found the library's)
    let verified: Vec<bool> = confirmed.iter().map(Option::is_some).collect();
    let mut hits = confirmed;
    // 3. same name and size only (no hash, or the file was edited in place): one candidate
    //    is taken, several are ambiguous and skipped rather than guessed. A file whose name is
    //    spelled as the photo's (in any case) is that photo's before a file that matches only
    //    once both names are composed: first among several files, and first among photos
    let named = |c: &FindCandidate, used: &HashSet<String>| -> Vec<String> {
        by_name
            .get(&name_key(&c.path))
            .map(|v| v.iter().filter(|f| !used.contains(*f) && (c.size == 0 || size_of(f) == Some(c.size))).cloned().collect())
            .unwrap_or_default()
    };
    for (c, hit) in lost.iter().zip(hits.iter_mut()) {
        if hit.is_none() {
            let named = named(c, &used);
            if let Some(f) = spelled_alike(&c.path, &named.iter().collect::<Vec<_>>()) {
                used.insert(f.clone());
                *hit = Some((f.clone(), MatchBy::Name));
            }
        }
    }
    for (c, hit) in lost.iter().zip(hits.iter_mut()) {
        if hit.is_none() {
            let named = named(c, &used);
            match named.as_slice() {
                [one] => {
                    used.insert(one.clone());
                    *hit = Some((one.clone(), MatchBy::Name));
                }
                [] => {}
                _ => plan.ambiguous.push(AmbiguousFile { id: c.id, from: c.path.clone(), candidates: named }),
            }
        }
    }
    for ((c, hit), verified) in lost.iter().zip(hits).zip(verified) {
        let Some((path, by)) = hit else { continue };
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
    // exact paths: the search already left out files that are a present photo's under another
    // spelling, and the session thread never reads the disk
    let mut in_use: HashSet<String> = candidates(&s.catalog).into_iter().collect();
    // if photos changed since the search, one may now use a found file under another spelling of
    // its path ([`same_file`], which this thread can't ask): such a match is left for a new search
    let mut alike: HashMap<String, Vec<String>> = HashMap::new();
    if stale {
        for p in &in_use {
            alike.entry(crate::text::compose(p)).or_default().push(p.clone());
        }
    }
    let taken_alike = |alike: &HashMap<String, Vec<String>>, f: &FoundFile| {
        stale && alike.get(&crate::text::compose(&f.to)).is_some_and(|ps| ps.iter().any(|p| *p != f.from && *p != f.to))
    };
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
        if (stale && !still_verified()) || in_use.contains(&f.to) || taken_alike(&alike, &f) {
            missing = missing.saturating_add(1);
            continue;
        }
        in_use.insert(f.to.clone());
        if stale {
            alike.entry(crate::text::compose(&f.to)).or_default().push(f.to.clone());
        }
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
    ]
}
