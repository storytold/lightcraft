//! The pixels an import reads for the Auto white balance of photos whose settings come from a preset.
//!
//! A preset on Auto stores the numbers of the photo it was saved from, so each new photo is given its own Auto, worked
//! out on its thumbnail source. Decoding that source is the slow part, and it runs here, in [`ImportJob::prepare`] (on
//! the import's worker); [`commit_prepared`](super::commit_prepared) only measures what was read.

use std::sync::Arc;

use super::job::PreparedItem;
use crate::media::{DecodedSource, FileLoader, SourceLevel, SourceRef};
use crate::presets::preset_brings_auto_wb;

/// What a new photo's file gave for its Auto white balance: its thumbnail source with the facts the decoder gave.
pub(super) struct AutoRead(pub(super) DecodedSource);

impl std::fmt::Debug for AutoRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutoRead").field("width", &self.0.image.width).field("height", &self.0.image.height).finish()
    }
}

/// Which new photos the import reads, and how: taken from the session when the job is made.
#[derive(Clone)]
pub(super) struct AutoReader {
    /// Some preset this import can apply (the import's own, or a default one) names Auto.
    wanted: bool,
    /// The import's own preset names Auto: it applies to every file, whatever its sidecar says.
    own_preset: bool,
    loader: Option<FileLoader>,
}

impl AutoReader {
    pub(super) fn new(s: &crate::Session, opts: &super::ImportOptions) -> Self {
        let own_preset = opts.preset.as_ref().is_some_and(preset_brings_auto_wb);
        let wanted = own_preset || super::defaults::defaults_bring_auto_wb(&s.import_defaults, &s.presets);
        AutoReader { wanted, own_preset, loader: s.media.file_loader.clone() }
    }

    /// Read the thumbnail source of every ready file in `items` that may end on a preset's Auto (several at once). A
    /// file whose sidecar names its own white balance does not, unless the import's preset names Auto after it. A
    /// file that does not decode has no read: the commit keeps the preset's numbers for it.
    pub(super) fn read(&self, items: &mut [PreparedItem]) {
        use rayon::prelude::*;
        if !self.wanted {
            return;
        }
        let mut asked: Vec<(&mut Option<AutoRead>, SourceRef)> = Vec::new();
        for it in items.iter_mut() {
            let PreparedItem::Ready(r) = it else { continue };
            if !self.own_preset && r.sidecar.as_ref().is_some_and(|sc| sc.names_wb()) {
                continue;
            }
            let from = SourceRef::File {
                path: r.stored.clone(),
                max_edge: SourceLevel::Thumb.max_edge(),
                loader: self.loader.clone(),
                fallback: None,
                denoise: None,
                camera_profile: None,
                outliers: r.info.kind == lightcraft_catalog::MediaKind::Raw,
                lens: None,
                reduced: None,
            };
            asked.push((&mut r.auto_read, from));
        }
        let loaded: Vec<Result<DecodedSource, String>> = asked.par_iter().map(|(_, from)| from.load_source()).collect();
        for ((slot, from), read) in asked.into_iter().zip(loaded) {
            match read {
                Ok(src) => *slot = Some(AutoRead(src)),
                Err(e) => {
                    if let SourceRef::File { path, .. } = &from {
                        log::warn!("Auto white balance on imported photo {path}: {e}");
                    }
                }
            }
        }
    }
}

impl AutoRead {
    /// The facts and pixels to work Auto out with for photo `p`, when this read is the source `p` develops from (its
    /// camera profile and chosen lens are those the read was made without).
    pub(super) fn for_photo(
        &self,
        s: &crate::Session,
        p: &lightcraft_catalog::Photo,
    ) -> Option<(Arc<lightcraft_raster::Rgb32f>, lightcraft_pipeline::SourceInfo)> {
        s.media.decoded_fits(&self.0, p).then(|| (self.0.image.clone(), self.0.info_or(crate::media::source_info(p))))
    }
}
