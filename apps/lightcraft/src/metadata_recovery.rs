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

pub(super) fn reports_dir() -> Option<PathBuf> {
    directory().filter(|dir| has_reports(dir))
}

fn has_reports(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let Some((time, pid)) = name.to_str().and_then(|s| s.strip_suffix(".json")).and_then(|s| s.split_once('-')) else { return false };
        time.parse::<u128>().is_ok() && pid.parse::<u32>().is_ok() && entry.file_type().is_ok_and(|kind| kind.is_file())
    })
}

pub(super) fn startup_notice(dir: Option<&Path>, after_loss: bool, x11_recovery: Option<&str>) -> Option<Notice> {
    let dir = dir?;
    // The first process consumes the loss marker before it knows whether Wayland can start.
    if !after_loss && x11_recovery.is_none() {
        return None;
    }
    Some(Notice::new(
        "Photo metadata recovery",
        format!(
            "{}\n\n{}",
            tr(
                "Use Help → Show Metadata Recovery Folder to review the reports. After you recover or discard an edit, you can delete its report in your file manager."
            ),
            dir.display()
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_x11_retry_still_points_to_reports_after_wayland_consumed_the_loss_marker() {
        let dir = Path::new("metadata-recovery");
        let retry = crate::gpu_crash::x11_recovery_notice(Some(&std::process::id().to_string()));
        let notice = startup_notice(Some(dir), false, retry.as_deref()).unwrap();
        assert!(notice.text.contains("metadata-recovery"));
        assert!(startup_notice(None, false, retry.as_deref()).is_none());
        assert!(startup_notice(Some(dir), false, None).is_none());
        assert!(startup_notice(Some(dir), true, None).is_some());
    }

    #[test]
    fn the_recovery_folder_remains_available_until_the_last_report_is_deleted() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("lc-metadata-recovery-test-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        std::fs::create_dir(dir.join("3-4.json"))?;
        let other = dir.join("unrelated.json");
        std::fs::write(&other, b"unrelated")?;
        let first = dir.join("1-2.json");
        let second = dir.join("2-2.json");
        std::fs::write(&first, b"{}")?;
        std::fs::write(&second, b"{}")?;

        std::fs::remove_file(first)?;
        assert!(has_reports(&dir));
        std::fs::remove_file(second)?;
        assert!(!has_reports(&dir));
        assert_eq!(std::fs::read(other)?, b"unrelated");
        std::fs::remove_dir_all(dir)
    }
}
