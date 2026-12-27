//! A raw LightCraft can't decode is shown from the camera's embedded JPEG ([`lightcraft_catalog::Photo::preview_only`]).
//! A rendered export would be made from that JPEG too, so it is refused unless the caller asks for it (issue #7062).

use std::sync::{Arc, OnceLock};

use lightcraft_catalog::{Catalog, Photo, PhotoId};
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

    /// Those among `ids` that `o` may not export: none when `o` allows them, or when it copies or converts the
    /// original instead of rendering it.
    pub fn refused(cat: &Catalog, ids: &[PhotoId], o: &ExportOptions) -> Option<Self> {
        if o.allow_preview_only || !o.format.is_rendered() {
            return None;
        }
        Some(Self::among(cat, ids)).filter(|found| !found.ids.is_empty())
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
/// holds for the bytes the library knew, and a raw that could be decoded then has none.
pub struct PreviewUse {
    file_name: String,
    /// The file the export was allowed for: its bytes' hash, where the library has it, and its size. `None`: not allowed.
    allowed: Option<(Option<Hash128>, u64)>,
    refused: OnceLock<String>,
}

impl PreviewUse {
    pub(super) fn of(p: &Photo, o: &ExportOptions) -> Self {
        let known = || (crate::cmd::missing::stored_hash(p).and_then(Hash128::parse), p.file_size);
        PreviewUse { file_name: p.file_name.clone(), allowed: o.allow_preview_only.then(known), refused: OnceLock::new() }
    }

    /// Asked with the bytes of a raw that can't be decoded, before its embedded JPEG is used instead.
    pub(crate) fn check(&self, bytes: &[u8]) -> Result<(), String> {
        let why = match self.allowed {
            Some((Some(hash), _)) if lightcraft_preview::hash_bytes(bytes) == hash => return Ok(()),
            Some((None, size)) if bytes.len() as u64 == size => return Ok(()),
            Some(_) => {
                "the file was replaced or changed after the library read it, so the choice to export from its embedded JPEG preview doesn't hold"
            }
            None => {
                "the file was replaced or changed after the library read it, and only the camera's embedded JPEG preview can be read from it now, not the raw data"
            }
        };
        let why = format!("{}: {why}. Reload it from disk, then export again.", self.file_name);
        Err(self.refused.get_or_init(|| why).clone())
    }

    /// Why the file was refused. (Its smart preview may have stood in for it since, as for an original that can't be read.)
    pub(super) fn refused(&self) -> Option<String> {
        self.refused.get().cloned()
    }

    /// Have `job` ask when it reads the photo's file.
    pub(super) fn guard(self: &Arc<Self>, job: &mut RenderJob) {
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

/// Refuse the whole export, before anything is written, when `o` doesn't allow a photo of it that has only its preview.
pub(super) fn check(cat: &Catalog, ids: &[PhotoId], o: &ExportOptions) -> Result<(), String> {
    let Some(found) = PreviewOnlyPhotos::refused(cat, ids, o) else { return Ok(()) };
    let names = match found.unnamed() {
        0 => found.names.join(", "),
        more => format!("{} and {more} more", found.names.join(", ")),
    };
    Err(format!(
        "nothing was exported: only the camera's embedded JPEG preview can be read from {names}, not the raw data. Set `allowPreviewOnly` to true to export from the preview. If the file can be read by now, reload it from disk first."
    ))
}
