//! Headless tests of the loupe's crop canvas when the render stays on the GPU: the photo must stay
//! visible.
//!
//! A render that stays on the GPU is shown from its native texture, and the egui texture is then a
//! 1 × 1 black placeholder (`Tex::show_native`). The loupe drew that placeholder instead of the
//! native texture, so the photo went black for as long as the drag lasted: a drag's draft is the
//! render that stays on the GPU (`Renderer::job_for`).

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::render::Slot;
use crate::softpaint::CpuTexture;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The id a GPU-resident render is shown under (the window's own texture).
const NATIVE: egui::TextureId = egui::TextureId::User(7);

fn crop_tool(lr: bool) -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    for (method, params) in [("ui.set", json!({"view": "detail"})), ("engine.execute", json!({"command": "panel.crop"}))] {
        let r = h.request(method, params, T);
        assert_eq!(r["ok"], true, "{r}");
    }
    if lr {
        let r = h.request("ui.clickWidget", json!({"id": "button:cropStyle-lightroom"}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.settle(SETTLE);
    h
}

/// The photo's own area on screen (the loupe's image rect), where the pixels must not go black.
fn photo_area(h: &Headless) -> egui::Rect {
    h.app.image_rect.expect("the photo on screen")
}

/// How much of the photo's middle is black: the share of the loupe's pixels that are (nearly) black.
fn black_share(im: &egui::ColorImage, rect: egui::Rect) -> f64 {
    // the middle of the photo, away from the crop grid drawn over its edges
    let rect = egui::Rect::from_center_size(rect.center(), rect.size() * 0.6);
    let mut black = 0usize;
    let mut total = 0usize;
    let x0 = rect.left().max(0.0).floor() as usize;
    let y0 = rect.top().max(0.0).floor() as usize;
    let x1 = (rect.right().min(im.size[0] as f32)).ceil() as usize;
    let y1 = (rect.bottom().min(im.size[1] as f32)).ceil() as usize;
    for y in y0..y1 {
        for x in x0..x1 {
            let c = im.pixels[y * im.size[0] + x];
            total += 1;
            if c.r() < 12 && c.g() < 12 && c.b() < 12 {
                black += 1;
            }
        }
    }
    if total == 0 { 0.0 } else { black as f64 / total as f64 }
}

/// How much of a small patch at the middle of the photo is white (the native fixture is): the
/// photo must be drawn there, not just be not black.
fn white_share(im: &egui::ColorImage, rect: egui::Rect) -> f64 {
    let rect = egui::Rect::from_center_size(rect.center(), rect.size() * 0.2);
    let (mut white, mut total) = (0usize, 0usize);
    let x0 = rect.left().max(0.0).floor() as usize;
    let y0 = rect.top().max(0.0).floor() as usize;
    let x1 = (rect.right().min(im.size[0] as f32)).ceil() as usize;
    let y1 = (rect.bottom().min(im.size[1] as f32)).ceil() as usize;
    for y in y0..y1 {
        for x in x0..x1 {
            let c = im.pixels[y * im.size[0] + x];
            total += 1;
            if c.r() > 230 && c.g() > 230 && c.b() > 230 {
                white += 1;
            }
        }
    }
    if total == 0 { 0.0 } else { white as f64 / total as f64 }
}

/// Put the loupe's render in the state a GPU-resident render leaves it in: the picture lives in a
/// native texture and the egui texture holds a 1 × 1 black placeholder (see `Tex::show_native`).
fn make_the_render_live_on_the_gpu(h: &mut Headless) {
    h.view.textures.insert(NATIVE, CpuTexture::linear(Arc::new(egui::ColorImage::filled([4, 4], egui::Color32::WHITE))));
    let Some(tex) = h.app.renderer.textures.get_mut(&Slot::Main) else { panic!("the loupe has a render") };
    let egui_id = egui::TextureHandle::id(&tex.tex);
    tex.native = Some(NATIVE);
    tex.tex.set(egui::ColorImage::filled([1, 1], egui::Color32::BLACK), egui::TextureOptions::LINEAR);
    // the painter reads the mirror of the context's textures, not the context
    h.view.textures.insert(egui_id, CpuTexture::linear(Arc::new(egui::ColorImage::filled([1, 1], egui::Color32::BLACK))));
}

/// Draw a frame with the loupe's render living on the GPU (a render that arrives meanwhile would
/// take the slot back, so the state is put in again until it holds for a whole frame).
fn draw_the_gpu_resident_render(h: &mut Headless) {
    for _ in 0..4 {
        make_the_render_live_on_the_gpu(h);
        h.step();
        if h.app.renderer.textures.get(&Slot::Main).is_some_and(|t| t.native.is_some()) {
            return;
        }
    }
    panic!("the loupe's render did not stay on the GPU");
}

/// The loupe draws a GPU-resident render from its native texture: the black placeholder the egui
/// texture holds then must not be stretched over the photo (the loupe went black while the crop
/// was dragged).
#[test]
fn the_loupe_draws_a_gpu_resident_render_from_its_native_texture() {
    for lr in [false, true] {
        let mut h = crop_tool(lr);
        let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.25, 0.25, 0.75, 0.75]}}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        draw_the_gpu_resident_render(&mut h);
        let im = h.paint();
        let black = black_share(&im, photo_area(&h));
        assert!(black < 0.5, "lr={lr}: the loupe drew the black placeholder instead of the native texture (black share {black})");
        let white = white_share(&im, photo_area(&h));
        assert!(white > 0.5, "lr={lr}: the native texture is not drawn (white share {white})");
    }
}

/// The same in the middle of a drag: the draft that stays on the GPU is what the loupe shows.
#[test]
fn the_loupe_draws_a_gpu_resident_draft_from_its_native_texture() {
    for lr in [false, true] {
        let mut h = crop_tool(lr);
        let r = h.request("engine.execute", json!({"command": "crop.set", "params": {"rect": [0.25, 0.25, 0.75, 0.75]}}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        // a drag inside the crop box, with the button still down
        let r = h.request(
            "ui.pointer",
            json!({"events": [{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.55, "y": 0.5}, {"kind": "drag", "x": 0.6, "y": 0.5}]}),
            T,
        );
        assert_eq!(r["ok"], true, "{r}");
        draw_the_gpu_resident_render(&mut h);
        assert!(h.app.gesture.is_some(), "lr={lr}: the crop drag is live when painting");
        assert!(h.app.session.interaction.is_some(), "lr={lr}: the drag's interaction is open when painting");
        let im = h.paint();
        let black = black_share(&im, photo_area(&h));
        assert!(black < 0.5, "lr={lr}: the loupe drew the black placeholder instead of the native texture while dragging (black share {black})");
        let white = white_share(&im, photo_area(&h));
        assert!(white > 0.5, "lr={lr}: the native texture is not drawn while dragging (white share {white})");
    }
}

/// A headless screenshot of a GPU-resident render whose pixels cannot be read back is reported as
/// failed, not saved without the photo (#6665).
#[test]
fn a_screenshot_that_cannot_read_the_gpu_render_back_fails() {
    let mut h = crop_tool(false);
    // the path a windowed app takes for `ui.screenshot {"headless": true}`
    h.app.headless_host = false;
    let ctx = h.view.ctx.clone();
    let (reply, answer) = std::sync::mpsc::channel();
    h.app.admit_shot(&ctx, None, true, reply).unwrap();
    for shot in &mut h.app.pending_screenshots {
        (shot.admitted_passes, shot.not_before_ms, shot.force_ms) = (0, 0.0, 0.0);
    }
    // no window texture stands behind this id, so reading it back yields nothing
    let tex = h.app.renderer.textures.get_mut(&Slot::Main).expect("the loupe has a render");
    (tex.native, tex.pixels) = (Some(NATIVE), None);
    h.app.issue_screenshots(&ctx);
    let r = answer.try_recv().expect("the screenshot is answered");
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().is_some_and(|e| e.contains("incomplete capture")), "{r}");
}
