//! The bottom bar: second window, view modes, sort, rating/flags pill, copy/paste settings, zoom and view toggles.

use craft::theme::TypeRole;
use craft::ui::buttons::Button;
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _, Trigger};
use craft::ui::controls::disclosure::DisclosureGlyph;
use craft::ui::display::Divider;
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::value_drag::Slider;
use egui::{Rect, Sense, pos2, vec2};
use lightcraft_catalog::Flag;
use lightcraft_develop::DevelopSettings;
use lightcraft_pipeline::geometry::Frame;
use serde_json::json;

use crate::LightcraftApp;
use crate::icons::{Icon, paint};
use crate::state::{ClickZoom, RightPanel, ViewMode, Zoom};
use crate::theme::Tokens;
use crate::widgets::{HitArea, icon_button};

const VIEW_MODES: &[(&str, Icon, ViewMode, &str)] = &[
    ("photoGrid", Icon::GridPhoto, ViewMode::PhotoGrid, "Photo Grid (G)"),
    ("squareGrid", Icon::GridSquare, ViewMode::SquareGrid, "Square Grid (G toggles)"),
    ("detail", Icon::Single, ViewMode::Detail, "Detail (D)"),
    ("compare", Icon::Compare, ViewMode::Compare, "Compare (Shift+C)"),
    ("survey", Icon::Survey, ViewMode::Survey, "Survey (N)"),
    ("people", Icon::People, ViewMode::People, "People"),
    ("map", Icon::MapPin, ViewMode::Map, "Map (Ctrl+Alt+3)"),
];

/// The bottom bar's zoom dropdown, up to the detail view's 1600 % ceiling (`state::MAX_ZOOM`).
const ZOOM_MENU: &[(&str, Zoom)] = &[
    ("Fit", Zoom::Fit),
    ("Fill", Zoom::Fill),
    ("50%", Zoom::Percent(50.0)),
    ("100%", Zoom::Percent(100.0)),
    ("200%", Zoom::Percent(200.0)),
    ("400%", Zoom::Percent(400.0)),
    ("800%", Zoom::Percent(800.0)),
    ("1600%", Zoom::Percent(1600.0)),
];

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    egui::Panel::bottom("bottom_bar")
        .exact_size(t.bottom_bar_h)
        .frame(egui::Frame::NONE.fill(t.chrome).inner_margin(egui::Margin::symmetric(craft::theme::Space::S12.px() as i8, 0)))
        .show(ui, |ui| {
            crate::widgets::announce_region(ui, egui::accesskit::Role::Toolbar, crate::i18n::tr("Bottom bar"));
            let full = ui.max_rect();
            let compact_zoom = full.width() < 360.0;
            let right_start = right_side(app, ui, full, compact_zoom);
            let left_rect = Rect::from_min_max(full.min, pos2((right_start - 12.0).max(full.left()), full.bottom()));
            let mut left_ui = ui.new_child(egui::UiBuilder::new().max_rect(left_rect));
            let left_end = left_ui
                .horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = gap.tight;
                    second_window_button(app, ui);
                    // Keep the rating/flag pill and its gap beside the full view/sort row;
                    // otherwise the compact View menu preserves those culling controls.
                    // (in the loupe the face boxes switch and its rule need their room beside the view buttons)
                    let wide = ui.available_width() >= 291.0 + 12.0 + PILL_W + if app.ui.view == ViewMode::Detail { 90.0 } else { 0.0 };
                    if wide {
                        for &(id, icon, mode, tip) in VIEW_MODES {
                            if icon_button(ui, id, icon, vec2(32.0, 32.0), app.ui.view == mode, true, tip).clicked() {
                                let _ = app.run(&format!("view.{id}"), json!({}));
                            }
                        }
                        ui.add_space(gap.item);
                        // a rule of its own size: one that fills its row would take part in sizing the row
                        let (rule, _) = ui.allocate_exact_size(vec2(1.0, 22.0), egui::Sense::hover());
                        Divider::vertical().id_salt("view-sort-rule").show_at(ui, rule);
                        ui.add_space(gap.item);
                        let sort = icon_button(ui, "sort", Icon::Sort, vec2(30.0, 30.0), false, true, "Sort");
                        let sort_enabled = ui.is_enabled();
                        sort_menu(app, ui, &sort.response, sort_enabled);
                    } else {
                        let current_icon = VIEW_MODES.iter().find(|(_, _, mode, _)| *mode == app.ui.view).map_or(Icon::More, |(_, icon, _, _)| *icon);
                        let more = icon_button(ui, "viewOptions", current_icon, vec2(40.0, 32.0), true, true, "View");
                        paint(
                            ui.painter(),
                            Rect::from_center_size(more.rect.right_bottom() - vec2(5.0, 5.0), vec2(7.0, 7.0)),
                            Icon::ChevronDown,
                            t.text,
                        );
                        let sort_enabled = ui.is_enabled();
                        view_menu(app, ui, &more.response, compact_zoom, sort_enabled);
                    }
                    if app.ui.view == ViewMode::Detail {
                        // the face boxes' switch, with the line about who is in the photo drawn to its right
                        if wide {
                            ui.add_space(10.0);
                            let (sep, _) = ui.allocate_exact_size(vec2(1.0, 22.0), Sense::hover());
                            ui.painter().rect_filled(sep, 0.0, t.button_border);
                            ui.add_space(10.0);
                        }
                        if icon_button(ui, "faceBoxes", Icon::FaceBox, vec2(30.0, 30.0), app.ui.face_boxes, true, "Face boxes").clicked() {
                            let _ = app.run("view.faceBoxes", json!({}));
                        }
                    }
                })
                .response
                .rect
                .right();
            let from = left_end + 12.0;
            // the centre group keeps its place whatever the line says; the line gets what is left before it (after the
            // photo count, when that is drawn). The line is made first, so that Tab reaches it after the face-boxes
            // button and before the rating pill, as they stand on screen.
            let plan = centre_plan(ui, full, from, right_start - 12.0, app.session.clipboard.is_some(), app.session.catalog.len());
            if app.ui.view == ViewMode::Detail {
                let line_from = count_place(app, ui, from, plan.start()).map_or(left_end + 6.0, |(_, _, size)| from + size.x + 12.0);
                face_summary(app, ui, full, line_from, plan.start());
            } else {
                app.ui.face_summary.clear();
            }
            let pill = centre(app, ui, full, &plan);
            active_position(app, ui, full, from, pill.map_or(right_start, |pill| pill.left()) - 12.0);
        });
}

fn second_window_button(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let label = crate::i18n::tr("Second Window");
    let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
    let tooltip = crate::shortcuts::shortcut_of(&app.ui.settings.keymap, "view.secondWindow")
        .map(|sc| format!("{label} ({})", crate::menubar::shortcut_text(sc, mac)))
        .unwrap_or_else(|| label.to_string());
    if icon_button(ui, "secondWindow", Icon::SecondWindow, vec2(32.0, 32.0), app.ui.second_window, true, &tooltip).clicked() {
        let _ = app.run("view.secondWindow", json!({}));
    }
}

/// Five 19-point stars, three 22-point flags, seven 3-point gaps, a 6-point group gap
/// and 10-point padding at both ends.
const PILL_W: f32 = 208.0;

/// Where the rating/flag pill and copy/paste settings go, worked out before anything is drawn.
struct CentrePlan {
    /// The copy button's text.
    label: &'static str,
    copy_width: f32,
    /// The side groups' edges the centre group sits between.
    to: f32,
    /// The pill's left edge and whether the copy buttons fit too; `None` when not even the pill fits.
    placed: Option<(f32, bool)>,
}

impl CentrePlan {
    /// The centre group's left edge, with its gap (`to` when nothing is drawn).
    fn start(&self) -> f32 {
        self.placed.map_or(self.to, |(left, _)| left - 12.0)
    }
}

/// Work out the centre group's place between `from` and `to` (the side groups), for a library of `total` photos.
fn centre_plan(ui: &egui::Ui, full: Rect, from: f32, to: f32, has_clip: bool, total: usize) -> CentrePlan {
    let t = Tokens::get(ui.ctx());
    let label = crate::i18n::tr(if has_clip { "Paste Edit Settings" } else { "Copy Edit Settings" });
    let copy_width = (ui.painter().layout_no_wrap(label.to_string(), Tokens::role(ui, TypeRole::Body), t.text_label).size().x + 24.0).max(136.0);
    let centre_width = PILL_W + 10.0 + copy_width + 4.0 + 30.0;
    let room = to - from;
    if room < PILL_W {
        return CentrePlan { label, copy_width, to, placed: None };
    }
    let with_copy = room >= centre_width;
    let w = if with_copy { centre_width } else { PILL_W };
    // Room the controls don't need goes to the photo count before them ([`active_position`]). It is sized for the whole
    // library: rating and flagging can change the view's total, and must not move the buttons under the pointer.
    let count = count_size(ui, total).x + 12.0;
    let from = if room - w >= count { from + count } else { from };
    // where it sits with room to spare (slightly left of centre), kept between the side groups
    // (not `clamp`, which panics should rounding put `from` past `to - w`)
    let left = (full.center().x - 60.0 - PILL_W / 2.0).max(from).min(to - w);
    CentrePlan { label, copy_width, to, placed: Some((left, with_copy)) }
}

/// The rating/flag pill and copy/paste settings where `plan` puts them, between the side groups: the
/// copy buttons go first when there is no room (they are in the Edit menu too), then the pill.
/// Returns where the pill is.
fn centre(app: &mut LightcraftApp, ui: &mut egui::Ui, full: Rect, plan: &CentrePlan) -> Option<Rect> {
    let t = Tokens::get(ui.ctx());
    let CentrePlan { label, copy_width, placed, .. } = *plan;
    let (left, with_copy) = placed?;
    let active = app.session.active().and_then(|id| app.session.catalog.photo(id).cloned());
    let pill = Rect::from_min_size(pos2(left, full.center().y - 15.0), vec2(PILL_W, 30.0));
    ui.painter().rect_filled(pill, 15.0, t.canvas);
    let mut pill_ui =
        ui.new_child(egui::UiBuilder::new().max_rect(pill.shrink2(vec2(10.0, 4.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
    // Pill geometry: the 3 and 6 point gaps are counted into PILL_W.
    pill_ui.spacing_mut().item_spacing.x = 3.0;
    let rating = active.as_ref().map(|p| p.rating).unwrap_or(0);
    if let Some(r) = crate::rating::Rating::new("bottom", rating).show(&mut pill_ui) {
        let mut params = json!({"rating": r});
        crate::panels::compare::target_active(app, &mut params);
        let _ = app.run("photo.rate", params);
    }
    pill_ui.add_space(6.0);
    let flag = active.as_ref().map(|p| p.flag).unwrap_or_default();
    for (id, icon, f) in [("unflag", Icon::Circle, Flag::None), ("pick", Icon::FlagPick, Flag::Pick), ("reject", Icon::FlagReject, Flag::Reject)] {
        let generation = app.session.library_generation();
        let active = app.session.active();
        let selection = app.session.selected();
        let culling = crate::panels::compare::culling(app);
        let owner = egui::Id::unique(("lc-bottom-flag", id, generation, active, &selection, culling));
        // Keep the original allocation slot; the flag's sensing belongs to the framework button.
        let (_, rect) = pill_ui.allocate_space(vec2(22.0, 22.0));
        let real = !pill_ui.is_sizing_pass() && !craft::ui::runtime::measure::active(pill_ui.ctx());
        let enabled = pill_ui.is_enabled();
        let hovered = pill_ui.ctx().read_response(owner).is_some_and(|response| response.hovered());
        // lit while the photo carries the flag; the unflag circle never lights
        let on = flag == f && f != Flag::None;
        let glyph = FlagGlyph {
            // the Pick button shows the flag the photo carries: filled while it is a pick
            icon: if on && f == Flag::Pick { Icon::FlagPickFilled } else { icon },
            ink: if on {
                if f == Flag::Reject { t.reject } else { t.pick }
            } else if hovered {
                t.text
            } else {
                t.icon
            },
        };
        let label = crate::i18n::tr(match f {
            Flag::None => "Unflagged",
            Flag::Pick => "Pick",
            Flag::Reject => "Reject",
        });
        // A measuring press must never arm a later real release: disable before framework sensing.
        let shown = craft::ui::buttons::IconButton::new(craft::ui::primitives::IconSpec::glyph(&glyph))
            .id(owner)
            .label(label)
            // (the unflag circle never lights: it stands for no flag, not a flag the photo carries)
            .selected(on)
            .enabled(real && enabled)
            .show_at(&mut pill_ui, rect);
        if real {
            crate::widgets::register_response(format!("flag:{id}"), shown.response.rect, &shown.response);
        }
        if real
            && enabled
            && pill_ui.is_visible()
            && pill_ui.clip_rect().intersects(shown.response.rect)
            && shown.clicked()
            && app.session.library_generation() == generation
            && app.session.active() == active
            && app.session.selected() == selection
            && crate::panels::compare::culling(app) == culling
        {
            let mut params = json!({"flag": match f { Flag::Pick => "pick", Flag::Reject => "reject", Flag::None => "none" }});
            crate::panels::compare::target_active(app, &mut params);
            let _ = app.run("photo.flag", params);
        }
    }
    // copy / paste settings
    if !with_copy {
        return Some(pill);
    }
    let copy_r = Rect::from_min_size(pos2(pill.right() + 10.0, pill.top()), vec2(copy_width, 30.0));
    let gear_r = Rect::from_min_size(pos2(copy_r.right() + 4.0, pill.top()), vec2(30.0, 30.0));
    settings_transfer_sdk(app, ui, &t, copy_r, gear_r, label, active.is_some());
    Some(pill)
}

/// The room [`active_position`] takes for up to `total` photos: enough for any digits (one can be wider than another),
/// so stepping through the photos moves nothing.
fn count_size(ui: &egui::Ui, total: usize) -> egui::Vec2 {
    let digits = total.to_string().len();
    let font = Tokens::role(ui, TypeRole::Label);
    let size = |digit: u8| {
        let widest = char::from(digit).to_string().repeat(digits);
        ui.painter().layout_no_wrap(format!("{widest} / {widest}"), font.clone(), egui::Color32::WHITE).size()
    };
    (b'0'..=b'9').map(size).fold(egui::Vec2::ZERO, egui::Vec2::max)
}

/// What [`active_position`] shows between `from` and `to`: the active photo's place, the view's total and the room the
/// text takes; `None` when there is no active photo in the view or no room for it.
fn count_place(app: &mut LightcraftApp, ui: &egui::Ui, from: f32, to: f32) -> Option<(usize, usize, egui::Vec2)> {
    let (generation, ids) = app.session.visible_shared();
    let at = app.session.active().and_then(|id| app.session.visible_position(generation, &ids, id))?;
    let total = ids.len();
    let size = count_size(ui, total);
    // (half a point for the rounding of the room `centre` left)
    (to - from + 0.5 >= size.x).then_some((at, total, size))
}

/// "612 / 1807": which photo of the grid and filmstrip the active one is, in the order the Sort button beside it sets.
/// Shown only where there is room between `from` and `to`.
fn active_position(app: &mut LightcraftApp, ui: &mut egui::Ui, full: Rect, from: f32, to: f32) {
    let Some((at, total, size)) = count_place(app, ui, from, to) else { return };
    let (font, ink) = (Tokens::role(ui, TypeRole::Label), Tokens::get(ui.ctx()).text_label);
    let text = format!("{} / {total}", at + 1);
    let rect = Rect::from_min_size(pos2(from, full.center().y - size.y / 2.0), size);
    ui.painter().text(rect.left_center(), egui::Align2::LEFT_CENTER, &text, font, ink);
    if measuring(ui) {
        return;
    }
    let tip = crate::i18n::tr("Position of the active photo in the grid and filmstrip");
    let target = crate::panels::detail::host::Target::new(format!("{text}: {tip}")).hover_only().tooltip_in_name(tip);
    let shown = crate::panels::detail::host::target(ui, "active-position", rect, target);
    // the arrow keys change the photo wherever the focus is, and nothing else says so
    crate::widgets::announce_live(&shown.response);
    crate::widgets::register(ui, "activePosition", rect);
}

// A held transfer belongs to its library, active source, ordered selection, view context,
// clipboard contents and chosen groups. Hash the existing values, not a fabricated UI epoch.
fn settings_transfer_owner(app: &LightcraftApp) -> egui::Id {
    egui::Id::unique((
        "lc-bottom-settings-transfer",
        app.session.library_generation(),
        app.session.active(),
        app.session.selected(),
        crate::panels::compare::culling(app),
        &app.session.clipboard,
        &app.session.copy_groups,
    ))
}

fn settings_transfer_sdk(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, copy_r: Rect, gear_r: Rect, label: &str, can_copy: bool) {
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    let enabled = ui.is_enabled();
    let has_clip = app.session.clipboard.is_some();
    let mut context = settings_transfer_owner(app);
    // Disable before sensing: a measuring/sizing press must not arm an ordinary release.
    let primary = craft::ui::buttons::Button::new(label.to_owned())
        .id(context.with("primary"))
        .variant(craft::theme::Variant::GHOST)
        .enabled(real && enabled && can_copy)
        .show_at(ui, copy_r);
    crate::widgets::register_response("button:copySettings", primary.response.rect, &primary.response);
    if real
        && enabled
        && can_copy
        && ui.is_visible()
        && ui.clip_rect().intersects(primary.response.rect)
        && primary.clicked()
        && settings_transfer_owner(app) == context
    {
        // Paste remains selection-wide in Compare. Do not use Pick's target_active adapter.
        // Paste feedback is shared by every entry point; a pending or refused paste is not success.
        let result = if has_clip { app.run("develop.paste", json!({})) } else { app.run("develop.copy", json!({})) };
        if !has_clip && result.is_ok() {
            app.toast(ui.ctx(), crate::i18n::tr("Edit settings copied"));
        }
        context = settings_transfer_owner(app);
    }
    let glyph = SettingsGearGlyph { ink: t.icon };
    let gear = craft::ui::buttons::IconButton::new(craft::ui::primitives::IconSpec::glyph(&glyph))
        .id(context.with("gear"))
        .label(crate::i18n::tr("Copy Settings…"))
        // Keep the native gear's policy: it does not itself require an active photo.
        .enabled(real && enabled)
        .show_at(ui, gear_r);
    crate::widgets::register_response("icon:copyGear", gear.response.rect, &gear.response);
    if real
        && enabled
        && ui.is_visible()
        && ui.clip_rect().intersects(gear.response.rect)
        && gear.clicked()
        && settings_transfer_owner(app) == context
    {
        let _ = app.run("dialog.copySettings", json!({}));
    }
}

/// The loupe's line saying who is in the photo, left-aligned in the free room `from..to` right of the face-boxes
/// button. It takes no room from anything else, is shortened with an ellipsis to fit (the tooltip then has it whole) and
/// goes before anything would overlap. It is a toggle for the face boxes, as the button is.
fn face_summary(app: &mut LightcraftApp, ui: &mut egui::Ui, full: Rect, from: f32, to: f32) {
    // the Photoshop-style crop tool draws the whole photo straight, whatever its angle (see `detail`'s `crop_display`)
    let straight = app.ui.right == RightPanel::Crop && (!app.ui.settings.crop_lightroom() || app.ui.tool == "guidedUpright");
    let who = app.session.active().and_then(|id| app.session.catalog.photo(id)).map(|p| {
        // only what places the face boxes: they ignore the lens and perspective corrections, which cost more to work out
        let placed = DevelopSettings { orientation: p.develop.orientation, crop: p.develop.crop, ..Default::default() };
        let shown = Frame::new(p.width.max(1) as usize, p.height.max(1) as usize, &placed, !straight);
        crate::panels::face_summary::who(&p.meta.regions, &shown)
    });
    let text = who.as_ref().and_then(crate::panels::face_summary::text).unwrap_or_default();
    app.ui.face_summary.clone_from(&text);
    let room = to - from;
    if text.is_empty() || room < 24.0 {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let mut job = egui::text::LayoutJob::simple(text.clone(), t.font(13.0), t.text_label, room);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let galley = ui.painter().layout_job(job);
    let rect = Rect::from_min_size(pos2(from, full.center().y - 15.0), vec2(galley.size().x, 30.0));
    let resp = HitArea::new(text.clone(), egui::Id::unique("face-summary")).widget("faceSummary").selected(app.ui.face_boxes).show_at(ui, rect);
    let colour = if resp.hovered() { t.text } else { t.text_label };
    let resp = if galley.elided { resp.on_hover_text(text) } else { resp };
    ui.painter().galley_with_override_text_color(pos2(rect.left(), rect.center().y - galley.size().y / 2.0), galley, colour);
    // the text fills the rectangle the focus ring is drawn in: the ring goes over it
    resp.face_under_ring();
    if resp.clicked() {
        let _ = app.run("view.faceBoxes", json!({}));
    }
}

// Only the app's existing glyph ink/geometry is local; the SDK owns all interaction.
#[derive(craft::ui::contract::MemoProps)]
struct SettingsGearGlyph {
    ink: egui::Color32,
}
impl craft::ui::primitives::Glyph for SettingsGearGlyph {
    fn paint(&self, painter: &egui::Painter, _: &craft::ui::style::UiTokens, rect: Rect, _: egui::Color32, _: bool) {
        paint(painter, Rect::from_center_size(rect.center(), vec2(16.0, 16.0)), Icon::Gear, self.ink);
    }
}

// Preserve LightCraft's flag drawings (outlined, or filled for a pick) inside the public SDK
// IconButton. This glyph has no sensing, event handling, component state or command binding.
#[derive(craft::ui::contract::MemoProps)]
struct FlagGlyph {
    icon: Icon,
    ink: egui::Color32,
}
impl craft::ui::primitives::Glyph for FlagGlyph {
    fn paint(&self, painter: &egui::Painter, _: &craft::ui::style::UiTokens, rect: Rect, _: egui::Color32, _: bool) {
        paint(painter, Rect::from_center_size(rect.center(), vec2(16.0, 16.0)), self.icon, self.ink);
    }
}

/// The right-hand group (zoom, view toggles or thumbnail size); returns its left edge.
fn right_side(app: &mut LightcraftApp, ui: &mut egui::Ui, full: Rect, compact_zoom: bool) -> f32 {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_max(pos2((full.right() - 360.0).max(full.left()), full.top()), full.right_bottom()))
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    child.spacing_mut().item_spacing.x = gap.inline;
    if matches!(app.ui.view, ViewMode::Compare | ViewMode::Survey)
        && icon_button(
            &mut child,
            "autoAdvance",
            Icon::ChevronRight,
            vec2(30.0, 30.0),
            app.ui.auto_advance,
            true,
            "Auto Advance after rating or flagging",
        )
        .clicked()
    {
        let _ = app.run("view.autoAdvance", json!({}));
    }
    if app.ui.view == ViewMode::Survey {
        // no zoom or thumbnail size in Survey
    } else if app.ui.view == ViewMode::Map {
        // the map has its own zoom; the grid's thumbnail size means nothing here, the filmstrip
        // under the map (to drag photos onto it) does
        if icon_button(&mut child, "filmstrip", Icon::Filmstrip, vec2(30.0, 30.0), app.ui.filmstrip, true, "Filmstrip (/)").clicked() {
            let _ = app.run("view.filmstrip", json!({}));
        }
    } else if matches!(app.ui.view, ViewMode::Detail | ViewMode::Compare) {
        if icon_button(&mut child, "beforeAfter", Icon::BeforeAfter, vec2(30.0, 30.0), app.ui.before_after.is_layout(), true, "Before/After (Y)")
            .clicked()
        {
            let _ = app.run("view.beforeAfter", json!({}));
        }
        if icon_button(&mut child, "filmstrip", Icon::Filmstrip, vec2(30.0, 30.0), app.ui.filmstrip, true, "Filmstrip (/)").clicked() {
            let _ = app.run("view.filmstrip", json!({}));
        }
        child.add_space(gap.item);
        let zoom_label = match app.ui.zoom {
            Zoom::Fit => "Fit".to_string(),
            Zoom::Fill => "Fill".to_string(),
            Zoom::Percent(p) => format!("{p:.0}%"),
        };
        let zr = dropdown_face(&mut child, "zoom", crate::i18n::tr(&zoom_label));
        let mut zoom_pick = None;
        if !measuring(&child) {
            Menu::new(crate::i18n::tr("Zoom")).id_salt("zoom-menu").values().opened_by(&zr, Trigger::Click).show(&mut child, |ui, _| {
                for &(label, z) in ZOOM_MENU {
                    if value_row(ui, ("zoom", label), crate::i18n::tr(label), app.ui.zoom == z) {
                        zoom_pick = Some(z);
                    }
                }
            });
        }
        if let Some(z) = zoom_pick {
            let _ = app.run("view.navigate", json!({"zoom": z, "pan": [0.5, 0.5]}));
        }
        if !compact_zoom {
            child.add_space(gap.inline);
            let cz = dropdown_face(&mut child, "clickZoom", &click_zoom_label(app.ui.click_zoom_mode()));
            let mut params = None;
            Menu::new(crate::i18n::tr("Click zoom")).id_salt("click-zoom-menu").values().opened_by(&cz, Trigger::Click).show(&mut child, |ui, _| {
                params = click_zoom_rows(app.ui.click_zoom_mode(), ui);
            });
            if let Some(params) = params {
                let _ = app.run("view.clickZoom", params);
            }
        }
    } else {
        // thumbnail size slider
        let (min, max) = (crate::state::THUMB_SIZE_MIN, crate::state::THUMB_SIZE_MAX);
        let (rect, _) = child.allocate_exact_size(vec2(110.0, 20.0), egui::Sense::hover());
        let mut size = f64::from(app.ui.thumb_size);
        // The framework slider is the screen readers' slider with its value and range, which Increment /
        // Decrement and the arrow keys move one step.
        let shown = Slider::new(Bind::bound(&mut size), f64::from(min)..=f64::from(max))
            .id_salt("thumb-size")
            .label(crate::i18n::tr("Thumbnail size"))
            // a key or a screen reader's nudge moves one step from the current size, not to a grid anchored at the minimum
            .key_policy(craft::ui::runtime::keys::ScalarKeyPolicy::new(f64::from(crate::state::THUMB_SIZE_STEP)))
            .wheel_step(f64::from(crate::state::THUMB_SIZE_STEP))
            .show_at(&mut child, rect);
        if !measuring(&child) {
            crate::widgets::register_response("slider:thumbSize", rect, &shown.response);
            if child.is_enabled() && size as f32 != app.ui.thumb_size {
                app.ui.thumb_size = (size as f32).clamp(min, max);
            }
        }
    }
    if child.min_rect().width() > 0.0 { child.min_rect().left() } else { full.right() }
}

/// Whether this pass draws nothing the user can reach: a sizing or measuring run publishes no
/// automation names and runs no command.
fn measuring(ui: &egui::Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

/// A dropdown face: the framework push button showing `text` and the menu chevron, published as
/// `dropdown:<id>`. The caller hangs a framework menu from the returned response.
fn dropdown_face(ui: &mut egui::Ui, id: &str, text: &str) -> egui::Response {
    let mut button = Button::new(text.to_owned())
        .id_salt(("bottom-dropdown", id))
        .variant(craft::theme::Variant::GHOST)
        // small, so the zoom group is as narrow as main's and the centre keeps its Copy Edit Settings beside Presets
        .size(craft::theme::ControlSize::Sm)
        .trailing_icon(DisclosureGlyph::dropdown());
    // The face takes the room it measures and is shown there. Shown in the flow, a framework body that measures the
    // shell's window first does not find it in what it kept, and asks for another pass every frame.
    // (measured as a measuring run: a measure in a real run is checked against the body's kept transcript, which holds
    // no face of ours)
    let ctx = ui.ctx().clone();
    let size = craft::ui::runtime::measure::run(&ctx, || button.measure_in(ui, craft::behavior::Proposal::Ideal));
    let (_, room) = ui.allocate_space(size);
    let shown = button.show_at(ui, room);
    if !measuring(ui) {
        crate::widgets::register_response(format!("dropdown:{id}"), shown.response.rect, &shown.response);
    }
    shown.response
}

/// One row of a value menu: radio-marked while `checked`, the lead when the menu opens. True when the row ran.
fn value_row(ui: &mut egui::Ui, salt: impl egui::AsIdSalt, caption: &str, checked: bool) -> bool {
    let row = MenuItem::new(caption.replace('&', "&&")).id_salt(salt).entry_checked(checked);
    let row = if checked { row.default_stop() } else { row };
    let out = row.show(ui);
    !measuring(ui) && out.ran
}

fn click_zoom_label(mode: ClickZoom) -> String {
    match mode {
        ClickZoom::Fixed(pct) => crate::i18n::tr_format!("Click {}:1", pct / 100),
        ClickZoom::LastUsed => crate::i18n::tr("Click Last Used").to_owned(),
    }
}

/// The click-zoom ratios as value rows; the command that sets the one that ran.
fn click_zoom_rows(current: ClickZoom, ui: &mut egui::Ui) -> Option<serde_json::Value> {
    let mut ran = None;
    for pct in crate::state::CLICK_ZOOMS {
        if value_row(ui, ("click-zoom", pct), &format!("{}:1", pct / 100), current == ClickZoom::Fixed(pct)) {
            ran = Some(json!({"ratio": pct / 100}));
        }
    }
    if value_row(ui, ("click-zoom", "lastUsed"), crate::i18n::tr("Last Used"), current == ClickZoom::LastUsed) {
        ran = Some(json!({"ratio": "lastUsed"}));
    }
    ran
}

/// One checked sort option in the Sort menu. The framework owns its focus and hit target.
fn sort_choice(ui: &mut egui::Ui, id: &str, label: &str, checked: bool, enabled: bool) -> bool {
    let measuring = measuring(ui);
    let row = MenuItem::new(crate::i18n::tr(label).replace('&', "&&")).id_salt(id).entry_checked(checked).enabled(enabled && !measuring).show(ui);
    if measuring {
        return false;
    }
    crate::widgets::register_response(id, row.response.rect, &row.response);
    enabled && row.ran
}

/// The rows of the Sort menu: what to sort by, direction and date groups. The row that ran is
/// left in `pick` for the caller to dispatch once the menu is drawn.
fn sort_rows(app: &LightcraftApp, ui: &mut egui::Ui, enabled: bool, pick: &mut Option<(&'static str, serde_json::Value)>) {
    use lightcraft_catalog::GroupBy;
    use lightcraft_catalog::SortKey::*;
    let cur = app.session.view_sort();
    MenuItem::heading(crate::i18n::tr("Sort by")).show(ui);
    // Custom Order outside a regular album sorts by capture date (`SortKey::Custom`): that row shows as on
    let in_album = crate::panels::grid::custom_order_album(app).is_some();
    let shown_key = cur.key;
    // only Recently Deleted has deletion dates to sort by
    let by_deletion = (app.session.source == lightcraft_engine::LibrarySource::RecentlyDeleted).then_some(("Date Deleted", DeleteDate, "deleteDate"));
    for (label, key, k) in by_deletion.into_iter().chain([
        ("Capture Date", CaptureDate, "captureDate"),
        ("Import Date", ImportDate, "importDate"),
        ("Modified Date", EditDate, "editDate"),
        ("File Name", FileName, "fileName"),
        ("Rating", Rating, "rating"),
        ("Flag", Flag, "flag"),
        ("File Size", FileSize, "fileSize"),
        ("Random", Random, "random"),
    ]) {
        if sort_choice(ui, &format!("sort:key:{k}"), label, shown_key == key, enabled) {
            *pick = Some(("library.sort", json!({"key": k})));
        }
    }
    // Custom Order: the order set by hand in a regular album (drag photos in the grid)
    if sort_choice(ui, "sort:key:custom", "Custom Order", shown_key == Custom, enabled && in_album) {
        *pick = Some(("library.sort", json!({"key": "custom"})));
    }
    if cur.key == Random {
        let row = MenuItem::new(crate::i18n::tr("Reshuffle")).id_salt("sort-reshuffle").enabled(enabled).show(ui);
        if !measuring(ui) && enabled && row.ran {
            *pick = Some(("library.shuffle", json!({})));
        }
    }
    // a view that holds its photos shows what matches now when asked to
    if app.session.hold_view {
        let row = MenuItem::new(crate::i18n::tr("Refresh View")).id_salt("sort-refresh-view").enabled(enabled).show(ui);
        if !measuring(ui) {
            crate::widgets::register_response("button:refreshView", row.response.rect, &row.response);
            if enabled && row.ran {
                *pick = Some(("library.refresh", json!({})));
            }
        }
    }
    Divider::horizontal().show(ui);
    // a shuffle has no direction worth choosing
    if sort_choice(ui, "sort:ascending", "Ascending", cur.key != Random && cur.ascending, enabled && cur.key != Random) {
        *pick = Some(("library.sort", json!({"ascending": true})));
    }
    if sort_choice(ui, "sort:descending", "Descending", cur.key != Random && !cur.ascending, enabled && cur.key != Random) {
        *pick = Some(("library.sort", json!({"ascending": false})));
    }
    Divider::horizontal().show(ui);
    MenuItem::heading(crate::i18n::tr("Group by date")).show(ui);
    for (label, g, k) in [
        ("Automatic", GroupBy::Auto, "auto"),
        ("Day", GroupBy::Day, "day"),
        ("Month", GroupBy::Month, "month"),
        ("Year", GroupBy::Year, "year"),
        ("None", GroupBy::None, "none"),
    ] {
        if sort_choice(ui, &format!("sort:group:{k}"), label, cur.group == g, enabled) {
            *pick = Some(("library.sort", json!({"group": k})));
        }
    }
}

/// The Sort menu hanging from the Sort button `opener`.
fn sort_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, opener: &egui::Response, enabled: bool) {
    // A measuring or sizing run shows no layer: its rows would claim the menu's ids a second time in the pass.
    if measuring(ui) {
        return;
    }
    let mut pick = None;
    Menu::new(crate::i18n::tr("Sort")).id_salt("sort-menu").opened_by(opener, Trigger::Click).show(ui, |ui, _| {
        sort_rows(app, ui, enabled, &mut pick);
    });
    if let Some((command, params)) = pick {
        let _ = app.run(command, params);
    }
}

/// The compact bar's View menu hanging from the view button `opener`: the view modes, then Sort and
/// (when it is not on the bar) Click zoom as submenus.
fn view_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, opener: &egui::Response, compact_zoom: bool, enabled: bool) {
    if measuring(ui) {
        return;
    }
    let mut pick: Option<(&'static str, serde_json::Value)> = None;
    let mut view = None;
    Menu::new(crate::i18n::tr("View")).id_salt("view-options-menu").opened_by(opener, Trigger::Click).show(ui, |ui, _| {
        for &(id, _, mode, label) in VIEW_MODES {
            let row = MenuItem::new(crate::i18n::tr(label).replace('&', "&&")).id_salt(("view-mode", id)).check(app.ui.view == mode).enabled(enabled);
            let out = row.show(ui);
            if !measuring(ui) && enabled && out.ran {
                view = Some(id);
            }
        }
        Divider::horizontal().show(ui);
        Menu::submenu_row_enabled(ui, crate::i18n::tr("Sort"), enabled, |ui, _| sort_rows(app, ui, enabled, &mut pick));
        if compact_zoom && matches!(app.ui.view, ViewMode::Detail | ViewMode::Compare) {
            let label = click_zoom_label(app.ui.click_zoom_mode());
            Menu::submenu_row_enabled(ui, label, enabled, |ui, _| {
                if let Some(params) = click_zoom_rows(app.ui.click_zoom_mode(), ui) {
                    pick = Some(("view.clickZoom", params));
                }
            });
        }
    });
    if let Some(id) = view {
        let _ = app.run(&format!("view.{id}"), json!({}));
    }
    if let Some((command, params)) = pick {
        let _ = app.run(command, params);
    }
}

#[cfg(test)]
mod visual_regressions {
    use super::*;

    fn scaled_input(size: egui::Vec2, scale: f32) -> egui::RawInput {
        let mut input = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)), ..Default::default() };
        input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(scale);
        input
    }

    #[test]
    fn capture_bottom_bar_visual_fixtures() {
        let Some(directory) = std::env::var_os("CRAFT_UI_VISUAL_FIXTURES").map(std::path::PathBuf::from) else { return };
        std::fs::create_dir_all(&directory).unwrap();
        for width in [280.0, 400.0, 600.0, 1000.0] {
            for view in [
                ViewMode::PhotoGrid,
                ViewMode::SquareGrid,
                ViewMode::Detail,
                ViewMode::Compare,
                ViewMode::Survey,
                ViewMode::Reference,
                ViewMode::People,
            ] {
                for scale in [1.0, 1.5, 2.0] {
                    let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Default::default());
                    app.ui.view = view;
                    let mut ready = false;
                    let mut harness =
                        egui_kittest::Harness::builder().with_size(vec2(width, 100.0)).with_pixels_per_point(scale).wgpu().build_ui_state(
                            move |ui, app: &mut LightcraftApp| {
                                if !ready {
                                    crate::theme::install_fonts(ui.ctx());
                                    crate::theme::apply(ui.ctx());
                                    ready = true;
                                    return;
                                }
                                crate::widgets::take_registry(ui.ctx());
                                show(app, ui);
                            },
                            app,
                        );
                    harness.input_mut().max_texture_side = Some(8192);
                    harness.run_steps(4);
                    let stem = format!("lightcraft-bottom-{view:?}-{width}-{scale}x");
                    harness.render().unwrap().save(directory.join(format!("{stem}.png"))).unwrap();
                    let panel_id = harness.ctx.viewport_id().root_ui_id().with("bottom_bar");
                    let panel = egui::containers::panel::PanelState::load(&harness.ctx, panel_id).unwrap().outer_rect;
                    let controls: serde_json::Map<String, serde_json::Value> = crate::widgets::take_registry(&harness.ctx)
                        .into_iter()
                        .map(|(id, r)| (id, json!([r.left(), r.top(), r.width(), r.height()])))
                        .collect();
                    std::fs::write(
                        directory.join(format!("{stem}.json")),
                        serde_json::to_vec_pretty(&json!({
                            "screen": [width, 100.0], "scale": scale,
                            "regions": {"bottom-bar": [panel.left(), panel.top(), panel.width(), panel.height()]},
                            "controls": controls
                        }))
                        .unwrap(),
                    )
                    .unwrap();
                }
            }
        }
    }

    #[test]
    fn bottom_bar_controls_do_not_overlap_in_narrow_canvas() {
        // Grid widths 450–470 leave 270–290 points after the Second Window button,
        // where the full view/sort row used to run into the thumbnail slider.
        for width in [280.0, 400.0, 450.0, 460.0, 470.0, 471.0, 480.0, 600.0, 1000.0] {
            for view in [
                ViewMode::PhotoGrid,
                ViewMode::SquareGrid,
                ViewMode::Detail,
                ViewMode::Compare,
                ViewMode::Survey,
                ViewMode::Reference,
                ViewMode::People,
            ] {
                for scale in [1.0, 1.5, 2.0] {
                    let ctx = egui::Context::default();
                    crate::theme::install_fonts(&ctx);
                    crate::theme::apply(&ctx);
                    let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Default::default());
                    app.ui.view = view;
                    let mut output = ctx.run_ui(scaled_input(vec2(width, 100.0), scale), |ui| show(&mut app, ui));
                    output.textures_delta.clear();
                    assert_eq!(ctx.content_rect().size(), vec2(width, 100.0));
                    assert_eq!(ctx.pixels_per_point(), scale);
                    let controls = crate::widgets::take_registry(&ctx);
                    assert!(!controls.is_empty());
                    assert!(controls.iter().any(|(id, _)| id == "icon:secondWindow"), "second window remains visible in {view:?} at {width}");
                    if matches!(view, ViewMode::PhotoGrid | ViewMode::SquareGrid) && (450.0..=470.0).contains(&width) {
                        assert!(controls.iter().any(|(id, _)| id == "icon:viewOptions"), "use the compact view menu at {width}");
                        assert!(!controls.iter().any(|(id, _)| id == "icon:sort"), "Sort belongs in the compact menu at {width}");
                    }
                    for (index, (id, rect)) in controls.iter().enumerate() {
                        assert!(rect.left() >= 0.0 && rect.right() <= width, "{view:?} at {width}: {id} outside viewport: {rect:?}");
                        for (other_id, other) in controls.iter().skip(index + 1) {
                            assert!(!rect.intersect(*other).is_positive(), "{view:?} at {width}: {id} overlaps {other_id}: {rect:?} / {other:?}");
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn rating_and_flags_remain_visible_when_the_view_row_crowds_them() {
        // These widths fit the pill beside the view row before Second Window was added.
        // Survey and Map have narrower controls on the right than the thumbnail views.
        for (view, width) in [
            (ViewMode::PhotoGrid, 660.0),
            (ViewMode::PhotoGrid, 680.0),
            (ViewMode::PhotoGrid, 691.0),
            (ViewMode::PhotoGrid, 692.0),
            (ViewMode::PhotoGrid, 700.0),
            (ViewMode::SquareGrid, 690.0),
            (ViewMode::People, 660.0),
            (ViewMode::Reference, 680.0),
            (ViewMode::Survey, 590.0),
            (ViewMode::Map, 590.0),
        ] {
            for scale in [1.0, 1.5, 2.0] {
                let ctx = egui::Context::default();
                crate::theme::install_fonts(&ctx);
                crate::theme::apply(&ctx);
                let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Default::default());
                app.ui.view = view;
                let mut output = ctx.run_ui(scaled_input(vec2(width, 100.0), scale), |ui| show(&mut app, ui));
                output.textures_delta.clear();
                let controls = crate::widgets::take_registry(&ctx);
                for id in ["star:bottom:1", "flag:unflag", "flag:pick", "flag:reject", "icon:secondWindow"] {
                    assert!(controls.iter().any(|(name, _)| name == id), "{view:?} at {width} ({scale}x): {id} remains visible");
                }
                for (index, (id, rect)) in controls.iter().enumerate() {
                    assert!(rect.left() >= 0.0 && rect.right() <= width, "{view:?} at {width}: {id} outside viewport: {rect:?}");
                    for (other_id, other) in controls.iter().skip(index + 1) {
                        assert!(!rect.intersect(*other).is_positive(), "{view:?} at {width}: {id} overlaps {other_id}: {rect:?} / {other:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn compact_view_menu_opens_and_changes_view_by_keyboard() {
        use egui_kittest::kittest::Queryable;

        for scale in [1.0, 1.5, 2.0] {
            let app = LightcraftApp::new(lightcraft_engine::Session::new(), Default::default());
            let mut ready = false;
            let mut harness = egui_kittest::Harness::builder().with_size(vec2(280.0, 640.0)).with_pixels_per_point(scale).build_ui_state(
                move |ui, app: &mut LightcraftApp| {
                    if !ready {
                        crate::theme::install_fonts(ui.ctx());
                        crate::theme::apply(ui.ctx());
                        // the framework menus need the runtime installed, as the app does at startup
                        app.install_framework(ui.ctx());
                        ready = true;
                        return;
                    }
                    crate::shortcuts::handle(app, ui.ctx());
                    crate::widgets::take_registry(ui.ctx());
                    show(app, ui);
                },
                app,
            );
            harness.run_steps(4);
            assert_eq!(harness.ctx.content_rect().size(), vec2(280.0, 640.0));
            assert_eq!(harness.ctx.pixels_per_point(), scale);
            let mut focused = false;
            for _ in 0..12 {
                harness.key_press(egui::Key::Tab);
                harness.run_steps(3);
                focused = harness.get_by_role_and_label(egui::accesskit::Role::Button, "View").is_focused();
                if focused {
                    break;
                }
            }
            assert!(focused, "Tab reaches the compact View control at {scale}x");
            harness.key_press(egui::Key::Space);
            harness.run_steps(3);
            let mut people_focused = false;
            // the menu's rows are one roving group: the arrow keys move through them
            for _ in 0..20 {
                harness.key_press(egui::Key::ArrowDown);
                harness.run_steps(3);
                people_focused = harness.get_by_label("People").is_focused();
                if people_focused {
                    break;
                }
            }
            assert!(people_focused, "ArrowDown reaches People at {scale}x");
            harness.key_press(egui::Key::Space);
            harness.run_steps(3);
            assert_eq!(harness.state().ui.view, ViewMode::People, "keyboard activation dispatches the view command");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Services;
    use crate::headless::HeadlessView;

    #[test]
    fn zoom_menu_reaches_the_zoom_ceiling() {
        let percents: Vec<f32> = ZOOM_MENU.iter().filter_map(|(_, z)| if let Zoom::Percent(p) = z { Some(*p) } else { None }).collect();
        assert!(percents.windows(2).all(|w| w[0] < w[1]), "the entries climb: {percents:?}");
        assert!(percents.iter().all(|&p| p <= crate::state::MAX_ZOOM), "no entry past the zoom ceiling: {percents:?}");
        assert_eq!(percents.last().copied(), Some(crate::state::MAX_ZOOM), "the dropdown tops out at the zoom ceiling");
        for (label, z) in ZOOM_MENU {
            if let Zoom::Percent(p) = z {
                assert_eq!(*label, format!("{p:.0}%"), "the entry's label matches the bar's zoom readout");
            }
        }
    }

    #[test]
    fn second_window_button_tracks_clicks_menu_shortcut_and_native_close() {
        use egui_kittest::kittest::{NodeT, Queryable};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let close = Arc::new(AtomicBool::new(false));
        let requested = close.clone();
        egui::Context::set_immediate_viewport_renderer(move |ctx, viewport| {
            let id = viewport.ids.this;
            let mut input = egui::RawInput { viewport_id: id, ..Default::default() };
            let info = input.viewports.entry(id).or_default();
            info.parent = Some(viewport.ids.parent);
            if requested.swap(false, Ordering::Relaxed) {
                info.events.push(egui::ViewportEvent::Close);
            }
            let mut callback = viewport.viewport_ui_cb;
            let mut output = ctx.run_ui(input, |ui| callback(ui));
            output.textures_delta.clear();
        });
        let app = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
        let mut ready = false;
        let mut h = egui_kittest::Harness::builder().with_size(vec2(1000.0, 640.0)).build_ui_state(
            move |ui, app: &mut LightcraftApp| {
                if !ready {
                    crate::theme::install_fonts(ui.ctx());
                    crate::theme::apply(ui.ctx());
                    // SDK buttons need the same input runtime that the desktop host installs.
                    app.install_framework(ui.ctx());
                    ui.ctx().set_embed_viewports(false);
                    ready = true;
                    return;
                }
                crate::shortcuts::handle(app, ui.ctx());
                show(app, ui);
                super::super::second::show(app, ui.ctx());
            },
            app,
        );
        h.run_steps(4);
        let assert_state = |h: &egui_kittest::Harness<'_, LightcraftApp>, open: bool| {
            assert_eq!(h.state().ui.second_window, open);
            assert_eq!(
                h.get_by_label("Second Window").accesskit_node().toggled(),
                Some(if open { egui::accesskit::Toggled::True } else { egui::accesskit::Toggled::False })
            );
        };
        assert_state(&h, false);
        let shortcut = crate::menubar::shortcut_text("Cmd+F11", h.ctx.os() == egui::os::OperatingSystem::Mac);
        assert_eq!(h.get_by_label("Second Window").accesskit_node().description().as_deref(), Some(shortcut.as_str()));
        h.get_by_label("Second Window").click();
        h.run_steps(3);
        assert_state(&h, true);
        h.get_by_label("Second Window").click();
        h.run_steps(3);
        assert_state(&h, false);
        crate::menubar::run_item(h.state_mut(), "view.secondWindow", json!({})).unwrap();
        h.run_steps(3);
        assert_state(&h, true);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::F11);
        h.run_steps(3);
        assert_state(&h, false);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::F11);
        h.run_steps(3);
        assert_state(&h, true);
        close.store(true, Ordering::Relaxed);
        h.run_steps(3);
        assert_state(&h, false);

        h.ctx.set_os(egui::os::OperatingSystem::Mac);
        h.run_steps(3);
        assert_eq!(h.get_by_label("Second Window").accesskit_node().description().as_deref(), Some("⌘F11"));
        crate::shortcuts::assign(&mut h.state_mut().ui.settings.keymap, "view.secondWindow", Some("Shift+F11")).unwrap();
        h.run_steps(3);
        let shortcut = crate::menubar::shortcut_text("Shift+F11", true);
        assert_eq!(h.get_by_label("Second Window").accesskit_node().description().as_deref(), Some(shortcut.as_str()));
    }

    /// The bar of `app` at `width`: its controls, and the texts it paints with their widths.
    fn shown(app: &mut LightcraftApp, width: f32) -> (Vec<(String, Rect)>, Vec<(String, f32)>) {
        let mut view = HeadlessView::new();
        for frame in 0..3 {
            crate::widgets::take_registry(&view.ctx);
            view.run(HeadlessView::raw_input(vec2(width, 100.0), 1.0, f64::from(frame) / 60.0, vec![]), |ui| show(app, ui));
        }
        let texts = view
            .shapes
            .iter()
            .filter_map(|s| if let egui::Shape::Text(t) = &s.shape { Some((t.galley.text().to_owned(), t.galley.size().x)) } else { None });
        let texts = texts.collect();
        (crate::widgets::take_registry(&view.ctx), texts)
    }

    #[test]
    fn the_bar_counts_the_active_photo_in_the_order_of_the_view() {
        for view in [ViewMode::PhotoGrid, ViewMode::Detail] {
            let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
            app.ui.view = view;
            let ids = app.session.visible().to_vec();
            let total = ids.len();
            let counted = |app: &mut LightcraftApp| shown(app, 1400.0).1.into_iter().map(|(text, _)| text).find(|text| text.contains(" / "));
            app.run("library.select", json!({"ids": [ids[2].0]})).unwrap();
            assert_eq!(counted(&mut app), Some(format!("3 / {total}")), "{view:?}");
            app.run("library.next", json!({})).unwrap();
            assert_eq!(counted(&mut app), Some(format!("4 / {total}")), "{view:?}: the next photo");
            // the same photo, counted from the other end
            let ascending = app.session.view_sort().ascending;
            app.run("library.sort", json!({"ascending": !ascending})).unwrap();
            let at = app.session.visible().iter().position(|id| *id == ids[3]).unwrap() + 1;
            assert_ne!(at, 4, "the order changed");
            assert_eq!(counted(&mut app), Some(format!("{at} / {total}")), "{view:?}: another order");
            assert_eq!(app.run("library.state", json!({})).unwrap()["activePosition"], at, "scripts read the same number");
            // what screen readers and the pointer find covers the text of every photo ("10 / 11" is wider than "11 / 11")
            let eleven: Vec<u64> = ids[..11].iter().map(|id| id.0).collect();
            app.run("library.select", json!({"ids": eleven})).unwrap();
            let album = app.run("album.create", json!({"name": "Eleven", "addSelected": true})).unwrap()["id"].clone();
            app.run("library.source", json!({"kind": "album", "id": album})).unwrap();
            for id in app.session.visible().to_vec() {
                app.session.selection = lightcraft_engine::Selection::single(id);
                let (controls, texts) = shown(&mut app, 1400.0);
                let (_, target) = controls.iter().find(|(id, _)| id == "activePosition").unwrap();
                let (text, width) = texts.iter().find(|(text, _)| text.contains(" / ")).unwrap();
                assert!(target.width() >= *width, "{view:?}: {text} is {width} wide in {target:?}");
            }
            app.session.selection = Default::default();
            assert_eq!(counted(&mut app), None, "{view:?}: no active photo");
        }
    }

    /// Going to the next photo moves no focus, so the count is what tells a screen reader of it.
    #[test]
    fn the_photo_count_is_announced_when_the_photo_changes() {
        let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
        let mut h = crate::headless::Headless::new(app, [1500.0, 900.0], 1.0);
        h.view.ctx.enable_accesskit();
        let mut count = |command: &str| {
            h.app.run(command, json!({})).unwrap();
            assert!(h.settle(std::time::Duration::from_secs(20)));
            let at = h.app.run("library.state", json!({})).unwrap()["activePosition"].to_string();
            let tree = h.view.accesskit.as_ref().expect("AccessKit is on");
            let named = |n: &egui::accesskit::Node| n.label().or(n.value()).is_some_and(|name| name.starts_with(&format!("{at} / ")));
            let (id, node) = tree.nodes.iter().find(|(_, n)| named(n)).unwrap_or_else(|| {
                let names: Vec<_> = tree.nodes.iter().filter_map(|(_, n)| n.label().or(n.value())).collect();
                panic!("nothing says {at}: {names:?}")
            });
            assert_eq!(node.live(), Some(egui::accesskit::Live::Polite), "{node:?}");
            (*id, at)
        };
        let (first, second) = (count("library.next"), count("library.next"));
        assert_eq!(first.0, second.0, "one region whose text changes");
        assert_ne!(first.1, second.1);
    }

    #[test]
    fn the_photo_count_only_takes_room_the_controls_do_not_need() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
        let first = app.session.visible()[0];
        let (mut with, mut without) = (0, 0);
        for view in [ViewMode::PhotoGrid, ViewMode::Detail, ViewMode::Compare, ViewMode::Survey, ViewMode::Map] {
            app.ui.view = view;
            for width in (300..1500).step_by(40) {
                let place = |app: &mut LightcraftApp, active| {
                    app.session.selection = active;
                    shown(app, width as f32).0
                };
                let bare = place(&mut app, Default::default());
                let mut controls = place(&mut app, lightcraft_engine::Selection::single(first));
                let Some(at) = controls.iter().position(|(id, _)| id == "activePosition") else {
                    without += 1;
                    assert_eq!(controls, bare, "{view:?} at {width}: the controls stay where they are without the count");
                    continue;
                };
                with += 1;
                let (_, count) = controls.remove(at);
                assert_eq!(controls, bare, "{view:?} at {width}: the controls stay where they are");
                for (id, rect) in &controls {
                    assert!(!rect.intersect(count).is_positive(), "{view:?} at {width}: over {id}");
                }
            }
        }
        assert!(with > 0 && without > 0, "shown in a wide window, left out of a narrow one: {with}, {without}");
    }

    /// Flagging a photo out of a filtered view can shorten its total: the controls stay under the pointer.
    #[test]
    fn flagging_a_photo_out_of_the_view_moves_no_control() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
        let ids: Vec<u64> = app.session.visible().iter().map(|id| id.0).collect();
        app.run("library.select", json!({"ids": ids})).unwrap();
        app.run("photo.flag", json!({"flag": "none"})).unwrap();
        app.run("library.select", json!({"ids": &ids[10..]})).unwrap();
        app.run("photo.flag", json!({"flag": "pick"})).unwrap();
        app.run("library.filter", json!({"flag": "none"})).unwrap();
        app.run("library.select", json!({"ids": [ids[0]]})).unwrap();
        // every few points from a narrow window to a wide one, so the pill's left limit is among them
        let widths = || (300..1500).step_by(4);
        let controls = |app: &mut LightcraftApp, width: u16| {
            let mut controls = shown(app, f32::from(width)).0;
            controls.retain(|(id, _)| id != "activePosition");
            controls
        };
        assert_eq!(app.session.visible().len(), 10);
        let before: Vec<_> = widths().map(|width| controls(&mut app, width)).collect();
        app.run("photo.flag", json!({"flag": "pick"})).unwrap();
        assert_eq!(app.session.visible().len(), 9, "the flagged photo left the view");
        for (width, before) in widths().zip(before) {
            assert_eq!(controls(&mut app, width), before, "at {width}");
        }
    }

    #[test]
    fn rating_and_flag_buttons_keep_padding_inside_the_pill() {
        for scale in [1.0, 2.0] {
            for room in [240.0, 500.0] {
                let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
                let mut view = HeadlessView::new();
                for frame in 0..3 {
                    let raw = HeadlessView::raw_input(vec2(700.0, 40.0), scale, frame as f64 / 60.0, vec![]);
                    view.run(raw, |ui| {
                        let full = ui.max_rect();
                        let plan = centre_plan(ui, full, 20.0, 20.0 + room, app.session.clipboard.is_some(), app.session.catalog.len());
                        centre(&mut app, ui, full, &plan);
                    });
                    let widgets = crate::widgets::take_registry(&view.ctx);
                    let star = widgets.iter().find(|(id, _)| id == "star:bottom:1").unwrap().1;
                    let pill = view
                        .shapes
                        .iter()
                        .find_map(|shape| match &shape.shape {
                            egui::Shape::Rect(rect) if rect.rect.contains(star.center()) && rect.rect.height() == 30.0 => Some(rect.rect),
                            _ => None,
                        })
                        .unwrap();
                    let inner = pill.shrink2(vec2(10.0, 4.0));
                    for (id, rect) in &widgets {
                        if id.starts_with("star:bottom:") || id.starts_with("flag:") {
                            assert!(inner.contains_rect(*rect), "{id} {rect:?} exceeds the pill's padded bounds {inner:?} at scale {scale}");
                        }
                    }
                    assert!(pill.left() >= 20.0 && pill.right() <= 20.0 + room);
                    if let Some((_, copy)) = widgets.iter().find(|(id, _)| id == "button:copySettings") {
                        assert!(copy.left() >= pill.right() + 10.0);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "bottombar/sort_popup_external_20261119.rs"]
mod sort_popup_external_20261119;

#[cfg(test)]
#[path = "bottombar/pick_flow_tests.rs"]
mod pick_flow_tests;

#[cfg(test)]
#[path = "bottombar/copy_paste_flow_tests.rs"]
mod copy_paste_flow_tests;
