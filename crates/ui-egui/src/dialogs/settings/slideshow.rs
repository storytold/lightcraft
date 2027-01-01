use super::display::duration_slider;
use super::widgets::{check, choices, heading, hint, row};
use super::{LightcraftApp, Tokens, Value, json};
use crate::widgets::register;

/// The Slideshow tab: the slide preview, then the settings, in one column the width of the page
/// (the page scrolls; a column beside the preview would be wider than the window). Without
/// `with_preview` the preview is left out: [`window`] has pinned it above the page.
pub(super) fn slideshow_tab(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, with_preview: bool) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    if with_preview {
        crate::panels::slide_layout::preview(app, ui, t, f32::INFINITY);
        ui.add_space(gap.stack);
    }
    crate::panels::slide_templates::section(app, ui, t);
    ui.add_space(gap.stack);
    playback_section(app, ui, t);
    ui.add_space(gap.stack);
    crate::panels::slide_layout::sections(app, ui, t);
    ui.add_space(gap.stack);
    crate::panels::slide_overlays::sections(app, ui, t);
    ui.add_space(gap.stack);
    crate::panels::slide_titles::sections(app, ui, t);
    ui.add_space(gap.stack);
    export_section(app, ui, t);
}

/// Export: PDF, JPEG sequence or video of the slideshow (View ▸ Slideshow ▸ Export Slideshow…).
fn export_section(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    use craft::ui::buttons::Button as FrameworkButton;
    use craft::ui::contract::{Props as _, Show as _};
    heading(ui, t, "Export");
    let running = app.session.slideshow_export.as_ref().is_some_and(|r| r.running());
    #[cfg(test)]
    let mut controls = Vec::new();
    ui.horizontal_wrapped(|ui| {
        // Both routes draw normally during a speculative pass, but neither may dispatch.
        let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
        let enabled = real && ui.is_enabled() && !running;
        for (id, label, format) in [
            ("slideshowExportPdf", "Export PDF…", "pdf"),
            ("slideshowExportJpeg", "Export JPEG…", "jpeg"),
            ("slideshowExportVideo", "Export Video…", "video"),
        ] {
            let (response, clicked) = {
                let output =
                    FrameworkButton::new(crate::i18n::tr(label).to_owned()).id_salt(("slideshow-export-launcher", id)).enabled(enabled).show(ui);
                let clicked = output.clicked();
                (output.response, clicked)
            };
            if real {
                crate::widgets::register_response(format!("button:{id}"), response.rect, &response);
            }
            #[cfg(test)]
            controls.push(json!({"alias":format!("button:{id}"),"format":format,"real":real,"enabled":enabled,
                "responseId":format!("{:?}",response.id),"rect":format!("{:?}",response.rect),"clicked":clicked}));
            if enabled && clicked {
                let _ = app.run("dialog.slideshowExport", json!({"format": format}));
            }
        }
    });
    #[cfg(test)]
    {
        let receipt = json!({"frame":ui.ctx().cumulative_frame_nr(),"pass":ui.ctx().cumulative_pass_nr(),"controls":controls});
        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::unique("slideshow-launcher-current-controls"), receipt));
    }
    hint(ui, t, crate::i18n::tr("The photos in view as slides, with the settings above. Progress shows in the activity stack."));
}

fn playback_section(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    use lightcraft_engine::slideshow::{FADE_MAX, SLIDE_MAX, SLIDE_MIN};
    heading(ui, t, "Playback");
    let s = app.session.slideshow.clone();
    let mut v = s.manual;
    if check(ui, "settings.slideshowManual", &mut v, "Manual slideshow") {
        let _ = app.run("slideshow.playback", json!({"manual": v}));
    }
    hint(ui, t, crate::i18n::tr("A manual slideshow shows each slide until → or ← changes it. Exports still use the slide duration."));
    row(ui, t, crate::i18n::tr("Slide duration"), |ui| {
        duration_slider(app, ui, "slideshowSlide", "Slide duration", "slideDuration", s.slide_duration, SLIDE_MIN..=SLIDE_MAX)
    });
    row(ui, t, crate::i18n::tr("Fade duration"), |ui| {
        duration_slider(app, ui, "slideshowFade", "Fade duration", "fadeDuration", s.fade_duration, 0.0..=FADE_MAX.min(s.slide_duration))
    });
    hint(ui, t, crate::i18n::tr("A slide stays up for its duration, its fade in included. A fade of 0 cuts."));
    row(ui, t, crate::i18n::tr("Fade"), |ui| {
        #[derive(Clone, Copy, PartialEq)]
        enum Fade {
            Cross,
            Black,
            White,
            Color,
        }
        let mut f = match s.fade_color {
            None => Fade::Cross,
            Some([0, 0, 0]) => Fade::Black,
            Some([255, 255, 255]) => Fade::White,
            Some(_) => Fade::Color,
        };
        let opts = [(Fade::Cross, "Crossfade"), (Fade::Black, "Through black"), (Fade::White, "Through white"), (Fade::Color, "Through a colour")];
        if choices(ui, "settingsSlideshowFade", &opts, &mut f) {
            let c = match f {
                Fade::Cross => Value::Null,
                Fade::Black => json!("#000000"),
                Fade::White => json!("#ffffff"),
                Fade::Color => json!([64, 64, 64]),
            };
            let _ = app.run("slideshow.playback", json!({"fadeColor": c}));
        }
        if f == Fade::Color
            && let Some(c) = s.fade_color
            && let Some(c) = super::controls::colour(ui, super::controls::owner("slideshowFadeColor"), "slideshowFadeColor", "Fade colour", c)
        {
            let _ = app.run("slideshow.playback", json!({"fadeColor": c}));
        }
    });
    let mut v = s.pan_and_zoom;
    if check(ui, "settings.slideshowPanAndZoom", &mut v, "Pan and zoom") {
        let _ = app.run("slideshow.playback", json!({"panAndZoom": v}));
    }
    row(ui, t, crate::i18n::tr("Amount"), |ui| {
        ui.add_enabled_ui(s.pan_and_zoom, |ui| {
            ui.label(crate::i18n::tr("Low"));
            let mut a = s.pan_and_zoom_amount;
            let r = ui.add(egui::Slider::new(&mut a, 0.0..=1.0).show_value(false));
            register(ui, "slider:slideshowPanAndZoom", r.rect);
            ui.label(crate::i18n::tr("High"));
            if r.changed()
                && let Ok(next) = app.session.slideshow.merged(&json!({"panAndZoomAmount": a}))
            {
                app.session.slideshow = next;
            }
            if r.drag_stopped() || (r.changed() && !r.dragged()) {
                let _ = app.run("slideshow.playback", json!({"panAndZoomAmount": a}));
                // the live value above already holds the amount, so the command finds no change
                // to save: save it here
                if let Err(e) = app.session.save_prefs() {
                    log::warn!("slideshow: {e}");
                }
            }
        });
    });
    hint(ui, t, crate::i18n::tr("Each photo moves and zooms slowly while it is up, on a path of its own. Exports show the photos still."));
    let mut v = s.random_order;
    if check(ui, "settings.slideshowRandom", &mut v, "Random order") {
        let _ = app.run("slideshow.playback", json!({"randomOrder": v}));
    }
    let mut v = s.repeat;
    if check(ui, "settings.slideshowRepeat", &mut v, "Repeat (off: the slideshow ends after the last photo)") {
        let _ = app.run("slideshow.playback", json!({"repeat": v}));
    }
    let mut v = s.prepare_previews;
    if check(ui, "settings.slideshowPrepare", &mut v, "Prepare previews in advance") {
        let _ = app.run("slideshow.playback", json!({"preparePreviews": v}));
    }
    hint(
        ui,
        t,
        crate::i18n::tr(
            "Renders the next slides while the current one is up, so fades never wait. Off: each slide renders when it is due (less memory and work).",
        ),
    );
    hint(
        ui,
        t,
        crate::i18n::tr("Slideshow in the View menu plays the photos in view from the selected one. These settings are saved with the library."),
    );
}

#[cfg(test)]
#[path = "slideshow_export_launcher_candidate_flow_tests.rs"]
mod slideshow_export_launcher_candidate_flow_tests;

#[cfg(test)]
#[path = "slideshow_duration_flow_tests.rs"]
mod slideshow_duration_flow_tests;
