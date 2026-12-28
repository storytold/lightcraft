//! Downloading the Depth Anything V2 Small model, only when the user asked for it. The downloader
//! itself (mirrors, resuming, checks, the pure-Rust HTTPS client) is the `lightcraft-fetch` crate;
//! this module says what the model needs and where it may come from.
//!
//! The weights are never part of LightCraft: they are the Depth Anything authors' Small
//! checkpoint, published under the Apache License 2.0.

pub use lightcraft_fetch::*;

use std::path::Path;

/// Size of the official `model.safetensors` (99 MB).
pub const WEIGHTS_SIZE: u64 = 99_173_660;

/// The licence of the weights.
pub const LICENCE_NAME: &str = "Apache License 2.0";
/// The model's page, which states the licence.
pub const LICENCE_URL: &str = "https://huggingface.co/depth-anything/Depth-Anything-V2-Small-hf";

/// The checkpoint [`crate::DepthModel::load`] needs, pinned to the official file (Hugging Face
/// LFS SHA-256).
pub const FILES: &[FileSpec] = &[FileSpec {
    name: crate::WEIGHTS_FILE,
    size: Some(WEIGHTS_SIZE),
    sha256: Some("3152477ce0d8d6978d76b995120de97cb5b928701fd0f817769f59e249a16b70"),
    max: WEIGHTS_SIZE,
}];

/// Where the model is downloaded from, in order: each is a base URL, and file `f` is at
/// `<base>/<f>`. The model's own repository is public (not gated), pinned to a revision, and the
/// file is verified against [`FILES`] wherever it comes from.
pub const DEFAULT_MIRRORS: &[&str] =
    &["https://huggingface.co/depth-anything/Depth-Anything-V2-Small-hf/resolve/5426e4f0f36572d16453bbda7a8389317b1bef99"];

/// Environment variable with extra mirrors (base URLs separated by commas, spaces or newlines),
/// tried before the defaults.
pub const MIRRORS_ENV: &str = "LIGHTCRAFT_DEPTH_MIRRORS";

/// The mirrors to try, in order: the environment variable's, then the mirrors file's (one base
/// URL per line, `#` comments), then [`DEFAULT_MIRRORS`].
pub fn mirrors(env: Option<&str>, file: Option<&Path>) -> Vec<String> {
    lightcraft_fetch::mirrors(env, file, DEFAULT_MIRRORS)
}
