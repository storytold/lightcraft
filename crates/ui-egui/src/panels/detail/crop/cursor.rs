//! Request the crop rotation pointer from the runtime that owns the window cursor.

use craft::behavior::{Cursor, CursorPriority, PaintedCursor};
use craft::ui::runtime::{cursor, env::Env};

pub(super) fn request(ctx: &egui::Context, turn: f32) -> Option<egui::CursorIcon> {
    let scale = ctx.native_pixels_per_point().unwrap_or_else(|| ctx.pixels_per_point() / ctx.zoom_factor());
    // Without an image target a painted request hides the real pointer and draws
    // at frame rate, so the caller paints the arrow into the frame instead. A
    // system hand would read as pan in Detail.
    if ctx.viewport_id() != egui::ViewportId::ROOT || !Env::of_root(ctx).view().shell().cursor_images(scale) {
        return None;
    }

    // Quantise only the artwork. Canonicalise the index before sin_cos so both
    // sides of atan2's wrap produce the exact same cache key.
    const DIRECTIONS: f32 = 64.0;
    const STEP: f32 = std::f32::consts::TAU / DIRECTIONS;
    let index = (turn / STEP).round().rem_euclid(DIRECTIONS);
    let (sin, cos) = (index * STEP).sin_cos();
    let arrow = PaintedCursor::turn(egui::vec2(-sin, cos));
    cursor::request(ctx, Cursor::Painted(arrow), CursorPriority::Tool);
    Some(egui::CursorIcon::Crosshair)
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft::host::target::{Backend, Os, Runtime, ShellInfo};
    use egui::{Context, CursorIcon, ViewportId};
    use std::sync::Arc;

    fn context(shell: ShellInfo) -> Context {
        let ctx = Context::default();
        let spec = craft::ui::InstallSpec::new(shell, Arc::new(craft::window::system::NoWindows));
        assert!(craft::ui::install(&ctx, spec).is_ok());
        ctx
    }

    fn frame(ctx: &Context, scale: f32, turn: Option<f32>) -> egui::PlatformOutput {
        let mut input = egui::RawInput::default();
        input.viewports.entry(ViewportId::ROOT).or_default().native_pixels_per_point = Some(scale);
        input.events.push(egui::Event::PointerMoved(egui::pos2(120.0, 80.0)));
        let mut out = ctx.run_ui(input, |ui| {
            let icon = turn.map_or(CursorIcon::Move, |t| request(ui.ctx(), t).unwrap_or(CursorIcon::None));
            ui.ctx().set_cursor_icon(icon);
        });
        out.textures_delta.clear();
        out.platform_output
    }

    #[test]
    fn rotation_uses_one_bitmap_across_the_angle_wrap() {
        let ctx = context(ShellInfo::default().runtime(Runtime::Native).backend(Backend::X11));
        let pi = std::f32::consts::PI;
        let a = frame(&ctx, 1.0, Some(1.5 * pi - 0.001));
        let b = frame(&ctx, 1.0, Some(-0.5 * pi + 0.001));
        assert!(a.cursor_image.zip(b.cursor_image).is_some_and(|(a, b)| Arc::ptr_eq(&a.rgba, &b.rgba)));
        let moved = frame(&ctx, 1.0, None);
        assert!(moved.cursor_image.is_none());
        assert_eq!(moved.cursor_icon, CursorIcon::Move);
    }

    #[test]
    fn rotation_leaves_the_arrow_to_the_frame_when_the_window_cannot_place_a_bitmap() {
        let native = ShellInfo::default().os(Os::Linux).runtime(Runtime::Native);
        let ctx = context(native.clone().backend(Backend::Wayland));
        assert!(frame(&ctx, 1.0, Some(0.0)).cursor_image.is_some());
        for scale in [1.25, 2.0] {
            let fallback = frame(&ctx, scale, Some(0.0));
            assert!(fallback.cursor_image.is_none());
            assert_eq!(fallback.cursor_icon, CursorIcon::None);
        }
        assert!(frame(&ctx, 1.0, Some(0.0)).cursor_image.is_some());
        let web = frame(&context(native.runtime(Runtime::Web)), 1.0, Some(0.0));
        assert!(web.cursor_image.is_none());
        assert_eq!(web.cursor_icon, CursorIcon::None);
    }
}
