//! A raw LightCraft can't decode is shown from the camera's embedded JPEG ([`lightcraft_catalog::Photo::preview_only`]).
//! A rendered export would be made from that JPEG too, so it is refused unless the caller asks for it (issue #7062).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use lightcraft_catalog::{Catalog, MediaKind, Photo, PhotoId, Source};
use lightcraft_preview::Hash128;

use super::ExportOptions;
use crate::media::{RawDecode, RenderJob, SourceRef};

/// The photos of an export that have only the camera's embedded JPEG to render from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreviewOnlyPhotos {
    pub ids: Vec<PhotoId>,
    /// The file names of the first [`PreviewOnlyPhotos::NAMED`] of them.
    pub names: Vec<String>,
    /// What tells each one's file from another put at its place and read since: its bytes' hash, where the catalog has it,
    /// else what the catalog knows of it and, in [`PreviewOnlyPhotos::to_allow`], its last read.
    files: Vec<String>,
    /// The paths of those whose file the catalog has no hash of: a permission needs to say which file it is for
    /// ([`allowed_files`]).
    pub unhashed: HashMap<PhotoId, String>,
}

impl PreviewOnlyPhotos {
    /// The most photos a message names; the rest are counted.
    pub const NAMED: usize = 5;

    /// Those among `ids`, each once.
    pub fn among(cat: &Catalog, ids: &[PhotoId]) -> Self {
        let mut found = Self::default();
        let mut seen = std::collections::HashSet::new();
        for p in ids.iter().filter(|id| seen.insert(**id)).filter_map(|id| cat.photo(*id)).filter(|p| p.preview_only.is_some()) {
            found.ids.push(p.id);
            found.files.push(p.content_hash.clone().unwrap_or_else(|| format!("{} {:?}", p.file_size, p.source)));
            if crate::cmd::missing::stored_hash(p).is_none()
                && let Source::File { path } = &p.source
            {
                found.unhashed.insert(p.id, path.clone());
            }
            if found.names.len() < Self::NAMED {
                found.names.push(p.file_name.clone());
            }
        }
        found
    }

    /// [`PreviewOnlyPhotos::among`], for a permission to be asked for: a file without a hash counts as another one once it
    /// was read again (Reload from Disk), as the catalog can't tell it from one of the same size and date.
    pub fn to_allow(s: &crate::Session, ids: &[PhotoId]) -> Self {
        let mut found = Self::among(&s.catalog, ids);
        for (id, file) in found.ids.iter().zip(&mut found.files) {
            if found.unhashed.contains_key(id)
                && let Some(p) = s.catalog.photo(*id)
            {
                file.push_str(&format!(" {}", s.reload_tickets.last_read(p)));
            }
        }
        found
    }

    /// Those among `ids` that `o` may not export: none when `o` allows each of them, or when it copies or converts the
    /// original instead of rendering it.
    pub fn refused(cat: &Catalog, ids: &[PhotoId], o: &ExportOptions) -> Option<Self> {
        if !o.format.is_rendered() {
            return None;
        }
        let not_allowed: Vec<PhotoId> = ids.iter().copied().filter(|id| !o.allows_preview_of(*id)).collect();
        Some(Self::among(cat, &not_allowed)).filter(|found| !found.ids.is_empty())
    }

    /// Whether these are `other`'s photos with the same files, so that an answer given for `other` holds for them.
    pub fn same_files(&self, other: &Self) -> bool {
        self.ids == other.ids && self.files == other.files
    }

    /// How many of them [`PreviewOnlyPhotos::names`] leaves out.
    pub fn unnamed(&self) -> usize {
        self.ids.len() - self.names.len()
    }
}

/// Whether an export may be rendered from the embedded JPEG of the file it reads. The file is read long after the export
/// was allowed and set up when the export waits for its turn, and another one can be in its place by then: a permission
/// is for one photo and the bytes its file had when it was given.
pub struct PreviewUse {
    file_name: String,
    /// The export was allowed for this photo ([`ExportOptions::allows_preview_of`]).
    allowed: bool,
    known: Known,
    refused: OnceLock<String>,
}

/// The hash of the file's bytes as the library read them, or as they were when the export was allowed ([`fingerprint`]).
/// `None`: not known, so no file can be told to be the one allowed.
enum Known {
    Now(Option<Hash128>),
    /// Which `file` was allowed is known already ([`allowed_files`], [`noting_files`]), so its bytes are read only when they
    /// are asked for, on the export's worker: the window's thread, which sets the export up, must not wait for a whole raw.
    Later {
        photo: Arc<Photo>,
        file: String,
        hash: OnceLock<Option<Hash128>>,
    },
}

impl Known {
    fn hash(&self) -> Option<Hash128> {
        match self {
            Known::Now(hash) => *hash,
            Known::Later { photo, file, hash } => *hash.get_or_init(|| fingerprint(photo, Some(file))),
        }
    }
}

impl PreviewUse {
    pub(super) fn of(p: &Arc<Photo>, o: &ExportOptions) -> Self {
        let allowed = o.allows_preview_of(p.id);
        let known = match crate::cmd::missing::stored_hash(p) {
            Some(hash) => Known::Now(Hash128::parse(hash)),
            // (also a raw the library doesn't list as preview-only: that can turn out while it is exported, when another file
            // can be in its place)
            None if allowed && (p.kind == MediaKind::Raw || o.preview_only_photos.is_some()) => match o.preview_only_files.get(&p.id) {
                Some(file) => Known::Later { photo: p.clone(), file: file.clone(), hash: OnceLock::new() },
                None => Known::Now(fingerprint(p, None)),
            },
            None => Known::Now(None),
        };
        PreviewUse { file_name: p.file_name.clone(), allowed, known, refused: OnceLock::new() }
    }

    /// Asked with the bytes of a raw that can't be decoded, before its embedded JPEG is used instead.
    pub(crate) fn check(&self, bytes: &[u8]) -> Result<(), String> {
        const RELOAD: &str = "Reload it from disk, then export again.";
        const ALLOW: &str = "To export from the preview, name this photo's id in `allowPreviewOnly`.";
        let (why, then) = match (self.allowed, self.known.hash().map(|hash| lightcraft_preview::hash_bytes(bytes) == hash)) {
            (true, Some(true)) => return Ok(()),
            (true, Some(false)) => (
                "the file was replaced or changed after the library read it, so the choice to export from its embedded JPEG preview doesn't hold",
                RELOAD,
            ),
            (true, None) => ("it can't be told whether this is still the file whose embedded JPEG preview was to be exported", RELOAD),
            (false, Some(false)) => (
                "the file was replaced or changed after the library read it, and only the camera's embedded JPEG preview can be read from it now, not the raw data",
                RELOAD,
            ),
            (false, _) => {
                ("only the camera's embedded JPEG preview can be read from it, not the raw data, and the export wasn't allowed to use that", ALLOW)
            }
        };
        let why = format!("{}: {why}. {then}", self.file_name);
        Err(self.refused.get_or_init(|| why).clone())
    }

    /// Why the file was refused. (Its smart preview may have stood in for it since, as for an original that can't be read.)
    pub(super) fn refused(&self) -> Option<String> {
        self.refused.get().cloned()
    }

    /// Have `job` ask when it reads the photo's file. A source decoded earlier to show the photo asked nobody, and may be
    /// of another file than the one allowed: when it is an embedded JPEG, the file is read again.
    pub(super) fn guard(self: &Arc<Self>, session: &mut crate::Session, job: &mut RenderJob) {
        let shown = match &job.source {
            SourceRef::Loaded(from) | SourceRef::Fit { from, .. } => from.info.as_ref().is_some_and(|info| info.embedded_preview),
            _ => false,
        };
        if shown && let Some(p) = session.catalog.photo(job.photo).cloned() {
            job.source = session.media.source_ref_uncached(&p, job.level);
        }
        let SourceRef::File { loader, denoise, .. } = &mut job.source else { return };
        if let Some(load) = loader.take() {
            let asked = self.clone();
            *loader = Some(Arc::new(move |path, max_edge, with| load(path, max_edge, RawDecode { preview: Some(&asked), ..with })));
        }
        if let Some((spec, load)) = denoise.take() {
            let asked = self.clone();
            *denoise =
                Some((spec, Arc::new(move |path, max_edge, spec, with| load(path, max_edge, spec, RawDecode { preview: Some(&asked), ..with }))));
        }
    }
}

impl ExportOptions {
    /// Whether photo `id` may be rendered from its embedded JPEG.
    pub fn allows_preview_of(&self, id: PhotoId) -> bool {
        self.allow_preview_only && self.preview_only_photos.as_ref().is_none_or(|ids| ids.contains(&id))
    }
}

/// The hash of the bytes of a photo's file that the library took in without reading all of them (a Lightroom import
/// describes a raw from its headers), read when its embedded JPEG is allowed, or later when it is known which file was
/// `allowed` ([`allowed_files`], [`noting_files`]). `None` when the file can't be read, is not that one, or is not the one
/// imported any more by its size or modification time.
fn fingerprint(p: &Photo, allowed: Option<&str>) -> Option<Hash128> {
    use std::io::Read;
    let Source::File { path } = &p.source else { return None };
    // opened once: another file put at the path from here on is neither looked at nor read
    let file = crate::read_file::open_regular(path).ok()?;
    let imported = p.header_probe_source.as_ref().filter(|imported| imported.path == *path);
    let is_imported = || {
        file.metadata().is_ok_and(|now| {
            let modified = now.modified().ok().and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok());
            now.len() == p.file_size && imported.is_none_or(|imported| Some(imported.modified) == modified)
        })
    };
    if !is_imported() {
        return None;
    }
    #[cfg(test)]
    if let Some(change) = BEFORE_HASH.take() {
        change();
    }
    let hash = crate::cmd::missing::hash_reader((&file).take(p.file_size))?;
    let is_allowed = || {
        allowed.is_none_or(|then| match identity(&file) {
            Some((now, tells)) => now == then || (!tells && hash == then),
            None => hash == then,
        })
    };
    // (asked again: the file can be written in place while it is read)
    if is_imported() && is_allowed() { Hash128::parse(&hash) } else { None }
}

/// [`super::prepare_export`] for a photo copied from the window, on the window's thread. A raw the library has no hash of can
/// be on a slow drive: which file it has now is only noted here, and the worker reads it if its embedded JPEG is needed.
/// That JPEG is refused when it can't be told which file it is ([`identity`]). A drive without a time of any change (FAT,
/// exFAT) can't tell a file written into since, with the same size and its modification time put back: only reading the
/// whole raw here would, and the window must not wait for that.
pub fn prepare_copy(session: &mut crate::Session, id: PhotoId, o: &ExportOptions) -> Result<super::PreparedExport, String> {
    let o = noting_files(&session.catalog, &[id], o, |path| {
        let now = crate::read_file::open_regular(path).ok().and_then(|file| identity(&file));
        Some(now.map(|(file, _)| file).unwrap_or_default())
    });
    super::prepare_export(session, id, &o, 1)
}

/// [`super::prepare_batch`] on the window's thread, for an export that runs on a worker. As in [`prepare_copy`], which file a
/// raw without a hash has now is only noted, and the worker reads it if its embedded JPEG is needed. A file whose [`stamp`]
/// doesn't tell a later change is still read whole here: read by the worker, one replaced meanwhile would pass for the one
/// allowed. That is any file last changed by a write to its content, however long ago (a plain `cp` on Linux leaves it so),
/// besides every file on a drive that keeps no time of other changes.
pub fn prepare_background(session: &mut crate::Session, ids: &[PhotoId], o: &ExportOptions) -> Result<Vec<super::PreparedExport>, String> {
    let o = noting_files(&session.catalog, ids, o, |path| stamp(&crate::read_file::open_regular(path).ok()?));
    super::prepare_batch(session, ids, &o)
}

/// `o` with what `note` says of the file at the path of each photo that [`PreviewUse::of`] would read whole to tell its file;
/// `None` leaves it to that.
fn noting_files(cat: &Catalog, ids: &[PhotoId], o: &ExportOptions, note: impl Fn(&str) -> Option<String>) -> ExportOptions {
    let mut o = o.clone();
    if !o.format.is_rendered() {
        return o;
    }
    for id in ids {
        if o.allows_preview_of(*id)
            && !o.preview_only_files.contains_key(id)
            && let Some(p) = cat.photo(*id)
            && (p.kind == MediaKind::Raw || o.preview_only_photos.is_some())
            && crate::cmd::missing::stored_hash(p).is_none()
            && let Source::File { path } = &p.source
            && let Some(file) = note(path)
        {
            Arc::make_mut(&mut o.preview_only_files).insert(*id, file);
        }
    }
    o
}

/// Which files are at `paths` now, for [`ExportOptions::preview_only_files`]; empty for one that can't be read, which no
/// file matches. It waits for the disk and may read whole files ([`stamp`]), so it is not for the window's thread.
pub fn allowed_files(paths: &HashMap<PhotoId, String>) -> HashMap<PhotoId, String> {
    paths.iter().map(|(id, path)| (*id, which_file(path, stamp).unwrap_or_default())).collect()
}

/// Which file is at `path`: its `stamp`, or the hash of its bytes when it has none.
fn which_file(path: &str, stamp: impl FnOnce(&std::fs::File) -> Option<String>) -> Option<String> {
    use std::io::Read;
    // (opened once: another file put at the path from here on isn't the one read)
    let file = crate::read_file::open_regular(path).ok()?;
    stamp(&file).or_else(|| {
        let size = file.metadata().ok()?.len();
        crate::cmd::missing::hash_reader((&file).take(size))
    })
}

/// Which file of the disk `file` is, and when it last changed in any way. Another file at its place, or written into it,
/// has another stamp also with the same size and modification time: a copy that keeps the dates can't set this one.
/// `None` where the drive doesn't record it (FAT and exFAT: no such time, or the modification time again), so that only
/// the bytes tell.
fn stamp(file: &std::fs::File) -> Option<String> {
    identity(file).filter(|(_, tells)| *tells).map(|(stamp, _)| stamp)
}

/// The [`stamp`] of `file`, and whether its time is known to be that of any change. When it is the modification time, the
/// drive may record no other, or nothing but the file's bytes was changed last. `None` where the drive gives neither a time
/// that tells nor an id of the file.
fn identity(file: &std::fs::File) -> Option<(String, bool)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let now = file.metadata().ok()?;
        let changed = (now.ctime(), now.ctime_nsec());
        Some((format!("{} {} {changed:?}", now.dev(), now.ino()), changed != (now.mtime(), now.mtime_nsec())))
    }
    #[cfg(windows)]
    {
        use lightcraft_catalog::safe_file::{open_file_change_time, open_file_id};
        use std::os::windows::fs::MetadataExt;
        let modified = file.metadata().ok()?.last_write_time();
        let changed = open_file_change_time(file).and_then(|at| u64::try_from(at).ok()).filter(|at| *at != modified);
        let id = open_file_id(file);
        // (two files can have the same modification time, so that alone doesn't tell which one it is)
        (changed.is_some() || id.is_some()).then(|| (format!("{id:?} {}", changed.unwrap_or(modified)), changed.is_some()))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        None
    }
}

#[cfg(test)]
thread_local! {
    /// Called once, when [`fingerprint`] has looked at a file's size and time and is about to read its bytes (tests only).
    pub(crate) static BEFORE_HASH: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

/// Refuse the whole export, before anything is written, when `o` doesn't allow a photo of it that has only its preview.
pub(super) fn check(cat: &Catalog, ids: &[PhotoId], o: &ExportOptions) -> Result<(), String> {
    let Some(found) = PreviewOnlyPhotos::refused(cat, ids, o) else { return Ok(()) };
    let names = match found.unnamed() {
        0 => found.names.join(", "),
        more => format!("{} and {more} more", found.names.join(", ")),
    };
    Err(format!(
        "nothing was exported: only the camera's embedded JPEG preview can be read from {names}, not the raw data. Set `allowPreviewOnly` to true, or to the ids of the photos it is allowed for, to export from the preview. If the file can be read by now, reload it from disk first."
    ))
}

#[cfg(test)]
mod tests {
    /// On a drive that records no change time a file is told by its bytes: those of the file that was looked at, also when
    /// another one is put at its path before they are read.
    #[test]
    fn a_file_without_a_change_time_is_read_through_the_handle_it_was_looked_at_with() {
        let dir = std::env::temp_dir().join(format!("lc-preview-only-handle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.nef");
        std::fs::write(&path, b"first").unwrap();
        let told = super::which_file(&path.to_string_lossy(), |_| {
            std::fs::rename(&path, dir.join("aside.nef")).unwrap();
            std::fs::write(&path, b"other").unwrap();
            None
        });
        assert_eq!(told, crate::cmd::missing::hash_reader(&b"first"[..]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
