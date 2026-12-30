//! Window regions and panels.

pub mod activity;
pub mod aidefringe;
pub mod bottombar;
pub mod bursts;
pub mod chips;
pub mod compare;
pub mod crop_overlay;
pub mod denoise;
pub mod detail;
pub mod edit;
pub mod empty_library;
pub mod filterbar;
pub mod grid;
pub mod histogram;
pub mod keyword_list;
pub mod keywording;
pub mod layout_overlay;
pub mod left;
pub mod library_problem;
pub mod locations;
pub mod map;
pub mod mask_effects;
pub mod masking;
pub mod negative;
pub mod notices;
pub mod people;
pub mod person;
pub mod pixel_values;
pub mod presets;
pub mod profiles;
pub mod right;
pub mod scopes;
pub(crate) mod scroll_focus;
pub mod second;
pub mod slideshow;
pub mod spot_outline;
pub mod strip;
pub mod topbar;
pub mod trash_files;
pub mod unnamed;

use craft::theme::TypeRole;
use craft::ui::buttons::IconButton;
use craft::ui::contract::{Props as _, Show as _};
use craft::ui::primitives::IconSpec;
use egui::{Rect, pos2, vec2};

use crate::LightcraftApp;
pub use crate::dialogs;
pub use crate::dialogs::faces;
pub use crate::dialogs::keymap;
pub use crate::dialogs::rules_editor;
pub use crate::dialogs::rules_editor::rules_move;
pub use crate::dialogs::settings;
pub use crate::dialogs::settings::slide_layout;
pub use crate::dialogs::settings::slide_overlays;
pub use crate::dialogs::settings::slide_templates;
pub use crate::dialogs::settings::slide_titles;
use crate::theme::Tokens;

/// A side panel the user resizes: which side, how it is drawn and how wide it may be.
pub struct SidePanel<'a> {
    /// the left side (else the right)
    pub left: bool,
    pub id: &'a str,
    pub frame: egui::Frame,
    /// the width the user chose
    pub width: f32,
    pub limits: crate::state::PanelWidth,
    /// room to leave for what is beside the photo
    pub reserve: f32,
}

/// Show a side panel the user resizes by dragging its inner edge. `width` (in [`crate::UiState`],
/// so it survives navigation and restarts) is the source of truth: egui's own remembered size is
/// dropped every frame, and a drag of the edge returns the new width to store. The panel never
/// takes more than `available − reserve − MIN_PHOTO_WIDTH` (its minimum permitting), so the photo
/// stays usable; a narrower window shrinks it without forgetting the chosen width.
pub fn resizable_side(ui: &mut egui::Ui, side: SidePanel, add: impl FnOnce(&mut egui::Ui)) -> Option<f32> {
    let SidePanel { left, id, frame, width, limits, reserve } = side;
    // `Panel::new` stores `IdSalt::new(id)`; the panel's persisted key is
    // `parent_ui.scope_id().with_salt(that_salt)`, which is exactly `scope_id().with(id)`.
    // (Passing an already-built `Id` through `Panel::left` would salt it a second time.)
    let pid = ui.scope_id().with(id);
    ui.ctx().data_mut(|d| d.remove::<egui::containers::panel::PanelState>(pid));
    let avail = ui.available_rect_before_wrap();
    let max = (avail.width() - reserve - crate::state::MIN_PHOTO_WIDTH).clamp(limits.min, limits.max);
    let panel = if left { egui::Panel::left(id) } else { egui::Panel::right(id) };
    let r = panel.frame(frame).resizable(true).size_range(limits.min..=max).default_size(limits.clamp(width).min(max)).show(ui, add);
    crate::widgets::register(ui, format!("panel:{id}"), r.response.rect);
    // egui names the edge's drag widget `<panel id>.with("__resize")`; the width is measured from
    // the panel's fixed edge to the pointer (contents wider than the panel don't count)
    if !ui.ctx().is_being_dragged(pid.with("__resize")) {
        return None;
    }
    let x = ui.ctx().pointer_interact_pos()?.x;
    let w = if left { x - avail.left() } else { avail.right() - x };
    Some(w.round().clamp(limits.min, max))
}

/// The toast's geometry: how its text wraps within the canvas, its padding, and how far from
/// the canvas edge it sits (from the top in a slideshow, clear of the playback controls).
const TOAST_WRAP_MARGIN: f32 = 80.0;
const TOAST_WRAP_MIN: f32 = 200.0;
const TOAST_WRAP_MAX: f32 = 720.0;
const TOAST_PAD_X: f32 = 40.0;
const TOAST_PAD_Y: f32 = 22.0;
const TOAST_MIN_HEIGHT: f32 = 40.0;
const TOAST_EDGE_OFFSET: f32 = 60.0;
/// The toast's text size, background opacity, corner radius, the fade-out ramp before it
/// expires, and how soon the next frame is asked for while it is shown.
const TOAST_FONT: f32 = 14.0;
const TOAST_BACKGROUND_ALPHA: u8 = 200;
const TOAST_CORNER: f32 = 6.0;
const TOAST_FADE_SECONDS: f64 = 0.25;
const TOAST_REPAINT_MS: u64 = 30;
/// The toast's ✕: its side, and the gap between it and the text.
const TOAST_CLOSE: f32 = 20.0;
const TOAST_CLOSE_GAP: f32 = 8.0;

/// The layer id of the HUD toast: the foreground painter layer, or the same id as a middle-order area while
/// something is open (see [`toast`]).
fn toast_id() -> egui::Id {
    egui::Id::unique("toast")
}

/// What the HUD toast shows at `now` (seconds of app time) and when it ends: the toast, then the warning that a
/// command's photo could not be read, then the photos whose metadata couldn't be read from or saved to file, on separate
/// lines, each only while it has not expired. They are set apart so a toast set while a warning shows neither replaces
/// it nor cuts it short.
pub(crate) fn shown_toast(ui: &crate::state::UiState, now: f64) -> Option<(String, f64)> {
    fn line(t: &Option<(String, f64)>) -> Option<(&str, f64)> {
        t.as_ref().map(|(text, until)| (text.as_str(), *until))
    }
    let lines = [ui.toast.as_ref().map(|(text, until, _, _)| (text.as_str(), *until)), line(&ui.kept_wb_toast), line(&ui.metadata_failed_toast)];
    let lines: Vec<(&str, f64)> = lines.into_iter().flatten().filter(|(_, until)| now <= *until).collect();
    // (the fade belongs to what stays longest)
    let until = lines.iter().map(|(_, until)| *until).reduce(f64::max)?;
    Some((lines.iter().map(|(text, _)| *text).collect::<Vec<_>>().join("\n"), until))
}

/// The HUD toast at the bottom centre of the canvas.
///
/// With nothing open it is painted on the foreground and is the top of what it covers: a press on it dismisses
/// it and reaches nothing underneath (grid, loupe, crop, brush), and a warning toast opens its full report
/// instead of only clearing itself (#3050). Its ✕ is a Tab stop: Return or Space dismiss it (#3050). A dialog,
/// prompt, blocking library window or popup is a foreground area, and egui draws a bare
/// foreground painter layer after every ordered area of the order, so the toast would cover them (the export
/// dialog's folder row). While one is open the toast is a non-interactive middle-order area kept topmost there:
/// above the dialog's dim backdrop and the activity stack, below every dialog and popup. (With Lights Out on, a
/// toast over a dialog is veiled by it, as the backdrop veils it.)
pub fn toast(app: &mut LightcraftApp, ctx: &egui::Context) {
    let now = app.tick_now();

    if app.ui.toast.as_ref().is_some_and(|(_, until, _, _)| now > *until) {
        app.ui.toast = None;
    }
    if app.ui.kept_wb_toast.as_ref().is_some_and(|(_, until)| now > *until) {
        app.ui.kept_wb_toast = None;
    }
    if app.ui.metadata_failed_toast.as_ref().is_some_and(|(_, until)| now > *until) {
        app.ui.metadata_failed_toast = None;
    }
    let Some((text, until)) = shown_toast(&app.ui, now) else { return };
    let ends = [app.ui.toast.as_ref().map(|t| t.1), app.ui.kept_wb_toast.as_ref().map(|t| t.1), app.ui.metadata_failed_toast.as_ref().map(|t| t.1)]
        .map(|e| e.map_or(0, f64::to_bits));
    let label = app.ui.toast.as_ref().and_then(|(_, _, label, _)| *label);
    let Some(canvas) = app.canvas_rect else { return };

    // a slideshow's playback controls sit at the bottom: the toast goes to the top there, clear of them
    let y = if app.ui.slideshow.is_some() { canvas.top() + TOAST_EDGE_OFFSET } else { canvas.bottom() - TOAST_EDGE_OFFSET };
    let fade = ((until - now) / TOAST_FADE_SECONDS).clamp(0.0, 1.0) as f32;
    let (galley, rect, background, foreground) = toast_layout(ctx, text.clone(), label, fade, canvas, y);
    use craft::ui::runtime::overlay::{OpenFilter, any_open};
    let under = any_open(ctx, OpenFilter::Any) || egui::Popup::is_any_open(ctx);
    if under {
        let area = egui::Area::new(toast_id())
            .order(egui::Order::Middle)
            .fixed_pos(rect.min)
            .interactable(false)
            .fade_in(false)
            .show(ctx, |ui| toast_paint(ui.painter(), &galley, rect, background, foreground));
        ctx.move_to_top(area.response.layer_id);
    } else {
        toast_paint(&ctx.layer_painter(toast_layer()), &galley, rect, background, foreground);
    }
    toast_live_region(ctx, ends, text, rect);
    if !under && let Some(press) = toast_dismissed(ctx, rect, app.ui.toast.as_ref().is_some_and(|t| t.3.is_some())) {
        match press {
            // Close is a direct dismissal whether or not the toast carries warnings (#4429 review).
            ToastPress::Close => {
                // the host's composed notices clear with the toast they were part of
                app.ui.toast_dismissed = true;
                app.ui.toast = None;
            }
            // The surface is the report's own action: the dialog takes the details out of the toast -
            // a move, not a copy, a large import's warnings are big - and the toast keeps its text;
            // the report's close clears it (#3050). A press on a plain toast clears it.
            ToastPress::Surface => {
                if app.ui.dialog.is_none()
                    && let Some(toast) = app.ui.toast.as_mut()
                    && let Some(warnings) = toast.3.take()
                {
                    // the report remembers which toast it emptied, so closing clears that toast and no
                    // other that arrived while the report was open; its groups are built once (#4429)
                    let own = (toast.0.clone(), toast.1);
                    app.ui.dialog = Some(crate::state::Dialog::ImportWarnings {
                        groups: std::sync::Arc::new(crate::import::task::report_groups(&warnings)),
                        toast: Some(own),
                    });
                } else if app.ui.toast.as_ref().is_some_and(|t| t.3.is_none()) {
                    app.ui.toast_dismissed = true;
                    app.ui.toast = None;
                }
            }
        }
        app.ui.kept_wb_toast = None;
        app.ui.metadata_failed_toast = None;
        return;
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(TOAST_REPAINT_MS));
}

fn toast_layer() -> egui::LayerId {
    egui::LayerId::new(egui::Order::Foreground, toast_id())
}

pub(crate) fn toast_surface_id() -> egui::Id {
    egui::Id::unique("toast-surface")
}

/// Whether `resp`, a canvas the toast may cover, takes wheel, pan and pinch input at the pointer:
/// it is hovered, or the toast (which takes presses, so the canvas is not hovered under it) is
/// what covers it there.
pub(crate) fn wheel_hovered(ctx: &egui::Context, resp: &egui::Response) -> bool {
    resp.hovered() || toast_passes_wheel(ctx, resp)
}

/// The pointer over `resp`, even where the toast covers it.
pub(crate) fn wheel_hover_pos(ctx: &egui::Context, resp: &egui::Response) -> Option<egui::Pos2> {
    resp.hover_pos().or_else(|| toast_passes_wheel(ctx, resp).then(|| ctx.input(|i| i.pointer.hover_pos())).flatten())
}

fn toast_passes_wheel(ctx: &egui::Context, resp: &egui::Response) -> bool {
    ctx.read_response(toast_surface_id()).is_some_and(|toast| toast.contains_pointer())
        && ctx.input(|i| i.pointer.hover_pos()).is_some_and(|pos| resp.rect.contains(pos))
}

/// The toast's ✕: its widget id and focus stop.
pub(crate) fn toast_close_id() -> egui::Id {
    egui::Id::unique("toast-close")
}

/// A new toast or warning has a new expiry, but its live node stays the same during the fade.
/// Unlike a focusable widget, the paint's accessible label does not intercept any input.
fn toast_live_region(ctx: &egui::Context, ends: [u64; 3], text: String, rect: Rect) {
    ctx.accesskit_node_builder(egui::Id::unique(("lc-toast", ends)), |node| {
        node.set_role(egui::accesskit::Role::Label);
        node.set_value(text);
        node.set_live(egui::accesskit::Live::Polite);
        node.set_bounds(egui::accesskit::Rect {
            x0: f64::from(rect.min.x),
            y0: f64::from(rect.min.y),
            x1: f64::from(rect.max.x),
            y1: f64::from(rect.max.y),
        });
    });
}

/// What dismissed the toast this pass: its Close button (or its Enter/Space) or the surface.
enum ToastPress {
    Close,
    Surface,
}

/// The toast's input, on its own layer: what dismissed it, if anything. The surface senses presses
/// but adds no Tab stop of its own (`Sense::CLICK`) and no accessibility node, yet takes the
/// press from everything on lower layers - except while it carries the warnings of a report it can
/// open: then it is a named button (`Sense::click()`, a translated name and the Click action), so
/// the report has a keyboard action that is not the Close button and an assistive technology can
/// open it too (#4429 review). The ✕ is a named focus stop either way.
fn toast_dismissed(ctx: &egui::Context, rect: Rect, report_action: bool) -> Option<ToastPress> {
    if craft::ui::runtime::measure::active(ctx) {
        return None;
    }
    let mut ui = egui::Ui::new(ctx.clone(), egui::Id::unique("toast-ui"), egui::UiBuilder::new().layer_id(toast_layer()).max_rect(rect));
    let sense = if report_action { egui::Sense::click() } else { egui::Sense::CLICK };
    let surface = ui.interact(rect, toast_surface_id(), sense);
    crate::widgets::register_response("toast", rect, &surface);
    // The report's own action reads as a button with a name, so a screen-reader user can tell what
    // it does and activate it; a plain toast's surface stays a bare press target with no node of
    // its own (#4429 review).
    if report_action {
        let name = crate::i18n::tr("Import warnings");
        surface.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
        ctx.accesskit_node_builder(toast_surface_id(), |node| node.add_action(egui::accesskit::Action::Click));
    }
    let close = Rect::from_center_size(
        pos2(rect.right() - TOAST_PAD_X / 2.0 - TOAST_CLOSE / 2.0, rect.top() + TOAST_MIN_HEIGHT / 2.0),
        vec2(TOAST_CLOSE, TOAST_CLOSE),
    );
    let shown = IconButton::new(IconSpec::svg(craft::behavior::IconId::new("close")))
        // a scrim and a strong glyph: the ✕ reads on the dark toast in every theme
        .variant(IconButton::OVER_PICTURE)
        .label(crate::i18n::tr("Close"))
        .tooltip(crate::i18n::tr("Close"))
        .id(toast_close_id())
        .show_at(&mut ui, close);
    crate::widgets::register_response("toast:close", close, &shown.response);
    // egui also moves focus with the arrows: a canvas handle's must not land on a toast that just appeared
    if crate::canvas_keys::has_focus(ctx) {
        ctx.memory_mut(|m| {
            m.ignore_focus(toast_close_id());
            if report_action {
                m.ignore_focus(toast_surface_id());
            }
        });
    }
    // Enter or Space on the focused surface is the report's own action, never the Close button's
    // (#4429 review).
    if report_action && surface.has_focus() && ctx.input(|i| i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space)) {
        return Some(ToastPress::Surface);
    }
    // So is an assistive technology's Click on that node: only its request acts here, so a
    // pointer press cannot open the report twice (#4429 review).
    if report_action && ctx.input(|i| i.has_accesskit_action_request(toast_surface_id(), egui::accesskit::Action::Click)) {
        return Some(ToastPress::Surface);
    }
    // The ✕ sits inside the surface rectangle, and egui may deliver a press to either widget: Close
    // is the direct dismissal wherever the press landed, and the keyboard activation of the focused
    // ✕ dismisses the same way (#4429 review).
    if shown.clicked() {
        return Some(ToastPress::Close);
    }
    // a press on the surface opens the report when the toast carries warnings; a plain toast
    // clears itself. Only the press frame acts: on the release frame `under` can still miss the
    // dialog the press just opened, and a second act would clear the toast the report keeps (#4429).
    if surface.is_pointer_button_down_on() {
        let on_close = ctx.input(|i| i.pointer.latest_pos().is_some_and(|p| close.contains(p)));
        return Some(if on_close { ToastPress::Close } else { ToastPress::Surface });
    }
    None
}

/// The toast's text wrapped and faded for this frame, and the rectangle it fills on `canvas`,
/// centred at `y` when it fits: the galley to paint, the rectangle, and the colours behind and in it.
fn toast_layout(
    ctx: &egui::Context,
    text: String,
    label: Option<lightcraft_catalog::ColorLabel>,
    fade: f32,
    canvas: Rect,
    y: f32,
) -> (std::sync::Arc<egui::epaint::Galley>, Rect, egui::Color32, egui::Color32) {
    let t = Tokens::get(ctx);
    // long messages (a save warning, the web build's notices) wrap within the canvas
    let wrap = (canvas.width() - TOAST_WRAP_MARGIN - TOAST_CLOSE - TOAST_CLOSE_GAP).clamp(TOAST_WRAP_MIN, TOAST_WRAP_MAX);
    // A neutral toast always sits on a dark photo overlay, even when the surrounding chrome uses dark ink.
    let (background, foreground) = label.map(crate::theme::label_toast_colors).unwrap_or_else(|| (t.shade(TOAST_BACKGROUND_ALPHA), t.photo_text));
    let foreground = foreground.gamma_multiply(fade);
    let background = background.gamma_multiply(fade);
    let galley = ctx.fonts_mut(|f| {
        // an exact size, not a role: the toast floats over the photo and is read at a glance, so it stays a step
        // larger than the panels' body text
        let font = t.font(TOAST_FONT);
        let full = f.layout(text, font.clone(), foreground, wrap);
        if full.size().y + TOAST_PAD_Y <= canvas.height() {
            return full;
        }
        // Even at the top of a short canvas, some warnings cannot fit. Keep
        // the final count or reason and give the live region the full text.
        let fit = full.rows.iter().take_while(|r| r.rect().bottom() + TOAST_PAD_Y <= canvas.height()).count();
        let mut lines: Vec<_> = full.rows.iter().take(fit.saturating_sub(2)).map(|r| r.text()).collect();
        if fit > 1 {
            lines.push("…".to_owned());
        }
        if let Some(last) = full.rows.last() {
            lines.push(last.text());
        }
        f.layout(lines.join("\n"), font, foreground, f32::INFINITY)
    });
    let size = vec2(galley.size().x + TOAST_PAD_X + TOAST_CLOSE + TOAST_CLOSE_GAP, (galley.size().y + TOAST_PAD_Y).max(TOAST_MIN_HEIGHT));
    // Measure before moving either a bottom toast or a slideshow's top toast.
    let y = y.min(canvas.bottom() - size.y / 2.0).max(canvas.top() + size.y / 2.0);
    (galley, Rect::from_center_size(pos2(canvas.center().x, y), size), background, foreground)
}

/// The toast's laid-out text painted at `rect` with `painter`.
fn toast_paint(
    painter: &egui::Painter,
    galley: &std::sync::Arc<egui::epaint::Galley>,
    rect: Rect,
    background: egui::Color32,
    foreground: egui::Color32,
) {
    painter.rect_filled(rect, TOAST_CORNER, background);
    painter.galley(pos2(rect.left() + TOAST_PAD_X / 2.0, rect.center().y - galley.size().y / 2.0), galley.clone(), foreground);
}

/// Paint a centred, dimmed message (empty states). Each line wraps to the area, so a long one (a
/// translation, an album named in it) is not cut off at its edges.
pub fn empty_message(ui: &egui::Ui, rect: Rect, title: &str, body: &str) {
    empty_message_in(ui, &Tokens::get(ui.ctx()), rect, title, body);
}

/// `empty_message` in the text colours of `t`, for a canvas whose colour is not the theme's (the
/// Detail view's Loupe Background).
pub fn empty_message_in(ui: &egui::Ui, t: &Tokens, rect: Rect, title: &str, body: &str) {
    let p = ui.painter();
    let wrap = (rect.width() - 32.0).max(120.0);
    let lay = |text: &str, font: egui::FontId, color: egui::Color32| {
        let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, wrap);
        job.halign = egui::Align::Center;
        p.layout_job(job)
    };
    let title = lay(crate::i18n::tr(title), Tokens::role(ui, TypeRole::Heading), t.text_label);
    let body = lay(crate::i18n::tr(body), Tokens::role(ui, TypeRole::Body), t.text_dim);
    // as one block, centred: one line each sits where the two lines always sat
    let top = rect.center().y - (title.size().y + 8.0 + body.size().y) / 2.0;
    p.galley(pos2(rect.center().x, top), title.clone(), t.text_label);
    p.galley(pos2(rect.center().x, top + title.size().y + 8.0), body, t.text_dim);
}

/// A button under an empty state's message: the command it runs, its label, and the id it is
/// registered under (`button:…`) for scripts and tests.
pub struct EmptyAction {
    pub command: &'static str,
    pub label: &'static str,
    pub widget: &'static str,
}

/// [`empty_message`] with the next step under it: a row of buttons (the first is the primary
/// one, filled with the accent) and an optional dimmed hint line below them. The block is
/// centred in `rect` as one. Returns the command of the button clicked this frame.
pub fn empty_state(ui: &mut egui::Ui, rect: Rect, title: &str, body: &str, actions: &[EmptyAction], hint: Option<&str>) -> Option<&'static str> {
    let t = Tokens::get(ui.ctx());
    empty_state_in(ui, &t, rect, [title, body], actions, hint)
}

/// `empty_state` with its text in the colours of `t`, for a canvas whose colour is not the theme's
/// (the Detail view's Loupe Background). The buttons keep their own fills.
pub fn empty_state_in(
    ui: &mut egui::Ui,
    t: &Tokens,
    rect: Rect,
    [title, body]: [&str; 2],
    actions: &[EmptyAction],
    hint: Option<&str>,
) -> Option<&'static str> {
    let wrap = (rect.width() - 48.0).max(80.0);
    let centred = |ui: &egui::Ui, text: &str, font: egui::FontId, color: egui::Color32| {
        let mut job = egui::text::LayoutJob::simple(text.to_string(), font, color, wrap);
        job.halign = egui::Align::Center;
        ui.painter().layout_job(job)
    };
    let title = centred(ui, crate::i18n::tr(title), Tokens::role(ui, TypeRole::Heading), t.text_label);
    let body = centred(ui, crate::i18n::tr(body), Tokens::role(ui, TypeRole::Body), t.text_dim);
    let hint = hint.map(|h| centred(ui, h, Tokens::role(ui, TypeRole::Label), t.text_dim));
    // the buttons' widths, and whether they fit side by side (else one above the other)
    const BUTTON_H: f32 = 30.0;
    const GAP: f32 = 8.0;
    let widths: Vec<f32> = actions
        .iter()
        .map(|a| ui.painter().layout_no_wrap(crate::i18n::tr(a.label).to_string(), Tokens::role(ui, TypeRole::BodyStrong), t.text).size().x + 32.0)
        .collect();
    let row_w = widths.iter().sum::<f32>() + GAP * widths.len().saturating_sub(1) as f32;
    let side_by_side = row_w <= wrap;
    let buttons_h = match (actions.len(), side_by_side) {
        (0, _) => 0.0,
        (_, true) => BUTTON_H,
        (n, false) => n as f32 * BUTTON_H + (n - 1) as f32 * GAP,
    };
    let gap_above_buttons = if actions.is_empty() { 0.0 } else { 20.0 };
    let hint_h = hint.as_ref().map_or(0.0, |g| 12.0 + g.size().y);
    let block = title.size().y + 6.0 + body.size().y + gap_above_buttons + buttons_h + hint_h;
    let top = rect.center().y - block / 2.0;
    let p = ui.painter().clone();
    let body_top = top + title.size().y + 6.0;
    let buttons_top = body_top + body.size().y + gap_above_buttons;
    p.galley(pos2(rect.center().x, top), title, t.text_label);
    p.galley(pos2(rect.center().x, body_top), body, t.text_dim);
    let mut clicked = None;
    let mut x = rect.center().x - row_w / 2.0;
    for (i, (a, w)) in actions.iter().zip(&widths).enumerate() {
        let r = if side_by_side {
            let r = Rect::from_min_size(pos2(x, buttons_top), vec2(*w, BUTTON_H));
            x += w + GAP;
            r
        } else {
            let w = widths.iter().copied().fold(0.0, f32::max).min(wrap);
            Rect::from_min_size(pos2(rect.center().x - w / 2.0, buttons_top + i as f32 * (BUTTON_H + GAP)), vec2(w, BUTTON_H))
        };
        use craft::ui::contract::{Props as _, Show as _};
        let shown = craft::ui::buttons::Button::new(crate::i18n::tr(a.label))
            .id_salt(("empty-state-action", a.widget))
            .variant(if i == 0 { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::SECONDARY })
            .show_at(ui, r);
        let measuring = ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx());
        if !measuring {
            crate::widgets::register_response(a.widget, shown.response.rect, &shown.response);
        }
        if !measuring && shown.clicked() {
            clicked = Some(a.command);
        }
    }
    if let Some(g) = hint {
        p.galley(pos2(rect.center().x, buttons_top + buttons_h + 12.0), g, t.text_dim);
    }
    clicked
}

#[cfg(test)]
mod empty_library_action_port_tests;

#[cfg(test)]
mod toast_layer_tests;
