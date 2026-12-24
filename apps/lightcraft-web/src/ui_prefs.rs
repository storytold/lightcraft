//! Recovery and autosave of the browser's per-library UI preferences.

use lightcraft_engine::catalog::LoadReport;
use lightcraft_ui_egui::UiState;
use lightcraft_ui_egui::docking::{decode_prefs, encode_prefs};
use lightcraft_ui_egui::i18n::Locale;
use lightcraft_ui_egui::panels::notices::{Notice, SETTINGS_FILE_PROBLEM};

use crate::files::Files;

const FILE: &str = "ui.json";
const BACKUP_PREFIX: &str = "ui.json.corrupt-";

/// Only accept names we can reconstruct exactly for the bounded recovery read.
pub(crate) fn newest_backup_time(names: &[String]) -> Option<u64> {
    names
        .iter()
        .filter_map(|name| {
            let time = name.strip_prefix(BACKUP_PREFIX)?;
            if (time.starts_with('0') && time.len() > 1) || !time.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            time.parse().ok()
        })
        .max()
}

pub(crate) struct LoadedPrefs {
    pub(crate) ui: Option<UiState>,
    pub(crate) writer: PrefsWriter,
    pub(crate) warning: Option<Warning>,
}

pub(crate) enum Warning {
    Docking,
    BackedUp(String),
    BackupFailed,
}

impl Warning {
    pub(crate) fn into_notice(self, language: Locale) -> Notice {
        let text = match self {
            Self::Docking => language
                .tr("Your panel layout couldn’t be restored. Your other settings loaded, but changes to UI settings won’t be saved this session.")
                .to_owned(),
            Self::BackedUp(name) => {
                language.tr("Your UI settings couldn’t be loaded. A copy was saved as {file}. Default settings are in use.").replace("{file}", &name)
            }
            Self::BackupFailed => language
                .tr("Your UI settings couldn’t be loaded or backed up. Default settings are in use. Changes won’t be saved to ui.json this session.")
                .to_owned(),
        };
        Notice::new(SETTINGS_FILE_PROBLEM, text)
    }
}

/// Only `ui.json` is protected by this writer. A failed recovery does not enter the library
/// flush queue, where it could block catalog and view saves.
pub(crate) struct PrefsWriter {
    /// Last saved bytes, or `None` when this session must leave the file alone.
    written: Option<Vec<u8>>,
}

impl PrefsWriter {
    pub(crate) fn save(&mut self, files: &Files, ui: &UiState) {
        if let Some(written) = &mut self.written
            && let Ok(bytes) = encode_prefs(ui)
            && bytes != *written
        {
            files.write(FILE, &bytes);
            *written = bytes;
        }
    }
}

/// An interrupted startup can leave both the original and its recovery copy in storage.
/// Check only the newest copy, and keep newer copies ordered even if the clock went back.
async fn backup(
    bytes: &[u8],
    mut time: u64,
    newest: Option<u64>,
    flush: impl AsyncFnOnce() -> Result<(), String>,
    read: impl AsyncFnOnce(&str, usize) -> Result<Option<Vec<u8>>, String>,
    create: impl AsyncFnOnce(&str, &[u8]) -> Result<(), String>,
) -> Result<String, String> {
    flush().await?;
    if let Some(newest) = newest {
        let name = format!("{BACKUP_PREFIX}{newest}");
        if read(&name, bytes.len()).await?.as_deref() == Some(bytes) {
            return Ok(name);
        }
        time = time.max(newest.checked_add(1).ok_or("no newer UI settings recovery copy timestamp is available")?);
    }
    let name = format!("{BACKUP_PREFIX}{time}");
    create(&name, bytes).await?;
    Ok(name)
}

/// A corrupt file must have a verified or newly created recovery copy before autosave is enabled.
/// Flush the library's pending writes before checking or creating that copy.
/// A failed library open still allows using readable settings, with all UI settings writes disabled.
pub(crate) async fn load(
    files: &Files,
    opened: &lightcraft_engine::Result<LoadReport>,
    time: u64,
    newest_backup: Option<u64>,
    flush: impl AsyncFnOnce() -> Result<(), String>,
    read: impl AsyncFnOnce(&str, usize) -> Result<Option<Vec<u8>>, String>,
    create: impl AsyncFnOnce(&str, &[u8]) -> Result<(), String>,
) -> LoadedPrefs {
    let blocked = opened.is_err();
    // An empty file holds no settings to lose, so it starts like a missing one.
    let Some(bytes) = files.get(FILE).filter(|bytes| !bytes.is_empty()) else {
        return LoadedPrefs { ui: None, writer: PrefsWriter { written: (!blocked).then(Vec::new) }, warning: None };
    };
    let (ui, warning, writable) = match decode_prefs(&bytes) {
        Ok((ui, false)) => (Some(ui), None, !blocked),
        Ok((ui, true)) => (Some(ui), Some(Warning::Docking), false),
        Err(_) if blocked => (None, Some(Warning::BackupFailed), false),
        Err(e) => {
            log::warn!("couldn't decode {FILE}: {e}");
            match backup(&bytes, time, newest_backup, flush, read, create).await {
                Ok(name) => (None, Some(Warning::BackedUp(name)), true),
                Err(e) => {
                    log::warn!("couldn't save the UI settings recovery copy: {e}");
                    (None, Some(Warning::BackupFailed), false)
                }
            }
        }
    };
    LoadedPrefs { ui, writer: PrefsWriter { written: writable.then_some(bytes) }, warning }
}

#[cfg(test)]
mod tests {
    use super::{FILE, LoadedPrefs, UiState, Warning, load, newest_backup_time};
    use crate::files::Files;
    use lightcraft_engine::catalog::journal::{LOG, SNAPSHOT, VERSION};
    use lightcraft_engine::catalog::{Catalog, CatalogError, Journal, LoadReport, Op};
    use lightcraft_engine::library::LibraryStores;
    use lightcraft_engine::{EngineError, Session};
    use lightcraft_ui_egui::docking::{DOCKING_VERSION, encode_prefs};
    use lightcraft_ui_egui::startup::LEGACY_SEEN_VERSION;
    use serde_json::json;
    use std::future::Future;

    fn ready<T>(future: impl Future<Output = T>) -> T {
        let mut future = std::pin::pin!(future);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        match future.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(result) => result,
            std::task::Poll::Pending => panic!("test recovery should complete immediately"),
        }
    }

    async fn unexpected_backup(_: &str, _: &[u8]) -> Result<(), String> {
        panic!("unexpected recovery copy");
    }

    async fn unexpected_read(_: &str, _: usize) -> Result<Option<Vec<u8>>, String> {
        panic!("unexpected recovery copy read");
    }

    async fn unexpected_flush() -> Result<(), String> {
        panic!("unexpected startup flush");
    }

    #[test]
    fn damaged_docking_preserves_other_settings_and_blocks_only_ui_autosave() {
        let saved = json!({"dockingVersion": DOCKING_VERSION, "docking": "invalid", "thumbSize": 180.0}).to_string().into_bytes();
        let files = Files::default();
        files.preload(FILE, saved.clone());
        let LoadedPrefs { ui, mut writer, warning } =
            ready(load(&files, &Ok(LoadReport::default()), 1, Some(1), unexpected_flush, unexpected_read, unexpected_backup));
        let mut ui = ui.unwrap();
        assert!(ui.docking.is_none());
        assert_eq!(ui.thumb_size, 180.0);
        assert_eq!(ui.seen_version.as_deref(), Some(LEGACY_SEEN_VERSION));
        assert!(matches!(warning, Some(Warning::Docking)));

        ui.thumb_size += 10.0;
        files.write("view.json", b"changed");
        for _ in 0..2 {
            writer.save(&files, &ui);
        }
        assert_eq!(files.get(FILE), Some(saved));
        let writes = files.take_dirty();
        assert_eq!(writes.iter().map(|op| op.name()).collect::<Vec<_>>(), ["view.json"]);
    }

    #[test]
    fn corrupt_settings_are_backed_up_before_autosave_can_replace_them() {
        // Files with invalid non-docking settings need a copy.
        for saved in [br#"{"thumbSize":false}"#.as_slice(), b"not json"] {
            let files = Files::default();
            files.preload(FILE, saved.to_vec());
            let mut copy = None;
            let LoadedPrefs { ui, mut writer, warning } = ready(load(
                &files,
                &Ok(LoadReport::default()),
                1,
                None,
                async || Ok(()),
                unexpected_read,
                async |name, bytes| {
                    assert_eq!(files.get(FILE).as_deref(), Some(saved));
                    assert!(!files.is_dirty());
                    copy = Some((name.to_owned(), bytes.to_vec()));
                    Ok(())
                },
            ));
            assert!(ui.is_none());
            let (name, bytes) = copy.unwrap();
            assert!(name.starts_with("ui.json.corrupt-"));
            assert_eq!(bytes, saved);
            assert!(warning.unwrap().into_notice(lightcraft_ui_egui::i18n::Locale::En).text.contains(&name));
            assert_eq!(files.get(FILE).as_deref(), Some(saved));
            assert!(!files.is_dirty(), "the copy never enters the library save queue");

            let ui = UiState::default();
            writer.save(&files, &ui);
            assert_eq!(files.get(FILE).unwrap(), encode_prefs(&ui).unwrap());
        }
    }

    #[test]
    fn interrupted_recovery_reuses_only_an_identical_newest_copy() {
        // A prior launch created a copy, then stopped before saving new defaults.
        let names = [
            "ui.json.corrupt-9",
            "ui.json.corrupt-11",
            "ui.json.corrupt-012",
            "ui.json.corrupt-+13",
            "ui.json.corrupt-14-extra",
            "ui.json.corrupt-18446744073709551616",
        ]
        .map(str::to_owned);
        let saved = b"bad ui!";
        for (newest_bytes, expected_name) in [(saved, "ui.json.corrupt-11"), (b"BAD UI!", "ui.json.corrupt-12")] {
            let files = Files::default();
            files.preload(FILE, saved.to_vec());
            let mut created = None;
            let LoadedPrefs { mut writer, warning, .. } = ready(load(
                &files,
                &Ok(LoadReport::default()),
                5,
                newest_backup_time(&names),
                async || Ok(()),
                async |name, limit| {
                    assert_eq!(name, "ui.json.corrupt-11");
                    assert_eq!(limit, saved.len());
                    Ok(Some(newest_bytes.to_vec()))
                },
                async |name, bytes| {
                    assert_eq!(bytes, saved);
                    created = Some(name.to_owned());
                    Ok(())
                },
            ));
            assert!(matches!(warning, Some(Warning::BackedUp(name)) if name == expected_name));
            assert_eq!(created.as_deref(), (newest_bytes != saved).then_some(expected_name));
            assert_eq!(files.get(FILE).as_deref(), Some(saved.as_slice()));
            writer.save(&files, &UiState::default());
            assert!(files.is_dirty());
        }
    }

    #[test]
    fn verification_error_or_timestamp_overflow_protects_the_original() {
        let saved = b"invalid ui settings";
        for (newest, read_result) in [(1, Err("browser storage refused the read".into())), (u64::MAX, Ok(None))] {
            let files = Files::default();
            files.preload(FILE, saved.to_vec());
            let LoadedPrefs { mut writer, warning, .. } =
                ready(load(&files, &Ok(LoadReport::default()), 1, Some(newest), async || Ok(()), async move |_, _| read_result, unexpected_backup));
            assert!(matches!(warning, Some(Warning::BackupFailed)));
            writer.save(&files, &UiState::default());
            assert_eq!(files.get(FILE).as_deref(), Some(saved.as_slice()));
            assert!(!files.is_dirty());
        }
    }

    #[test]
    fn catalog_recovery_has_priority_over_ui_recovery() {
        let source = Files::default();
        let (mut journal, _, _) = Journal::open(Box::new(source.store())).unwrap();
        journal.append(&[Op::Batch { ops: vec![] }]).unwrap();
        let bad_log = [b"invalid record\n".as_slice(), &source.get(LOG).unwrap()].concat();
        let saved = b"invalid ui settings";

        for catalog_fails in [false, true] {
            let files = Files::for_browser_storage(true);
            files.preload(SNAPSHOT, source.get(SNAPSHOT).unwrap());
            files.preload(LOG, bad_log.clone());
            files.preload(FILE, saved.to_vec());
            let mut session = Session::new();
            let stores = LibraryStores { dir: "browser".into(), catalog: Box::new(files.store()), files: Box::new(files.store()), on_disk: false };
            let opened = session.open_library_in(stores, false).cloned();
            let damaged = opened.as_ref().unwrap().damaged.as_deref().unwrap();
            let mut applied = Vec::new();
            let mut attempted = false;
            let LoadedPrefs { mut writer, warning, .. } = ready(load(
                &files,
                &opened,
                1,
                Some(1),
                async || {
                    files
                        .flush_pending(async |op| {
                            if catalog_fails && op.name() == SNAPSHOT {
                                return Err("catalog snapshot write failed".into());
                            }
                            applied.push(op.name().to_owned());
                            Ok(())
                        })
                        .await
                },
                async |_, _| {
                    assert!(!files.is_dirty(), "catalog repair must finish before checking the UI copy");
                    Ok(None)
                },
                async |_, _| {
                    attempted = true;
                    assert!(!files.is_dirty(), "catalog repair must finish before the UI copy");
                    Err("UI copy write failed".into())
                },
            ));
            assert_eq!(attempted, !catalog_fails);
            assert!(matches!(warning, Some(Warning::BackupFailed)));
            writer.save(&files, &UiState::default());
            assert_eq!(files.get(FILE).as_deref(), Some(saved.as_slice()));
            assert_eq!(files.is_dirty(), catalog_fails);

            if catalog_fails {
                assert_eq!(applied, [damaged]);
                ready(files.flush_pending(async |op| {
                    applied.push(op.name().to_owned());
                    Ok(())
                }))
                .unwrap();
                writer.save(&files, &UiState::default());
            }
            assert_eq!(applied, [damaged, SNAPSHOT, LOG]);
            assert!(!files.is_dirty());
        }
    }

    #[test]
    fn failed_or_blocked_backup_keeps_the_corrupt_file() {
        for blocked in [false, true] {
            let files = Files::default();
            let saved = b"invalid ui settings";
            files.preload(FILE, saved.to_vec());
            let mut attempted = false;
            let opened = if blocked { Err(EngineError::Other("library open failed".into())) } else { Ok(LoadReport::default()) };
            let LoadedPrefs { ui, mut writer, warning } = ready(load(
                &files,
                &opened,
                1,
                None,
                async || {
                    assert!(!blocked);
                    Ok(())
                },
                unexpected_read,
                async |_, _| {
                    attempted = true;
                    Err("browser storage refused the write".to_owned())
                },
            ));
            assert_eq!(attempted, !blocked);
            assert!(ui.is_none());
            assert!(matches!(warning, Some(Warning::BackupFailed)));

            writer.save(&files, &UiState::default());
            assert_eq!(files.get(FILE).as_deref(), Some(saved.as_slice()));
            assert!(!files.is_dirty());
        }
    }

    #[test]
    fn newer_catalog_refusal_blocks_ui_recovery_and_autosave() {
        let snapshot = format!(r#"{{"format":"lightcraft-catalog","version":{},"seq":2,"catalog":{}}}"#, VERSION + 1, Catalog::new().to_snapshot());
        let files = Files::default();
        files.preload(SNAPSHOT, snapshot.into_bytes());
        let mut session = Session::new();
        let stores = LibraryStores { dir: "browser".into(), catalog: Box::new(files.store()), files: Box::new(files.store()), on_disk: false };
        let opened = session.open_library_in(stores, true).cloned();
        assert!(matches!(&opened, Err(EngineError::Catalog(CatalogError::Newer(_)))));

        let valid = encode_prefs(&UiState::default()).unwrap();
        for (saved, readable) in [(b"invalid ui settings".as_slice(), false), (valid.as_slice(), true)] {
            files.preload(FILE, saved.to_vec());
            let LoadedPrefs { ui, mut writer, .. } = ready(load(&files, &opened, 1, Some(1), unexpected_flush, unexpected_read, unexpected_backup));
            assert_eq!(ui.is_some(), readable);

            let mut ui = ui.unwrap_or_default();
            ui.thumb_size += 10.0;
            writer.save(&files, &ui);
            assert_eq!(files.get(FILE).as_deref(), Some(saved));
            assert!(!files.is_dirty());
        }
    }

    #[test]
    fn missing_and_valid_settings_allow_normal_autosave() {
        let opened = Ok(LoadReport::default());
        let files = Files::default();
        files.preload(FILE, Vec::new());
        let LoadedPrefs { ui, writer: mut empty_writer, warning } =
            ready(load(&files, &opened, 1, Some(1), unexpected_flush, unexpected_read, unexpected_backup));
        assert!(ui.is_none() && warning.is_none(), "an empty file starts like a missing one");
        empty_writer.save(&files, &UiState::default());
        assert!(files.is_dirty());
        files.take_dirty();
        let files = Files::default();
        let LoadedPrefs { ui, mut writer, warning } = ready(load(&files, &opened, 1, Some(1), unexpected_flush, unexpected_read, unexpected_backup));
        assert!(ui.is_none() && warning.is_none());
        writer.save(&files, &UiState::default());
        assert!(files.is_dirty());
        files.take_dirty();

        let LoadedPrefs { ui, mut writer, warning } = ready(load(&files, &opened, 1, Some(1), unexpected_flush, unexpected_read, unexpected_backup));
        assert!(warning.is_none());
        let mut ui = ui.unwrap();
        assert!(ui.seen_version.is_none(), "an explicit null keeps first-run state");
        writer.save(&files, &ui);
        assert!(!files.is_dirty());
        ui.thumb_size -= 10.0;
        writer.save(&files, &ui);
        assert!(files.is_dirty());
    }
}
