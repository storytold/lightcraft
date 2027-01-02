//! Window ▸ Second Window has its own view and shares the main selection and sort order.

mod views;

use craft::theme::TypeRole;
use egui::{Color32, Rect, pos2, vec2};

use crate::LightcraftApp;
use crate::i18n::tr;
use crate::render::Slot;
use crate::state::{SecondFollow, SecondView};
use lightcraft_catalog::PhotoId;
use serde_json::{Value, json};

pub(crate) const PHOTO_WIDGET_PREFIX: &str = "secondPhoto:";

fn parse_view(p: &Value) -> Result<Option<SecondView>, String> {
    p.get("view")
        .filter(|v| !v.is_null())
        .map(|v| serde_json::from_value(v.clone()).map_err(|_| "view.secondWindow: view must be loupe, grid, compare or survey".to_owned()))
        .transpose()
}

/// Prefer a pointed-at cell over a keyboard-focused one, independent of paint order.
pub(crate) fn thumbnail(app: &mut LightcraftApp, id: PhotoId, response: &egui::Response) {
    if app.ui.second_window
        && app.ui.second_follow == SecondFollow::Live
        && (response.hovered() || (response.has_focus() && app.ui.second_hover.is_none()))
    {
        app.ui.second_hover = Some(id);
    }
}

fn target(app: &LightcraftApp) -> Option<PhotoId> {
    match app.ui.second_follow {
        SecondFollow::Normal => app.session.active(),
        SecondFollow::Live => app.ui.second_hover.or_else(|| app.session.active()),
        SecondFollow::Locked(id) => super::compare::live(app, id).then_some(id),
    }
    .filter(|&id| app.session.catalog.photo(id).is_some())
}

/// The photos the open second window renders full-size now: its Loupe's target (locked, pointed
/// at, or active), its Compare pair, or its Survey tiles. Nothing when the window is closed.
pub(crate) fn photos_in_use(app: &mut LightcraftApp) -> Vec<PhotoId> {
    if !app.ui.second_window {
        return Vec::new();
    }
    match app.ui.second_view {
        SecondView::Loupe => target(app).into_iter().collect(),
        SecondView::Compare => views::pair(app).map_or_else(Vec::new, |(a, b)| vec![a, b]),
        SecondView::Survey => super::compare::survey_photos(app),
        SecondView::Grid => Vec::new(),
    }
}

const MODES: [(&str, &str); 3] = [("Normal", "normal"), ("Live", "live"), ("Locked", "locked")];

fn choice(mode: SecondFollow) -> usize {
    match mode {
        SecondFollow::Normal => 0,
        SecondFollow::Live => 1,
        SecondFollow::Locked(_) => 2,
    }
}

pub(crate) fn inspect(app: &LightcraftApp) -> Value {
    json!({"show": app.ui.second_window, "view": app.ui.second_view, "mode": MODES[choice(app.ui.second_follow)].1, "id":target(app)})
}

pub(crate) fn configure(app: &mut LightcraftApp, p: &Value, show: Option<bool>) -> Result<Value, String> {
    let view = parse_view(p)?;
    let mode = p.get("mode").filter(|v| !v.is_null());
    let reference = p.get("id").filter(|v| !v.is_null());
    if reference.is_some() && mode.and_then(Value::as_str) != Some("locked") {
        return Err("view.secondWindow: id requires locked mode".into());
    }
    if let Some(mode) = mode {
        app.ui.second_follow = match mode.as_str() {
            Some("normal") => SecondFollow::Normal,
            Some("live") => SecondFollow::Live,
            Some("locked") => {
                let id = match reference {
                    Some(value) => value.as_u64().map(PhotoId),
                    None => app.session.active(),
                };
                let Some(id) = id.filter(|&id| super::compare::live(app, id)) else {
                    return Err(tr("Select a photo to lock in the second window").to_string());
                };
                SecondFollow::Locked(id)
            }
            _ => return Err("view.secondWindow: mode must be normal, live or locked".into()),
        };
    }
    if let Some(view) = view.or_else(|| mode.map(|_| SecondView::Loupe)) {
        app.ui.second_view = view;
    }
    app.ui.second_window = show.unwrap_or(view.is_some() || mode.is_some() || !app.ui.second_window);
    if !app.ui.second_window || app.ui.second_view != SecondView::Compare {
        app.ui.second_compare = None;
    }
    Ok(inspect(app))
}

/// Show the optional second window: an immediate viewport titled "LightCraft — Second Window"
/// with an independent view selector. Closing a real window turns the option off;
/// embedded web and headless hosts get a floating window instead.
pub fn show(app: &mut LightcraftApp, ctx: &egui::Context) {
    // The main grid has already kept last frame's other visible cells.
    app.renderer.second_grid.clear();
    if !app.ui.second_window {
        app.applied_second_title_bar_logo = None;
        app.renderer.release_second_tiles();
        if app.renderer.wanted(Slot::Second).is_some() {
            app.renderer.forget(Slot::Second);
        }
        return;
    }
    let vid = egui::ViewportId::from_hash_of("lightcraft-second-window");
    let title = crate::i18n::tr("LightCraft — Second Window");
    let builder = egui::ViewportBuilder::default()
        .with_title(title)
        .with_icon(crate::title_bar_logo::full_color_viewport_icon())
        .with_inner_size([960.0, 640.0]);
    ctx.show_viewport_immediate(vid, builder, |ui, class| {
        if class != egui::ViewportClass::EmbeddedWindow && ui.ctx().input(|i| i.viewport().close_requested()) {
            app.ui.second_window = false;
            app.ui.second_compare = None;
            app.applied_second_title_bar_logo = None;
            return;
        }
        // 0.37 passes the viewport's root `Ui` (not a `Context`). Do not enter `root_ui` from it.
        // (without native windows — web, headless — egui wraps this in a floating window)
        let t = crate::theme::Tokens::get(ui.ctx());
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(t.chrome)).show(ui, |ui| body(app, ui));
        if class != egui::ViewportClass::EmbeddedWindow {
            let mode = app.ui.settings.title_bar_logo_mode;
            let scale = ui.ctx().native_pixels_per_point().unwrap_or_else(|| ui.ctx().pixels_per_point());
            let want = (mode, scale.to_bits());
            let origin = ui.ctx().input(|i| i.viewport().inner_rect).map(|r| [(r.min.x * scale).round() as i32, (r.min.y * scale).round() as i32]);
            let find_native =
                || craft::window::native::NativeWindow::titled(title, origin).or_else(|| craft::window::native::NativeWindow::titled(title, None));
            if app.applied_second_title_bar_logo != Some(want) {
                if let Some(native) = find_native() {
                    if crate::title_bar_logo::apply_to_native_window(&native, mode) || !cfg!(windows) {
                        app.applied_second_title_bar_logo = Some(want);
                    }
                } else if origin.is_some() && !cfg!(windows) {
                    // On non-Windows platforms without titled native handles, treat placement as a no-op;
                    // on Windows retry on subsequent frames until the native window matches.
                    app.applied_second_title_bar_logo = Some(want);
                }
            } else if cfg!(windows)
                && mode != crate::state::TitleBarLogoMode::FullColor
                && let Some(native) = find_native()
            {
                let _ = crate::title_bar_logo::refresh_native_window(&native);
            }
        }
    });
}

fn body(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    const VIEWS: [(&str, &str, SecondView); 4] = [
        ("Loupe", "loupe", SecondView::Loupe),
        ("Grid", "grid", SecondView::Grid),
        ("Compare", "compare", SecondView::Compare),
        ("Survey", "survey", SecondView::Survey),
    ];
    let choices = VIEWS.map(|(label, key, _)| (label, key));
    let selected = VIEWS.iter().position(|v| v.2 == app.ui.second_view);
    let t = crate::theme::Tokens::get(ui.ctx());
    let widest = choices
        .iter()
        .map(|(label, _)| {
            ui.painter().layout_no_wrap(crate::i18n::tr(label).to_owned(), crate::theme::Tokens::role(ui, TypeRole::Label), t.text).size().x
        })
        .fold(0.0, f32::max)
        + 2.0 * ui.spacing().button_padding.x;
    let per_row = if ui.available_width() >= 4.0 * widest {
        4
    } else if ui.available_width() >= 2.0 * widest {
        2
    } else {
        1
    };
    if let Some(i) = crate::widgets::segmented(ui, "secondView", &choices, selected, per_row)
        && let Err(e) = app.run("view.secondWindow", json!({"view": VIEWS[i].2}))
    {
        app.toast(ui.ctx(), e);
    }
    if app.ui.second_view == SecondView::Loupe {
        loupe(app, ui);
        app.renderer.release_second_tiles();
        return;
    }
    let area = ui.available_rect_before_wrap();
    if !area.is_positive() || !super::detail::host::live(ui) {
        return;
    }
    crate::widgets::register(ui, "view:secondWindow", area);
    ui.painter().rect_filled(area, 0.0, t.canvas);
    if app.renderer.wanted(Slot::Second).is_some() {
        app.renderer.forget(Slot::Second);
    }
    if app.ui.second_view == SecondView::Grid {
        views::grid(app, ui);
        app.renderer.release_second_tiles();
    } else {
        views::tiles(app, ui);
    }
}

fn loupe(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = crate::theme::Tokens::get(ui.ctx());
    let width = ui.available_width() / MODES.len() as f32;
    let fits = MODES.iter().all(|(label, _)| {
        let text = ui.painter().layout_no_wrap(tr(label).to_string(), crate::widgets::text_button_font(ui), t.text);
        text.size().x + ui.spacing().button_padding.x * 2.0 <= width
    });
    let per_row = if fits { MODES.len() } else { 1 };
    if let Some(i) = crate::widgets::segmented(ui, "secondFollow", &MODES, Some(choice(app.ui.second_follow)), per_row)
        && let Err(e) = app.run("view.secondWindow", json!({"mode":MODES[i].1}))
    {
        app.toast(ui.ctx(), e);
    }
    let photo = target(app);
    let status = match (app.ui.second_follow, photo.and_then(|id| app.session.catalog.photo(id))) {
        (SecondFollow::Normal, Some(p)) => crate::i18n::tr_format!("Selected photo · {}", p.file_name),
        (SecondFollow::Live, Some(p)) => crate::i18n::tr_format!("Live preview · {}", p.file_name),
        (SecondFollow::Locked(_), Some(p)) => crate::i18n::tr_format!("Locked photo · {}", p.file_name),
        (SecondFollow::Locked(_), None) => tr("Locked photo unavailable").to_string(),
        _ => tr("No photo selected").to_string(),
    };
    let label = ui.add(egui::Label::new(&status).truncate());
    crate::widgets::announce_live(&label);
    let area = ui.available_rect_before_wrap();
    if !area.is_positive() || !super::detail::host::live(ui) {
        return;
    }
    crate::widgets::register(ui, "view:secondWindow", area);
    let response = ui.allocate_rect(area, egui::Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, &status));
    ui.painter().rect_filled(area, 0.0, t.canvas);
    if let Some(id) = photo {
        let _ = fit_photo(app, ui, id, area, Slot::Second);
    } else if app.renderer.wanted(Slot::Second).is_some() {
        app.renderer.forget(Slot::Second);
    }
}

/// Draw a fitted render specific to this window, without disturbing another
/// view's zoom, pan, or work in progress for the same photo. Return the drawn
/// rectangle and the key we need, even when drawing an older texture.
fn fit_photo(app: &mut LightcraftApp, ui: &egui::Ui, id: PhotoId, area: Rect, slot: Slot) -> (Option<Rect>, Option<u64>) {
    // a render sized for this window
    let ppp = ui.ctx().pixels_per_point();
    let side = super::detail::texture_side(ui.ctx()).clamp(64, 4096);
    let (w, h) = (((area.width() * ppp) as usize).clamp(64, side), ((area.height() * ppp) as usize).clamp(64, side));
    let job = app.session.loupe_job(id, w, h, true).map(|j| app.renderer.job_for(slot, j));
    if job.as_ref().is_some_and(|j| j.needs_full_source()) {
        app.need_full_source(id);
    }
    let requested = job.as_ref().map(|j| j.key);
    if let Some(job) = job
        && app.renderer.textures.get(&slot).is_none_or(|t| t.key != job.key)
        && !app.renderer.is_pending(slot)
    {
        // tiles queue as the main window's Compare and Survey tiles do
        let priority = if matches!(slot, Slot::SecondTile(_)) { 60 } else { 95 };
        app.renderer.request(slot, job, priority);
    }
    app.renderer.thumb_asked(id);
    let mine = |s: Slot| app.renderer.textures.get(&s).filter(|t| t.photo == id);
    // Main can be explicitly zoomed while this automatic Fit view is open. Do not borrow
    // its nearest sampler: use the smooth thumbnail until this window's render is ready.
    let tex = mine(slot).or_else(|| app.renderer.main_for_fit(id, [area.width() * ppp, area.height() * ppp])).or_else(|| app.renderer.thumb(id));
    let drawn = tex.map(|t| {
        // (the frame's size: a GPU-resident render's `tex` is only a placeholder)
        let [tw, th] = t.size.map(|n| n.max(1));
        let s = (area.width() / tw as f32).min(area.height() / th as f32);
        let r = Rect::from_center_size(area.center(), vec2(tw as f32 * s, th as f32 * s));
        ui.painter().image(t.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        r
    });
    (drawn, requested)
}

#[test]
fn a_second_window_in_another_viewport_cannot_queue_a_click_in_the_main_window() {
    let photos = crate::tests_fixtures::SyntheticLibrary::new("second-native-click");
    let mut app = photos.app();
    let photo = app.session.active().unwrap();
    app.ui.second_window = true;
    app.ui.second_view = SecondView::Grid;
    let ctx = egui::Context::default();
    app.install_framework(&ctx);
    let child = egui::ViewportId::from_hash_of("second");
    let mut input = crate::headless::HeadlessView::raw_input(vec2(800.0, 600.0), 1.0, 0.0, Vec::new());
    input.viewport_id = child;
    input.viewports.entry(child).or_default().parent = Some(egui::ViewportId::ROOT);
    ctx.run_ui(input, |ui| body(&mut app, ui)).drop_without_applying_deltas();
    (app.widgets, app.widget_hits) = crate::widgets::take_registries(&ctx);
    assert!(app.renderer.second_grid.contains(&photo));
    let click = json!({"id": format!("secondPhoto:{}", photo.0)});
    assert!(crate::control::gesture_events(&mut app, &ctx, "ui.clickWidget", &click).is_err());
    assert!(app.synthetic.is_empty());
}
