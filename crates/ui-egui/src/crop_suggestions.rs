//! Suggestions for the current edit. At most one preview runs at a time. No
//! result can be applied to a different edit, even with the same photo id.
use craft::theme::TypeRole;
use std::sync::{Arc, Weak, atomic::AtomicBool};

use egui::{Align2, Rect, Stroke, StrokeKind, TextureHandle, Ui, pos2, vec2};
use lightcraft_catalog::{Photo, PhotoId};
use lightcraft_engine::crop_suggest::{self, Choice, DEFAULT_MAX_TRIM, Job};

use crate::LightcraftApp;
use crate::i18n::{tr, tr_format};
use crate::panels::detail::host::{Target, target};
use crate::theme::Tokens;
use crate::widgets::{announce_live, register_response, text_button};

const LABEL: &str = "Crop Suggestions";
enum Display {
    Choices(TextureHandle, Vec<Choice>),
    NoFit(&'static str),
}

pub(crate) struct State {
    owner: Weak<Photo>,
    inputs: crop_suggest::Target,
    aspect: Option<f64>,
    result: Result<Display, String>,
}

/// An untouched photo can show a remembered crop without storing an edit yet.
fn preview_aspect(app: &LightcraftApp, photo: &Photo) -> Option<f64> {
    let preview = app.crop_tool_preview()?;
    let (w, h) = (f64::from(photo.width.max(1)), f64::from(photo.height.max(1)));
    let (w, h) = if photo.develop.orientation.swaps_axes() { (h, w) } else { (w, h) };
    Some(preview.rect_px(w, h).aspect())
}

/// Check the suggestion before changing even the initial aspect lock.
fn apply(app: &mut LightcraftApp, choice: Choice) -> Result<(), String> {
    let mut params = serde_json::json!(choice);
    if let Some((w, h)) = app.crop_tool_aspect() {
        params["initialAspect"] = serde_json::json!([f64::from(w) / 100.0, f64::from(h) / 100.0]);
    }
    app.run("crop.applySuggestion", params).map(|_| ())
}

fn start(app: &mut LightcraftApp, photo: &Arc<Photo>, aspect: Option<f64>, inputs: crop_suggest::Target) -> Result<(), String> {
    let owner = Arc::downgrade(photo);
    let job = Job::prepare(&mut app.session, photo.id, aspect, DEFAULT_MAX_TRIM)?;
    let cancel = Arc::new(AtomicBool::new(false));
    crate::tasks::spawn_tracked(
        app,
        LABEL,
        "cropSuggestions",
        cancel,
        move |progress| {
            if progress.is_cancelled() {
                return Err(tr("Crop suggestions cancelled.").to_owned());
            }
            let result = job.run()?;
            if progress.is_cancelled() {
                return Err(tr("Crop suggestions cancelled.").to_owned());
            }
            Ok(result)
        },
        move |app, ctx, result| {
            if app
                .session
                .active()
                .and_then(|id| app.session.catalog.photo(id))
                .is_some_and(|p| owner.ptr_eq(&Arc::downgrade(p)) && inputs == crop_suggest::target(&app.session, p))
            {
                let result = result.map(|r| {
                    if let Some(reason) = r.reason {
                        return Display::NoFit(reason);
                    }
                    let pixels = crate::render::color_image(&r.preview);
                    Display::Choices(ctx.load_texture("crop-suggestions", pixels, egui::TextureOptions::LINEAR), r.choices)
                });
                app.caches.crop_suggestions = Some(State { owner, inputs, aspect, result });
            }
        },
    )
}

/// Reserve the thumbnail row during analysis to keep the controls below it still.
pub(crate) fn show(app: &mut LightcraftApp, ui: &mut Ui, id: PhotoId) {
    if cfg!(target_arch = "wasm32") {
        ui.small(tr("Crop suggestions need the desktop app."));
        return;
    }
    let Some(photo) = app.session.catalog.photo(id).cloned() else { return };
    let owner = Arc::downgrade(&photo);
    let aspect = preview_aspect(app, &photo);
    // Denoise and Defringe results can change the render between frames
    // without replacing the catalog's Arc. Use the same key as apply.
    let inputs = crop_suggest::target(&app.session, &photo);
    let cached =
        app.caches.crop_suggestions.as_ref().filter(|s| s.owner.ptr_eq(&owner) && s.aspect == aspect && s.inputs == inputs).map(|s| &s.result);
    let title = match cached {
        Some(Ok(Display::Choices(_, choices))) => tr_format!("Crop Suggestions ({})", choices.len()),
        _ => tr(LABEL).to_owned(),
    };
    announce_live(&ui.label(egui::RichText::new(title).font(Tokens::role(ui, TypeRole::BodyStrong))));
    let height = 88.0;
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
    if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) || !ui.is_enabled() || app.session.active() != Some(id) {
        return;
    }
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(row).layout(egui::Layout::top_down(egui::Align::Min)));
    if app.session.interaction.is_some() {
        child.small(tr("Suggestions update after the edit."));
        return;
    }
    match cached {
        Some(Ok(Display::NoFit(reason))) => {
            announce_live(&child.label(tr(reason)));
        }
        Some(Ok(Display::Choices(texture, choices))) => {
            if let Some(choice) = thumbnails(&mut child, row, id, texture, choices)
                && let Err(error) = apply(app, choice)
            {
                if inputs != crop_suggest::target(&app.session, &photo) {
                    app.caches.crop_suggestions = None;
                }
                app.toast_error(ui.ctx(), error);
            }
        }
        Some(Err(message)) => {
            announce_live(&child.label(tr(message)));
            if text_button(&mut child, "retryCropSuggestions", tr("Try Again"), false).clicked() {
                app.caches.crop_suggestions = None;
            }
        }
        None => {
            announce_live(&child.label(tr("Finding crops…")));
            if !app.tasks.is_running(LABEL)
                && let Err(error) = start(app, &photo, aspect, inputs.clone())
            {
                app.caches.crop_suggestions = Some(State { owner, inputs, aspect, result: Err(error) });
            }
        }
    }
}

fn thumbnails(ui: &mut Ui, row: Rect, id: PhotoId, texture: &TextureHandle, choices: &[Choice]) -> Option<Choice> {
    let t = Tokens::get(ui.ctx());
    let width = row.width() / choices.len().max(1) as f32;
    let full = texture.size_vec2();
    let mut result = None;
    for (i, c) in choices.iter().enumerate() {
        let r = Rect::from_min_size(row.min + vec2(i as f32 * width, 0.0), vec2(width, row.height())).shrink(2.0);
        let label = tr_format!("Crop {}", i + 1);
        // Two suggestions can retain the same area. Describe where each sits on the preview.
        let center = |axis: usize| (c.outline.iter().map(|p| p[axis]).sum::<f32>() * 25.0).round() as i32;
        let name = tr_format!(
            "{} — keep {}% of the photo, centered {}% from the left and {}% from the top",
            label,
            (c.kept * 100.0).round() as u32,
            center(0),
            center(1)
        );
        let hit = target(ui, ("crop-suggestion", id, i), r, Target::new(name.clone()).tooltip(name));
        register_response(format!("button:cropSuggestion{}", i + 1), r, &hit.response);
        let painter = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
        let size = full * ((r.width() - 6.0) / full.x).min((r.height() - 26.0) / full.y).max(0.0);
        let img = Rect::from_center_size(r.center() - vec2(0.0, 9.0), size);
        if hit.hovered() {
            painter.rect_filled(r, 3.0, t.hover);
        }
        painter.image(texture.id(), img, Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)), egui::Color32::WHITE);
        let corners = c.outline.map(|[x, y]| img.min + vec2(x * img.width(), y * img.height()));
        for stroke in [Stroke::new(3.0, t.chrome), Stroke::new(1.0, t.text)] {
            painter.add(egui::Shape::closed_line(corners.to_vec(), stroke));
        }
        painter.text(r.center_bottom() - vec2(0., 3.), Align2::CENTER_BOTTOM, label, Tokens::role(ui, TypeRole::Caption), t.text);
        if hit.has_focus() {
            painter.rect_stroke(r, 3.0, Stroke::new(2.0, t.focus), StrokeKind::Inside);
        }
        if hit.clicked() {
            result = Some(c.clone());
        }
    }
    result
}
