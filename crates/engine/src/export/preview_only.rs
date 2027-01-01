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

    /// Whether nothing told the file from another when the export was set up.
    fn unknown(&self) -> bool {
        matches!(self, Known::Later { file, .. } if file == UNKNOWN)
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
        const DIALOG: &str = "Choose it in the Export dialog, which reads the whole file first.";
        const ALLOW: &str = "To export from the preview, name this photo's id in `allowPreviewOnly`.";
        let (why, then) = match (self.allowed, self.known.hash().map(|hash| lightcraft_preview::hash_bytes(bytes) == hash)) {
            (true, Some(true)) => return Ok(()),
            (true, Some(false)) => (
                "the file was replaced or changed after the library read it, so the choice to export from its embedded JPEG preview doesn't hold",
                RELOAD,
            ),
            (true, None) if self.known.unknown() => {
                ("it can't be told whether the file was changed since its embedded JPEG preview was asked for", DIALOG)
            }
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
    if allowed == Some(UNKNOWN) {
        return None;
    }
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
    let hash = hash_of(&file, p.file_size)?;
    let is_allowed = || allowed.is_none_or(|then| hash == then || stamp(&file).is_some_and(|(now, _)| now == then));
    // (asked again: the file can be written in place while it is read)
    if is_imported() && is_allowed() { Hash128::parse(&hash) } else { None }
}

/// [`super::prepare_export`] for a photo copied from the window, on the window's thread, which must not wait for a whole raw
/// on a slow drive. Which file a raw without a hash has now is only noted here, and the worker reads all of it if its
/// embedded JPEG is needed. Where nothing but the bytes would tell a later change ([`stamp`]), that JPEG is refused: the
/// file the worker finds may not be the one there now.
pub fn prepare_copy(session: &mut crate::Session, id: PhotoId, o: &ExportOptions) -> Result<super::PreparedExport, String> {
    let o = noting_files(&session.catalog, &[id], o);
    super::prepare_export(session, id, &o, 1)
}

/// [`super::prepare_batch`] on the window's thread, for an export that runs on a worker; as [`prepare_copy`].
pub fn prepare_background(session: &mut crate::Session, ids: &[PhotoId], o: &ExportOptions) -> Result<Vec<super::PreparedExport>, String> {
    let o = noting_files(&session.catalog, ids, o);
    super::prepare_batch(session, ids, &o)
}

/// What stands for a file that nothing is known to tell from another: no file is that one.
const UNKNOWN: &str = "";

/// `o` with the [`stamp`] of the file of each photo that [`PreviewUse::of`] would read whole to tell its file, or
/// [`UNKNOWN`], also for a file changed a moment ago ([`settled`]).
fn noting_files(cat: &Catalog, ids: &[PhotoId], o: &ExportOptions) -> ExportOptions {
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
        {
            let file = crate::read_file::open_regular(path).ok().and_then(|file| stamp(&file)).filter(|(_, changed)| settled(*changed));
            Arc::make_mut(&mut o.preview_only_files).insert(*id, file.map_or_else(|| UNKNOWN.to_owned(), |(stamp, _)| stamp));
        }
    }
    o
}

/// Which files are at `paths` now, for [`ExportOptions::preview_only_files`]: the hash of all their bytes, or [`UNKNOWN`] for
/// one that can't be read. Reading whole files takes a while, so it is not for the window's thread.
pub fn allowed_files(paths: &HashMap<PhotoId, String>) -> HashMap<PhotoId, String> {
    paths.iter().map(|(id, path)| (*id, whole_hash(path).unwrap_or_else(|| UNKNOWN.to_owned()))).collect()
}

fn whole_hash(path: &str) -> Option<String> {
    // (opened once: another file put at the path from here on isn't the one read)
    let file = crate::read_file::open_regular(path).ok()?;
    let size = file.metadata().ok()?.len();
    hash_of(&file, size)
}

/// The hash of the first `size` bytes of an open file.
fn hash_of(file: &std::fs::File, size: u64) -> Option<String> {
    #[cfg(test)]
    if let Some(change) = BEFORE_HASH.take() {
        change();
    }
    crate::cmd::missing::hash_reader(std::io::Read::take(file, size))
}

/// Which file of the disk `file` is, and when it last changed in any way, for the time until a worker has read it, and that
/// time alone, in seconds since 1970. Another file at its place, or written into it, has another stamp also with the same
/// size and modification time: a copy that keeps the dates can't set this one. `None` where it can't be told whether the
/// drive records it: FAT and exFAT have no such time or give the modification time again, which a file last changed by a
/// write to its content has too. `None` too where the drive doesn't say which file it is: another one could have the same times.
fn stamp(file: &std::fs::File) -> Option<(String, i64)> {
    #[cfg(test)]
    if NO_STAMPS.get() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let now = file.metadata().ok()?;
        let changed = (now.ctime(), now.ctime_nsec());
        // (0: a network or phone drive that has no such time to give)
        let tells = changed != (now.mtime(), now.mtime_nsec()) && changed.0 != 0;
        let inode = Some(now.ino()).filter(|inode| *inode != 0);
        #[cfg(test)]
        let inode = inode.filter(|_| !NO_FILE_IDS.get());
        inode.filter(|_| tells).map(|inode| (format!("{} {inode} {changed:?}", now.dev()), changed.0))
    }
    #[cfg(windows)]
    {
        use lightcraft_catalog::safe_file::{open_file_change_time, open_file_id};
        use std::os::windows::fs::MetadataExt;
        let modified = file.metadata().ok()?.last_write_time();
        let changed = open_file_change_time(file).and_then(|at| u64::try_from(at).ok()).filter(|at| *at != modified)?;
        // (counted in 100 ns since 1601)
        let seconds = i64::try_from(changed / 10_000_000).ok()? - 11_644_473_600;
        let id = open_file_id(file);
        #[cfg(test)]
        let id = id.filter(|_| !NO_FILE_IDS.get());
        id.map(|id| (format!("{id:?} {changed}"), seconds))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        None
    }
}

/// Whether a file last changed `at` these seconds since 1970 gets another time when it is changed from now on. A drive can
/// count in whole seconds, or two: a change right after the last one can then leave the time as it was. Not when the time is
/// to come, by a clock that is off.
fn settled(at: i64) -> bool {
    const COARSEST: i64 = 2;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok().and_then(|now| i64::try_from(now.as_secs()).ok());
    #[cfg(test)]
    let now = now.map(|now| now + LATER.get());
    now.is_some_and(|now| now.saturating_sub(at) > COARSEST)
}

#[cfg(test)]
thread_local! {
    /// How many seconds later than it is [`settled`] takes it to be (tests only).
    pub(crate) static LATER: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
    /// Files have no [`stamp`], as on a drive that records no change time (tests only).
    pub(crate) static NO_STAMPS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The drive tells when files last changed, and not which file is which (tests only).
    pub(crate) static NO_FILE_IDS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Called once, when a file was opened and looked at and its bytes are about to be read (tests only).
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
    /// A file is told by its bytes: those of the file that was opened, also when another one is put at its path before they
    /// are read.
    #[test]
    fn a_file_is_read_through_the_handle_it_was_looked_at_with() {
        let dir = std::env::temp_dir().join(format!("lc-preview-only-handle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.nef");
        std::fs::write(&path, b"first").unwrap();
        let (from, aside) = (path.clone(), dir.join("aside.nef"));
        super::BEFORE_HASH.set(Some(Box::new(move || {
            std::fs::rename(&from, &aside).unwrap();
            std::fs::write(&from, b"other").unwrap();
        })));
        let told = super::whole_hash(&path.to_string_lossy());
        assert_eq!(std::fs::read(&path).unwrap(), b"other", "the file was replaced after it was opened");
        assert_eq!(told, crate::cmd::missing::hash_reader(&b"first"[..]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
