use lightcraft_ui_egui::UiState;

use crate::files::Files;

/// Unreadable settings stay protected unless the user chooses to keep a copy and start fresh.
pub(super) struct UiPrefs {
    written: Option<Vec<u8>>,
}

impl UiPrefs {
    pub(super) fn load(files: &Files, ui: &mut UiState, frozen: bool, confirm_recovery: impl FnOnce() -> bool) -> Self {
        let Some(bytes) = files.get("ui.json") else { return Self { written: Some(Vec::new()) } };
        match decode(&bytes) {
            Ok((saved, migration)) => {
                *ui = saved;
                // Backup reads the mirror directly, even before the first autosave.
                if !frozen && let Some(updated) = migration {
                    files.write("ui.json", &updated);
                    return Self { written: Some(updated) };
                }
                Self { written: Some(bytes) }
            }
            Err(e) => {
                log::warn!("Cannot load ui.json, preserving stored preferences: {e}");
                if !frozen && confirm_recovery() {
                    // Flush stops at the first failure and retries in order. Never replace
                    // ui.json until the exact original bytes are safe in the library folder.
                    let copy = format!("ui-recovery-{}.json", crate::store::content_hash(&bytes));
                    files.write(&copy, &bytes);
                    return Self { written: Some(bytes) };
                }
                Self { written: None }
            }
        }
    }

    pub(super) fn unreadable(&self) -> bool {
        self.written.is_none()
    }

    pub(super) fn changed(&mut self, ui: &UiState) -> Option<&[u8]> {
        let written = self.written.as_mut()?;
        let bytes = serde_json::to_vec_pretty(ui).ok()?;
        if bytes == *written {
            return None;
        }
        *written = bytes;
        Some(written)
    }
}

fn decode(bytes: &[u8]) -> serde_json::Result<(UiState, Option<Vec<u8>>)> {
    let mut saved: serde_json::Value = serde_json::from_slice(bytes)?;
    let mut migration = None;
    if let Some(fields) = saved.as_object_mut() {
        migration = lightcraft_ui_egui::startup::migrate_click_zoom(fields);
        lightcraft_ui_egui::docking::drop_outdated(fields);
        lightcraft_ui_egui::startup::migrate_legacy_seen_version(fields);
    }
    Ok((serde_json::from_value(saved)?, migration))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        UiPrefs::load(&files, &mut ui, true, || false);
        assert!(!files.is_dirty());
        let mut prefs = UiPrefs::load(&files, &mut ui, false, || false);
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
        let blocked = UiPrefs::load(&files, &mut ui, true, || true);
        assert!(blocked.unreadable());
        assert!(!files.is_dirty());

        let mut prefs = UiPrefs::load(&files, &mut ui, false, || true);
        ui.filmstrip = false;
        files.write("ui.json", prefs.changed(&ui).unwrap_or_default());
        let ops = files.take_dirty();
        assert_eq!(ops.len(), 2);
        assert_ne!(ops[0].name(), "ui.json");
        assert_eq!(files.get(ops[0].name()).as_deref(), Some(original.as_slice()));
        assert_eq!(ops[1].name(), "ui.json");
        files.failed(&ops);
        assert_eq!(files.take_dirty(), ops);
        let mut reopened = UiState::default();
        assert!(!UiPrefs::load(&files, &mut reopened, false, || false).unreadable());
        assert!(!reopened.filmstrip);
    }

    #[test]
    fn click_zoom_unreadable_preferences_survive_autosave() {
        for bytes in [b"{".as_slice(), br#"{"clickZoom":"unknown"}"#, b""] {
            let mut ui = UiState::default();
            let files = Files::default();
            files.preload("ui.json", bytes.to_vec());
            let mut prefs = UiPrefs::load(&files, &mut ui, false, || false);
            assert!(prefs.unreadable());
            ui.filmstrip = !ui.filmstrip;
            assert!(prefs.changed(&ui).is_none());
        }
        let ui = &mut UiState::default();
        let mut fresh = UiPrefs::load(&Files::default(), ui, false, || false);
        assert!(fresh.changed(ui).is_some());
        assert!(fresh.changed(ui).is_none());
    }
}
