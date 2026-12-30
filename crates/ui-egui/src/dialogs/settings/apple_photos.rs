//! Settings → Integrations → Apple Photos (macOS): which photos get a copy in the Mac's Photos library, how the copy
//! is rendered, and how the library stands with Photos now. Every control saves through `applePhotos.settings`.

use super::controls::{self, Shape, Step};
use super::widgets::{check, choices, field, heading, hint, row};
use super::{LightcraftApp, RichText, Tokens, json};

pub(super) fn section(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    if !crate::photos_sync::available(app) {
        return;
    }
    use lightcraft_engine::photos_sync::Auto;
    heading(ui, t, "Apple Photos");
    hint(
        ui,
        t,
        "Keep a copy of your photos in the Photos library of this Mac, as they look in LightCraft. When you edit a photo again, its copy is replaced.",
    );
    let Ok(now) = app.session.execute("applePhotos.settings", &json!({})) else { return };
    let set = |app: &mut LightcraftApp, ui: &egui::Ui, patch: serde_json::Value| {
        if let Err(e) = app.run("applePhotos.settings", patch) {
            app.toast_error(ui.ctx(), e);
        }
    };

    let mut add = now["add"].as_str().and_then(Auto::parse).unwrap_or_default();
    let picked = row(ui, t, "Photos to copy", |ui| {
        choices(
            ui,
            "applePhotosAdd",
            &[(Auto::Chosen, "Chosen by hand"), (Auto::Edited, "Edited"), (Auto::Picked, "Picked"), (Auto::Rated, "Rated")],
            &mut add,
        )
    });
    if picked {
        set(app, ui, json!({"add": add.name()}));
    }
    if add == Auto::Rated {
        let mut least = now["minRating"].as_u64().unwrap_or(1) as u8;
        let changed = row(ui, t, "Rated at least", |ui| {
            choices(ui, "applePhotosRating", &[(1u8, "★"), (2, "★★"), (3, "★★★"), (4, "★★★★"), (5, "★★★★★")], &mut least)
        });
        if changed {
            set(app, ui, json!({"minRating": least}));
        }
    }
    hint(ui, t, "Any photo can be added or taken out by hand: Photo → Apple Photos.");

    let mut automatic = now["automatic"] == true;
    if check(ui, "applePhotosAutomatic", &mut automatic, "Sync automatically") {
        set(app, ui, json!({"automatic": automatic}));
        if automatic {
            // the first run is the one macOS asks about: it starts when the box is ticked, not at some later moment
            let _ = app.run("applePhotos.sync", json!({}));
        }
    }
    hint(
        ui,
        t,
        "Copies update when you leave a photo, and when LightCraft starts. The first sync, when macOS asks for your Photos library, is started with Sync Now.",
    );

    row(ui, t, "Album", |ui| {
        let id = egui::Id::unique(("apple-photos-album", app.session.library_generation()));
        let current = now["album"].as_str().unwrap_or_default();
        let mut name = ui.data(|m| m.get_temp::<String>(id)).unwrap_or_else(|| current.to_owned());
        let r = field(
            ui,
            crate::text_field::TextField::singleline("field:settingsApplePhotosAlbum", &mut name)
                .label(crate::i18n::tr("Album"))
                .hint(crate::i18n::tr("None"))
                .width(180.0)
                .saves_with(|typed| {
                    let typed = typed.trim();
                    (typed != current).then(|| crate::text_field::Save::new("applePhotos.settings", json!({"album": typed})))
                }),
        );
        if let Some(save) = r.save {
            let _ = app.run(save.command, save.params);
        }
        if r.editing {
            ui.data_mut(|m| m.insert_temp(id, name));
        } else {
            ui.data_mut(|m| m.remove::<String>(id));
        }
    });

    let mut formats: Vec<String> =
        now["formats"].as_array().map(|a| a.iter().filter_map(|f| f.as_str().map(str::to_owned)).collect()).unwrap_or_default();
    // a saved format this build can't write stays shown, so that another can be chosen
    let saved = now["format"].as_str().unwrap_or_default();
    if !formats.iter().any(|f| f == saved) {
        formats.push(saved.to_owned());
    }
    if formats.len() > 1 {
        let mut format = now["format"].as_str().unwrap_or_default().to_owned();
        let options: Vec<(usize, &str)> = formats.iter().enumerate().map(|(i, f)| (i, format_name(f))).collect();
        let mut index = formats.iter().position(|f| *f == format).unwrap_or(0);
        if row(ui, t, "Format", |ui| choices(ui, "applePhotosFormat", &options, &mut index)) {
            format.clone_from(&formats[index.min(formats.len() - 1)]);
            set(app, ui, json!({"format": format}));
        }
    }

    row(ui, t, "Quality", |ui| {
        let draft = egui::Id::unique(("apple-photos-quality", app.session.library_generation()));
        let saved = now["quality"].as_f64().unwrap_or(90.0);
        let shown = ui.data(|d| d.get_temp::<f64>(draft)).unwrap_or(saved);
        let shape = Shape { label: "Quality", lo: 1.0, hi: 100.0, unit: "", step: 1.0, log: false };
        for step in controls::slider(ui, controls::owner("applePhotosQuality"), "applePhotosQuality", &shape, shown) {
            match step {
                Step::Begin(_) => {}
                Step::Preview(v) => {
                    ui.data_mut(|d| d.insert_temp(draft, v.round()));
                }
                Step::Save(v) => {
                    ui.data_mut(|d| d.insert_temp(draft, v.round()));
                    set(app, ui, json!({"quality": v.round().clamp(1.0, 100.0) as u64}));
                }
                Step::End => {
                    ui.data_mut(|d| d.remove::<f64>(draft));
                }
            }
        }
    });

    let mut edge = now["longEdge"].as_u64().unwrap_or(0);
    let sized = row(ui, t, "Size", |ui| {
        let mut options = vec![(0u64, "Full size"), (4096, "4096 px"), (3072, "3072 px"), (2048, "2048 px")];
        // (a size set by a script stays choosable)
        let own = format!("{edge} px");
        if !options.iter().any(|(v, _)| *v == edge) {
            options.push((edge, own.as_str()));
        }
        choices(ui, "applePhotosSize", &options, &mut edge)
    });
    if sized {
        set(app, ui, json!({"longEdge": if edge == 0 { serde_json::Value::Null } else { json!(edge) }}));
    }
    hint(ui, t, "A change of format, quality or size sends every copy again.");

    status(app, ui, t);
}

fn format_name(extension: &str) -> &'static str {
    match extension {
        "heic" => "HEIC",
        _ => "JPEG",
    }
}

/// How the library stands with Photos, in words: `(text, whether something needs the user)`.
pub(crate) fn standing(v: &serde_json::Value) -> (String, bool) {
    use crate::i18n::{tr, tr_format};
    let n = |key: &str| v[key].as_u64().unwrap_or(0);
    if v["active"] == true {
        let (done, total) = (v["running"]["done"].as_u64().unwrap_or(0), v["running"]["total"].as_u64().unwrap_or(0));
        return (tr_format!("Syncing: {done} of {total}", done = done, total = total), false);
    }
    let (current, outdated, waiting, failed) = (n("current"), n("outdated"), n("waiting"), n("failed"));
    if current + outdated + waiting + failed == 0 {
        return (tr("No photos in Apple Photos yet").to_string(), false);
    }
    let mut parts = vec![tr_format!("{n} up to date", n = current)];
    if outdated > 0 {
        parts.push(tr_format!("{n} edited since", n = outdated));
    }
    if waiting > 0 {
        parts.push(tr_format!("{n} waiting", n = waiting));
    }
    if failed > 0 {
        parts.push(tr_format!("{n} failed", n = failed));
    }
    (parts.join(" · "), failed > 0)
}

fn status(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    let Ok(v) = app.session.execute("applePhotos.status", &json!({})) else { return };
    let (text, caution) = standing(&v);
    let pending = v["outdated"].as_u64().unwrap_or(0) + v["waiting"].as_u64().unwrap_or(0) + v["failed"].as_u64().unwrap_or(0);
    let start = row(ui, t, "In Apple Photos", |ui| {
        let r = ui.push_id("apple-photos-standing", |ui| ui.label(RichText::new(&text).color(if caution { t.caution } else { t.text }))).inner;
        crate::widgets::announce_live(&r);
        crate::widgets::register(ui, "label:applePhotosStanding", r.rect);
        // (with copies and nothing pending, a sync still looks whether they are all in Photos)
        let can = pending > 0 || v["copies"].as_u64().unwrap_or(0) > 0;
        controls::button(ui, "applePhotosSyncNow", "Sync Now", v["active"] != true && can)
    });
    if start && let Err(e) = app.run("applePhotos.sync", json!({})) {
        app.toast_error(ui.ctx(), e);
    }
    // what stopped the last run stays readable here after its toast is gone
    if let Some(why) = v["error"].as_str().or_else(|| v["last"]["stopped"].as_str()) {
        ui.label(RichText::new(why).color(t.caution));
    } else if v["failed"].as_u64().unwrap_or(0) > 0
        && let Some(why) = v["last"]["firstError"].as_str()
    {
        ui.label(RichText::new(why).color(t.caution));
    }
    if v["available"] == false {
        hint(ui, t, "This library is not saved on this Mac, so nothing is sent.");
    }
}
