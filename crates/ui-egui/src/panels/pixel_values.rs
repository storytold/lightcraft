//! The strip under the histogram with the values of the pixel under the pointer (Window ▸ Pixel
//! Values): a swatch and the colour written as RGB, RGB %, HSL, HSB or Lab, chosen from its menu.
//!
//! The colour is read from the photo as rendered for the scopes ([`crate::panels::scopes`]): in the colour
//! space they measure in (sRGB unless chosen), cropped, the 3 × 3 pixels round the point averaged. RGB is
//! written as that space encodes it; HSL, HSB and Lab are of the colour as sRGB shows it. In a space other
//! than sRGB the readout's name says which.

use craft::theme::TypeRole;
use craft::ui::buttons::Button;
use craft::ui::contract::{Props as _, Show as _, ShowContainer as _, Trigger};
use craft::ui::controls::disclosure::DisclosureGlyph;
use craft::ui::menu::{Menu, MenuItem};
use egui::{Align2, Color32, Rect, Sense, Stroke, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_color::perceptual::{rgb_to_hsl, rgb_to_hsv, srgb_to_cielab};
use lightcraft_raster::scope::ScopeSpace;
use serde_json::json;

use crate::LightcraftApp;
use crate::state::PixelFormat;
use crate::theme::Tokens;

const HEIGHT: f32 = 30.0;
/// The line under the values that names their colour space when it isn't sRGB: what the strip grows by.
const SPACE_LINE: f32 = 16.0;

pub(crate) fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width();
    // the colour under the pointer, encoded in the space of the scopes' frame
    let color = crate::panels::scopes::hovered_color(app, ui.ctx(), id);
    // (a space other than sRGB is named whole on a line of its own under the values, so the panel's edge never cuts
    // it off; the strip keeps that height while such a space is chosen, so it doesn't jump as the pointer moves)
    let srgb = lightcraft_engine::pipeline::OutputSpace::Srgb;
    let named = app.ui.scope_space != srgb || color.is_some_and(|(_, of)| of != srgb);
    let (r, _) = ui.allocate_exact_size(vec2(w, HEIGHT + if named { SPACE_LINE } else { 0.0 }), Sense::hover());
    // the middle of the first line
    let line = r.top() + HEIGHT / 2.0;
    let p = ui.painter().clone();
    p.rect_filled(r, 0.0, t.field);
    p.line_segment([r.left_top(), r.right_top()], Stroke::new(1.0, t.divider));
    let live = crate::panels::detail::host::live(ui);
    let format = app.ui.pixel_format;
    // as wide as its label (measured, then shown at that width)
    let mut face = face(format);
    let ctx = ui.ctx().clone();
    let width = craft::ui::runtime::measure::run(&ctx, || face.measure_in(ui, craft::behavior::Proposal::Ideal)).x;
    let face_rect = Rect::from_min_size(pos2(r.left() + 8.0, line - 11.0), vec2(width, 22.0));
    let face = face.show_at(ui, face_rect);
    if live {
        crate::widgets::register_response("dropdown:pixelFormat", face_rect, &face.response);
    }
    let mut picked = None;
    Menu::new(crate::i18n::tr("Pixel value format").to_owned()).id_salt("pixel-format-menu").values().opened_by(&face.response, Trigger::Click).show(
        ui,
        |ui, _| {
            for f in PixelFormat::ALL {
                let row = MenuItem::new(crate::i18n::tr(f.label()).to_owned())
                    .id_salt(("pixel-format-item", f.label()))
                    .entry_checked(f == format)
                    .show(ui);
                if row.ran {
                    picked = Some(f);
                }
            }
        },
    );
    if live && let Some(f) = picked {
        let _ = app.run("view.pixelValues", json!({"format": f}));
    }
    // the swatch and the values, or what to do to get some
    let x = face_rect.right() + 12.0;
    let text = match color {
        Some((rgb, of)) => {
            let space = of.scope_space();
            let swatch = Rect::from_center_size(pos2(x + 6.0, line), vec2(12.0, 12.0));
            let [sr, sg, sb] = space.to_srgb8(rgb);
            p.rect_filled(swatch, 2.0, Color32::from_rgb(sr, sg, sb));
            p.rect_stroke(swatch, 2.0, Stroke::new(1.0, t.text_dim), egui::StrokeKind::Outside);
            let text = values_in(format, rgb, &space);
            p.text(pos2(swatch.right() + 8.0, line), Align2::LEFT_CENTER, &text, Tokens::role(ui, TypeRole::Body), t.text);
            if space.is_srgb() {
                text
            } else {
                // (which space, under the values: they mean nothing without it)
                p.text(
                    pos2(x, line + SPACE_LINE),
                    Align2::LEFT_CENTER,
                    crate::i18n::tr(super::scopes::space_short(of)),
                    Tokens::role(ui, TypeRole::Body),
                    t.text_dim,
                );
                crate::i18n::tr_format!("{values} in {space}", values = text, space = crate::i18n::tr(of.label()))
            }
        }
        None => {
            let hint = crate::i18n::tr("Point at the photo").to_string();
            p.text(pos2(x, line), Align2::LEFT_CENTER, &hint, Tokens::role(ui, TypeRole::Body), t.text_dim);
            hint
        }
    };
    if live {
        // a screen reader reads the values as the label they are
        let values_rect = Rect::from_min_max(pos2(x, r.top()), r.max);
        let _ =
            crate::panels::detail::host::target(ui, ("pixelValues", id), values_rect, crate::panels::detail::host::Target::new(text).hover_only());
        crate::widgets::register(ui, "pixelValues", values_rect);
    }
}

/// The format menu's face, showing `format`.
fn face(format: PixelFormat) -> Button<'static> {
    Button::new(crate::i18n::tr("Pixel value format"))
        .painted(crate::i18n::tr(format.label()).to_string())
        .trailing_icon(DisclosureGlyph::dropdown())
        .id_salt("pixel-format")
}

/// `v` rounded to a whole number, without a minus on a zero (a gray's Lab a and b come out a hair
/// below 0).
fn whole(v: f32) -> f32 {
    v.round() + 0.0
}

/// A hue in whole degrees, 0..360 (one that rounds up to 360 reads 0).
fn degrees(h: f32) -> f32 {
    whole(h).rem_euclid(360.0)
}

/// `rgb` (0..255, encoded in `space`) written in `format`: RGB as it is encoded, the rest of the colour as sRGB
/// shows it.
pub(crate) fn values_in(format: PixelFormat, rgb: [u8; 3], space: &ScopeSpace) -> String {
    let shown = space.to_srgb8(rgb);
    let c = shown.map(|v| f32::from(v) / 255.0);
    let c_enc = rgb.map(|v| f32::from(v) / 255.0);
    let pct = |v: f32| whole(v * 100.0);
    match format {
        PixelFormat::Rgb => {
            let [r, g, b] = rgb;
            crate::i18n::tr_format!("R {r}  G {g}  B {b}", r = r, g = g, b = b)
        }
        PixelFormat::RgbPercent => {
            let [r, g, b] = c_enc.map(|v| v * 100.0);
            crate::i18n::tr_format!("R {r:.1}%  G {g:.1}%  B {b:.1}%", r = r, g = g, b = b)
        }
        PixelFormat::Hsl => {
            let [h, s, l] = rgb_to_hsl(c);
            crate::i18n::tr_format!("H {h:.0}°  S {s:.0}%  L {l:.0}%", h = degrees(h), s = pct(s), l = pct(l))
        }
        PixelFormat::Hsb => {
            let [h, s, v] = rgb_to_hsv(c);
            crate::i18n::tr_format!("H {h:.0}°  S {s:.0}%  B {v:.0}%", h = degrees(h), s = pct(s), v = pct(v))
        }
        PixelFormat::Lab => {
            let [l, a, b] = srgb_to_cielab(c);
            crate::i18n::tr_format!("L {l:.0}  a {a:.0}  b {b:.0}", l = whole(l), a = whole(a), b = whole(b))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(format: PixelFormat, rgb: [u8; 3]) -> String {
        values_in(format, rgb, &ScopeSpace::SRGB)
    }

    /// The numbers in a readout, in order.
    fn numbers(s: &str) -> Vec<f32> {
        s.split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-')).filter_map(|w| w.parse().ok()).collect()
    }

    /// Each format writes the colour its own way: a warm orange reads as its channels, as their share
    /// of 255, as a hue near 30°, and with positive Lab a and b.
    #[test]
    fn each_format_writes_the_color() {
        let orange = [230u8, 130, 30];
        assert_eq!(numbers(&values(PixelFormat::Rgb, orange)), orange.map(f32::from));
        let percent = numbers(&values(PixelFormat::RgbPercent, orange));
        assert!(percent.iter().zip(orange).all(|(p, c)| (p - f32::from(c) / 2.55).abs() < 0.1), "{percent:?}");
        for f in [PixelFormat::Hsl, PixelFormat::Hsb] {
            let hue = numbers(&values(f, orange))[0];
            assert!((hue - 30.0).abs() <= 1.0, "{f:?}: {hue}");
        }
        let lab = numbers(&values(PixelFormat::Lab, orange));
        assert!(lab[1] > 0.0 && lab[2] > 0.0, "{lab:?}");
    }

    /// A gray reads no saturation and Lab a and b of 0, not "-0"; a red a hair short of 360° reads 0°.
    #[test]
    fn grays_and_reds_read_as_zero() {
        let gray = values(PixelFormat::Lab, [128, 128, 128]);
        assert!(!gray.contains('-') && numbers(&gray)[1..] == [0.0, 0.0], "{gray}");
        assert_eq!(numbers(&values(PixelFormat::Hsl, [128, 128, 128]))[1], 0.0, "a gray has no saturation");
        for f in [PixelFormat::Hsl, PixelFormat::Hsb] {
            let hue = numbers(&values(f, [255, 0, 1]))[0];
            assert!(hue < 1.0, "{f:?}: {hue}");
        }
    }
}
