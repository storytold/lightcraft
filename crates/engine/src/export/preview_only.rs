//! A raw LightCraft can't decode is shown from the camera's embedded JPEG ([`lightcraft_catalog::Photo::preview_only`]).
//! A rendered export would be made from that JPEG too, so it is refused unless the caller asks for it (issue #7062).

use lightcraft_catalog::{Catalog, PhotoId};

use super::ExportOptions;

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
