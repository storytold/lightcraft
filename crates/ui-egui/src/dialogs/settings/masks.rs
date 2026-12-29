//! Settings ▸ AI Masks: the SAM 3 model (get it, see what it can do, remove it) and where it runs.

use super::controls::button;
use super::widgets::{choices, heading, hint, row};
use super::{LightcraftApp, RichText, Tokens, json, register};

pub(super) fn masks_tab(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    if !lightcraft_engine::segment::Segmenter::AVAILABLE {
        ui.label(crate::i18n::tr("AI masks are not available in this build"));
        return;
    }
    // (a remote worker has the model: nothing to install here)
    if app.session.segmenter.remote_endpoint().is_none() && app.session.segmenter.dir.is_some() {
        model(app, ui, t);
    }
    processor(app, ui, t);
}

/// The model: whether it is installed and what it can select, a button to get it (or the rest of it), and Remove, which
/// names the room it gives back.
fn model(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    heading(ui, t, "Model");
    hint(
        ui,
        t,
        "Subject, Background, Sky, Object and Describe masks use SAM 3, Meta's segmentation model. Without it, Subject, Background and Sky use basic detection.",
    );
    let g = &app.session.segmenter;
    let download = g.download_status();
    let (state, get) = if download.running {
        ("Downloading…", Some("Show Download…"))
    } else if !g.installed() {
        ("Not installed", Some(if g.downloadable(false) { "Download…" } else { "Install…" }))
    } else if g.unreadable() {
        ("Installed, but it can't be read.", Some(if g.downloadable(false) { "Download Again…" } else { "Install Again…" }))
    } else if g.only_descriptions() {
        ("Installed. Object masks need the whole model.", Some("Get the Whole Model…"))
    } else {
        ("Installed", None)
    };
    let bytes = g.disk_bytes();
    // (empty files take no room and still have to go)
    let removable = bytes > 0 || g.installed();
    let in_use = g.in_use();
    row(ui, t, "SAM 3", |ui| {
        let r = ui.label(RichText::new(crate::i18n::tr(state)).color(t.text));
        register(ui, "settings:aiMasksModel", r.rect);
        if let Some(label) = get
            && button(ui, "settingsAiMasksGet", label, true)
        {
            app.open_sam_setup();
        }
        if removable {
            let label = crate::i18n::tr_format!("Remove ({size})", size = crate::panels::denoise::mb(Some(bytes)));
            if button(ui, "settingsAiMasksRemove", &label, !in_use)
                && let Err(e) = app.run("segment.model.remove", json!({"id": "sam3"}))
            {
                app.toast_error(ui.ctx(), e);
            }
        }
    });
    if removable {
        hint(ui, t, "Masks already made stay when the model is removed.");
    }
}

/// Where AI masks (SAM 3) run: the choice (`segment.settings {runOn}`), what they run on, why not on
/// the GPU, and how long the last photo took (`segment.model.status` → `backend`), as Settings ▸
/// Faces shows its models' processor. The same lines whatever the state, so nothing moves when the
/// model loads.
fn processor(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    heading(ui, t, "Processor");
    let current = app.session.segmenter.run_on().name();
    let mut run_on = current;
    if row(ui, t, "Run on", |ui| choices(ui, "settingsAiMasksRunOn", &[("auto", "Automatic (GPU when available)"), ("cpu", "CPU")], &mut run_on))
        && let Err(e) = app.run("segment.settings", json!({"runOn": run_on}))
    {
        app.toast(ui.ctx(), e);
    }
    let g = &app.session.segmenter;
    let b = g.backend();
    let device = if g.remote_endpoint().is_some() {
        crate::i18n::tr("Remote worker").to_string()
    } else {
        b["device"].as_str().map_or_else(|| crate::i18n::tr("Not loaded yet").to_string(), str::to_string)
    };
    let text = match b["fallback"].as_str() {
        Some(why) if g.remote_endpoint().is_none() => format!("{device} ({why})"),
        _ => device,
    };
    row(ui, t, "Device", |ui| {
        let r = ui.add(egui::Label::new(RichText::new(text.clone()).color(t.text)).truncate()).on_hover_text(text);
        register(ui, "settings:aiMasksDevice", r.rect);
    });
    let took = match (b["analyzeMs"].as_u64().or(b["encodeMs"].as_u64()), b["encodeMs"].as_u64()) {
        (Some(all), Some(encoder)) => {
            crate::i18n::tr_format!("{all:.1} s, image encoder {encoder:.1} s", all = all as f64 / 1000.0, encoder = encoder as f64 / 1000.0)
        }
        _ => "—".to_string(),
    };
    row(ui, t, "Last photo", |ui| {
        let r = ui.label(RichText::new(took).color(t.text));
        register(ui, "settings:aiMasksTime", r.rect);
    });
    hint(
        ui,
        t,
        crate::i18n::tr(if lightcraft_engine::segment::Segmenter::candle_on_metal() {
            "Automatic runs the model on the Mac's graphics card. Choose CPU if AI masks fail there; on the processor they take much longer."
        } else {
            "Object and Describe masks analyze each photo once, on the graphics card unless CPU is chosen or “Use the GPU for rendering” is off. On the processor that takes much longer."
        }),
    );
}
