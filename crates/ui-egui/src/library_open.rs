//! Opening a library from the menus or the Open Library dialog (issue #2718). A large library
//! takes a while to open, and opening it in the frame of the click left that frame's menu on screen
//! with no word of what was happening, as if the app had hung. From those places the open waits:
//! the window first shows "Opening library “…”…" over everything, with the menu closed, and the
//! library opens at the start of a later frame. `app.openLibrary` itself (CLI, MCP, the control
//! channel) still opens the library before it answers, and a library it opens replaces any open
//! still waiting here. While an open waits, its message owns the keyboard as well as the pointer:
//! app shortcuts and native menu commands wait (see [`blocks_input`]).

use serde_json::Value;

use crate::LightcraftApp;

/// A library to open once its message has been on screen.
pub struct Pending {
    /// The `app.openLibrary` parameters (`path` set).
    pub params: Value,
    /// "Opening library “name”…", in the UI language.
    pub message: String,
    /// Window frames drawn with the message and no menu left over it.
    pub(crate) painted: u8,
    /// The last window frame counted in `painted` (a frame may draw more than once).
    pub(crate) last_frame: Option<u64>,
    /// Opened at the start of this frame: the frame's keys were pressed while the message was up,
    /// so they still wait; the next draw drops the message.
    pub(crate) opened: bool,
}

/// Frames the message is drawn with no menu over it before the library opens: the frame of the
/// click still draws the menu that was clicked, which then fades out over several frames; those
/// frames don't count, since opening a library holds the window still and would leave the menu on it.
const FRAMES_SHOWN: u8 = 3;

/// `app.openLibrary {path}` from a menu item or a folder dialog's answer: wait to open it until the
/// window says so → `Some(Ok(null))`. `None` for any other command (run it as usual).
pub fn later(app: &mut LightcraftApp, id: &str, params: &Value) -> Option<Result<Value, String>> {
    // (the launch list opens its choice at once: it has its own screen, and files waiting to be
    // imported into that library go in as soon as it is open)
    if app.library_problem.is_some() {
        return None;
    }
    let path = params.get("path").and_then(Value::as_str).filter(|_| id == "app.openLibrary")?;
    let name = crate::panels::settings::library_name(std::path::Path::new(path));
    let message = crate::i18n::tr_format!("Opening library “{name}”…", name = name);
    app.opening_library = Some(Pending { params: params.clone(), message, painted: 0, last_frame: None, opened: false });
    Some(Ok(Value::Null))
}

/// Whether a library waiting to open owns input: its message covers the window, so a shortcut or
/// native menu command must not act on the library being left (nor, in the frame that opens it,
/// on the new one with keys pressed while the message was up).
pub fn blocks_input(app: &LightcraftApp) -> bool {
    app.opening_library.is_some()
}

/// Drop the host's key presses and text while an open waits, before egui sees them: a focused text
/// field (the Enter Keywords box, say) would otherwise apply its edit to the library being left.
/// Releases and modifier changes stay, so no key is left held once the message goes.
pub fn filter_raw_input(app: &LightcraftApp, raw: &mut egui::RawInput) {
    if !blocks_input(app) {
        return;
    }
    raw.events.retain(|event| {
        !matches!(
            event,
            egui::Event::Key { pressed: true, .. }
                | egui::Event::Text(_)
                | egui::Event::Ime(_)
                | egui::Event::Copy
                | egui::Event::Cut
                | egui::Event::Paste(_)
                | egui::Event::PasteImage(_)
                | egui::Event::MiddleClickPaste { .. }
        )
    });
}

/// At the start of a frame: open the waiting library once its message has been shown; a refusal
/// or failure is a toast (the current library stays open).
pub fn run_pending(app: &mut LightcraftApp, ctx: &egui::Context) {
    if !app.opening_library.as_ref().is_some_and(|p| p.painted >= FRAMES_SHOWN && !p.opened) {
        return;
    }
    let Some(params) = app.opening_library.as_mut().map(|p| {
        p.opened = true;
        p.params.clone()
    }) else {
        return;
    };
    if let Err(e) = app.run("app.openLibrary", params) {
        app.toast_error(ctx, e);
    }
    ctx.request_repaint();
}

/// Draw the message of a waiting open over the whole window (which takes no input meanwhile).
pub fn show(app: &mut LightcraftApp, ctx: &egui::Context) {
    // (an offscreen draw, for a screenshot, shows the message but leaves the wait as it is: the
    // window's own draw and shortcut pass count the frames)
    let offscreen = app.drawing_offscreen;
    if !offscreen && app.opening_library.as_ref().is_some_and(|p| p.opened) {
        app.opening_library = None;
        ctx.request_repaint();
        return;
    }
    let Some(pending) = app.opening_library.as_mut() else { return };
    let t = crate::theme::Tokens::get(ctx);
    let screen = ctx.content_rect();
    egui::Area::new(egui::Id::unique("library-opening")).order(egui::Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
        let (all, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click_and_drag());
        // a status a screen reader announces as it appears (once per open: it goes when the library is open)
        ui.ctx().accesskit_node_builder(resp.id, |node| {
            node.set_role(egui::accesskit::Role::Status);
            node.set_label(pending.message.clone());
            node.set_live(egui::accesskit::Live::Polite);
        });
        let p = ui.painter();
        p.rect_filled(all, 0.0, egui::Color32::from_black_alpha(120));
        let galley = p.layout(
            pending.message.clone(),
            crate::theme::Tokens::role(ui, craft::theme::TypeRole::Heading),
            t.text,
            (all.width() - 80.0).clamp(200.0, 720.0),
        );
        let r = egui::Rect::from_center_size(all.center(), egui::vec2(galley.size().x + 48.0, galley.size().y + 32.0));
        p.rect_filled(r, 8.0, t.chrome);
        p.rect_stroke(r, 8.0, egui::Stroke::new(1.0, t.divider), egui::StrokeKind::Inside);
        p.galley(r.center() - galley.size() / 2.0, galley, t.text);
        crate::widgets::register(ui, "libraryOpening", r);
    });
    // (one count per window frame, however often it draws, and none while the clicked menu is still
    // closing: CodeRabbit on #2742. The framework no longer calls a menu open once it fades out, but
    // still draws its rows, so the rows drawn this pass are what tells)
    let frame = ctx.cumulative_frame_nr();
    let menu_up = egui::Popup::is_any_open(ctx) || crate::dialogs::popup_open(ctx) || crate::widgets::drawn(ctx, "menu-level:");
    if !offscreen && !menu_up && pending.last_frame != Some(frame) {
        pending.last_frame = Some(frame);
        pending.painted = pending.painted.saturating_add(1);
    }
    ctx.request_repaint();
}
