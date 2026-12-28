//! A raw LightCraft can't decode is shown from the camera's embedded JPEG ([`lightcraft_catalog::Photo::preview_only`]).
//! A rendered export would be made from that JPEG too, so it is refused unless the caller asks for it (issue #7062).

use std::sync::{Arc, OnceLock};

use lightcraft_catalog::{Catalog, Photo, PhotoId, Source};
use lightcraft_preview::Hash128;

use super::ExportOptions;
use crate::media::{RawDecode, RenderJob, SourceRef};

/// The photos of an export that have only the camera's embedded JPEG to render from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreviewOnlyPhotos {
    pub ids: Vec<PhotoId>,
    /// The file names of the first [`PreviewOnlyPhotos::NAMED`] of them.
    pub names: Vec<String>,
    /// What tells each one's file from another put at its place and read since: its bytes' hash, where the catalog has it.
    files: Vec<String>,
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
            if found.names.len() < Self::NAMED {
                found.names.push(p.file_name.clone());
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
    /// The hash of the file's bytes as the library read them, or as they were when the export was allowed
    /// ([`fingerprint`]). `None`: not known, so no file can be told to be the one allowed.
    known: Option<Hash128>,
    refused: OnceLock<String>,
}

impl PreviewUse {
    pub(super) fn of(p: &Photo, o: &ExportOptions) -> Self {
        let allowed = o.allows_preview_of(p.id);
        let known = match crate::cmd::missing::stored_hash(p) {
            Some(hash) => Hash128::parse(hash),
            // (allowing a whole batch doesn't read every raw of a Lightroom import twice: only a photo known to need it)
            None if allowed && (p.preview_only.is_some() || o.preview_only_photos.is_some()) => fingerprint(p),
            None => None,
        };
        PreviewUse { file_name: p.file_name.clone(), allowed, known, refused: OnceLock::new() }
    }

    /// Asked with the bytes of a raw that can't be decoded, before its embedded JPEG is used instead.
    pub(crate) fn check(&self, bytes: &[u8]) -> Result<(), String> {
        const RELOAD: &str = "Reload it from disk, then export again.";
        // (a reload leaves an unchanged Lightroom import without a hash; naming the photo has its file read)
        const EITHER: &str = "Reload it from disk or name this photo's id in `allowPreviewOnly`, then export again.";
        const ALLOW: &str = "To export from the preview, name this photo's id in `allowPreviewOnly`.";
        let (why, then) = match (self.allowed, self.known.map(|hash| lightcraft_preview::hash_bytes(bytes) == hash)) {
            (true, Some(true)) => return Ok(()),
            (true, Some(false)) => (
                "the file was replaced or changed after the library read it, so the choice to export from its embedded JPEG preview doesn't hold",
                RELOAD,
            ),
            (true, None) => ("it can't be told whether this is still the file whose embedded JPEG preview was to be exported", EITHER),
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
/// describes a raw from its headers), read when its embedded JPEG is allowed. `None` when the file can't be read, or is
/// not the one imported any more by its size or modification time.
fn fingerprint(p: &Photo) -> Option<Hash128> {
    let Source::File { path } = &p.source else { return None };
    let file = std::fs::metadata(path).ok()?;
    let modified = file.modified().ok().and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok());
    let imported = p.header_probe_source.as_ref().filter(|imported| imported.path == *path);
    if file.len() != p.file_size || imported.is_some_and(|imported| Some(imported.modified) != modified) {
        return None;
    }
    crate::cmd::missing::file_hash(path).as_deref().and_then(Hash128::parse)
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
