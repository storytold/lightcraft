//! Downloading the SAM 3 model, only when the user asked for it. The downloader itself (mirrors,
//! resuming, checks, the pure-Rust HTTPS client) is the `lightcraft-fetch` crate; this module
//! says what SAM 3 needs and where it may come from.
//!
//! The weights are never part of LightCraft (SAM License, see docs/ai-masks.md). Two downloads are known:
//! SAM 3 ([`SAM3_FILES`]), from the user's own mirrors, and SAM 3.1 ([`PUBLIC_FILES`]), from public repositories.

pub use lightcraft_fetch::*;

use std::path::Path;

const VOCAB: FileSpec = FileSpec {
    name: "vocab.json",
    size: Some(862_328),
    sha256: Some("5047b556ce86ccaf6aa22b3ffccfc52d391ea4accdab9c2f2407da5b742d4363"),
    max: 4 << 20,
};

const MERGES: FileSpec = FileSpec {
    name: "merges.txt",
    size: Some(524_619),
    sha256: Some("9fd691f7c8039210e0fced15865466c65820d09b63988b0174bfe25de299051a"),
    max: 4 << 20,
};

/// The tokenizer files alone, the same in both downloads: what a repair of them fetches.
pub const TOKENIZER_FILES: &[FileSpec] = &[VOCAB, MERGES];

/// The `facebook/sam3` checkpoint files [`crate::Sam3::load`] needs.
///
/// All three are pinned (exact size + SHA-256) to the official `facebook/sam3` checkpoint files,
/// checked against a copy of them on 2026-10-13.
pub const SAM3_FILES: &[FileSpec] = &[
    VOCAB,
    MERGES,
    FileSpec {
        name: crate::WEIGHTS_FILE,
        size: Some(SAM3_WEIGHTS_SIZE),
        sha256: Some("6d06f0a5f84e435071fe6603e61d0b4cc7b40e0d39d487cfd4d67d8cc11cc14a"),
        max: SAM3_WEIGHTS_SIZE,
    },
];

/// Size of the official `model.safetensors` (3.44 GB).
pub const SAM3_WEIGHTS_SIZE: u64 = 3_439_938_512;

/// SAM 3.1, whole: Meta's checkpoint stored as F16, as `Comfy-Org/sam3.1` publishes it. The tokenizer files are the ones
/// of `facebook/sam3`.
pub const PUBLIC_FILES: &[FileSpec] = &[
    VOCAB,
    MERGES,
    FileSpec {
        name: crate::WEIGHTS_FILE,
        size: Some(PUBLIC_WEIGHTS_SIZE),
        sha256: Some("9ba99c92703c2e8b4f47de2d34a539bb8e18923049e238b780d70dbe6368eb03"),
        max: PUBLIC_WEIGHTS_SIZE,
    },
];

/// Size of the public `model.safetensors` (1.75 GB).
pub const PUBLIC_WEIGHTS_SIZE: u64 = 1_745_546_848;

/// Where [`PUBLIC_FILES`] are: under this, at [`PUBLIC_PATHS`].
pub const PUBLIC_MIRRORS: &[&str] = &["https://huggingface.co"];

/// The public Hugging Face repositories (no account), each pinned to one revision. The one with the weights has no
/// tokenizer files.
pub const PUBLIC_PATHS: &[(&str, &str)] = &[
    (crate::WEIGHTS_FILE, "Comfy-Org/sam3.1/resolve/7bb8374780a725b4353ed31f3a9395c9742b5621/checkpoints/sam3.1_multiplex_fp16.safetensors"),
    ("vocab.json", "unsloth/sam3.1/resolve/cd3538905f98152ba184d2791fc5aa5d06e2ae45/vocab.json"),
    ("merges.txt", "unsloth/sam3.1/resolve/cd3538905f98152ba184d2791fc5aa5d06e2ae45/merges.txt"),
];

/// Where LightCraft downloads SAM 3 from, in order: each is a base URL, and file `f` is at
/// `<base>/<f>`.
/// Hugging Face's `facebook/sam3` can't be a default: it is gated (each user must accept the
/// SAM License there and download with their own token).
// TODO(maintainer): add LightCraft's CDN locations (https, primary first), e.g.
// "https://<cdn-host>/models/sam3/<revision>" — the files there must match `SAM3_FILES`.
pub const DEFAULT_MIRRORS: &[&str] = &[];

/// Environment variable with extra mirrors (base URLs separated by commas, spaces or newlines),
/// tried before the defaults.
pub const MIRRORS_ENV: &str = "LIGHTCRAFT_SAM3_MIRRORS";

/// The mirrors to try for SAM 3, in order: the environment variable's, then the mirrors file's
/// (one base URL per line, `#` comments), then [`DEFAULT_MIRRORS`].
pub fn mirrors(env: Option<&str>, file: Option<&Path>) -> Vec<String> {
    lightcraft_fetch::mirrors(env, file, DEFAULT_MIRRORS)
}

/// Download settings for SAM 3: the defaults, plus [`TOKEN_ENV`] for a gated mirror.
pub fn options() -> Options {
    Options { token_env: Some(TOKEN_ENV), ..Options::default() }
}

/// Environment variable with a bearer token for the SAM 3 mirror's own host (a gated Hugging Face repository).
pub const TOKEN_ENV: &str = "LIGHTCRAFT_SAM3_TOKEN";

/// What to tell the user when there is no mirror for the SAM 3 model.
pub fn no_mirrors_message() -> String {
    format!(
        "no download location is configured for the SAM 3 model in this build (set {MIRRORS_ENV}, or put the files in the model folder yourself; see docs/ai-masks.md)"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sam3_mirrors_come_from_the_environment_the_file_and_the_defaults() {
        let m = mirrors(Some("https://a.example/x/"), Some(Path::new("/nonexistent/mirrors.txt")));
        assert_eq!(m.len(), 1 + DEFAULT_MIRRORS.len());
        assert!(no_mirrors_message().contains(MIRRORS_ENV));
    }

    #[test]
    fn without_a_configured_mirror_the_message_names_where_to_set_one() {
        assert!(mirrors(None, None).is_empty(), "no download location is built in until the maintainer adds one");
        assert!(no_mirrors_message().contains(MIRRORS_ENV));
    }
}
