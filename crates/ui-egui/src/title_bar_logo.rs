//! Runtime icon masking (astronomical-red and transparent-background), cached RGBA buffers,
//! cached UI textures, and cross-platform window-icon application for the window title-bar logo
//! (`TitleBarLogoMode`).
//!
//! No static pre-rendered alternate icon assets are shipped: both the astronomical-red and
//! transparent variants are derived dynamically at runtime from the existing embedded full-color
//! application icon PNGs and cached once per size.

use std::sync::OnceLock;

use craft::window::native::{NativeWindow, RgbaIcon, TitleBarIcon};
use egui::{ColorImage, Context, Id, TextureHandle, TextureId, TextureOptions};

use crate::state::TitleBarLogoMode;

/// Maximum red channel intensity (`0x99` → `#990000`) for astronomical red dark-adaptation icons.
pub const ASTRONOMICAL_RED_MAX: u8 = 153;

/// Embedded full-color 256×256 PNG used for native desktop window icons.
const WINDOW_ICON_PNG: &[u8] = include_bytes!("../../../assets/app-icon/hicolor/256x256/apps/ai.storyteller.lightcraft.png");

/// Embedded full-color 128×128 PNG used for Settings preview cards.
const PREVIEW_ICON_PNG: &[u8] = include_bytes!("../../../assets/app-icon/hicolor/128x128/apps/ai.storyteller.lightcraft.png");

/// Decoded or masked straight-alpha RGBA image cached in memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedRgba {
    /// Packed straight-alpha RGBA pixel bytes (`width * height * 4`, row-major top-down).
    pub rgba: Vec<u8>,
    /// Width in physical pixels.
    pub width: u32,
    /// Height in physical pixels.
    pub height: u32,
}

impl CachedRgba {
    /// Borrows this buffer as a validated [`RgbaIcon`] for `craft-window`.
    pub fn as_rgba_icon(&self) -> Option<RgbaIcon<'_>> {
        RgbaIcon::new(&self.rgba, self.width, self.height)
    }
}

/// Linear red-minus-blue chroma thresholds separating the neutral/cream lynx artwork (max `R - B`
/// is 19 on the warm cream fur `(239, 233, 220)`) from the amber background `(242, 165, 22)`
/// (`R - B == 220`). Because blending any neutral pixel `(k, k, k)` with amber gives
/// `R - B = 220 * t` linearly regardless of `k`, linear chroma avoids HSV saturation's
/// overestimation on dark anti-aliased fur edges.
const BG_CHROMA_LOW: f64 = 24.0;
const BG_CHROMA_HIGH: f64 = 214.0;

/// Rec. 709 luminance and RGB of the embedded icon's amber/yellow background (`rgb(242, 165, 22)`).
const BG_R: f64 = 242.0;
const BG_G: f64 = 165.0;
const BG_B: f64 = 22.0;
const BG_REFERENCE_LUMA: f64 = 0.2126 * BG_R + 0.7152 * BG_G + 0.0722 * BG_B;

/// Returns `0.0` for neutral/cream artwork pixels (white/cream/gray/black lynx fur), `1.0` for
/// warm amber background pixels, and a linear blend factor on anti-aliased boundary pixels.
fn background_blend(r: u8, g: u8, b: u8) -> f64 {
    if r >= g && g > b {
        let chroma = f64::from(r - b);
        ((chroma - BG_CHROMA_LOW) / (BG_CHROMA_HIGH - BG_CHROMA_LOW)).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Dynamically recolors the icon's warm yellow/amber background to astronomical red (`#990000`)
/// while keeping the neutral white/cream/gray/black lynx emblem untouched.
///
/// For each pixel `[R, G, B, A]`:
/// - Alpha `A` is preserved pixel-for-pixel so rounded corners and anti-aliased edges stay sharp.
/// - Neutral and warm-cream lynx pixels (`R - B <= 24`) are preserved verbatim so the cat stays
///   white/cream.
/// - Warm amber background pixels (`R >= G > B`, `R - B >= 214`) are mapped to pure astronomical
///   red (`R <= ASTRONOMICAL_RED_MAX`, `G = 0`, `B = 0`) proportional to their Rec. 709 luminance
///   relative to the amber background.
/// - Anti-aliased boundary pixels blend smoothly between the original pixel and astronomical red
///   using linear chroma weight so no yellow fringe remains around the ears or whiskers.
pub fn mask_astronomical_red(rgba: &[u8]) -> Vec<u8> {
    let (pixels, _) = rgba.as_chunks::<4>();
    let mut out = Vec::with_capacity(pixels.len() * 4);
    let max_red = f64::from(ASTRONOMICAL_RED_MAX);
    for &[r, g, b, a] in pixels {
        let t = background_blend(r, g, b);
        if t <= 0.0 {
            out.extend_from_slice(&[r, g, b, a]);
        } else {
            let luma = 0.2126 * f64::from(r) + 0.7152 * f64::from(g) + 0.0722 * f64::from(b);
            let bg_red = (max_red * (luma / BG_REFERENCE_LUMA)).clamp(0.0, max_red);
            let keep = 1.0 - t;
            let red = (f64::from(r) * keep + bg_red * t).round().clamp(0.0, 255.0) as u8;
            let green = (f64::from(g) * keep).round().clamp(0.0, 255.0) as u8;
            let blue = (f64::from(b) * keep).round().clamp(0.0, 255.0) as u8;
            out.extend_from_slice(&[red, green, blue, a]);
        }
    }
    out
}

/// Dynamically removes the icon's warm yellow/amber background to full transparency while keeping
/// the neutral white/cream/black lynx emblem in its original colors.
///
/// For each pixel `[R, G, B, A]`:
/// - Neutral and warm-cream lynx pixels (`R - B <= 24`) are preserved verbatim.
/// - Warm amber background pixels become fully transparent (`[0, 0, 0, 0]`).
/// - Anti-aliased boundary pixels unmix the amber background contribution using linear chroma
///   weight, zero RGB whenever output alpha rounds to `0`, and keep channels neutral-to-warm
///   (`R >= G >= B`) so no yellow halo or cyan/teal fringe appears on dark or light title bars.
pub fn mask_transparent(rgba: &[u8]) -> Vec<u8> {
    let (pixels, _) = rgba.as_chunks::<4>();
    let mut out = Vec::with_capacity(pixels.len() * 4);
    for &[r, g, b, a] in pixels {
        let t = background_blend(r, g, b);
        if t <= 0.0 {
            out.extend_from_slice(&[r, g, b, a]);
        } else if t >= 1.0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            let keep = 1.0 - t;
            let ua = (f64::from(a) * keep).round().clamp(0.0, 255.0) as u8;
            if ua == 0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let ur = ((f64::from(r) - t * BG_R) / keep).clamp(0.0, 255.0);
                let ug = ((f64::from(g) - t * BG_G) / keep).clamp(0.0, 255.0);
                let ub = ((f64::from(b) - t * BG_B) / keep).clamp(0.0, 255.0);
                let neutral = (ur + ug + ub) / 3.0;
                let ur = ur.max(neutral).min(255.0);
                let ug = ug.min(ur);
                let ub = ub.min(ug);
                out.extend_from_slice(&[ur.round() as u8, ug.round() as u8, ub.round() as u8, ua]);
            }
        }
    }
    out
}

fn decode_png_rgba(png: &[u8]) -> CachedRgba {
    match craft_image_codecs::decode_as(craft_image_codecs::Format::Png, png) {
        Ok(img) => {
            let rgba_img = img.convert(craft_image_codecs::ChannelLayout::Rgba, craft_image_codecs::SampleType::U8);
            let width = rgba_img.width();
            let height = rgba_img.height();
            CachedRgba { rgba: rgba_img.into_data(), width, height }
        }
        Err(_) => CachedRgba { rgba: Vec::new(), width: 0, height: 0 },
    }
}

/// Cached full-color 256×256 RGBA bytes decoded once from the embedded application icon PNG.
pub fn window_full_color_rgba() -> &'static CachedRgba {
    static CACHE: OnceLock<CachedRgba> = OnceLock::new();
    CACHE.get_or_init(|| decode_png_rgba(WINDOW_ICON_PNG))
}

/// Cached astronomical-red 256×256 RGBA bytes generated once at runtime from [`window_full_color_rgba`].
pub fn window_astronomical_red_rgba() -> &'static CachedRgba {
    static CACHE: OnceLock<CachedRgba> = OnceLock::new();
    CACHE.get_or_init(|| {
        let src = window_full_color_rgba();
        CachedRgba { rgba: mask_astronomical_red(&src.rgba), width: src.width, height: src.height }
    })
}

/// Cached transparent-background 256×256 RGBA bytes generated once at runtime from [`window_full_color_rgba`].
pub fn window_transparent_rgba() -> &'static CachedRgba {
    static CACHE: OnceLock<CachedRgba> = OnceLock::new();
    CACHE.get_or_init(|| {
        let src = window_full_color_rgba();
        CachedRgba { rgba: mask_transparent(&src.rgba), width: src.width, height: src.height }
    })
}

/// Cached full-color 128×128 RGBA bytes decoded once for Settings preview cards.
pub fn preview_full_color_rgba() -> &'static CachedRgba {
    static CACHE: OnceLock<CachedRgba> = OnceLock::new();
    CACHE.get_or_init(|| decode_png_rgba(PREVIEW_ICON_PNG))
}

/// Cached astronomical-red 128×128 RGBA bytes generated once at runtime for Settings preview cards.
pub fn preview_astronomical_red_rgba() -> &'static CachedRgba {
    static CACHE: OnceLock<CachedRgba> = OnceLock::new();
    CACHE.get_or_init(|| {
        let src = preview_full_color_rgba();
        CachedRgba { rgba: mask_astronomical_red(&src.rgba), width: src.width, height: src.height }
    })
}

/// Cached transparent-background 128×128 RGBA bytes generated once at runtime for Settings preview cards.
pub fn preview_transparent_rgba() -> &'static CachedRgba {
    static CACHE: OnceLock<CachedRgba> = OnceLock::new();
    CACHE.get_or_init(|| {
        let src = preview_full_color_rgba();
        CachedRgba { rgba: mask_transparent(&src.rgba), width: src.width, height: src.height }
    })
}

/// Cached full-color `Arc<egui::IconData>` for secondary top-level desktop viewports so taskbar
/// and switcher icons stay in full color regardless of the active [`TitleBarLogoMode`], while
/// keeping a stable `Arc` pointer so `egui::ViewportBuilder::patch` does not re-emit
/// `ViewportCommand::Icon` on every frame.
pub fn full_color_viewport_icon() -> std::sync::Arc<egui::IconData> {
    static ICON: OnceLock<std::sync::Arc<egui::IconData>> = OnceLock::new();
    ICON.get_or_init(|| {
        let src = window_full_color_rgba();
        std::sync::Arc::new(egui::IconData { rgba: src.rgba.clone(), width: src.width, height: src.height })
    })
    .clone()
}

/// Resolves `mode` to the cross-platform [`TitleBarIcon`] payload passed to `craft-window`.
pub fn title_bar_icon_for_mode(mode: TitleBarLogoMode) -> TitleBarIcon<'static> {
    match mode {
        TitleBarLogoMode::FullColor => TitleBarIcon::Default,
        TitleBarLogoMode::AstronomicalRed => window_astronomical_red_rgba().as_rgba_icon().map_or(TitleBarIcon::Default, TitleBarIcon::Custom),
        TitleBarLogoMode::Transparent => window_transparent_rgba().as_rgba_icon().map_or(TitleBarIcon::Default, TitleBarIcon::Custom),
    }
}

/// Applies `mode` to `native` through `craft-window`'s cross-platform title-bar icon API.
pub fn apply_to_native_window(native: &NativeWindow, mode: TitleBarLogoMode) -> bool {
    native.set_title_bar_icon(title_bar_icon_for_mode(mode))
}

/// Re-applies the active custom title-bar icon on `native` if another layer (such as `eframe`'s
/// lazy startup `AppTitleIconSetter`) overwrote `ICON_SMALL`. Clean no-op when intact or off Windows.
pub fn refresh_native_window(native: &NativeWindow) -> bool {
    native.refresh_title_bar_icon()
}

/// Cached UI texture handles for the full-color, astronomical-red, and transparent Settings preview cards.
#[derive(Clone)]
struct PreviewTextures {
    full_color: TextureHandle,
    astronomical_red: TextureHandle,
    transparent: TextureHandle,
}

/// Returns `(full_color, astronomical_red, transparent)` textures cached per `egui::Context` so
/// texture upload and masking execute once rather than on every frame.
pub(crate) fn preview_textures(ctx: &Context) -> Option<(TextureId, TextureId, TextureId)> {
    let key = Id::unique("lightcraft-title-bar-logo-preview-textures");
    if let Some(cached) = ctx.data(|d| d.get_temp::<PreviewTextures>(key)) {
        return Some((cached.full_color.id(), cached.astronomical_red.id(), cached.transparent.id()));
    }
    let full = preview_full_color_rgba();
    let red = preview_astronomical_red_rgba();
    let transparent = preview_transparent_rgba();
    if full.width == 0 || full.height == 0 || red.width == 0 || red.height == 0 || transparent.width == 0 || transparent.height == 0 {
        return None;
    }
    let full_img = ColorImage::from_rgba_unmultiplied([full.width as usize, full.height as usize], &full.rgba);
    let red_img = ColorImage::from_rgba_unmultiplied([red.width as usize, red.height as usize], &red.rgba);
    let transparent_img = ColorImage::from_rgba_unmultiplied([transparent.width as usize, transparent.height as usize], &transparent.rgba);
    let full_tex = ctx.load_texture("settings-logo-full-color", full_img, TextureOptions::LINEAR);
    let red_tex = ctx.load_texture("settings-logo-astronomical-red", red_img, TextureOptions::LINEAR);
    let transparent_tex = ctx.load_texture("settings-logo-transparent", transparent_img, TextureOptions::LINEAR);
    let ids = (full_tex.id(), red_tex.id(), transparent_tex.id());
    ctx.data_mut(|d| d.insert_temp(key, PreviewTextures { full_color: full_tex, astronomical_red: red_tex, transparent: transparent_tex }));
    Some(ids)
}
