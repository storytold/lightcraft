use lightcraft_ui_egui::UiState;

/// Only a missing file or a successful decode permits autosaving, including after a backup restore.
pub(super) struct UiPrefs {
    written: Option<Vec<u8>>,
}

impl UiPrefs {
    pub(super) fn load(bytes: Option<Vec<u8>>, ui: &mut UiState) -> Self {
        let Some(bytes) = bytes else { return Self { written: Some(Vec::new()) } };
        match decode(&bytes) {
            Ok(saved) => {
                *ui = saved;
                Self { written: Some(bytes) }
            }
            Err(e) => {
                log::warn!("Cannot load ui.json, preserving stored preferences: {e}");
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

fn decode(bytes: &[u8]) -> serde_json::Result<UiState> {
    let mut saved: serde_json::Value = serde_json::from_slice(bytes)?;
    if let Some(fields) = saved.as_object_mut() {
        lightcraft_ui_egui::docking::drop_outdated(fields);
        lightcraft_ui_egui::startup::migrate_saved_ui(fields);
    }
    serde_json::from_value(saved)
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
        let mut prefs = UiPrefs::load(Some(br#"{"clickZoom":"lastUsed","filmstrip":false}"#.to_vec()), &mut ui);
        assert!(ui.click_zoom_last_used);
        let bytes = prefs.changed(&ui).unwrap_or_default();
        let old: OlderPrefs = serde_json::from_slice(bytes)?;
        assert_eq!(old.click_zoom, UiState::default().click_zoom);
        assert!(!old.filmstrip);
        assert!(decode(bytes)?.click_zoom_last_used);
        Ok(())
    }

    #[test]
    fn click_zoom_unreadable_preferences_survive_autosave() {
        for bytes in [b"{".as_slice(), br#"{"clickZoom":"unknown"}"#, b""] {
            let mut ui = UiState::default();
            let mut prefs = UiPrefs::load(Some(bytes.to_vec()), &mut ui);
            assert!(prefs.unreadable());
            ui.filmstrip = !ui.filmstrip;
            assert!(prefs.changed(&ui).is_none());
        }
        let ui = &mut UiState::default();
        let mut fresh = UiPrefs::load(None, ui);
        assert!(fresh.changed(ui).is_some());
        assert!(fresh.changed(ui).is_none());
    }
}
