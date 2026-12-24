use std::cell::Cell;
use std::rc::Rc;

use lightcraft_ui_egui::UiState;

use crate::files::Files;

/// Unreadable settings stay protected until a separate recovery write has committed.
pub(super) enum UiPrefs {
    Writable(Vec<u8>),
    Protected(Vec<u8>),
    Recovering(Rc<Cell<bool>>),
}

impl UiPrefs {
    pub(super) fn load(files: &Files, ui: &mut UiState, frozen: bool) -> Self {
        let Some(bytes) = files.get("ui.json") else { return Self::Writable(Vec::new()) };
        match decode(&bytes) {
            Ok((saved, migration)) => {
                *ui = saved;
                if !frozen && let Some(updated) = migration {
                    files.write("ui.json", &updated);
                    return Self::Writable(updated);
                }
                Self::Writable(bytes)
            }
            Err(e) => {
                log::warn!("Cannot load ui.json, preserving stored preferences: {e}");
                Self::Protected(bytes)
            }
        }
    }

    pub(super) fn unreadable(&self) -> bool {
        matches!(self, Self::Protected(_))
    }

    /// Hand the original bytes to a separate write. Only a confirmed commit unlocks autosave.
    pub(super) fn begin_recovery(&mut self, write: impl FnOnce(String, Vec<u8>, Rc<Cell<bool>>)) {
        let Self::Protected(bytes) = self else { return };
        let name = format!("ui-recovery-{}.json", crate::store::content_hash(bytes));
        let committed = Rc::new(Cell::new(false));
        write(name, std::mem::take(bytes), committed.clone());
        *self = Self::Recovering(committed);
    }

    pub(super) fn changed(&mut self, ui: &UiState) -> Option<&[u8]> {
        if matches!(self, Self::Recovering(done) if done.get()) {
            *self = Self::Writable(Vec::new());
        }
        let Self::Writable(written) = self else { return None };
        let bytes = lightcraft_ui_egui::docking::encode_prefs(ui).ok()?;
        if bytes == *written {
            return None;
        }
        *written = bytes;
        Some(written)
    }
}

/// A frozen library may still have the legacy string. Only convert a fully readable copy.
pub(super) fn for_backup(bytes: Vec<u8>) -> Vec<u8> {
    match decode(&bytes) {
        Ok((_, Some(updated))) => updated,
        _ => bytes,
    }
}

fn decode(bytes: &[u8]) -> serde_json::Result<(UiState, Option<Vec<u8>>)> {
    let mut saved: serde_json::Value = serde_json::from_slice(bytes)?;
    let Some(fields) = saved.as_object_mut() else {
        return Err(serde::de::Error::custom("settings must be an object"));
    };
    let migration = lightcraft_ui_egui::startup::migrate_click_zoom(fields);
    lightcraft_ui_egui::docking::drop_outdated(fields);
    lightcraft_ui_egui::startup::migrate_legacy_seen_version(fields);
    Ok((serde_json::from_value(saved)?, migration))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_zoom_backup_keeps_nonlegacy_and_unreadable_bytes_verbatim() {
        for bytes in [br#"{ "clickZoom": 200 }"#.as_slice(), br#"{"clickZoom":"lastUsed","filmstrip":"bad"}"#, b"{"] {
            assert_eq!(for_backup(bytes.to_vec()), bytes);
        }
    }

    #[test]
    fn click_zoom_rollback_keeps_other_preferences() -> Result<(), serde_json::Error> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct OlderPrefs {
            click_zoom: u32,
            filmstrip: bool,
        }

        let mut ui = UiState::default();
        let files = Files::default();
        files.preload("ui.json", br#"{"clickZoom":"lastUsed","filmstrip":false}"#.to_vec());
        UiPrefs::load(&files, &mut ui, true);
        assert!(!files.is_dirty());
        let mut prefs = UiPrefs::load(&files, &mut ui, false);
        let backup = files.get("ui.json").unwrap_or_default();
        let restored: OlderPrefs = serde_json::from_slice(&backup)?;
        assert_eq!(restored.click_zoom, UiState::default().click_zoom);
        assert!(!restored.filmstrip);
        assert!(decode(&backup)?.0.click_zoom_last_used);
        ui.click_zoom = 300;
        assert!(ui.click_zoom_last_used);
        let bytes = prefs.changed(&ui).unwrap_or_default();
        let old: OlderPrefs = serde_json::from_slice(bytes)?;
        assert_eq!(old.click_zoom, 300);
        assert!(!old.filmstrip);
        assert!(decode(bytes)?.0.click_zoom_last_used);
        Ok(())
    }

    #[test]
    fn click_zoom_recovery_preserves_original_before_replacement_even_on_retry() {
        let files = Files::default();
        let original = br#"{"clickZoom":"unknown"}"#;
        files.preload("ui.json", original.to_vec());
        let mut ui = UiState::default();
        let blocked = UiPrefs::load(&files, &mut ui, true);
        assert!(blocked.unreadable());
        assert!(!files.is_dirty());

        let mut prefs = UiPrefs::load(&files, &mut ui, false);
        // A failed backend write never confirms the copy.
        prefs.begin_recovery(|name, bytes, _| {
            assert_ne!(name, "ui.json");
            assert_eq!(bytes.as_slice(), original);
        });
        ui.filmstrip = false;
        assert!(prefs.changed(&ui).is_none());
        assert!(!files.is_dirty());
        files.write("catalog.log", b"edits");
        files.write("view.json", b"{}");
        let ops = files.take_dirty();
        assert_eq!(ops.iter().map(|op| op.name()).collect::<Vec<_>>(), ["catalog.log", "view.json"]);
        assert_eq!(files.get("ui.json").as_deref(), Some(original.as_slice()));
        assert!(prefs.changed(&ui).is_none());

        let mut prefs = UiPrefs::load(&files, &mut ui, false);
        prefs.begin_recovery(|name, bytes, committed| {
            assert_ne!(name, "ui.json");
            assert_eq!(bytes.as_slice(), original);
            committed.set(true);
        });
        files.write("ui.json", prefs.changed(&ui).unwrap_or_default());
        let ops = files.take_dirty();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].name(), "ui.json");
        files.failed(&ops);
        assert_eq!(files.take_dirty(), ops);
        let mut reopened = UiState::default();
        assert!(!UiPrefs::load(&files, &mut reopened, false).unreadable());
        assert!(!reopened.filmstrip);
    }

    #[test]
    fn click_zoom_unreadable_preferences_survive_autosave() {
        for bytes in [b"{".as_slice(), br#"{"clickZoom":"unknown"}"#, b"", b"[]"] {
            let mut ui = UiState::default();
            let files = Files::default();
            files.preload("ui.json", bytes.to_vec());
            let mut prefs = UiPrefs::load(&files, &mut ui, false);
            assert!(prefs.unreadable());
            ui.filmstrip = !ui.filmstrip;
            assert!(prefs.changed(&ui).is_none());
        }
        let ui = &mut UiState::default();
        let mut fresh = UiPrefs::load(&Files::default(), ui, false);
        assert!(fresh.changed(ui).is_some());
        assert!(fresh.changed(ui).is_none());
    }
}
