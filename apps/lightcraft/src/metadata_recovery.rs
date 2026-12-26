//! Retain Info edits that a forced GPU shutdown could not save in the catalog.

use std::io;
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
    #[cfg(windows)]
    {
        publish_on_volume(volume_flags(dir)?, &path, &bytes)
    }
    #[cfg(not(windows))]
    {
        lightcraft_engine::catalog::safe_file::write_new_private(&path, &bytes)
    }
}

#[cfg(windows)]
fn volume_flags(dir: &Path) -> io::Result<winsafe::co::FILE_VOL> {
    let dir = std::path::absolute(dir)?;
    let root = winsafe::GetVolumePathName(dir.to_str().ok_or(io::ErrorKind::InvalidInput)?).map_err(io::Error::other)?;
    let mut flags = winsafe::co::FILE_VOL::default();
    winsafe::GetVolumeInformation(Some(&root), None, None, None, Some(&mut flags), None).map_err(io::Error::other)?;
    Ok(flags)
}

#[cfg(windows)]
fn publish_on_volume(flags: winsafe::co::FILE_VOL, path: &Path, bytes: &[u8]) -> io::Result<()> {
    // A portable profile can be on a volume that ignores the staging file's access list.
    // Craft checks the final file after publication. Refuse such volumes before the first write.
    if !flags.has(winsafe::co::FILE_VOL::PERSISTENT_ACLS) {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "the recovery volume cannot enforce private access"));
    }
    craft::platform::owner_only::create_private_file_for_current_user(path, bytes)
}

pub(super) fn reports_dir() -> Option<PathBuf> {
    directory().filter(|dir| has_reports(dir))
}

fn has_reports(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let Some((time, pid)) = name.to_str().and_then(|s| s.strip_suffix(".json")).and_then(|s| s.split_once('-')) else { return false };
        // On volumes without hard links, an interrupted rename can leave an empty reservation.
        time.parse::<u128>().is_ok() && pid.parse::<u32>().is_ok() && entry.metadata().is_ok_and(|m| m.is_file() && m.len() > 0)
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
    fn only_complete_private_reports_are_published() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("lc-metadata-write-test-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        let drafts = [json!({"edit": {"ids": [1], "title": "Rome"}})];
        #[cfg(windows)]
        {
            let flags = winsafe::co::FILE_VOL::CASE_PRESERVED_NAMES;
            let refusal = publish_on_volume(flags, &dir.join("1-2.json"), b"private");
            assert_eq!(refusal.unwrap_err().kind(), io::ErrorKind::Unsupported);
            assert!(std::fs::read_dir(&dir)?.next().is_none());
        }
        // The catalog writer has a disk-full fault injector. Windows uses the platform
        // writer instead and checks the actual access list below.
        #[cfg(not(windows))]
        {
            let _full = lightcraft_engine::catalog::safe_file::fail_writes_after(8);
            assert!(write_report(&dir, None, &drafts).is_err());
            assert!(!has_reports(&dir));
        }
        write_report(&dir, None, &drafts)?;
        let entries = std::fs::read_dir(&dir)?.collect::<io::Result<Vec<_>>>()?;
        let recovered: Value = serde_json::from_slice(&std::fs::read(entries[0].path())?)?;
        #[cfg(unix)]
        let mode = std::os::unix::fs::PermissionsExt::mode(&entries[0].metadata()?.permissions());
        #[cfg(windows)]
        let access = {
            use craft::platform::owner_only;
            let descriptor = owner_only::sddl_of(&entries[0].path())?;
            owner_only::foreign_access(&descriptor, &owner_only::current_user_sid()?)
        };
        std::fs::remove_dir_all(dir)?;
        assert_eq!(entries.len(), 1);
        assert_eq!(recovered["drafts"], json!(drafts));
        #[cfg(unix)]
        assert_eq!(mode & 0o077, 0);
        #[cfg(windows)]
        assert_eq!(access, None);
        Ok(())
    }

    #[test]
    fn the_recovery_folder_remains_available_until_the_last_report_is_deleted() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("lc-metadata-recovery-test-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        std::fs::create_dir(dir.join("3-4.json"))?;
        std::fs::write(dir.join("4-5.json"), b"")?;
        std::fs::write(dir.join("4-5.json.tmp"), b"{")?;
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
