//! The photo-movie frame dialog: scrub the short movie a phone records beside a photo (an iPhone's
//! Live Photo), see the frame at the chosen moment, and save it as a new photo stacked on the still.
//! Saving goes through the `live.*` commands. Showing is instant: when the dialog opens one background
//! job decodes every frame of the movie into a cache (as a video player's scrubber does), and the
//! slider then reads frames from it. Native only: the web has no files.

use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::state::Dialog;

/// Size of the picture area (points); frames of any shape fit inside it.
const PREVIEW: [f32; 2] = [520.0, 390.0];

/// The movie was found, frames can be taken and its frames are known: otherwise the dialog only explains.
pub(crate) fn usable(info: &Value) -> bool {
    info["paired"] == true && info["ffmpeg"] == true && info["frameTimes"].as_array().is_some_and(|t| !t.is_empty())
}

/// When each frame is shown, in seconds.
fn frame_times(info: &Value) -> Vec<f64> {
    info["frameTimes"].as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default()
}

/// The frame shown at `time`: the last one that starts at or before it.
fn frame_at(times: &[f64], time: f64) -> usize {
    times.partition_point(|t| *t <= time + 1e-6).saturating_sub(1).min(times.len().saturating_sub(1))
}

/// Open the dialog for the active photo (`dialog.liveFrame`, `{time?}`): at the frame the camera
/// chose for the still, else the middle of the movie.
pub(crate) fn open(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    let photo = app.session.active().ok_or("no photo selected")?.0;
    let info = app.run("live.info", json!({"id": photo}))?;
    let duration = info["duration"].as_f64().unwrap_or(0.0);
    let start = p.get("time").and_then(Value::as_f64).or_else(|| info["keyTime"].as_f64()).unwrap_or(duration / 2.0);
    let times = frame_times(&info);
    let time = if times.is_empty() { start.clamp(0.0, duration.max(0.0)) } else { times[frame_at(&times, start)] };
    app.ui.dialog = Some(Dialog::LiveFrame { photo, info, time });
    Ok(Value::Null)
}

/// The command the confirm button runs.
pub(crate) fn confirm(app: &mut LightcraftApp, photo: u64, time: f64) -> Result<Value, String> {
    app.run("live.saveKeyFrame", json!({"id": photo, "time": time}))
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn body(_app: &mut LightcraftApp, ui: &mut egui::Ui, _photo: u64, _info: &Value, _time: &mut f64) {
    ui.label(crate::i18n::tr("A photo's movie needs its files, which the web version doesn't have."));
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn body(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: u64, info: &Value, time: &mut f64) {
    use egui::{Button, Slider};

    if !usable(info) {
        let why = if info["paired"] == true {
            crate::i18n::tr(lightcraft_engine::live::NO_FFMPEG).to_string()
        } else {
            let reason = info["reason"].as_str().unwrap_or("no movie was found");
            crate::i18n::tr_format!("This photo has no companion movie: {reason}.", reason = reason)
        };
        ui.add(egui::Label::new(why).wrap());
        return;
    }
    let times = frame_times(info);
    let count = times.len();
    let mut index = frame_at(&times, *time);
    let key = info["keyTime"].as_f64().map(|k| frame_at(&times, k));

    preview_area(app, ui, photo, info, index);

    ui.add_space(6.0);
    ui.label(crate::i18n::tr_format!(
        "Frame {number} of {count} · {time} s of {total} s",
        number = index + 1,
        count = count,
        time = format!("{:.3}", times[index]),
        total = format!("{:.3}", info["duration"].as_f64().unwrap_or(0.0))
    ));
    let mut number = index + 1;
    ui.spacing_mut().slider_width = PREVIEW[0] - 140.0;
    ui.add(Slider::new(&mut number, 1..=count).text(crate::i18n::tr("Frame")));
    ui.horizontal(|ui| {
        let back = ui.add(Button::new(crate::i18n::tr("◀ Previous Frame")));
        let next = ui.add(Button::new(crate::i18n::tr("Next Frame ▶")));
        let arrows = !ui.ctx().egui_wants_keyboard_input();
        let left = arrows && ui.input(|i| i.key_pressed(egui::Key::ArrowLeft));
        let right = arrows && ui.input(|i| i.key_pressed(egui::Key::ArrowRight));
        if back.clicked() || left {
            number = number.saturating_sub(1).max(1);
        }
        if next.clicked() || right {
            number = (number + 1).min(count);
        }
        if let Some(k) = key
            && ui.add(Button::new(crate::i18n::tr("Go to the Camera's Chosen Frame"))).clicked()
        {
            number = k + 1;
        }
    });
    index = number.clamp(1, count) - 1;
    *time = times[index];

    ui.add_space(4.0);
    let mut notes = vec![crate::i18n::tr("The saved photo has the movie's resolution, lower than the still's.").to_string()];
    if info["verified"] != true {
        notes.push(crate::i18n::tr("The movie was matched by file name only: the files don't carry the same pairing identifier.").to_string());
    }
    for n in notes {
        ui.add(egui::Label::new(egui::RichText::new(n).weak()).wrap());
    }
}

/// Textures of the frames looked at last, kept so going back and forth costs nothing.
const KEPT_TEXTURES: usize = 16;

/// What the picture area keeps between frames.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Default)]
struct Strip {
    /// The cache folder the background job fills.
    dir: Option<std::path::PathBuf>,
    /// Why the job failed.
    failed: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    textures: std::sync::Arc<std::sync::Mutex<Vec<(usize, egui::TextureHandle)>>>,
}

/// Draw frame `index`. Starts the background job the first time (one decode of the whole movie),
/// then every frame is a file read away.
#[cfg(not(target_arch = "wasm32"))]
fn preview_area(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: u64, info: &Value, index: usize) {
    use std::sync::PoisonError;

    let (rect, area) = ui.allocate_exact_size(egui::vec2(PREVIEW[0], PREVIEW[1]), egui::Sense::hover());
    // the picture is drawn, not a widget: give it a name so a screen reader says which frame is shown
    let name = crate::i18n::tr_format!("Movie frame {number}", number = index + 1);
    area.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, name.clone()));
    if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) {
        return;
    }
    let ctx = ui.ctx().clone();
    let key = egui::Id::unique(("live-frame-strip", photo));
    let mut strip = ctx.data(|d| d.get_temp::<Strip>(key)).unwrap_or_default();

    if strip.dir.is_none() {
        let runner = lightcraft_engine::live::runner_for(app.session.live_frames.clone());
        if let (Some(run), Some(movie)) = (runner, info["movie"].as_str().map(std::path::PathBuf::from)) {
            strip.dir = Some(lightcraft_engine::live::strip_dir(&movie));
            let (failed, repaint) = (strip.failed.clone(), ctx.clone());
            let spawned = std::thread::Builder::new().name("lc-live-strip".into()).spawn(move || {
                if let Err(e) = lightcraft_engine::live::make_strip(&run, &movie) {
                    *failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(e);
                }
                repaint.request_repaint();
            });
            if let Err(e) = spawned {
                *strip.failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(format!("can't start reading the movie: {e}"));
            }
        }
    }

    let mut texture = None;
    if let Some(dir) = &strip.dir {
        let mut kept = strip.textures.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = kept.iter().position(|(i, _)| *i == index) {
            // most recently used last
            let hit = kept.remove(at);
            texture = Some(hit.1.clone());
            kept.push(hit);
        } else if lightcraft_engine::live::strip_frame_ready(dir, index) {
            let path = lightcraft_engine::live::strip_frame_path(dir, index);
            if let Ok(mut img) = lightcraft_engine::export::read_graphic(&path.to_string_lossy()) {
                if let Some(d) = app.renderer.display()
                    && let Err(e) = d.profile.from_srgb(&mut img)
                {
                    log::warn!("photo movie frame, display profile: {e}");
                }
                let color = egui::ColorImage::from_rgba_unmultiplied([img.width, img.height], &img.as_bytes());
                let tex = ctx.load_texture(format!("live-frame-{index}"), color, egui::TextureOptions::LINEAR);
                texture = Some(tex.clone());
                kept.push((index, tex));
                if kept.len() > KEPT_TEXTURES {
                    drop(kept.remove(0));
                }
            }
        }
    }
    let failed = strip.failed.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let wanted_is_shown = texture.is_some();
    // until the wanted frame is ready, keep showing the last one looked at
    let on_screen = texture.or_else(|| strip.textures.lock().unwrap_or_else(PoisonError::into_inner).last().map(|(_, t)| t.clone()));
    let working = strip.dir.as_ref().is_some_and(|d| !lightcraft_engine::live::strip_done(d)) && failed.is_none();
    if working || !wanted_is_shown && failed.is_none() {
        ctx.request_repaint();
    }

    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, ui.visuals().extreme_bg_color);
    if let Some(tex) = &on_screen {
        let px = tex.size_vec2();
        let scale = (rect.width() / px.x).min(rect.height() / px.y);
        let shown = egui::Rect::from_center_size(rect.center(), px * scale);
        painter.image(tex.id(), shown, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
    }
    if let Some(why) = failed {
        painter.text(rect.center(), egui::Align2::CENTER_CENTER, why, egui::FontId::proportional(14.0), ui.visuals().warn_fg_color);
    } else if !wanted_is_shown {
        painter.text(
            rect.center_bottom() - egui::vec2(0.0, 14.0),
            egui::Align2::CENTER_CENTER,
            crate::i18n::tr("Preparing frames…"),
            egui::FontId::proportional(14.0),
            ui.visuals().text_color(),
        );
    }
    ctx.data_mut(|d| d.insert_temp(key, strip));
}
