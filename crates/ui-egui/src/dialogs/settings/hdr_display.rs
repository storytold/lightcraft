//! Settings for HDR display (LR-VIEW-HDR-DISPLAY): the switch on the Performance tab and the note
//! on the Display tab that an HDR window sets the monitor profile aside.

use super::widgets::{check, hint};
use super::{LightcraftApp, RichText, Tokens};

/// Performance ▸ Rendering: "Show HDR photos in HDR on HDR displays" and what it does now.
pub(super) fn hdr_display_switch(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    check(ui, "settings.hdrDisplay", &mut app.ui.settings.hdr_display, "Show HDR photos in HDR on HDR displays");
    let hdr_status = match (app.hdr_active(), app.ui.settings.hdr_display) {
        (true, true) => "Use Fit to see HDR highlights above SDR white. High zoom uses sharp SDR tiles.",
        (true, false) => "Turns off after a restart.",
        (false, true) if app.renderer.scrgb_window() => "The current display has no available HDR headroom. The preview shows the SDR rendition.",
        (false, true) => "This window isn't HDR (no HDR display or system support, or turned on since the start: restart).",
        (false, false) => "Applies after a restart.",
    };
    if app.hdr_display_override.is_some_and(|value| value != app.ui.settings.hdr_display) {
        hint(ui, t, "Remove LIGHTCRAFT_HDR_DISPLAY and restart to apply this setting.");
    } else {
        hint(ui, t, hdr_status);
    }
    #[cfg(target_os = "linux")]
    hint(ui, t, "Off by default on Linux: HDR display needs a native Wayland window, which can't take files dragged in from the file manager.");
}

/// Display: an HDR window is colour-managed by the system, so no monitor profile applies.
pub(super) fn hdr_window_note(app: &LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    if app.renderer.scrgb_window() {
        let note = crate::i18n::tr("This window is HDR: the system manages its colour, so no monitor profile is applied.");
        ui.label(RichText::new(note).size(11.0).color(t.text_dim));
    }
}
