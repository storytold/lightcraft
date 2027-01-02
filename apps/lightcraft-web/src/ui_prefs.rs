//! Recovery and autosave of the browser's per-library UI preferences.

use lightcraft_ui_egui::UiState;
use lightcraft_ui_egui::docking::{decode_prefs, decode_prefs_migrating, encode_prefs, is_newer_layout, newer_layout_notice, newer_settings_notice};
use lightcraft_ui_egui::i18n::Locale;
use lightcraft_ui_egui::panels::notices::{Notice, SETTINGS_FILE_PROBLEM};
use std::cell::Cell;
use std::rc::Rc;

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
    /// A newer version saved something this one can't use; the rest loaded and is saved as usual.
    Newer,
    /// A newer version saved the panel layout in a form this one can't read.
    NewerLayout,
    BackedUp(String),
    BackupFailed,
}

impl Warning {
    pub(crate) fn into_notice(self, language: Locale) -> Notice {
        let text = match self {
            Self::Docking => language
                .tr("Your panel layout couldn’t be restored. Your other settings loaded, but changes to UI settings won’t be saved this session.")
                .to_owned(),
            Self::Newer => newer_settings_notice(language, FILE),
            Self::NewerLayout => newer_layout_notice(language, FILE),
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
pub(crate) enum PrefsWriter {
    Writable(Vec<u8>),
    Blocked,
    Recovering { pending: Option<Recovery>, result: RecoveryResult },
}

type RecoveryResult = Rc<Cell<Option<Result<String, String>>>>;

impl PrefsWriter {
    pub(crate) fn save(&mut self, files: &Files, ui: &UiState) {
        if let Self::Writable(written) = self
            && let Ok(bytes) = encode_prefs(ui)
            && bytes != *written
        {
            files.write(FILE, &bytes);
            *written = bytes;
        }
    }

    pub(crate) fn is_recovering(&self) -> bool {
        matches!(self, Self::Recovering { .. })
    }

    /// The normal save pass flushes the catalog first. Taking the dirty queue for an in-flight
    /// flush is not enough: the writes must have reached storage before we try the optional copy.
    pub(crate) fn take_recovery(&mut self, files: &Files, flushing: bool) -> Option<(Recovery, RecoveryResult)> {
        if let Self::Recovering { pending, result } = self
            && !flushing
            && !files.is_dirty()
            && files.error().is_none()
        {
            return pending.take().map(|recovery| (recovery, result.clone()));
        }
        None
    }

    pub(crate) fn finish_recovery(&mut self, files: &Files) -> Option<Warning> {
        let Self::Recovering { pending, result } = self else { return None };
        // A catalog save failure ends this optional recovery, while the catalog retries as usual.
        let outcome = match pending {
            Some(_) => Err(files.error()?),
            None => result.take()?,
        };
        match outcome {
            Ok(name) => {
                *self = Self::Writable(Vec::new());
                Some(Warning::BackedUp(name))
            }
            Err(e) => {
                log::warn!("couldn't save the UI settings recovery copy: {e}");
                *self = Self::Blocked;
                Some(Warning::BackupFailed)
            }
        }
    }
}

pub(crate) struct Recovery {
    bytes: Vec<u8>,
    time: u64,
    newest: Option<u64>,
}

impl Recovery {
    /// Check only the newest copy, and keep newer copies ordered even if the clock went back.
    pub(crate) async fn backup(
        self,
        read: impl AsyncFnOnce(&str, usize) -> Result<Option<Vec<u8>>, String>,
        create: impl AsyncFnOnce(&str, &[u8]) -> Result<(), String>,
    ) -> Result<String, String> {
        let Self { bytes, mut time, newest } = self;
        if let Some(newest) = newest {
            let name = format!("{BACKUP_PREFIX}{newest}");
            if read(&name, bytes.len()).await?.as_deref() == Some(bytes.as_slice()) {
                return Ok(name);
            }
            time = time.max(newest.checked_add(1).ok_or("no newer UI settings recovery copy timestamp is available")?);
        }
        let name = format!("{BACKUP_PREFIX}{time}");
        create(&name, &bytes).await?;
        Ok(name)
    }
}

/// Decode the in-memory settings and prepare optional recovery for the running app's save pass.
/// After a failed library open, readable settings can still be used with writes disabled.
pub(crate) fn load(files: &Files, opened: bool, recovery_allowed: bool, time: u64, newest: Option<u64>) -> LoadedPrefs {
    let writable = |bytes| if opened { PrefsWriter::Writable(bytes) } else { PrefsWriter::Blocked };
    // An empty file holds no settings to lose, so it starts like a missing one.
    let Some(bytes) = files.get(FILE).filter(|bytes| !bytes.is_empty()) else {
        return LoadedPrefs { ui: None, writer: writable(Vec::new()), warning: None };
    };
    let (ui, writer, warning) = match decode_prefs(&bytes) {
        Ok((ui, false)) => {
            let warning = ui.newer.leaves_out().then_some(Warning::Newer);
            (Some(ui), writable(bytes), warning)
        }
        Ok((ui, true)) => {
            let warning = if is_newer_layout(&ui) { Warning::NewerLayout } else { Warning::Docking };
            (Some(ui), PrefsWriter::Blocked, Some(warning))
        }
        Err(e) => {
            log::warn!("couldn't decode {FILE}: {e}");
            if opened && recovery_allowed {
                let pending = Some(Recovery { bytes, time, newest });
                (None, PrefsWriter::Recovering { pending, result: Rc::default() }, None)
            } else {
                (None, PrefsWriter::Blocked, Some(Warning::BackupFailed))
            }
        }
    };
    LoadedPrefs { ui, writer, warning }
}

/// The stored settings as a library backup holds them: a library that failed to open is never rewritten, so its
/// file may still have the early Last Used value older builds can't read. Only a fully readable copy is converted.
pub(crate) fn for_backup(bytes: Vec<u8>) -> Vec<u8> {
    match decode_prefs_migrating(&bytes) {
        Ok((_, _, Some(updated))) => updated,
        _ => bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::{FILE, LoadedPrefs, UiState, Warning, for_backup, load, newest_backup_time};
    use crate::files::{Files, FlushOp};
    use lightcraft_engine::catalog::journal::{LOG, SNAPSHOT, VERSION};
    use lightcraft_engine::catalog::{Catalog, CatalogError, Journal, Op};
    use lightcraft_engine::library::LibraryStores;
    use lightcraft_engine::{EngineError, Session};
    use lightcraft_ui_egui::docking::{DOCKING_VERSION, decode_prefs, encode_prefs};
    use lightcraft_ui_egui::startup::LEGACY_SEEN_VERSION;
    use serde_json::json;
    use std::collections::BTreeMap;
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

    #[test]
    fn damaged_docking_preserves_other_settings_and_blocks_only_ui_autosave() {
        let saved = json!({"dockingVersion": DOCKING_VERSION, "docking": "invalid", "thumbSize": 180.0}).to_string().into_bytes();
        let files = Files::default();
        files.preload(FILE, saved.clone());
        let LoadedPrefs { ui, mut writer, warning } = load(&files, true, true, 1, Some(1));
        let mut ui = ui.unwrap();
        assert!(ui.docking.is_none());
        assert_eq!(ui.thumb_size, 180.0);
        assert_eq!(ui.seen_version.as_deref(), Some(LEGACY_SEEN_VERSION));
        assert!(matches!(warning, Some(Warning::Docking)));
        assert!(!writer.is_recovering());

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
        for saved in [br#"{"thumbSize":false}"#.as_slice(), b"not json", b"[]"] {
            let files = Files::default();
            files.preload(FILE, saved.to_vec());
            let mut copy = None;
            let LoadedPrefs { ui, mut writer, warning } = load(&files, true, true, 1, None);
            assert!(ui.is_none() && warning.is_none());
            let ui = UiState::default();
            let (recovery, result) = writer.take_recovery(&files, false).unwrap();
            assert!(writer.take_recovery(&files, false).is_none(), "only one backup attempt");
            writer.save(&files, &ui);
            result.set(Some(ready(recovery.backup(unexpected_read, async |name, bytes| {
                assert_eq!(files.get(FILE).as_deref(), Some(saved));
                assert!(!files.is_dirty());
                copy = Some((name.to_owned(), bytes.to_vec()));
                Ok(())
            }))));
            writer.save(&files, &ui);
            assert!(writer.is_recovering());
            let warning = writer.finish_recovery(&files).unwrap();
            assert!(writer.finish_recovery(&files).is_none(), "deliver the notice once");
            let (name, bytes) = copy.unwrap();
            assert!(name.starts_with("ui.json.corrupt-"));
            assert_eq!(bytes, saved);
            assert!(warning.into_notice(lightcraft_ui_egui::i18n::Locale::En).text.contains(&name));
            assert_eq!(files.get(FILE).as_deref(), Some(saved));
            assert!(!files.is_dirty(), "the copy never enters the library save queue");

            assert!(!writer.is_recovering());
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
            let mut writer = load(&files, true, true, 5, newest_backup_time(&names)).writer;
            let (recovery, result) = writer.take_recovery(&files, false).unwrap();
            result.set(Some(ready(recovery.backup(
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
            ))));
            assert!(matches!(writer.finish_recovery(&files), Some(Warning::BackedUp(name)) if name == expected_name));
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
            let mut writer = load(&files, true, true, 1, Some(newest)).writer;
            let (recovery, result) = writer.take_recovery(&files, false).unwrap();
            result.set(Some(ready(recovery.backup(async move |_, _| read_result, unexpected_backup))));
            assert!(matches!(writer.finish_recovery(&files), Some(Warning::BackupFailed)));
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
            let mut writer = load(&files, opened.is_ok(), true, 1, Some(1)).writer;
            assert!(writer.take_recovery(&files, false).is_none(), "catalog repair is queued");
            let flushed = ready(files.flush_pending(async |op| {
                if catalog_fails && op.name() == SNAPSHOT {
                    return Err("catalog snapshot write failed".into());
                }
                applied.push(op.name().to_owned());
                Ok(())
            }));
            assert_eq!(flushed.is_err(), catalog_fails);
            files.set_error(flushed.err());

            if catalog_fails {
                assert!(writer.take_recovery(&files, false).is_none());
            } else {
                let (recovery, result) = writer.take_recovery(&files, false).unwrap();
                result.set(Some(ready(recovery.backup(
                    async |_, _| {
                        assert_eq!(applied, [damaged, SNAPSHOT, LOG]);
                        Ok(None)
                    },
                    async |_, _| Err("UI copy write failed".into()),
                ))));
            }
            assert!(matches!(writer.finish_recovery(&files), Some(Warning::BackupFailed)));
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
                files.set_error(None);
                assert!(writer.take_recovery(&files, false).is_none());
                writer.save(&files, &UiState::default());
            }
            assert_eq!(applied, [damaged, SNAPSHOT, LOG]);
            assert!(!files.is_dirty());
        }
    }

    #[test]
    fn catalog_upgrade_waits_for_the_running_app_before_ui_recovery() {
        let old_snapshot =
            format!(r#"{{"format":"lightcraft-catalog","version":{},"seq":2,"catalog":{}}}"#, VERSION - 1, Catalog::new().to_snapshot()).into_bytes();
        let saved = b"invalid ui settings";
        let mut disk = BTreeMap::from([(SNAPSHOT.to_owned(), old_snapshot.clone()), (FILE.to_owned(), saved.to_vec())]);
        let prepare = |disk: &BTreeMap<String, Vec<u8>>| {
            let files = Files::for_browser_storage(true);
            for (name, bytes) in disk {
                files.preload(name, bytes.clone());
            }
            let mut session = Session::new();
            let stores = LibraryStores { dir: "browser".into(), catalog: Box::new(files.store()), files: Box::new(files.store()), on_disk: false };
            let opened = session.open_library_in(stores, false).unwrap();
            assert_eq!(opened.upgraded_from, Some(VERSION - 1));
            let prefs = load(&files, true, true, 1, None);
            assert!(prefs.ui.is_none() && prefs.warning.is_none() && prefs.writer.is_recovering());
            assert!(files.is_dirty(), "the upgrade is queued in memory");
            assert_eq!(files.get(FILE).as_deref(), Some(saved.as_slice()));
            (session, files, prefs.writer)
        };

        // If the runner never starts, dropping the prepared session must leave the old
        // format readable on the next launch.
        drop(prepare(&disk));
        let (_session, files, mut writer) = prepare(&disk);
        assert!(writer.take_recovery(&files, false).is_none());
        let ui = UiState::default();
        writer.save(&files, &ui);
        ready(files.flush_pending(async |op| {
            assert!(writer.take_recovery(&files, true).is_none(), "the drained queue is still being written");
            let FlushOp::Write { name, data } = op else { panic!("unexpected operation: {op:?}") };
            assert!(name == SNAPSHOT || name == LOG, "unexpected save before recovery: {name}");
            disk.insert(name.clone(), data.clone());
            Ok(())
        }))
        .unwrap();

        let (recovery, result) = writer.take_recovery(&files, false).unwrap();
        result.set(Some(ready(recovery.backup(unexpected_read, async |name, bytes| {
            assert_ne!(disk[SNAPSHOT], old_snapshot, "the upgrade is already durable");
            assert_eq!(disk.get(SNAPSHOT), files.get(SNAPSHOT).as_ref());
            assert_eq!(disk.get(LOG), files.get(LOG).as_ref());
            assert_eq!(disk[FILE].as_slice(), saved.as_slice());
            assert!(disk.insert(name.to_owned(), bytes.to_vec()).is_none());
            Ok(())
        }))));
        writer.save(&files, &ui);
        assert_eq!(files.get(FILE).as_deref(), Some(saved.as_slice()));
        let Some(Warning::BackedUp(name)) = writer.finish_recovery(&files) else { panic!("missing backup notice") };
        assert_eq!(disk[&name].as_slice(), saved.as_slice());
        writer.save(&files, &ui);
        assert_eq!(files.get(FILE).unwrap(), encode_prefs(&ui).unwrap());
    }

    #[test]
    fn failed_or_blocked_backup_keeps_the_corrupt_file() {
        for (opened, recovery_allowed) in [(true, true), (true, false), (false, true)] {
            let files = Files::default();
            let saved = b"invalid ui settings";
            files.preload(FILE, saved.to_vec());
            let LoadedPrefs { ui, mut writer, warning } = load(&files, opened, recovery_allowed, 1, None);
            let warning = if opened && recovery_allowed {
                assert!(warning.is_none());
                let (recovery, result) = writer.take_recovery(&files, false).unwrap();
                result.set(Some(ready(recovery.backup(unexpected_read, async |_, _| Err("browser storage refused the write".to_owned())))));
                writer.finish_recovery(&files)
            } else {
                assert!(writer.take_recovery(&files, false).is_none());
                warning
            };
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
            let LoadedPrefs { ui, mut writer, .. } = load(&files, opened.is_ok(), true, 1, Some(1));
            assert_eq!(ui.is_some(), readable);
            assert!(!writer.is_recovering(), "a refused library must never schedule a recovery copy");

            let mut ui = ui.unwrap_or_default();
            ui.thumb_size += 10.0;
            writer.save(&files, &ui);
            assert_eq!(files.get(FILE).as_deref(), Some(saved));
            assert!(!files.is_dirty());
        }
    }

    /// Issue #7709: the browser keeps a newer version's settings as the desktop does, and goes on saving.
    #[test]
    fn settings_of_a_newer_version_survive_a_session() {
        let mut saved: serde_json::Value = serde_json::from_slice(&encode_prefs(&UiState::default()).unwrap()).unwrap();
        saved["docking"] = json!(lightcraft_ui_egui::docking::default_workspace());
        saved["docking"] = serde_json::from_str(&saved["docking"].to_string().replace("\"presets\"", "\"panelFromTheFuture\"")).unwrap();
        saved["settingFromTheFuture"] = json!(true);
        saved["view"] = json!("viewFromTheFuture");
        let files = Files::default();
        files.preload(FILE, saved.to_string().into_bytes());
        let LoadedPrefs { ui, mut writer, warning } = load(&files, true, true, 1, None);
        assert!(matches!(warning, Some(Warning::Newer)));
        let mut ui = ui.unwrap().sanitized();
        ui.thumb_size = 180.0;
        writer.save(&files, &ui);
        saved["thumbSize"] = json!(180.0);
        let now: serde_json::Value = serde_json::from_slice(&files.get(FILE).unwrap()).unwrap();
        for key in ["docking", "settingFromTheFuture", "view", "thumbSize"] {
            assert_eq!(now[key], saved[key], "{key}");
        }
    }

    #[test]
    fn click_zoom_backup_keeps_nonlegacy_and_unreadable_bytes_verbatim() {
        for bytes in [br#"{ "clickZoom": 200 }"#.as_slice(), br#"{"clickZoom":"lastUsed","filmstrip":"bad"}"#, b"{"] {
            assert_eq!(for_backup(bytes.to_vec()), bytes);
        }
    }

    #[test]
    fn click_zoom_rollback_keeps_other_preferences() {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct OlderPrefs {
            click_zoom: u32,
            filmstrip: bool,
        }

        let files = Files::default();
        files.preload(FILE, br#"{"clickZoom":"lastUsed","filmstrip":false}"#.to_vec());
        let LoadedPrefs { ui, mut writer, .. } = load(&files, false, true, 1, None);
        writer.save(&files, &ui.unwrap());
        assert!(!files.is_dirty(), "a library that failed to open is left alone");

        // The first autosave rewrites the legacy value even if the user changes nothing.
        let LoadedPrefs { ui, mut writer, warning } = load(&files, true, true, 1, None);
        assert!(warning.is_none());
        let mut ui = ui.unwrap();
        for click_zoom in [ui.click_zoom, 300] {
            ui.click_zoom = click_zoom;
            writer.save(&files, &ui);
            let saved = files.get(FILE).unwrap();
            let old: OlderPrefs = serde_json::from_slice(&saved).unwrap();
            assert_eq!(old.click_zoom, click_zoom);
            assert!(!old.filmstrip);
            assert!(decode_prefs(&saved).unwrap().0.click_zoom_last_used);
        }
    }

    #[test]
    fn missing_and_valid_settings_allow_normal_autosave() {
        let files = Files::default();
        files.preload(FILE, Vec::new());
        let LoadedPrefs { ui, writer: mut empty_writer, warning } = load(&files, true, true, 1, Some(1));
        assert!(ui.is_none() && warning.is_none(), "an empty file starts like a missing one");
        empty_writer.save(&files, &UiState::default());
        assert!(files.is_dirty());
        files.take_dirty();
        let files = Files::default();
        let LoadedPrefs { ui, mut writer, warning } = load(&files, true, true, 1, Some(1));
        assert!(ui.is_none() && warning.is_none());
        writer.save(&files, &UiState::default());
        assert!(files.is_dirty());
        files.take_dirty();

        let LoadedPrefs { ui, mut writer, warning } = load(&files, true, true, 1, Some(1));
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
