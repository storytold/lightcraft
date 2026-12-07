//! DSRNet transmission inference, ported from mingcv/DSRNet (Apache-2.0).
//! Modified work: LightCraft contributors, 2026. See NOTICE. No PyTorch process at runtime.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
mod net;
#[cfg(not(target_arch = "wasm32"))]
pub use net::Net;

pub const MAX_EDGE: usize = 1024;
pub const WEIGHTS: &str = "model.safetensors";

/// The only weights the app loads: (architecture, SHA-256 of the converted `model.safetensors`,
/// SHA-256 of the author's checkpoint it was converted from). The conversion
/// (`tools/convert-reflection-model.py`) is deterministic, so a model the user converts from the
/// authors' published checkpoints and torchvision's VGG19 (`VGG19_SHA256`) has exactly this hash.
/// The `manifest.json` beside the weights only names the architecture; provenance comes from here.
pub const PINNED: [(&str, &str, &str); 3] = [
    (
        "dsrnet-s",
        "5621c9441dfbc1aab956287a972a946a131da901da52847ae30fecdb40cfbb5c",
        "3d85041c53c025511c654b1b42da35a404d6c76cb1fb790a2adad4028875554c",
    ),
    (
        "dsrnet-l",
        "753c23e67d7a3475a9dc361266d26020f32b72efb80a346fc9c9c85422a408ae",
        "0e6a825e7342a9166eafea8e7714870d6decb3dae2febea603bb67a78341251f",
    ),
    (
        "dsrnet-l-nature",
        "6e52ae5766f7f7443e788d813e5ffcf36fc4d98d2fa52f9a6f7419e329204313",
        "09a7acdb3efef6ad7065164e205bf5173a016ce8b24fc56d9751c8791cf65cff",
    ),
];
/// torchvision's `vgg19-dcbb9e9d.pth`, whose first 30 feature layers every model embeds.
pub const VGG19_SHA256: &str = "dcbb9e9dad569fff7a846263a77324fc34978fea2bfb039c012d710e1776ae44";

/// The pinned SHA-256 of `architecture`'s converted weights, if it is a known model.
pub fn pinned_sha256(architecture: &str) -> Option<&'static str> {
    PINNED.iter().find(|(a, _, _)| *a == architecture).map(|(_, sha, _)| *sha)
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub architecture: String,
    pub sha256: String,
    pub source_sha256: String,
    pub vgg_sha256: String,
}
pub fn installed(dir: &Path) -> bool {
    dir.join(WEIGHTS).is_file() && dir.join("manifest.json").is_file()
}
pub fn manifest(dir: &Path) -> Result<Manifest, String> {
    use std::io::Read;
    let file = std::fs::File::open(dir.join("manifest.json")).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(8193).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    if bytes.len() > 8192 {
        return Err("reflection model manifest too large".into());
    }
    let m: Manifest = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let pinned = PINNED.iter().find(|(a, _, _)| *a == m.architecture);
    if m.version != 1 || pinned.is_none() {
        return Err("unsupported reflection manifest".into());
    }
    if pinned.is_some_and(|(_, sha, source)| !m.sha256.eq_ignore_ascii_case(sha) || !m.source_sha256.eq_ignore_ascii_case(source))
        || !m.vgg_sha256.eq_ignore_ascii_case(VGG19_SHA256)
    {
        return Err("reflection model is not one of the published DSRNet checkpoints".into());
    }
    Ok(m)
}
pub fn verified_weights(dir: &Path) -> Result<(Manifest, Vec<u8>), String> {
    use std::io::Read;
    let m = manifest(dir)?;
    let f = std::fs::File::open(dir.join(WEIGHTS)).map_err(|e| e.to_string())?;
    let n = f.metadata().map_err(|e| e.to_string())?.len();
    if !(16..=768 * 1024 * 1024).contains(&n) {
        return Err("invalid reflection model size".into());
    }
    let mut bytes = Vec::with_capacity(n as usize);
    f.take(n + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    // Checked against the hash compiled into the app, not the manifest's own claim.
    let pinned = pinned_sha256(&m.architecture).ok_or("unsupported reflection manifest")?;
    if bytes.len() as u64 != n || format!("{:x}", Sha256::digest(&bytes)) != pinned {
        return Err("reflection model checksum mismatch".into());
    }
    Ok((m, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn converter_source_hashes_match_the_pins() {
        let script = include_str!("../../../tools/convert-reflection-model.py");
        for (_, _, source) in PINNED {
            assert!(script.contains(source), "convert-reflection-model.py does not pin {source}");
        }
        assert!(script.contains(VGG19_SHA256));
    }
    #[test]
    fn oversized_manifest_and_bad_checksums_are_rejected() {
        let dir = std::env::temp_dir().join(format!("lc-reflection-manifest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("manifest.json"), vec![b' '; 8193]).unwrap();
        assert!(manifest(&dir).unwrap_err().contains("too large"));
        // A manifest that vouches for its own (unknown) weights is not enough.
        let mut m = Manifest {
            version: 1,
            architecture: "dsrnet-s".into(),
            sha256: "0".repeat(64),
            source_sha256: "0".repeat(64),
            vgg_sha256: "0".repeat(64),
        };
        std::fs::write(dir.join("manifest.json"), serde_json::to_vec(&m).unwrap()).unwrap();
        std::fs::write(dir.join(WEIGHTS), vec![0u8; 16]).unwrap();
        assert!(verified_weights(&dir).unwrap_err().contains("published DSRNet"));
        // The right manifest with other bytes: the compiled-in hash decides.
        let (_, sha, source) = PINNED[0];
        (m.sha256, m.source_sha256, m.vgg_sha256) = (sha.into(), source.into(), VGG19_SHA256.into());
        std::fs::write(dir.join("manifest.json"), serde_json::to_vec(&m).unwrap()).unwrap();
        assert!(verified_weights(&dir).unwrap_err().contains("checksum mismatch"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
