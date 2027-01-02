//! The denoise models LightCraft knows about: what each one is, who may use it, and where to fetch it.
//!
//! None is part of LightCraft. A model with an address here can be downloaded when the user asks and has accepted
//! its terms; anything else is brought by the user as an `.onnx` file with a `denoise-model.json` beside it.

#[cfg(any(feature = "rawnind-model", feature = "nlmf-model", test))]
use crate::licence::{Commercial, Licence};

use crate::manifest::DenoiserManifest;
#[cfg(any(feature = "rawnind-model", feature = "nlmf-model", test))]
use crate::manifest::{Domain, Gain, ModelFormat};

/// A known model, and how to get it.
pub struct Known {
    pub manifest: DenoiserManifest,
    /// What to fetch (an archive or the `.onnx` itself); `None` when the user must bring the file.
    pub download: Option<Download>,
    /// The `.onnx` inside the downloaded archive (`None`: the download is the `.onnx`).
    pub entry: Option<&'static str>,
}

// Keep the darktable export's identity for existing installations and local imports.
#[cfg(feature = "rawnind-model")]
const DARKTABLE_ARCHIVE_SHA256: &str = "d71b5f1e727c85a359e6f74dca9e2016c9d8fc3e2f7ac3e9b347d80ceca969af";

#[cfg(any(feature = "rawnind-model", test))]
fn rawnind_bayer() -> Known {
    let manifest = DenoiserManifest {
        id: "rawnind-bayer".into(),
        name: "RawNIND UtNet2 (Bayer)".into(),
        version: "1.0".into(),
        licence: Licence {
            name: "CC-BY-4.0 OR GPL-3.0".into(),
            commercial: Commercial::Yes,
            url: Some("https://creativecommons.org/licenses/by/4.0/".into()),
            notice: "RawNIND by Benoit Brummer. Its author licenses these weights under your choice of Creative Commons \
                     Attribution 4.0 (CC BY 4.0) or the GNU General Public License v3; LightCraft uses them under CC BY 4.0. \
                     This file is an ONNX conversion of the author's checkpoint \
                     made by the darktable-ai project and packed in its release archive. \
                     You may use the weights for any purpose, commercial work included. If you pass the model file on, credit the author (RawNIND by Benoit \
                     Brummer), name the licence with a link to it (creativecommons.org/licenses/by/4.0) and say whether \
                     you changed the file."
                .into(),
        },
        source: Some("https://github.com/darktable-org/darktable-ai/tree/master/models/rawdenoise-nind".into()),
        sha256: Some("da27509dab6a2915da67e988acd86cf71f9d5bbc8d1aa0ed32933578a887b901".into()),
        size_bytes: Some(31_056_425),
        // shown after "Trained on:"
        provenance: "RawNIND, real photographs of the same scenes taken noisy and clean (images CC BY 4.0 and CC0, \
                     published on Wikimedia Commons and by the University of Louvain). Dataset and model by Benoit Brummer; \
                     papers by Benoit Brummer and Christophe De Vleeschouwer: Joint Denoising, Demosaicing, and Compression: \
                     A Recommended Paradigm for Learning-Based Image Workflows (EUVIP 2026), and arXiv 2501.08924."
            .into(),
        domain: Domain::BayerToRgb,
        tile: 512,
        overlap: 64,
        gain: Gain::MatchMean { nominal: 1.0e6, max_deviation: 0.05 },
        format: ModelFormat::Onnx,
    };
    Known { manifest, download: None, entry: Some("model_bayer.onnx") }
}

#[cfg(any(feature = "rawnind-model", test))]
fn rawnind_bayer_rawmakase() -> Known {
    const REPOSITORY: &str = "https://huggingface.co/pch/rawmakase-models";
    const REVISION: &str = "ce76dbfa066e6eafb1162048613534ae204346b3";
    const SHA256: &str = "5111f19a66a9377002e2ff4ca87de8e3303085b33e6dc11746e42ce811bf6cc1";
    const SIZE: u64 = 31_057_086;
    let manifest = DenoiserManifest {
        id: "rawnind-bayer-rawmakase".into(),
        name: "RawNIND UtNet2 (Bayer, checkpoint 4350000)".into(),
        version: "4350000-ce76dbf".into(),
        licence: Licence {
            name: "CC-BY-4.0".into(),
            commercial: Commercial::Yes,
            url: Some("https://creativecommons.org/licenses/by/4.0/".into()),
            notice: "RawNIND UtNet2 by Benoit Brummer (UCLouvain), licensed under CC BY 4.0 \
                     (https://creativecommons.org/licenses/by/4.0/). RAWmakase converted checkpoint 4350000 from PyTorch to ONNX \
                     with unchanged weights. If you redistribute the file, give credit, link the licence and indicate any changes. \
                     Provided as is, without warranties. The model page links to the full attribution notice."
                .into(),
        },
        source: Some(format!("{REPOSITORY}/blob/{REVISION}/rawnind-utnet2-bayer/MODEL_CARD.md")),
        sha256: Some(SHA256.into()),
        size_bytes: Some(SIZE),
        provenance: "RawNIND dataset (https://doi.org/10.14428/DVN/DEQCIM). Bayer UtNet2 by Benoit Brummer; \
                     research by Benoit Brummer and Christophe De Vleeschouwer (EUVIP 2026, https://arxiv.org/abs/2501.08924)."
            .into(),
        domain: Domain::BayerToRgb,
        tile: 512,
        overlap: 64,
        gain: Gain::MatchMean { nominal: 1.0e6, max_deviation: 0.05 },
        format: ModelFormat::Onnx,
    };
    let download = Download {
        id: manifest.id.clone(),
        url: format!("{REPOSITORY}/resolve/{REVISION}/rawnind-utnet2-bayer/model_bayer.onnx"),
        file_name: "model_bayer.onnx".into(),
        size_bytes: SIZE,
        sha256: SHA256.into(),
    };
    Known { manifest, download: Some(download), entry: None }
}

/// Only files of a catalogued size need hashing to identify a known model.
pub fn matches_known_file_size(bytes: u64) -> bool {
    (cfg!(feature = "rawnind-model") && bytes == 57_700_134) || all().into_iter().any(|k| k.manifest.size_bytes == Some(bytes))
}

/// Identify an archive supported by the local file installer.
pub fn by_archive_sha256(sha256: &str) -> Option<Known> {
    #[cfg(feature = "rawnind-model")]
    {
        (sha256 == DARKTABLE_ARCHIVE_SHA256).then(rawnind_bayer)
    }
    #[cfg(not(feature = "rawnind-model"))]
    {
        let _ = sha256;
        None
    }
}

/// The nonlocal matching-and-filtering raw denoiser (Sánchez-Beeckman and Buades, arXiv 2604.17453), its "rawnoise" model
/// with 25 / 15 / 9 neighbours, as the authors publish it: a PyTorch checkpoint in release v1.0.0 of their MIT-licensed
/// repository. The release states no separate terms for the weights, and they were trained on clean images taken
/// from several research datasets, some of which have terms of their own.
#[cfg(any(feature = "nlmf-model", test))]
fn nlmf_raw() -> Known {
    let sha256 = "b31bc8e21022389b0b209a9d1e6649485ed4dacc552b7ea04612df5f7515fcf2";
    let size = 183_578_760;
    let manifest = DenoiserManifest {
        id: "nlmf-raw".into(),
        name: "Nonlocal Match-Filter (raw)".into(),
        version: "1.0.0".into(),
        licence: Licence {
            name: "MIT (code); no separate terms stated for the weights".into(),
            commercial: Commercial::Unknown,
            url: Some("https://github.com/MIA-UIB/nonlocal-matchfilter/blob/main/LICENSE".into()),
            notice: "The weights are published by the University of the Balearic Islands' authors in their MIT-licensed \
                     repository, which states no separate terms for them. They were trained on clean raw images taken from \
                     the research datasets SID, ELD, SIDD, RawNIND, CRVD, ReCRVD and a Nikon set, with noise added by a \
                     model; some of those datasets have terms of their own, so whether commercial use of the weights is \
                     allowed is unclear. LightCraft does not include them: they are downloaded to your computer at your \
                     request and used by it only."
                .into(),
        },
        source: Some("https://github.com/MIA-UIB/nonlocal-matchfilter".into()),
        sha256: Some(sha256.into()),
        size_bytes: Some(size),
        provenance: "Clean raw images curated from SID, ELD, SIDD, RawNIND, Nikon, CRVD and ReCRVD (460 for training), with \
                     shot and read noise of seven phone and camera sensors added. Paper: arXiv 2604.17453."
            .into(),
        domain: Domain::BayerToRgb,
        tile: 128,
        overlap: 16,
        gain: Gain::None,
        format: ModelFormat::NonlocalMatchFilter,
    };
    let download = Download {
        id: manifest.id.clone(),
        url: "https://github.com/MIA-UIB/nonlocal-matchfilter/releases/download/v1.0.0/rawnoise_25_15_9nbr.ckpt".into(),
        file_name: "rawnoise_25_15_9nbr.ckpt".into(),
        size_bytes: size,
        sha256: sha256.into(),
    };
    Known { manifest, download: Some(download), entry: None }
}

/// Every model LightCraft knows.
pub fn all() -> Vec<Known> {
    vec![
        #[cfg(feature = "rawnind-model")]
        rawnind_bayer_rawmakase(),
        #[cfg(feature = "rawnind-model")]
        rawnind_bayer(),
        #[cfg(feature = "nlmf-model")]
        nlmf_raw(),
    ]
}

/// The known model with this id.
pub fn find(id: &str) -> Option<Known> {
    all().into_iter().find(|k| k.manifest.id == id)
}

/// The known model whose `.onnx` has this SHA-256.
pub fn by_sha256(sha256: &str) -> Option<DenoiserManifest> {
    all().into_iter().map(|k| k.manifest).find(|m| m.sha256.as_deref() == Some(sha256))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Download {
    pub id: String,
    pub url: String,
    /// The name the file is kept under while it waits for the user to accept its terms.
    pub file_name: String,
    pub size_bytes: u64,
    pub sha256: String,
}

pub fn host(url: &str) -> &str {
    url.strip_prefix("https://").and_then(|r| r.split('/').next()).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::validate;

    #[cfg(feature = "rawnind-model")]
    #[test]
    fn the_bayer_offer_keeps_the_legacy_file_import_identity() {
        let legacy = by_archive_sha256(DARKTABLE_ARCHIVE_SHA256).unwrap();
        let old_onnx = by_sha256(legacy.manifest.sha256.as_deref().unwrap()).unwrap();
        let mut offers = all().into_iter().filter(|model| model.download.is_some());
        let offer = offers.next().unwrap();
        assert!(offers.next().is_none());
        assert_eq!(old_onnx, legacy.manifest);
        assert!(find(&old_onnx.id).unwrap().download.is_none());
        assert_ne!(offer.manifest.id, old_onnx.id);
        let downloaded = by_sha256(&offer.download.unwrap().sha256).unwrap();
        assert_eq!(downloaded, offer.manifest);
    }

    #[test]
    fn known_models_are_valid_unique_and_downloaded_over_https() {
        let all = all();
        assert_eq!(all.is_empty(), !cfg!(feature = "rawnind-model") && !cfg!(feature = "nlmf-model"));
        validate(&rawnind_bayer().manifest).unwrap();
        validate(&rawnind_bayer_rawmakase().manifest).unwrap();
        validate(&nlmf_raw().manifest).unwrap();
        for (i, k) in all.iter().enumerate() {
            validate(&k.manifest).unwrap();
            assert!(all.iter().skip(i + 1).all(|o| o.manifest.id != k.manifest.id), "unique ids");
            assert!(!k.manifest.licence.name.is_empty() && !k.manifest.licence.notice.is_empty(), "terms are shown before use");
            if let Some(d) = &k.download {
                assert_eq!(d.id, k.manifest.id);
                assert!(d.url.starts_with("https://") && d.sha256.len() == 64 && d.size_bytes > 0);
                // a name that cannot leave the staging folder
                assert!(!d.file_name.contains(['/', '\\']) && !d.file_name.starts_with('.'));
            }
            // a model that may not be used commercially is never offered for download
            if k.manifest.licence.commercial == Commercial::No {
                assert!(k.download.is_none(), "{}", k.manifest.id);
            }
        }
        assert_eq!(find("rawnind-bayer").is_some(), cfg!(feature = "rawnind-model"));
        assert!(find("nothing").is_none());
        // CC BY 4.0 is the option we use: it allows any use and asks for credit, a licence link and a note of changes,
        // which the terms give (#1760)
        let rawnind = rawnind_bayer_rawmakase().manifest;
        assert!(rawnind.licence.name.starts_with("CC-BY-4.0") && rawnind.licence.commercial == Commercial::Yes);
        assert!(rawnind.licence.notice.contains("Benoit Brummer") && rawnind.provenance.contains("Benoit Brummer"));
        assert_eq!(
            by_sha256("da27509dab6a2915da67e988acd86cf71f9d5bbc8d1aa0ed32933578a887b901").map(|m| m.id),
            if cfg!(feature = "rawnind-model") { Some("rawnind-bayer".into()) } else { None }
        );
    }
}
