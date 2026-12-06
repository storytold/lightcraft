//! A strip of the app's own UI as the window's title bar: its empty part moves the window when
//! dragged and follows the system's title-bar double-click setting.
//!
//! craft-window's egui `title_bar` module moved into the framework's `AppShell`, which LightCraft does not draw its
//! window with yet, so the strip keeps its behaviour here (from craft-window at b2d2a1e9). The macOS `movable` flag
//! goes through `craft_window::mac::set_movable`.
//!
//! On macOS the full-size content view makes AppKit hand every click in the title-bar band to the
//! app, and AppKit does not zoom the window. It does move the window when a drag starts anywhere in
//! the band, on the strip's controls and on any in-window panel over the band, unless the window is
//! not movable. [`window_movable`] says when the pointer is on one of those, and [`sync_movable`]
//! sets the window's `movable` flag from it before the press.
//!
//! In full screen the strip is not a title bar: neither a drag nor a double-click acts on the window.

#[cfg(target_os = "macos")]
use std::sync::{Once, OnceLock};

/// System Settings › Desktop & Dock › "Double-click a window's title bar to".
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DoubleClick {
    Zoom,
    Minimize,
    Nothing,
}

/// The value of the global default `AppleActionOnDoubleClick`, as `defaults read` prints it.
/// Anything other than "Minimize" or "None" zooms, the macOS default ("Maximize"; macOS 15 adds
/// "Fill", which zooming comes closest to).
#[cfg(any(target_os = "macos", test))]
fn parse(defaults_output: &str) -> DoubleClick {
    match defaults_output.trim() {
        "Minimize" => DoubleClick::Minimize,
        "None" => DoubleClick::Nothing,
        _ => DoubleClick::Zoom,
    }
}

#[cfg(target_os = "macos")]
static ACTION: OnceLock<DoubleClick> = OnceLock::new();
#[cfg(target_os = "macos")]
static READ: Once = Once::new();

/// Starts reading the system setting on a background thread, once per run.
#[cfg(target_os = "macos")]
fn prefetch() {
    READ.call_once(|| {
        #[cfg(not(test))]
        {
            // No thread, no setting: the strip zooms.
            let _ = std::thread::Builder::new().name("title-bar-setting".into()).spawn(|| {
                let action = match std::process::Command::new("/usr/bin/defaults").args(["read", "-g", "AppleActionOnDoubleClick"]).output() {
                    Ok(out) if out.status.success() => parse(&String::from_utf8_lossy(&out.stdout)),
                    // Absent (never changed) or unreadable: the default.
                    _ => DoubleClick::Zoom,
                };
                let _ = ACTION.set(action);
            });
        }
    });
}

/// What a double-click on the empty title bar asks of the window: the system setting, zoom until it
/// has been read, and always zoom outside macOS.
#[cfg(target_os = "macos")]
fn double_click_command(maximized: bool) -> Option<egui::ViewportCommand> {
    match ACTION.get().copied().unwrap_or(DoubleClick::Zoom) {
        DoubleClick::Zoom => Some(egui::ViewportCommand::Maximized(!maximized)),
        DoubleClick::Minimize => Some(egui::ViewportCommand::Minimized(true)),
        DoubleClick::Nothing => None,
    }
}

#[cfg(not(target_os = "macos"))]
fn double_click_command(maximized: bool) -> Option<egui::ViewportCommand> {
    Some(egui::ViewportCommand::Maximized(!maximized))
}

/// Makes the empty part of `rect` act as a title bar. Call it before drawing the strip's controls:
/// they sit on top and take their own clicks.
///
/// The area senses clicks only. A drag-sensing background would also receive drags that start
/// on a click-only control (egui gives clicks and drags to different widgets), so a drag is
/// detected here as a press on the empty area that has stopped being a click.
/// It takes no keyboard focus: Tab goes to the strip's controls.
///
/// Returns the empty area's response, for an accessible label or a tooltip.
pub fn empty_area(ui: &mut egui::Ui, rect: egui::Rect) -> egui::Response {
    #[cfg(target_os = "macos")]
    prefetch();
    let resp = ui.interact(rect, ui.scope_id().with("title_bar_empty"), egui::Sense::CLICK);
    let covered = ui.ctx().pointer_hover_pos().filter(|p| rect.contains(*p)).and_then(|p| ui.ctx().layer_id_at(p));
    let covered = covered.is_some_and(|top| covers(top, ui.layer_id(), resp.hovered()));
    let pass = ui.ctx().cumulative_pass_nr();
    ui.data_mut(|d| d.insert_temp(movable_id(), (pass, !covered)));
    // egui forgets which widget a press landed on once it can no longer be a click, so the press
    // is remembered (by its start time) while it still can.
    let armed = resp.id.with("drag_press");
    if ui.input(|i| i.viewport().fullscreen).unwrap_or(false) {
        ui.data_mut(|d| d.remove::<Option<f64>>(armed));
        return resp;
    }
    if resp.double_clicked() {
        let maximized = ui.input(|i| i.viewport().maximized).unwrap_or(false);
        if let Some(cmd) = double_click_command(maximized) {
            ui.ctx().send_viewport_cmd(cmd);
        }
    }
    let press = ui.input(|i| i.pointer.press_start_time());
    if resp.is_pointer_button_down_on() {
        ui.data_mut(|d| d.insert_temp(armed, press));
    }
    if press.is_some() && ui.input(|i| i.pointer.is_decidedly_dragging()) && ui.data(|d| d.get_temp::<Option<f64>>(armed)) == Some(press) {
        // Once per press: AppKit's drag loop takes the mouse-up, so egui may still see the button
        // down afterwards.
        ui.data_mut(|d| d.remove::<Option<f64>>(armed));
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    resp
}

/// Whether `top`, the topmost layer under the pointer, keeps a drag there from moving the window.
///
/// In the strip's own layer a control covers the empty area when the empty area is not hovered.
/// A `Middle` layer is an in-window panel lying over the strip (a floating dock, an
/// `egui::Window`). A layer above those (a modal's backdrop, a tooltip) leaves the window movable,
/// as AppKit's own title bar would be.
fn covers(top: egui::LayerId, strip: egui::LayerId, empty_hovered: bool) -> bool {
    if top == strip { !empty_hovered } else { top.order == egui::Order::Middle }
}

fn movable_id() -> egui::Id {
    egui::Id::unique("title_bar_window_movable")
}

/// Whether AppKit may move the window when a drag starts in the title-bar band: false while the
/// pointer is on one of the strip's controls or on an in-window panel over the strip, so pressing
/// and dragging there does not move the window. True when neither this pass nor the one before
/// drew a title bar.
#[cfg(any(target_os = "macos", test))]
pub fn window_movable(ctx: &egui::Context) -> bool {
    match ctx.data(|d| d.get_temp::<(u64, bool)>(movable_id())) {
        Some((pass, movable)) if ctx.cumulative_pass_nr().saturating_sub(pass) <= 1 => movable,
        _ => true,
    }
}

/// Sets the key window's `movable` flag from this pass's [`window_movable`]. Call it once per frame,
/// after the UI has run. `applied` holds the value last set, so AppKit is only called when it changes.
#[cfg(target_os = "macos")]
pub fn sync_movable(ctx: &egui::Context, applied: &mut Option<bool>) {
    let movable = window_movable(ctx);
    if *applied != Some(movable) {
        craft_window::mac::set_movable(movable, applied);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_defaults_output() {
        assert_eq!(parse("Maximize\n"), DoubleClick::Zoom);
        assert_eq!(parse("Minimize\n"), DoubleClick::Minimize);
        assert_eq!(parse("None\n"), DoubleClick::Nothing);
        for junk in ["", "Fill", "minimize", "1"] {
            assert_eq!(parse(junk), DoubleClick::Zoom, "{junk:?}");
        }
    }
}
