//! Retain Info edits that a forced GPU shutdown could not save in the catalog.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use lightcraft_ui_egui::i18n::tr;
use lightcraft_ui_egui::panels::notices::Notice;
use serde_json::{Value, json};

fn directory() -> Option<PathBuf> {
    super::prefs::prefs_path().map(|path| path.with_file_name("metadata-recovery"))
}

pub(super) fn preserve(library: Option<&Path>, drafts: &[Value]) {
    let result = directory().ok_or_else(|| io::Error::other("no settings folder")).and_then(|dir| write_report(&dir, library, drafts));
    if let Err(error) = result {
        log::error!("could not write metadata recovery report: {error}");
        super::launch::stopped_while_running(
            tr("LightCraft stopped after a graphics problem and could not preserve unfinished photo metadata."),
            None,
        );
    }
}

fn write_report(dir: &Path, library: Option<&Path>, drafts: &[Value]) -> io::Result<()> {
    let report = json!({"library": library.map(Path::to_string_lossy), "drafts": drafts});
    let bytes = serde_json::to_vec_pretty(&report)?;
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let path = dir.join(format!("{time}-{}.json", std::process::id()));
    std::fs::create_dir_all(dir)?;
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(&bytes)?;
    file.sync_all()
}

pub(super) fn notice() -> Option<Notice> {
    let dir = directory()?;
    std::fs::read_dir(&dir).ok()?.flatten().any(|entry| entry.path().extension().is_some_and(|ext| ext == "json")).then(|| {
        Notice::new(
            "Photo metadata recovery",
            format!("{}\n\n{}", tr("Review the recovery files for any unfinished photo metadata edits."), dir.display()),
        )
    })
}
