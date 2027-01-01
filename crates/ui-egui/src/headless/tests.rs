/// A raw photo is offered the AI Denoise switch with no set-up and one click turns it on with the built-in
/// denoiser; Settings still offers installing a model, and a photo that is not raw is not offered it.
#[test]
fn detail_offers_ai_denoise_for_raw_photos_without_any_set_up() {
    use crate::state::Dialog;
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let dir = std::env::temp_dir().join(format!("lc-ui-denoise-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    h.app.session.set_denoise_models_dir(Some(dir.join("denoise-models")));
    // a raw photo (its file need not exist: nothing here reads it)
    let id = PhotoId(h.app.session.catalog.photos().map(|p| p.id.0).max().unwrap_or(0) + 1);
    let mut raw = Photo::new(
        id,
        Source::File { path: dir.join("IMG_1.dng").to_string_lossy().into_owned() },
        "IMG_1.dng",
        "DNG",
        6000,
        4000,
        "2026-10-01T00:00:00",
    );
    raw.kind = MediaKind::Raw;
    h.app.session.commit("setup", Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    let widgets = |h: &mut Headless| h.request("ui.widgets", json!({}), t).to_string();
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0]}}), t);
    h.request("ui.set", json!({"view": "detail"}), t);
    h.app.ui.open_sections = vec!["detail".to_string()];
    h.settle(SETTLE);
    h.step();
    h.step();
    let w = widgets(&mut h);
    assert!(w.contains("\"denoise:enabled\"") && !w.contains("\"denoise:setup\""), "a raw photo is offered the switch, with no set-up: {w}");
    // One click turns it on with the built-in denoiser: nothing to install first.
    let r = h.request("ui.clickWidget", json!({"id": "denoise:enabled"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(h.app.ui.dialog, None);
    assert!(h.app.session.develop_of(id).is_some_and(|d| d.enhance.denoise_enabled()));
    assert_eq!(h.app.session.execute("denoise.status", &json!({})).unwrap()["model"]["id"], "builtin");
    // Settings still offers installing a model of one's own.
    h.app.ui.dialog = Some(Dialog::Settings { tab: "denoise".into() });
    h.settle(SETTLE);
    let listed = h.app.session.execute("denoise.models.list", &json!({})).unwrap();
    let shown = listed["models"].as_array().unwrap();
    let offers: Vec<_> = lightcraft_denoise::known::all().into_iter().filter(|model| model.download.is_some()).collect();
    assert_eq!(shown.len(), offers.len(), "{listed}");
    let w = widgets(&mut h);
    for model in offers {
        assert!(w.contains(&format!("\"denoise:download:{}\"", model.manifest.id)), "{w}");
    }
    assert!(w.contains("\"denoise:installFile\""));
    h.app.ui.dialog = None;
    // a photo that is not raw: no offer
    h.request(
        "engine.execute",
        json!({"command": "library.select", "params": {"ids": [h.app.session.catalog.photos().find(|p| p.id != id).unwrap().id.0]}}),
        t,
    );
    h.settle(SETTLE);
    h.step();
    h.step();
    assert_eq!(h.app.session.denoise_photo_state(h.app.session.active().unwrap()), lightcraft_engine::denoise::PhotoState::NotApplicable);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Install from file… with a model the engine rejects says why in the AI Denoise section (#1381), instead of
/// leaving the button looking dead.
#[test]
fn a_rejected_model_file_says_why_in_settings() {
    use crate::state::Dialog;
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let dir = std::env::temp_dir().join(format!("lc-ui-denoise-rejected-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    h.app.session.set_denoise_models_dir(Some(dir.join("denoise-models")));
    // without the runtime the button is disabled (the workspace build turns it on through the desktop app)
    if h.app.session.execute("denoise.models.list", &json!({})).unwrap()["runtime"] != true {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    // another app's model folder: the .onnx with that app's model.json, and no denoise-model.json
    let onnx = dir.join("rawdenoise.onnx");
    std::fs::write(&onnx, b"not a model").unwrap();
    std::fs::write(dir.join("model.json"), br#"{"name": "rawdenoise", "scale": 2}"#).unwrap();
    let picked = onnx.to_string_lossy().into_owned();
    h.app.services.pick_denoise_model = Some(Box::new(move |_| vec![picked.clone()]));
    h.app.ui.dialog = Some(Dialog::Settings { tab: "denoise".into() });
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "denoise:installFile"}), t);
    assert_eq!(r["ok"], true, "{r}");
    // the file is checked on a worker thread
    assert!(h.step_until(SETTLE, |h| h.app.tasks.is_empty()));
    h.step();
    h.step();
    assert_eq!(h.app.ui.dialog, Some(Dialog::Settings { tab: "denoise".into() }));
    let painted = h.painted_text();
    assert!(
        painted
            .iter()
            .any(|s| s.starts_with("No denoise-model.json beside this .onnx file. The model.json there") && s.ends_with("(see docs/denoise.md)")),
        "{painted:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The file picked with Install from file… is checked off the UI thread (#6457): frames go on meanwhile and say so, a
/// second pick waits, and the terms open when the check ends, but only while Settings ▸ AI Denoise is still open.
#[test]
fn a_picked_model_file_is_checked_without_holding_the_window() {
    use crate::state::Dialog;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let dir = tempfile::tempdir().unwrap();
    h.app.session.set_denoise_models_dir(Some(dir.path().join("denoise-models")));
    // without the runtime the button is disabled (the workspace build turns it on through the desktop app)
    if h.app.session.execute("denoise.models.list", &json!({})).unwrap()["runtime"] != true {
        return;
    }
    let onnx = dir.path().join("mine.onnx");
    std::fs::write(&onnx, b"weights").unwrap();
    let manifest = json!({
        "id": "mine", "name": "Mine", "version": "1", "domain": "bayerToRgb", "tile": 512, "overlap": 64, "gain": {"kind": "none"},
        "sha256": lightcraft_denoise::hash::sha256_file(&onnx).unwrap(),
    });
    std::fs::write(dir.path().join("denoise-model.json"), manifest.to_string()).unwrap();
    let picks = Arc::new(AtomicUsize::new(0));
    let (counted, picked) = (picks.clone(), onnx.to_string_lossy().into_owned());
    h.app.services.pick_denoise_model = Some(Box::new(move |_| {
        counted.fetch_add(1, Ordering::Relaxed);
        vec![picked.clone()]
    }));
    let settings = Some(Dialog::Settings { tab: "denoise".into() });
    let click = |h: &mut Headless| {
        let r = h.request("ui.clickWidget", json!({"id": "denoise:installFile"}), t);
        assert_eq!(r["ok"], true, "{r}");
    };

    h.app.ui.dialog = settings.clone();
    h.settle(SETTLE);
    let (release, hold) = std::sync::mpsc::channel();
    h.app.caches.denoise.hold_check = Some(hold);
    click(&mut h);
    h.step();
    assert_eq!(h.app.ui.dialog, settings, "the check has not ended");
    assert!(h.painted_text().iter().any(|s| s == "Checking…"), "{:?}", h.painted_text());
    click(&mut h);
    assert_eq!(picks.load(Ordering::Relaxed), 1, "no second pick while a file is checked");
    release.send(()).unwrap();
    assert!(h.step_until(SETTLE, |h| h.app.tasks.is_empty()));
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::DenoiseModel { info, .. }) if info["model"]["id"] == "mine"), "{:?}", h.app.ui.dialog);

    // Settings left for another dialog during the check: that one stays
    h.app.ui.dialog = settings.clone();
    h.settle(SETTLE);
    let (release, hold) = std::sync::mpsc::channel();
    h.app.caches.denoise.hold_check = Some(hold);
    click(&mut h);
    assert_eq!(picks.load(Ordering::Relaxed), 2);
    h.app.ui.dialog = Some(Dialog::About);
    release.send(()).unwrap();
    assert!(h.step_until(SETTLE, |h| h.app.tasks.is_empty()));
    assert_eq!(h.app.ui.dialog, Some(Dialog::About));
    assert!(h.app.ui.toast.is_some(), "how the check ended is said");

    // another library opened during a check that refuses the file: a toast says so there too
    std::fs::write(&onnx, b"other weights").unwrap();
    h.app.ui.dialog = settings.clone();
    h.settle(SETTLE);
    let (release, hold) = std::sync::mpsc::channel();
    h.app.caches.denoise.hold_check = Some(hold);
    click(&mut h);
    h.app.session.open_library(dir.path().join("Other"), false).unwrap();
    h.app.ui.toast = None;
    release.send(()).unwrap();
    assert!(h.step_until(SETTLE, |h| h.app.tasks.is_empty()));
    assert_eq!(h.app.ui.dialog, settings);
    assert!(h.app.ui.toast.is_some(), "the refusal is said in the library open now");
}

use super::*;
use std::sync::Arc;

#[test]
fn denoise_manifest_help_copies_a_valid_example() {
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    assert_eq!(h.request("engine.execute", json!({"command": "app.language.english"}), t)["ok"], true);
    let dir = std::env::temp_dir().join(format!("lc-manifest-help-{}", std::process::id()));
    h.app.session.set_denoise_models_dir(Some(dir));
    h.app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "denoise".into() });
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "denoise:manifestHelp"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.painted_text().iter().any(|s| s.contains("Save denoise-model.json")));
    h.request("ui.scroll", json!({"dy": -500.0}), t);
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "denoise:copyManifestExample"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let manifest = lightcraft_denoise::manifest::parse(h.view.clipboard.as_bytes()).unwrap();
    assert_eq!(manifest.id, "my-bayer-model");
}

/// The pretend host has a clipboard, as a desktop does: text the UI copies lands in it, and a
/// cut, copy or paste request (from a context menu) comes back as that event on the next frame.
#[test]
fn the_headless_host_has_a_clipboard() {
    let mut view = HeadlessView::new();
    let raw = || HeadlessView::raw_input(egui::vec2(200.0, 100.0), 1.0, 0.0, vec![]);
    view.run(raw(), |ui| ui.ctx().copy_text("Lisbon".into()));
    assert_eq!(view.clipboard, "Lisbon");
    for (command, event) in [
        (ViewportCommand::RequestPaste, egui::Event::Paste("Lisbon".into())),
        (ViewportCommand::RequestCopy, egui::Event::Copy),
        (ViewportCommand::RequestCut, egui::Event::Cut),
    ] {
        // (the event is the next frame's input; the framework's key stage then takes clipboard events out of egui's
        // input as edit commands, so the host's side is what is checked)
        view.run(raw(), |ui| ui.ctx().send_viewport_cmd(command.clone()));
        assert!(view.owed.contains(&event), "{command:?}: {:?}", view.owed);
        view.run(raw(), |_| {});
        assert!(view.owed.is_empty(), "delivered once");
    }
    // an empty clipboard pastes nothing, as a desktop host does
    view.clipboard.clear();
    view.run(raw(), |ui| ui.ctx().send_viewport_cmd(ViewportCommand::RequestPaste));
    assert!(!view.owed.iter().any(|e| matches!(e, egui::Event::Paste(_))), "{:?}", view.owed);
}

/// Waiting on a render gives it the CPU: `settle` and `step_until` draw a frame each time a render
/// finishes or [`BUSY_PAUSE`] passes, not one frame after another (#3981).
#[test]
fn waits_pace_their_frames_while_a_render_is_out() {
    let app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [800.0, 600.0], 1.0);
    // a render that never finishes
    h.app.renderer.force_in_flight_for_test(1);
    let limit = Duration::from_millis(300);
    for wait in ["settle", "step_until"] {
        assert!(h.busy(), "{wait}: the render is still out");
        let (frames, t0) = (h.frames(), Instant::now());
        let done = if wait == "settle" { h.settle(limit) } else { h.step_until(limit, |_| false) };
        let (ran, took) = (h.frames() - frames, t0.elapsed());
        assert!(!done, "{wait}: nothing finished");
        // one frame per pause at most, and one more for the frame that found the limit passed
        let paced = (took.as_millis() / BUSY_PAUSE.as_millis()) as u64 + 2;
        assert!(ran <= paced, "{wait}: {ran} frames in {took:?}, at most {paced} paced ones");
    }
}

#[test]
fn screenshot_dimensions_are_checked_before_layout() {
    assert_eq!(viewport_pixels([1600.0, 1000.0], 2.0).unwrap(), [3200, 2000]);
    assert_eq!(viewport_pixels([345.0, 200.0], 0.9).unwrap(), [311, 180]);
    // The largest accepted surface is exactly the 128 MiB screenshot budget (32 Mi pixels).
    assert_eq!(viewport_pixels([16384.0, 2048.0], 1.0).unwrap(), [16384, 2048]);
    assert_eq!(viewport_pixels([5792.0, 5792.0], 1.0).unwrap(), [5792, 5792]);
    for (size, scale) in [
        ([f32::NAN, 10.0], 1.0),
        ([10.0, f32::INFINITY], 1.0),
        ([10.0, 10.0], f32::INFINITY),
        ([10.0, 10.0], f32::NAN),
        ([10.0, 10.0], 0.0),
        ([0.0, 10.0], 1.0),
        ([10.0, 10.0], 0.01),
        ([16384.0, 2049.0], 1.0),
        ([8000.0, 8000.0], 1.0),
        ([5793.0, 5793.0], 1.0),
        ([9000.0, 9000.0], 1.0),
        ([9000.0, 100.0], 2.0),
    ] {
        assert!(viewport_pixels(size, scale).is_err(), "{size:?} at {scale}");
    }
    let raw = HeadlessView::raw_input(egui::vec2(f32::INFINITY, 10.0), 1.0, 0.0, vec![]);
    assert_eq!(raw.screen_rect.unwrap().size(), egui::vec2(1600.0, 1000.0));
}

#[test]
fn ui_zoom_preserves_host_pixels_and_scales_layout() {
    for (size, scale, expected) in
        [(egui::vec2(400.0, 240.0), 1.0, [400, 240]), (egui::vec2(345.0, 200.0), 0.9, [311, 180]), (egui::vec2(400.0, 240.0), 2.0, [800, 480])]
    {
        let mut view = HeadlessView::new();
        for frame in 0..9 {
            // the interface scale changes between frames (Cmd+Plus / Cmd+Minus are the
            // photo's zoom, issue #566: egui's own keyboard zoom is off)
            match frame {
                1 => view.ctx.set_zoom_factor(1.1),
                5 => view.ctx.set_zoom_factor(1.0),
                _ => {}
            }
            let raw = HeadlessView::raw_input(size, scale, frame as f64 / 60.0, vec![]);
            view.run(raw, |ui| {
                ui.label("UI zoom changes layout, keeping the host viewport size");
            });
            assert_eq!(view.size_px(), expected, "frame {frame} at scale {scale}");
            assert_eq!(view.paint(&HashMap::new()).size, expected);
            if frame == 4 {
                assert!(view.ctx.zoom_factor() > 1.0);
                assert!(view.ctx.content_rect().width() < size.x);
            }
            if frame == 8 {
                assert!(view.ctx.zoom_factor() < 1.01);
            }
        }
    }
}

#[test]
fn shadow_capture_matches_thumbnails_uploaded_before_the_request() {
    use crate::softpaint::TextureSource;

    let mut h = demo([900.0, 600.0]);
    h.app.ui.settings.gpu = false;
    h.app.renderer.host_mirrors_textures = false; // exercise the desktop retention policy
    assert!(h.step_until(SETTLE, |h| h.app.renderer.thumb_textures() > 0));
    assert!(h.settle(SETTLE));

    // The host saw the original uploads. The desktop shadow has to reconstruct them.
    let uploaded: HashMap<_, _> =
        h.app.renderer.textures.values().filter_map(|t| h.view.textures.texture(t.id()).map(|image| (t.id(), image.clone()))).collect();
    let shot = h.app.headless_screenshot(&h.view.ctx, true).unwrap();
    let shadow = h.app.shadow.as_ref().unwrap();
    let expected = shadow.paint(&uploaded);
    assert!(expected.pixels != shadow.paint(&HashMap::new()).pixels, "the frame must show a previously uploaded photo");
    assert!(shot.pixels == expected.pixels, "the captured grid differs from the original uploads");
}

#[test]
fn shadow_screenshot_keeps_the_zoomed_hosts_size_and_scale() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
    app.ui.settings.gpu = false;
    let mut h = Headless::new(app, [480.0, 320.0], 2.0);
    let t = Duration::from_secs(5);
    h.view.ctx.set_zoom_factor(1.1);
    assert_eq!(h.request("ui.inspect", json!({}), t)["ok"], true);
    assert!(h.view.ctx.zoom_factor() > 1.0);
    let main = h.view.ctx.clone();
    let screenshot = h.app.headless_screenshot(&main, true).unwrap();
    assert_eq!(screenshot.size, [960, 640]);
    let shadow = h.app.shadow.as_ref().unwrap();
    assert!((shadow.ctx.pixels_per_point() - main.pixels_per_point()).abs() < 0.001);
    assert!((shadow.ctx.content_rect().width() - main.content_rect().width()).abs() < 0.1);
}

#[test]
fn control_resize_uses_effective_points_after_ui_zoom() {
    for scale in [0.9, 1.0, 2.0] {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        app.ui.settings.gpu = false;
        let mut h = Headless::new(app, [480.0, 320.0], scale);
        let t = Duration::from_secs(5);
        assert_eq!(h.request("ui.zoomFactor", json!({"factor": 1.1}), t)["ok"], true);
        h.step();
        assert!(h.view.ctx.zoom_factor() > 1.0);
        let native_size = resized_viewport([320.0, 240.0], scale, h.view.ctx.zoom_factor()).unwrap();
        let expected = native_viewport_pixels([native_size.x, native_size.y], scale).unwrap();
        assert_eq!(h.request("ui.resize", json!({"width": 320, "height": 240}), t)["ok"], true);
        assert_eq!(h.view.size_px(), expected);
        assert!((h.view.ctx.content_rect().width() - 320.0).abs() < 0.1);
        let main = h.view.ctx.clone();
        assert_eq!(h.app.headless_screenshot(&main, true).unwrap().size, expected);
    }
}

#[test]
fn control_resize_keeps_a_minimum_width_after_zooming_out() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
    app.ui.settings.gpu = false;
    let mut h = Headless::new(app, [480.0, 320.0], 1.0);
    h.view.ctx.set_zoom_factor(0.5);
    let t = Duration::from_secs(5);
    assert_eq!(h.request("ui.resize", json!({"width": 1, "height": 120}), t)["ok"], true);
    assert_eq!(h.size, egui::vec2(0.5, 60.0));
    assert_eq!(h.view.size_px(), [1, 60]);
    assert!((h.view.ctx.content_rect().width() - 1.0).abs() < 0.01);
    let main = h.view.ctx.clone();
    assert_eq!(h.app.headless_screenshot(&main, true).unwrap().size, [1, 60]);
}

#[test]
fn control_resize_rounds_in_native_points_after_a_fractional_zoom_out() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
    app.ui.settings.gpu = false;
    let mut h = Headless::new(app, [480.0, 320.0], 0.9);
    let t = Duration::from_secs(5);
    h.view.ctx.set_zoom_factor(0.9);
    h.step();
    assert!((h.view.ctx.zoom_factor() - 0.9).abs() < 0.001);
    assert_eq!(h.request("ui.resize", json!({"width": 150, "height": 150}), t)["ok"], true);
    assert_eq!(h.size, egui::vec2(135.0, 135.0));
    assert_eq!(h.view.size_px(), [122, 122]);
    assert!((h.view.ctx.content_rect().width() - 150.0).abs() < 0.01);
    let main = h.view.ctx.clone();
    assert_eq!(h.app.headless_screenshot(&main, true).unwrap().size, [122, 122]);
}

/// The offscreen capture draws the window as it is: with its theme, its sizes and its language. `fork_into` copies
/// the memory the controls are laid out from, but not the frame input the window sets each pass, so the shadow
/// installs the window's own input instead of drawing the framework's fallback root (light, default sizes, English).
#[test]
fn a_headless_capture_draws_with_the_windows_own_theme_and_language() {
    let mut h = demo([1200.0, 800.0]);
    h.app.ui.settings.gpu = false;
    h.app.ui.settings.appearance_mode = crate::state::AppearanceMode::Dark;
    h.app.ui.language = crate::i18n::Locale::Fr;
    h.settle(SETTLE);
    let main = h.view.ctx.clone();
    assert!(crate::theme::current(&main).is_some_and(|kind| kind.is_dark()), "the window draws dark, so its framework controls must too");
    assert!(h.app.headless_screenshot(&main, true).is_some(), "the capture renders");
    let shadow = h.app.shadow.as_ref().expect("the capture keeps its shadow");
    let window = craft::ui::runtime::env::Env::of_root(&main);
    let capture = craft::ui::runtime::env::Env::of_root(&shadow.ctx);
    assert_eq!(capture.view().mode(), window.view().mode(), "the capture draws the framework's controls in the window's mode");
    let french = crate::i18n::framework_host(crate::i18n::Locale::Fr).expect("French has the framework's words");
    let host = capture.view().host().expect("the capture gives the framework the window's words");
    assert!(std::sync::Arc::ptr_eq(host, &french), "the capture draws the framework's words in the window's language");
}

#[test]
fn invalid_control_resize_preserves_the_headless_viewport() {
    let app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
    let mut h = Headless::new(app, [480.0, 320.0], 2.0);
    h.app.ui.settings.gpu = false;
    h.step();
    let size = h.size;
    let rejected = h.request("ui.resize", json!({"width": 9000, "height": 8000}), Duration::from_secs(5));
    assert_eq!(rejected["ok"], false, "{rejected}");
    assert_eq!(h.size, size);
    for bad in [json!({"width": "320", "height": 240}), json!({"width": 320, "height": null}), json!({"width": true})] {
        let rejected = h.request("ui.resize", bad, Duration::from_secs(5));
        assert_eq!(rejected["ok"], false, "{rejected}");
        assert_eq!(h.size, size);
    }
    let accepted = h.request("ui.resize", json!({"width": 320, "height": 240}), Duration::from_secs(5));
    assert_eq!(accepted["ok"], true, "{accepted}");
    assert_eq!(h.size, egui::vec2(320.0, 240.0));
    assert_eq!(h.view.size_px(), [640, 480]);
}

/// Generous: renders are slow when the machine is loaded (parallel builds), and a timed-out
/// settle would show a half-rendered UI.
const SETTLE: Duration = Duration::from_secs(120);

fn demo(size: [f32; 2]) -> Headless {
    let services = crate::Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    Headless::new(app, size, 1.0)
}

/// Agents cut, copy and paste in a text field as the system does for ⌘X / ⌘C / ⌘V
/// (`ui.clipboard`), and `ui.inspect` → `copied` says what the UI last copied.
#[test]
fn agents_cut_copy_and_paste_in_text_fields() {
    let mut h = demo([1200.0, 760.0]);
    let t = Duration::from_secs(10);
    let ask = |h: &mut Headless, method: &str, params: serde_json::Value| {
        let r = h.request(method, params.clone(), t);
        assert_eq!(r["ok"], true, "{method} {params}: {r}");
        h.step();
        h.step();
        r
    };
    h.settle(SETTLE);
    ask(&mut h, "ui.clickWidget", json!({"id": "field:search"}));
    ask(&mut h, "ui.text", json!({"text": "wedding"}));
    ask(&mut h, "ui.key", json!({"key": "a", "cmd": true}));
    ask(&mut h, "ui.clipboard", json!({"action": "copy"}));
    assert_eq!(ask(&mut h, "ui.inspect", json!({}))["result"]["copied"], "wedding");
    ask(&mut h, "ui.clipboard", json!({"action": "cut"}));
    assert_eq!(h.app.ui.search, "");
    ask(&mut h, "ui.clipboard", json!({"action": "paste", "text": "travel"}));
    assert_eq!(h.app.ui.search, "travel");
    let r = h.request("ui.clipboard", json!({"action": "shred"}), t);
    assert_eq!(r["ok"], false, "an unknown action is refused: {r}");
}

/// `ui.clipboard` acts in a text field: with none focused it is refused, rather than doing
/// what ⌘V does there on one platform (paste edit settings) and nothing on another.
#[test]
fn the_clipboard_method_needs_a_text_field() {
    let mut h = demo([1200.0, 760.0]);
    let t = Duration::from_secs(10);
    h.settle(SETTLE);
    let undo = h.app.session.undo.len();
    for action in ["copy", "paste"] {
        let r = h.request("ui.clipboard", json!({"action": action, "text": "travel"}), t);
        assert_eq!(r["ok"], false, "{action}: {r}");
        assert!(r["error"].as_str().is_some_and(|e| e.contains("text field")), "{r}");
    }
    h.settle(SETTLE);
    assert_eq!(h.app.session.undo.len(), undo, "nothing was pasted");
}

/// `ui.clickWidget` right-clicks with `button: "right"`, as `ui.click` does (MCP `click`
/// passes it on with a widget): a filmstrip photo's context menu opens.
#[test]
fn click_widget_right_clicks() {
    let mut h = demo([1200.0, 760.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail"}), t);
    h.settle(SETTLE);
    let cell = h.app.widgets.iter().find(|(w, _)| w.starts_with("film:")).map(|(w, _)| w.clone()).expect("a filmstrip photo");
    assert!(!craft::ui::runtime::overlay::any_open(&h.view.ctx, craft::ui::runtime::overlay::OpenFilter::Any));
    let r = h.request("ui.clickWidget", json!({"id": cell, "button": "right"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(craft::ui::runtime::overlay::any_open(&h.view.ctx, craft::ui::runtime::overlay::OpenFilter::Any), "its context menu");
}

/// #1877: a right-click while another photo's context menu is open closes that menu and
/// opens this photo's, which stays open (it flashed and closed again).
#[test]
fn right_clicking_elsewhere_moves_the_context_menu() {
    use craft::ui::runtime::overlay::{OpenFilter, any_open, entry, is_open, top};
    let mut h = demo([1200.0, 760.0]);
    let t = Duration::from_secs(10);
    h.settle(SETTLE);
    let thumbs: Vec<String> = h.app.widgets.iter().filter(|(w, _)| w.starts_with("thumb:")).map(|(w, _)| w.clone()).collect();
    let (Some(a), Some(b)) = (thumbs.first().cloned(), thumbs.get(1).cloned()) else { panic!("two grid photos: {thumbs:?}") };
    assert!(!any_open(&h.view.ctx, OpenFilter::Any));
    let r = h.request("ui.clickWidget", json!({"id": a, "button": "right"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    // The SDK menu's layer is named by the photo it hangs from: the first photo's menu is the one open.
    let menu_a = top(&h.view.ctx).expect("the first photo's menu is open");
    assert!(is_open(&h.view.ctx, menu_a) && any_open(&h.view.ctx, OpenFilter::Any), "the first photo's menu is open");
    // A real click: the press and the release reach the UI on different frames, with the
    // pointer resting on the photo in between (`ui.clickWidget` sends both on one frame).
    let rect = h.app.widgets.iter().find(|(w, _)| *w == b).map(|(_, r)| *r).expect("the second photo on screen");
    let at = egui::pos2(rect.left() + rect.width() * 0.9, rect.center().y);
    let button = egui::PointerButton::Secondary;
    let modifiers = egui::Modifiers::NONE;
    h.app.synthetic.push(egui::Event::PointerMoved(at));
    h.step();
    h.step();
    h.app.synthetic.push(egui::Event::PointerButton { pos: at, button, pressed: true, modifiers });
    h.step();
    h.step();
    h.app.synthetic.push(egui::Event::PointerButton { pos: at, button, pressed: false, modifiers });
    for _ in 0..6 {
        h.step();
    }
    h.settle(SETTLE);
    // The SDK's menu layer absorbs a press outside it, as every framework menu does: the right-click elsewhere closes
    // the open menu (it no longer lingers) and a second right-click opens the new photo's menu.
    assert!(!is_open(&h.view.ctx, menu_a), "the first photo's menu closed");
    if !any_open(&h.view.ctx, OpenFilter::Any) {
        h.app.synthetic.push(egui::Event::PointerMoved(at));
        h.step();
        h.step();
        h.app.synthetic.push(egui::Event::PointerButton { pos: at, button, pressed: true, modifiers });
        h.step();
        h.step();
        h.app.synthetic.push(egui::Event::PointerButton { pos: at, button, pressed: false, modifiers });
        // one frame at a time: the menu flashed for a frame or two before it closed
        let mut second = None;
        for frame in 0..6 {
            h.step();
            if let Some(menu) = top(&h.view.ctx).filter(|menu| *menu != menu_a) {
                second = Some(menu);
            }
            if let Some(menu) = second {
                assert!(is_open(&h.view.ctx, menu), "frame {frame}: the second photo's menu stays open");
            }
        }
        assert!(second.is_some(), "the second photo's menu opened");
    }
    h.settle(SETTLE);
    let menu_b = top(&h.view.ctx).filter(|menu| *menu != menu_a).expect("the second photo's menu stays open");
    // The same photo again, elsewhere on it (the menu that is open belongs to this very
    // widget): the menu moves to the pointer and stays.
    let before = entry(&h.view.ctx, menu_b).map(|e| e.rect).expect("the menu's layer");
    let at = egui::pos2(rect.left() + rect.width() * 0.2, rect.center().y);
    h.app.synthetic.push(egui::Event::PointerMoved(at));
    h.step();
    h.step();
    h.app.synthetic.push(egui::Event::PointerButton { pos: at, button, pressed: true, modifiers });
    h.step();
    h.step();
    h.app.synthetic.push(egui::Event::PointerButton { pos: at, button, pressed: false, modifiers });
    for frame in 0..6 {
        h.step();
        if frame > 0 {
            assert!(is_open(&h.view.ctx, menu_b), "frame {frame}: the menu is open after a right-click on the same photo");
        }
    }
    h.settle(SETTLE);
    assert!(is_open(&h.view.ctx, menu_b), "the menu stays open");
    let after = entry(&h.view.ctx, menu_b).map(|e| e.rect).expect("the menu's layer");
    assert!((after.left() - at.x).abs() < 4.0, "the menu moved to the pointer: {after:?} vs {at:?} (was {before:?})");
}

/// #1171: Up / Down in the grid go to the cell above / below; in the filmstrip, one photo.
#[test]
fn up_and_down_move_through_the_grid_rows() {
    let mut h = demo([1200.0, 760.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "grid"}), t);
    h.settle(SETTLE);
    let first = h.app.session.visible_cloned()[0];
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [first.0]}}), t);
    h.settle(SETTLE);
    let rect = |h: &Headless| {
        let a = h.app.session.selection.active.unwrap();
        h.app.widgets.iter().find(|(w, _)| *w == format!("thumb:{}", a.0)).map(|(_, r)| *r).expect("grid cell")
    };
    let top = rect(&h);
    h.request("ui.key", json!({"key": "down"}), t);
    h.settle(SETTLE);
    let below = rect(&h);
    let pos = {
        let a = h.app.session.selection.active;
        h.app.session.visible_cloned().iter().position(|x| Some(*x) == a)
    }
    .unwrap();
    assert!(below.top() > top.bottom(), "the next row, at {pos}: {top:?} -> {below:?}");
    assert!(below.left() < top.right() && below.right() > top.left(), "overlapping horizontally");
    h.request("ui.key", json!({"key": "up"}), t);
    h.settle(SETTLE);
    assert_eq!(h.app.session.selection.active, Some(first), "back up");
    h.request("ui.key", json!({"key": "up"}), t);
    h.settle(SETTLE);
    assert_eq!(h.app.session.selection.active, Some(first), "the top row stays put");
    // the filmstrip (one row): Down is the next photo
    h.request("ui.set", json!({"view": "detail"}), t);
    h.settle(SETTLE);
    h.request("ui.key", json!({"key": "down"}), t);
    h.settle(SETTLE);
    assert_eq!(
        {
            let a = h.app.session.selection.active;
            h.app.session.visible_cloned().iter().position(|x| Some(*x) == a)
        },
        Some(1)
    );
}

/// The search field is a shared text field: right-click ▸ Paste puts the clipboard's text in
/// and filters by it.
#[test]
fn the_search_field_pastes_from_its_menu() {
    let mut h = demo([1200.0, 760.0]);
    let t = Duration::from_secs(10);
    h.settle(SETTLE);
    h.view.clipboard = "wedding".into();
    for (id, button) in [("field:search", "right"), ("field:search:paste", "left")] {
        let r = h.request("ui.clickWidget", json!({"id": id, "button": button}), t);
        assert_eq!(r["ok"], true, "{id}: {r}");
        h.settle(SETTLE);
    }
    assert_eq!(h.app.ui.search, "wedding");
    assert_eq!(h.app.session.filter.text, "wedding", "and the library is filtered by it");
}

/// Issue #1648: clearing the filters from the loupe's pill empties the search field too, so
/// the field never shows a search that is no longer applied.
#[test]
fn clearing_the_loupe_filters_empties_the_search_field() {
    let mut h = demo([1200.0, 760.0]);
    let t = Duration::from_secs(10);
    h.settle(SETTLE);
    for (method, params) in [("ui.clickWidget", json!({"id": "field:search"})), ("ui.text", json!({"text": "a"}))] {
        let r = h.request(method, params, t);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
    }
    assert_eq!(h.app.session.filter.text, "a", "filtered while typing");
    assert!(!h.app.session.visible_cloned().is_empty(), "the search finds photos, so the loupe has one to show");
    h.request("engine.execute", json!({"command": "view.detail"}), t);
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "loupe:filters"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!((h.app.ui.search.as_str(), h.app.session.filter.text.as_str()), ("", ""));
}

/// Hidden photos are never invisible: the grid has a chip that says how many and brings them back, and so does the
/// loupe's pill, together with the filters it clears.
#[test]
fn the_grid_and_the_loupe_say_how_many_photos_are_hidden_and_show_them_again() {
    let mut h = demo([1200.0, 760.0]);
    let t = Duration::from_secs(10);
    h.settle(SETTLE);
    let all = h.app.session.visible_cloned();
    let hide = json!({"command": "photo.hide", "params": {"ids": [all[0].0, all[1].0]}});
    let press = |h: &mut Headless, id: &str| {
        let r = h.request("ui.clickWidget", json!({"id": id}), t);
        assert_eq!(r["ok"], true, "{id}: {r}");
        h.settle(SETTLE);
    };
    h.request("engine.execute", hide.clone(), t);
    h.settle(SETTLE);
    assert_eq!(h.app.session.visible().len(), all.len() - 2);
    press(&mut h, "chip:0");
    assert_eq!(h.app.session.visible_cloned(), all, "the chip brings them back");
    // by keyboard, and as a screen reader names it
    h.view.ctx.enable_accesskit();
    h.request("engine.execute", hide.clone(), t);
    h.settle(SETTLE);
    let on_the_chip = |h: &Headless| {
        let tree = h.view.accesskit.as_ref()?;
        let (_, node) = tree.nodes.iter().find(|(id, _)| *id == tree.focus)?;
        let named = node.label().is_some_and(|l| l.starts_with("Show Hidden Photos") && l.contains("2 hidden"));
        (named && node.role() == egui::accesskit::Role::Button).then_some(())
    };
    let reached = (0..80).any(|_| {
        h.request("ui.key", json!({"key": "tab"}), t);
        h.settle(SETTLE);
        on_the_chip(&h).is_some()
    });
    assert!(reached, "Tab reaches the chip's button, named after what it does and how many are hidden");
    h.request("ui.key", json!({"key": "enter"}), t);
    h.settle(SETTLE);
    assert_eq!(h.app.session.visible_cloned(), all, "Enter on it shows them");
    h.request("engine.execute", hide, t);
    h.request("engine.execute", json!({"command": "library.filter", "params": {"text": "a"}}), t);
    h.request("engine.execute", json!({"command": "view.detail"}), t);
    h.settle(SETTLE);
    let pill = h.view.accesskit.as_ref().and_then(|tree| {
        let filtered =
            |n: &egui::accesskit::Node| n.role() == egui::accesskit::Role::Button && n.label().is_some_and(|l| l.starts_with("Filtered: "));
        tree.nodes.iter().map(|(_, n)| n).find(|n| filtered(n)).map(|n| (n.label().map(str::to_owned), n.description().map(str::to_owned)))
    });
    let (name, what_it_does) = pill.expect("the pill is a button named as it reads");
    assert!(name.is_some_and(|l| l.contains(" hidden")), "its name says how many photos are hidden");
    assert!(
        what_it_does.is_some_and(|d| d.contains("clear these filters") && d.contains("show the hidden photos")),
        "and its description both actions"
    );
    press(&mut h, "loupe:filters");
    assert_eq!(h.app.session.visible_cloned(), all, "the pill clears the filter and shows them");
}

/// A photo hidden while it is on screen leaves Compare, Survey, the second window it is locked in and the reference
/// pane, and none of them takes it back from a selection that names it.
#[test]
fn a_hidden_photo_leaves_the_comparisons_and_the_locked_second_window() {
    let mut h = demo([1200.0, 760.0]);
    let t = Duration::from_secs(10);
    h.settle(SETTLE);
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    let run = |h: &mut Headless, command: &str, params: serde_json::Value| {
        let r = h.request("engine.execute", json!({"command": command, "params": params}), t);
        h.settle(SETTLE);
        r
    };
    let shown =
        |h: &Headless| -> Vec<u64> { h.app.widgets.iter().filter_map(|(id, _)| id.strip_prefix("cull:").and_then(|n| n.parse().ok())).collect() };
    run(&mut h, "library.select", json!({"ids": [ids[0], ids[1]], "active": ids[0]}));
    run(&mut h, "photo.setReference", json!({"id": ids[1]}));
    run(&mut h, "view.secondWindow", json!({"show": true, "mode": "locked", "id": ids[1]}));
    run(&mut h, "view.compare", json!({}));
    assert!(shown(&h).contains(&ids[1]), "{:?}", shown(&h));
    run(&mut h, "photo.hide", json!({"ids": [ids[1]]}));
    let left = |h: &Headless, view: &str| {
        let now = shown(h);
        assert!(now.contains(&ids[0]) && !now.contains(&ids[1]), "{view}: {now:?}");
    };
    left(&h, "Compare");
    assert!(crate::panels::second::photos_in_use(&mut h.app).is_empty(), "the second window no longer shows it");
    run(&mut h, "library.select", json!({"ids": [ids[0], ids[1]], "active": ids[0]}));
    run(&mut h, "view.compare", json!({}));
    left(&h, "Compare again");
    run(&mut h, "view.survey", json!({}));
    left(&h, "Survey");
    for (command, id) in [("photo.setReference", ids[1]), ("compare.set", ids[1])] {
        let r = run(&mut h, command, json!({"id": id}));
        assert_eq!(r["ok"], false, "{command}: {r}");
    }
    run(&mut h, "library.showHidden", json!({}));
    assert_eq!(crate::panels::second::photos_in_use(&mut h.app).len(), 1, "it comes back where it was locked");
}

/// A hidden photo that automation selects and makes active in Compare or Survey isn't on screen there, so the rating keys
/// leave it alone and act on a photo that is.
#[test]
fn a_hidden_active_photo_is_not_rated_in_the_comparisons() {
    let mut h = demo([1200.0, 760.0]);
    let t = Duration::from_secs(10);
    h.settle(SETTLE);
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    let run = |h: &mut Headless, command: &str, params: serde_json::Value| {
        let r = h.request("engine.execute", json!({"command": command, "params": params}), t);
        assert_eq!(r["ok"], true, "{command}: {r}");
        h.settle(SETTLE);
    };
    let rating = |h: &Headless, id: u64| h.app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().rating;
    run(&mut h, "photo.rate", json!({"ids": ids, "rating": 1}));
    run(&mut h, "library.select", json!({"ids": [ids[0]]}));
    run(&mut h, "photo.hide", json!({"ids": [ids[1]]}));
    for view in ["compare", "survey"] {
        for selected in [&ids[..], &ids[1..]] {
            let select = json!({"ids": selected, "active": ids[1]});
            let rated = |h: &mut Headless, stars: u8| {
                h.settle(SETTLE);
                assert_eq!(rating(h, ids[1]), 1, "{view} {selected:?}: the hidden photo was rated");
                let active = h.app.session.active().map(|id| id.0);
                // (a survey of nothing but the hidden photo has no photo to rate)
                assert_eq!(active.is_none(), view == "survey" && selected.len() == 1, "{view} {selected:?}: {active:?}");
                if let Some(active) = active {
                    assert!(h.app.widgets.iter().any(|(id, _)| *id == format!("cull:{active}")), "{view} {selected:?}: {active} is on screen");
                    assert_eq!(rating(h, active), stars, "{view} {selected:?}: and is the one rated");
                }
            };
            // selected before the view is set
            run(&mut h, "view.detail", json!({}));
            run(&mut h, "library.select", select.clone());
            let r = h.request("ui.set", json!({"view": view}), t);
            assert_eq!(r["ok"], true, "{r}");
            h.request("ui.key", json!({"key": "3"}), t);
            rated(&mut h, 3);
            // in the view itself it can't be selected
            assert!(h.app.run("library.select", select).is_err());
            let _ = crate::menubar::run_item(&mut h.app, "photo.rate", json!({"rating": 4}));
            rated(&mut h, 4);
        }
    }
}

/// The same when the script's next request comes before a frame is drawn.
#[test]
fn a_hidden_photo_is_not_rated_right_after_the_view_is_set() {
    let mut h = demo([1200.0, 760.0]);
    h.settle(SETTLE);
    let ids: Vec<_> = h.app.session.visible_cloned().into_iter().take(2).collect();
    for view in ["compare", "survey"] {
        let _ = h.app.run("view.detail", json!({}));
        // (there are none the first time)
        let _ = h.app.run("library.showHidden", json!({}));
        for (command, params) in [
            ("photo.rate", json!({"ids": ids, "rating": 1})),
            ("photo.hide", json!({"ids": [ids[1]]})),
            ("library.select", json!({"ids": ids, "active": ids[1]})),
        ] {
            h.app.run(command, params).unwrap();
        }
        let set = h.send("ui.set", json!({"view": view})).unwrap();
        let rate = h.send("engine.execute", json!({"command": "photo.rate", "params": {"rating": 3}})).unwrap();
        h.settle(SETTLE);
        assert!([set, rate].iter().all(|reply| reply.try_recv().is_ok_and(|r| r["ok"] == true)), "{view}");
        let rating = |id| h.app.session.catalog.photo(id).unwrap().rating;
        let active = h.app.session.active().expect("a photo on show");
        assert_eq!((rating(active), rating(ids[1])), (3, 1), "{view}");
    }
}

/// In Compare a script that selects a hidden photo is refused: nothing else is selected in its place, for the script's next
/// command to act on.
#[test]
fn a_hidden_photo_cannot_be_selected_beside_the_compared_pair() {
    let mut h = demo([1200.0, 760.0]);
    let t = Duration::from_secs(10);
    h.settle(SETTLE);
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    let mut run = |command: &str, params: serde_json::Value| h.request("engine.execute", json!({"command": command, "params": params}), t);
    run("photo.hide", json!({"ids": [ids[2]]}));
    run("library.select", json!({"ids": ids[..2]}));
    run("view.compare", json!({}));
    run("library.select", json!({"ids": [ids[0]]}));
    let selection = |r: serde_json::Value| r["result"]["selection"].clone();
    let before = selection(run("library.state", json!({})));
    assert!(before.to_string().contains(&ids[0].to_string()), "{before}");
    for select in [json!({"ids": [ids[2]]}), json!({"ids": [ids[0], ids[2]]}), json!({"ids": [ids[2]], "mode": "add"})] {
        let r = run("library.select", select.clone());
        assert_eq!(r["ok"], false, "{select}: {r}");
        assert_eq!(selection(run("library.state", json!({}))), before, "{select}");
    }
    run("photo.delete", json!({}));
    let deleted = ids.iter().map(|id| h.app.session.catalog.photo(lightcraft_catalog::PhotoId(*id)).unwrap().deleted);
    assert_eq!(deleted.collect::<Vec<_>>(), [true, false, false]);
}

/// Esc in the search field gives back the search from before the edit, and the filter with it.
#[test]
fn escape_in_the_search_field_gives_back_the_search() {
    let mut h = demo([1200.0, 760.0]);
    let t = Duration::from_secs(10);
    h.settle(SETTLE);
    for (method, params) in [("ui.clickWidget", json!({"id": "field:search"})), ("ui.text", json!({"text": "travel"}))] {
        let r = h.request(method, params, t);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
    }
    assert_eq!(h.app.session.filter.text, "travel", "filtered while typing");
    let r = h.request("ui.key", json!({"key": "Escape"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!((h.app.ui.search.as_str(), h.app.session.filter.text.as_str()), ("", ""));
}

#[test]
fn demo_grid_snapshot_has_ui_pixels() {
    let t0 = Instant::now();
    let mut h = demo([1200.0, 760.0]);
    // settle() can see a quiet spell before the first thumbnails land on a loaded machine
    h.step_until(SETTLE, |h| h.app.renderer.thumb_textures() > 0);
    let img = h.snapshot(SETTLE);
    eprintln!("headless snapshot: {:?} in {:?} ({} frames)", img.size, t0.elapsed(), h.frames());
    assert_eq!(img.size, [1200, 760]);
    // not blank: many distinct colours
    let mut colours: Vec<u32> = img.pixels.iter().map(|c| u32::from_le_bytes(c.to_array())).collect();
    colours.sort_unstable();
    colours.dedup();
    assert!(colours.len() > 200, "only {} colours", colours.len());
    // text in the top bar: bright pixels on the dark chrome
    let top_h = crate::theme::Tokens::default().top_bar_h as usize;
    let bright = img.pixels[..top_h * 1200].iter().filter(|c| c.r() > 150 && c.g() > 150 && c.b() > 150).count();
    assert!(bright > 30, "no text in the top bar ({bright} bright px)");
    // thumbnails arrived (photo textures were drawn)
    assert!(h.app.renderer.thumb_textures() > 0);
    // The software host already holds the upload. Retaining a packed copy would waste memory.
    use crate::softpaint::TextureSource;
    let thumb = h.app.session.catalog.photos().find_map(|photo| h.app.renderer.thumb(photo.id)).unwrap();
    assert!(Arc::ptr_eq(&thumb.cpu_image().unwrap(), &h.view.textures.texture(thumb.id()).unwrap().image));
    // and are counted for benchmarks, a count that eviction doesn't lower
    let r = h.request("ui.inspect", json!({}), SETTLE);
    let made = r["result"]["perf"]["thumbsMade"].as_u64().unwrap_or(0);
    assert!(made >= h.app.renderer.thumb_textures() as u64, "{}", r["result"]["perf"]);
}

#[test]
fn snapshots_are_deterministic_and_control_requests_work() {
    let shot = || {
        let mut h = demo([900.0, 600.0]);
        let r = h.request("ui.set", json!({"view": "detail"}), Duration::from_secs(10));
        assert_eq!(r["ok"], true, "{r}");
        // Compare only fully settled frames: a timed-out settle would compare half-rendered
        // pictures and fail as a misleading pixel diff (seen on loaded CI machines).
        assert!(h.settle(Duration::from_secs(300)), "the demo detail view did not settle within 300 s");
        h.paint()
    };
    let (a, b) = (shot(), shot());
    assert_eq!(a.size, b.size);
    // The photo may come from the GPU in one run and the CPU in the other (the GPU warms up in
    // the background), which differ by ≤ 1–2 LSB; anything more is a real difference.
    let diff = a.pixels.iter().zip(&b.pixels).filter(|(x, y)| x.to_array().iter().zip(y.to_array()).any(|(p, q)| p.abs_diff(q) > 2)).count();
    assert_eq!(diff, 0, "{diff} pixels differ between two runs");
}

/// Keyboard culling: Compare (rating keys hit the candidate, arrows move it, auto-advance),
/// Survey (keys hit the active photo only), and auto-advance in Detail.
#[test]
fn compare_survey_and_auto_advance_by_keyboard() {
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    let rating = |h: &Headless, id: u64| h.app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().rating;
    let flag = |h: &Headless, id: u64| h.app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().flag;
    let vis: Vec<u64> = h.app.session.visible_cloned().iter().map(|p| p.0).collect();
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [vis[0], vis[1]]}}), t);
    let r = h.request("engine.execute", json!({"command": "view.compare"}), t);
    assert_eq!(r["result"], json!({"select": vis[0], "candidate": vis[1]}), "{r}");
    assert_eq!(h.app.ui.view, crate::state::ViewMode::Compare);
    // rating applies to the candidate (active) only
    let before = rating(&h, vis[0]);
    h.request("ui.key", json!({"key": "2"}), t);
    assert_eq!((rating(&h, vis[0]), rating(&h, vis[1])), (before, 2));
    // arrows move the candidate; the select stays
    h.request("ui.key", json!({"key": "right"}), t);
    assert_eq!(h.app.ui.compare, Some((vis[0], vis[2])));
    h.request("ui.key", json!({"key": "left"}), t);
    assert_eq!(h.app.ui.compare, Some((vis[0], vis[1])));
    // Shift+X: reject and advance to the next candidate
    h.request("ui.key", json!({"key": "x", "shift": true}), t);
    assert_eq!(flag(&h, vis[1]), lightcraft_catalog::Flag::Reject);
    assert_eq!(h.app.ui.compare, Some((vis[0], vis[2])));
    h.request("engine.execute", json!({"command": "compare.swap"}), t);
    assert_eq!(h.app.ui.compare, Some((vis[2], vis[0])));
    h.request("engine.execute", json!({"command": "compare.makeSelect"}), t);
    assert_eq!(h.app.ui.compare.map(|c| c.0), Some(vis[0]));
    // Survey: the selection tiled; keys hit the active photo, auto-advance walks the survey
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [vis[3], vis[4], vis[5]], "active": vis[3]}}), t);
    let r = h.request("engine.execute", json!({"command": "view.survey"}), t);
    assert_eq!(r["result"]["photos"], 3);
    h.request("engine.execute", json!({"command": "view.autoAdvance"}), t);
    assert!(h.app.ui.auto_advance);
    h.request("ui.key", json!({"key": "5"}), t);
    h.request("ui.key", json!({"key": "p"}), t);
    assert_eq!((rating(&h, vis[3]), flag(&h, vis[4])), (5, lightcraft_catalog::Flag::Pick));
    assert_eq!(h.app.session.selection.active.map(|p| p.0), Some(vis[5]));
    assert_eq!(h.app.session.selection.ids.len(), 3, "the survey keeps its selection");
    let img = h.snapshot(SETTLE);
    assert_eq!(img.size, [1000, 700]);
    // Detail: auto-advance moves to the next photo
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [vis[6]]}}), t);
    h.request("ui.set", json!({"view": "detail"}), t);
    h.request("ui.key", json!({"key": "u"}), t);
    assert_eq!(h.app.session.selection.active.map(|p| p.0), Some(vis[7]));
    // Escape leaves the culling views for Detail
    h.request("ui.set", json!({"view": "survey"}), t);
    h.request("ui.key", json!({"key": "escape"}), t);
    assert_eq!(h.app.ui.view, crate::state::ViewMode::Detail);
    // let in-flight renders finish: worker threads must not outlive the test process' TLS
    h.settle(SETTLE);
}

/// Naming a face in the loupe: point at an unnamed face, click its "Add name" label, type, Enter. Needs the
/// recognition runtime only for the background indexer, so the naming itself is tested whatever the build.
#[test]
fn naming_a_face_in_the_loupe() {
    use crate::state::NameEdit;
    use lightcraft_catalog::Op;
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let id = h.app.session.active().unwrap();
    let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
    meta.regions = vec![lightcraft_meta::Region {
        rect: lightcraft_geom::Rect { x0: 0.3, y0: 0.2, x1: 0.55, y1: 0.6 },
        kind: lightcraft_meta::RegionKind::Face,
        name: None,
        description: None,
    }];
    h.app.session.commit("setup", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    h.request("ui.set", json!({"view": "detail", "right": "none"}), t);
    h.settle(SETTLE);
    // pointing at the box shows the invitation; clicking it opens the name box
    h.request("ui.pointer", json!({"events": [{"kind": "move", "x": 0.42, "y": 0.4}]}), t);
    h.step();
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "regionLabel:0"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(matches!(&h.app.ui.name_edit, Some(NameEdit { index: 0, .. })), "{:?}", h.app.ui.name_edit);
    // Escape closes it without naming anything
    let r = h.request("ui.key", json!({"key": "escape"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(h.app.ui.name_edit.is_none(), "{:?}", h.app.ui.name_edit);
    assert_eq!(h.app.session.catalog.photo(id).unwrap().meta.regions[0].name, None);
    // open it again, type a name, Enter: the face is named, in one undo step
    h.request("ui.pointer", json!({"events": [{"kind": "move", "x": 0.42, "y": 0.4}]}), t);
    h.step();
    h.step();
    h.request("ui.clickWidget", json!({"id": "regionLabel:0"}), t);
    h.step();
    h.step();
    let undo = h.app.session.undo.len();
    h.request("ui.text", json!({"text": "Ann"}), t);
    h.step();
    h.request("ui.key", json!({"key": "enter"}), t);
    h.step();
    h.step();
    assert_eq!(h.app.session.catalog.photo(id).unwrap().meta.regions[0].name.as_deref(), Some("Ann"));
    assert_eq!(h.app.session.undo.len(), undo + 1);
    assert!(h.app.ui.name_edit.is_none());
}

/// A face box too small to hold its × still has one, beside it, and it removes the box; of two overlapping boxes,
/// the one the pointer is on (the smaller) is the one its controls act on.
#[test]
fn a_small_or_covered_face_box_can_be_removed() {
    use lightcraft_catalog::Op;
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let id = h.app.session.active().unwrap();
    let face = |x0, y0, x1, y1, name: &str| lightcraft_meta::Region {
        rect: lightcraft_geom::Rect { x0, y0, x1, y1 },
        kind: lightcraft_meta::RegionKind::Face,
        name: Some(name.into()),
        description: None,
    };
    let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
    // a big box, a tiny one inside it, and a tiny one on its own
    meta.regions = vec![face(0.2, 0.2, 0.6, 0.7, "Big"), face(0.40, 0.40, 0.41, 0.41, "Inside"), face(0.80, 0.30, 0.81, 0.31, "Small")];
    h.app.session.commit("setup", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    h.request("ui.set", json!({"view": "detail", "right": "none"}), t);
    h.app.ui.face_boxes = true;
    h.settle(SETTLE);
    let names =
        |h: &Headless| -> Vec<String> { h.app.session.catalog.photo(id).unwrap().meta.regions.iter().filter_map(|r| r.name.clone()).collect() };
    for (x, y, gone) in [(0.805, 0.305, "Small"), (0.405, 0.405, "Inside")] {
        h.request("ui.pointer", json!({"events": [{"kind": "move", "x": x, "y": y}]}), t);
        h.step();
        h.step();
        let index = names(&h).iter().position(|n| n == gone).unwrap();
        let r = h.request("ui.clickWidget", json!({"id": format!("regionRemove:{index}")}), t);
        assert_eq!(r["ok"], true, "{gone}: {r}");
        h.step();
        h.step();
        assert!(!names(&h).iter().any(|n| n == gone), "{gone} is still there: {:?}", names(&h));
    }
    assert_eq!(names(&h), ["Big"]);
}

/// Adding a face model: the dialog shows the file's terms, the model is installed only once they are
/// accepted, and a file LightCraft cannot use only says why.
#[test]
fn adding_a_face_model_shows_its_terms_and_installs_only_once_accepted() {
    use crate::state::Dialog;
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let dir = std::env::temp_dir().join(format!("lc-ui-facemodel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    h.app.session.face_models_dir = Some(dir.join("models"));
    let model = dir.join("Mine.onnx");
    std::fs::write(&model, lightcraft_faces::synthetic::tiny_embedder_model(512)).unwrap();
    let open = |h: &mut Headless, path: &std::path::Path| {
        h.request("engine.execute", json!({"command": "dialog.faceModel", "params": {"path": path.to_string_lossy()}}), t)
    };

    // the dialog opens for the chosen file, with nothing accepted and nothing installed
    assert_eq!(open(&mut h, &model)["ok"], true);
    h.settle(SETTLE);
    h.step();
    let Some(dlg) = h.app.ui.dialog.clone() else { panic!("no dialog") };
    let Dialog::FaceModel { info, accepted, .. } = &dlg else { panic!("{dlg:?}") };
    assert!(!accepted);
    assert_eq!(info["kind"], "draft");
    assert!(!dir.join("models").exists());
    // OK does nothing yet
    assert!(crate::panels::dialogs::confirm_dialog(&mut h.app, &dlg).is_err());
    assert!(!dir.join("models").exists());
    // ticking the box and confirming installs it
    let r = h.request("ui.clickWidget", json!({"id": "check:faceModel.accept"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::FaceModel { accepted: true, .. })));
    // Consent is accepted, but no model is installed until confirmation. Keep this UI
    // fixture on the CPU so it does not start an unrelated background GPU probe.
    let models = dir.join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("settings.json"), br#"{"cpuOnly":true}"#).unwrap();
    assert_eq!(h.app.session.execute("faces.gpu", &json!({})).unwrap()["cpuOnly"], true);
    let before_confirm = h.app.session.execute("faces.models.list", &json!({})).unwrap();
    assert!(before_confirm["models"].as_array().unwrap().iter().all(|m| m["installed"] != true), "{before_confirm}");
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_eq!(r["ok"], true, "{r}");
    let listed = h.app.run("faces.models.list", json!({})).unwrap();
    assert!(listed["models"].as_array().unwrap().iter().any(|m| m["installed"] == true && m["known"] == false), "{listed}");
    // installed, in use and recognition on: back in Settings ▸ Faces, where the scan can be watched
    assert_eq!(h.app.ui.dialog, Some(Dialog::Settings { tab: "faces".into() }));
    assert_eq!(listed["enabled"], true);
    h.app.ui.dialog = None;

    // a file that is not a usable model says why and offers no install
    let junk = dir.join("junk.onnx");
    std::fs::write(&junk, b"not a model").unwrap();
    assert_eq!(open(&mut h, &junk)["ok"], true);
    h.step();
    let Some(Dialog::FaceModel { info, .. }) = h.app.ui.dialog.clone() else { panic!("no dialog") };
    assert_eq!(info["kind"], "unsupported");
    // a path that does not exist is an error, not a dialog
    h.app.ui.dialog = None;
    assert_eq!(open(&mut h, &dir.join("nope.onnx"))["ok"], false);
    assert!(h.app.ui.dialog.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Photo > Metadata > Detect Faces without the detector offers the download: the terms first, nothing fetched before they are
/// accepted, and the model's row in Settings has its Download button.
#[test]
fn detect_faces_without_the_detector_offers_the_download_and_fetches_nothing_before_acceptance() {
    use crate::state::Dialog;
    let mut h = demo([1400.0, 900.0]);
    let dir = std::env::temp_dir().join(format!("lc-ui-detector-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    h.app.session.face_models_dir = Some(dir.join("models"));

    let r = h.app.run("faces.detect", json!({}));
    assert!(r.is_err(), "no detector yet");
    let Some(dlg) = h.app.ui.dialog.clone() else { panic!("the download was not offered") };
    let Dialog::FaceModel { info, accepted, .. } = &dlg else { panic!("{dlg:?}") };
    assert!(!accepted);
    assert_eq!((info["download"].as_str(), info["host"].as_str()), (Some("yunet-2023mar"), Some("github.com")));
    assert_eq!(info["model"]["licence"]["name"], "MIT");
    // OK without accepting the terms starts nothing
    assert!(crate::panels::dialogs::confirm_dialog(&mut h.app, &dlg).is_err());
    assert!(h.app.session.face_downloads.snapshot().is_empty());
    assert!(!dir.join("models").join(".downloads").exists());
    assert!(h.app.caches.faces_dl_watch.is_empty());

    // Settings > Faces shows the detector with a Download button
    h.app.ui.dialog = Some(Dialog::Settings { tab: "faces".into() });
    h.step();
    // (the first request switches the widget list on, the next frame fills it)
    h.request("ui.widgets", json!({}), Duration::from_secs(10));
    h.step();
    let w = h.request("ui.widgets", json!({"filter": "faces:"}), Duration::from_secs(10));
    assert!(w.to_string().contains("faces:download:yunet-2023mar"), "{w}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Pressing Download in Settings shows the model's terms first and fetches nothing until they are accepted; a build
/// that cannot run recognition models offers no download. The licence dialog replaces Settings, which it was opened from.
#[test]
fn download_shows_the_terms_first_and_fetches_nothing_until_accepted() {
    use crate::state::Dialog;
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let dir = std::env::temp_dir().join(format!("lc-ui-facedl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    h.app.session.face_models_dir = Some(dir.join("models"));
    h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "faces"}}), t);
    h.settle(SETTLE);
    h.step();
    let runtime = h.app.session.execute("faces.models.list", &json!({})).unwrap()["runtime"] == true;
    let r = h.request("ui.clickWidget", json!({"id": "faces:download:sface-2021dec"}), t);
    if !runtime {
        assert_eq!(r["ok"], false, "a build that cannot run the model offers no download: {r}");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    let Some(dlg) = h.app.ui.dialog.clone() else { panic!("no dialog") };
    let Dialog::FaceModel { path, info, accepted } = &dlg else { panic!("the terms did not replace Settings: {dlg:?}") };
    assert_eq!((info["download"].as_str(), *accepted, path.as_str()), (Some("sface-2021dec"), false, ""));
    assert_eq!(info["model"]["licence"]["commercial"], "unknown");
    // OK does nothing until the terms are accepted, and nothing has been fetched
    assert!(crate::panels::dialogs::confirm_dialog(&mut h.app, &dlg).is_err());
    assert_eq!(h.app.session.execute("faces.models.downloads", &json!({})).unwrap()["downloads"], json!([]));
    // cancelling leaves it that way
    h.request("ui.key", json!({"key": "escape"}), t);
    h.step();
    assert!(h.app.ui.dialog.is_none());
    assert_eq!(h.app.session.execute("faces.models.downloads", &json!({})).unwrap()["downloads"], json!([]));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Until face recognition is set up, the People view and the loupe's name box say so and offer the next step: with no
/// model, a button that opens Settings ▸ Faces; with a model installed but recognition off, one that switches it on.
#[test]
fn people_and_the_name_box_offer_to_set_face_recognition_up() {
    use crate::state::{Dialog, ViewMode};
    use lightcraft_catalog::Op;
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let dir = std::env::temp_dir().join(format!("lc-ui-facesetup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // The setup offer tests recognition controls, not GPU attachment. Seed only this
    // fixture's settings before any model can load, without detaching a shared detector.
    let models = dir.join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("settings.json"), br#"{"cpuOnly":true}"#).unwrap();
    h.app.session.face_models_dir = Some(models);
    assert_eq!(h.app.session.execute("faces.gpu", &json!({})).unwrap()["cpuOnly"], true);
    let runtime = h.app.session.execute("faces.models.list", &json!({})).unwrap()["runtime"] == true;
    let id = h.app.session.active().unwrap();
    let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
    meta.regions = vec![lightcraft_meta::Region {
        rect: lightcraft_geom::Rect { x0: 0.3, y0: 0.2, x1: 0.55, y1: 0.6 },
        kind: lightcraft_meta::RegionKind::Face,
        name: None,
        description: None,
    }];
    h.app.session.commit("setup", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    let offers = |h: &mut Headless| h.request("ui.widgets", json!({}), t).to_string().contains("\"faces:setup\"");

    h.request("engine.execute", json!({"command": "view.people"}), t);
    h.settle(SETTLE);
    h.step();
    assert_eq!(h.app.ui.view, ViewMode::People);
    if !runtime {
        assert!(!offers(&mut h), "a build that cannot run recognition offers nothing");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    // no model: the offer is there, and one click lands in Settings ▸ Faces
    assert!(offers(&mut h));
    let r = h.request("ui.clickWidget", json!({"id": "faces:setup"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(h.app.ui.dialog, Some(Dialog::Settings { tab: "faces".into() }));
    h.app.ui.dialog = None;

    // the loupe's name box offers it too, and its button leaves for Settings with the box closed
    h.request("ui.set", json!({"view": "detail", "right": "none"}), t);
    h.settle(SETTLE);
    h.request("ui.pointer", json!({"events": [{"kind": "move", "x": 0.42, "y": 0.4}]}), t);
    h.step();
    h.step();
    h.request("ui.clickWidget", json!({"id": "regionLabel:0"}), t);
    h.step();
    h.step();
    assert!(h.app.ui.name_edit.is_some() && offers(&mut h), "the name box offers the setup");
    let r = h.request("ui.clickWidget", json!({"id": "faces:setup"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(h.app.ui.name_edit.is_none());
    assert_eq!(h.app.ui.dialog, Some(Dialog::Settings { tab: "faces".into() }));
    h.app.ui.dialog = None;

    // a model installed but recognition off: "Turn on" does it on the spot
    let model = dir.join("Mine.onnx");
    std::fs::write(&model, lightcraft_faces::synthetic::tiny_embedder_model(512)).unwrap();
    let installed = h.app.run("faces.models.install", json!({"path": model.to_string_lossy(), "acknowledged": true, "activate": false})).unwrap();
    h.app.run("faces.models.select", json!({"id": installed["installed"]["id"]})).unwrap();
    h.app.caches.faces_epoch += 1;
    h.request("engine.execute", json!({"command": "view.people"}), t);
    h.settle(SETTLE);
    h.step();
    assert!(offers(&mut h));
    assert_eq!(h.app.session.execute("faces.models.list", &json!({})).unwrap()["enabled"], false);
    h.app.ui.language = crate::i18n::Locale::De;
    crate::i18n::set_language(crate::i18n::Locale::De);
    h.step();
    h.step();
    assert!(offers(&mut h), "the offer is still there in German");
    let r = h.request("ui.clickWidget", json!({"id": "faces:setup"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(h.app.session.execute("faces.models.list", &json!({})).unwrap()["enabled"], true);
    assert_eq!(
        h.app.ui.toast.as_ref().map(|toast| toast.0.as_str()),
        Some(crate::i18n::Locale::De.tr("Face recognition is on")),
        "the toast is looked up in the UI language"
    );
    h.app.ui.language = crate::i18n::Locale::En;
    crate::i18n::set_language(crate::i18n::Locale::En);
    assert_eq!(h.app.ui.dialog, None, "nothing to go to Settings for");
    h.step();
    assert!(!offers(&mut h), "once it is on the offer is gone");
    h.settle(SETTLE);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A click on a person's card opens their page, which shows only cropped faces (one per face, not per photo); a double
/// click on one opens its photo; Back, the People button and Escape return to everyone.
#[test]
fn a_persons_page_shows_their_faces_and_back_returns_to_everyone() {
    use crate::state::ViewMode;
    use lightcraft_catalog::Op;
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let ids: Vec<_> = h.app.session.catalog.photos().map(|p| p.id).take(3).collect();
    let face = |x: f64, name: &str| lightcraft_meta::Region {
        rect: lightcraft_geom::Rect { x0: x, y0: 0.2, x1: x + 0.25, y1: 0.6 },
        kind: lightcraft_meta::RegionKind::Face,
        name: Some(name.to_string()),
        description: None,
    };
    // Jane Doe twice in the first photo and once in the second; John Roe in the third
    for (id, regions) in
        [(ids[0], vec![face(0.1, "Jane Doe"), face(0.5, "jane doe")]), (ids[1], vec![face(0.3, "Jane Doe")]), (ids[2], vec![face(0.3, "John Roe")])]
    {
        let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
        meta.regions = regions;
        h.app.session.commit("setup", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    }
    let open_people = |h: &mut Headless| {
        h.request("engine.execute", json!({"command": "view.people"}), t);
        h.settle(SETTLE);
        h.step();
    };
    open_people(&mut h);
    assert_eq!((h.app.ui.view, h.app.ui.person_page.clone()), (ViewMode::People, None));
    // the card opens the page: a face tile for each of the three faces, not a tile per photo
    let r = h.request("ui.clickWidget", json!({"id": "person:Jane Doe"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!((h.app.ui.view, h.app.ui.person_page.as_deref()), (ViewMode::People, Some("Jane Doe")));
    let widgets = h.request("ui.widgets", json!({}), t).to_string();
    for (id, index) in [(ids[0], 0), (ids[0], 1), (ids[1], 0)] {
        assert!(widgets.contains(&format!("\"person-face:{}:{index}\"", id.0)), "a tile for each face: {widgets}");
    }
    assert!(!widgets.contains(&format!("\"person-face:{}:0\"", ids[2].0)), "someone else's face is not on the page");
    // a face opens its photo in the detail view
    for _ in 0..30 {
        h.step();
    }
    h.request("ui.clickWidget", json!({"id": format!("person-face:{}:0", ids[1].0), "count": 2}), t);
    h.step();
    h.step();
    assert_eq!((h.app.ui.view, h.app.session.active()), (ViewMode::Detail, Some(ids[1])));
    // Escape from that photo goes back to the page, not to the grid
    h.request("ui.key", json!({"key": "escape"}), t);
    h.step();
    assert_eq!((h.app.ui.view, h.app.ui.person_page.as_deref()), (ViewMode::People, Some("Jane Doe")));
    // the People button from a photo shows everyone, with the person last left one click away next to the title
    for _ in 0..30 {
        h.step();
    }
    h.request("ui.clickWidget", json!({"id": format!("person-face:{}:0", ids[1].0), "count": 2}), t);
    h.step();
    h.step();
    assert_eq!(h.app.ui.view, ViewMode::Detail);
    open_people(&mut h);
    assert_eq!((h.app.ui.view, h.app.ui.person_page.clone()), (ViewMode::People, None));
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "people:last"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!((h.app.ui.view, h.app.ui.person_page.as_deref()), (ViewMode::People, Some("Jane Doe")));
    // a photo reached any other way goes back to the grid on Escape
    h.request("engine.execute", json!({"command": "view.detail"}), t);
    h.request("ui.key", json!({"key": "escape"}), t);
    h.step();
    assert_eq!(h.app.ui.view, ViewMode::PhotoGrid);
    h.request("engine.execute", json!({"command": "view.person", "params": {"name": "Jane Doe"}}), t);
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "person:back"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(h.app.ui.person_page, None);
    h.request("engine.execute", json!({"command": "view.person", "params": {"name": "Jane Doe"}}), t);
    h.request("ui.key", json!({"key": "escape"}), t);
    h.step();
    assert_eq!((h.app.ui.view, h.app.ui.person_page.clone()), (ViewMode::People, None), "Escape goes back to everyone");
    h.request("engine.execute", json!({"command": "view.person", "params": {"name": "John Roe"}}), t);
    open_people(&mut h);
    assert_eq!(h.app.ui.person_page, None, "the People button shows everyone");
    // a missing or empty name is refused
    assert_eq!(h.request("engine.execute", json!({"command": "view.person", "params": {}}), t)["ok"], false);
    assert_eq!(h.request("engine.execute", json!({"command": "view.person", "params": {"name": "  "}}), t)["ok"], false);
}

/// ✓✓ (or A on the hovered or focused suggestion) selects a score-bounded batch without naming anyone, or unselects it
/// when it all is selected; the bar's Confirm then names it in one undo step. Hidden, lower-score and already named faces are left alone.
#[test]
fn person_more_selects_all_above_for_one_confirm() {
    use lightcraft_catalog::Op;
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let ids: Vec<_> = h.app.session.catalog.photos().map(|p| p.id).take(7).collect();
    assert_eq!(ids.len(), 7);
    let region = |name: Option<&str>| lightcraft_meta::Region {
        rect: lightcraft_geom::Rect { x0: 0.25, y0: 0.2, x1: 0.55, y1: 0.6 },
        kind: lightcraft_meta::RegionKind::Face,
        name: name.map(str::to_string),
        description: None,
    };
    for (id, name) in ids.iter().zip([Some("Jane Doe"), None, None, None, None, None, Some("John Roe")]) {
        let mut meta = h.app.session.catalog.photo(*id).unwrap().meta.clone();
        meta.regions = vec![region(name)];
        h.app.session.commit("setup", Op::SetMeta { id: *id, meta: Box::new(meta) }).unwrap();
    }
    h.request("engine.execute", json!({"command": "view.person", "params": {"name": "Jane Doe"}}), t);
    h.settle(SETTLE);
    let page = crate::panels::person::PersonPage {
        name: "Jane Doe".into(),
        total: 1,
        confirmed: vec![crate::panels::person::Face { photo: ids[0].0, index: 0, rect: region(None).rect, score: 0.0 }].into(),
        more: ids[1..6]
            .iter()
            .zip([0.95, 0.80, 0.80, 0.80, 0.60])
            .map(|(id, score)| crate::panels::person::Face { photo: id.0, index: 0, rect: region(None).rect, score })
            .collect(),
        ready: true,
        pending: 0,
        ..Default::default()
    };
    let set_page = |h: &mut Headless| {
        h.app.caches.person_page =
            Some(("Jane Doe".into(), h.app.session.catalog.revision, h.app.session.face_index_generation(), 0.0, Arc::new(page.clone())));
        h.step();
    };
    h.app.ui.dismissed_faces.insert(ids[4].0, vec![region(None).rect]);
    set_page(&mut h);
    let bulk_id = format!("more-face-above:{}:0", ids[2].0);
    assert!(h.request("ui.widgets", json!({"filter": "more-face-above:"}), t).to_string().contains(&bulk_id));
    let undo = h.app.session.undo.len();
    let r = h.request("ui.clickWidget", json!({"id": bulk_id}), t);
    assert_eq!(r["ok"], true, "{r}");
    set_page(&mut h);
    let names = |h: &Headless| ids.iter().map(|id| h.app.session.catalog.photo(*id).unwrap().meta.regions[0].name.clone()).collect::<Vec<_>>();
    let batch: std::collections::HashSet<(u64, usize)> = [ids[1], ids[2], ids[3]].iter().map(|id| (id.0, 0)).collect();
    assert_eq!(h.app.ui.more_selected.1, batch, "✓✓ selects the faces at or above its score");
    assert_eq!(names(&h)[1..6], [None, None, None, None, None], "and names nobody");
    assert_eq!(h.app.session.undo.len(), undo);
    // once they all are selected, ✓✓ unselects them; one face of the batch unselected, it selects them all again
    for _ in 0..30 {
        h.step();
    }
    h.request("ui.clickWidget", json!({"id": bulk_id}), t);
    set_page(&mut h);
    assert!(h.app.ui.more_selected.1.is_empty(), "a second ✓✓ unselects the batch");
    h.app.ui.more_selected.1.extend(batch.iter().copied().filter(|k| *k != (ids[1].0, 0)));
    for _ in 0..30 {
        h.step();
    }
    h.request("ui.clickWidget", json!({"id": bulk_id}), t);
    set_page(&mut h);
    assert_eq!(h.app.ui.more_selected.1, batch, "with one of them unselected, ✓✓ selects them all");
    let r = h.request("ui.clickWidget", json!({"id": "person:confirmSelected"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(
        names(&h),
        vec![Some("Jane Doe".into()), Some("Jane Doe".into()), Some("Jane Doe".into()), Some("Jane Doe".into()), None, None, Some("John Roe".into())]
    );
    assert_eq!(h.app.session.undo.len(), undo + 1);
    h.request("engine.execute", json!({"command": "edit.undo"}), t);
    h.step();
    assert_eq!(names(&h), vec![Some("Jane Doe".into()), None, None, None, None, None, Some("John Roe".into())]);
    let unselect = |h: &mut Headless| h.app.ui.more_selected.1.clear();
    unselect(&mut h);
    // With no target A selects nothing, even on this page.
    h.request("ui.move", json!({"x": 1, "y": 1}), t);
    h.view.ctx.memory_mut(|m| m.surrender_focus(egui::Id::unique(("more-face-above", ids[2].0, 0_usize))));
    set_page(&mut h);
    h.request("ui.key", json!({"key": "a"}), t);
    h.step();
    assert!(h.app.ui.more_selected.1.is_empty());
    // Text editing owns A even if a face was the last pointer target.
    let search = h.request("ui.clickWidget", json!({"id": "field:search"}), t);
    assert_eq!(search["ok"], true, "{search}");
    h.step();
    h.request("ui.key", json!({"key": "a"}), t);
    h.step();
    assert!(h.app.ui.more_selected.1.is_empty());
    h.request("ui.key", json!({"key": "escape"}), t);
    h.step();
    // Hovering a tile is enough for the A key, without clicking or moving keyboard focus there.
    let tile_id = format!("more-face:{}:0", ids[2].0);
    let rect = h.app.widgets.iter().find(|(id, _)| id == &tile_id).unwrap().1;
    h.request("ui.move", json!({"x": rect.center().x, "y": rect.center().y}), t);
    h.step();
    h.request("ui.key", json!({"key": "a"}), t);
    h.step();
    assert_eq!(h.app.ui.more_selected.1, batch);
    assert_eq!(h.app.session.undo.len(), undo, "nothing is named");
    unselect(&mut h);
    h.request("ui.move", json!({"x": 1, "y": 1}), t);
    set_page(&mut h);
    // Keyboard focus on the candidate makes the same batch action available without hovering it.
    h.view.ctx.memory_mut(|m| m.request_focus(egui::Id::unique(("more-face", ids[2].0, 0_usize))));
    h.request("ui.key", json!({"key": "a"}), t);
    h.step();
    assert_eq!(h.app.ui.more_selected.1, batch);
    unselect(&mut h);
    h.request("engine.execute", json!({"command": "view.photoGrid"}), t);
    h.request("ui.key", json!({"key": "a"}), t);
    h.step();
    assert!(h.app.ui.more_selected.1.is_empty(), "A outside the person page selects no faces");
    assert_eq!(h.app.session.undo.len(), undo, "nor names any");
}

/// A person page with Jane Doe named in the first demo photo and `scores.len()` suggestions after it, one per photo,
/// held still (the engine's own suggestions depend on recognition). Returns the page and the photos.
fn suggestions_page(scores: &[f32]) -> (Headless, Vec<lightcraft_catalog::PhotoId>, impl Fn(&mut Headless)) {
    use lightcraft_catalog::Op;
    let mut h = demo([1400.0, 900.0]);
    let ids: Vec<_> = h.app.session.catalog.photos().map(|p| p.id).take(scores.len() + 1).collect();
    let rect = lightcraft_geom::Rect { x0: 0.25, y0: 0.2, x1: 0.55, y1: 0.6 };
    for (k, id) in ids.iter().enumerate() {
        let mut meta = h.app.session.catalog.photo(*id).unwrap().meta.clone();
        let name = (k == 0).then(|| "Jane Doe".to_string());
        meta.regions = vec![lightcraft_meta::Region { rect, kind: lightcraft_meta::RegionKind::Face, name, description: None }];
        h.app.session.commit("setup", Op::SetMeta { id: *id, meta: Box::new(meta) }).unwrap();
    }
    h.request("engine.execute", json!({"command": "view.person", "params": {"name": "Jane Doe"}}), Duration::from_secs(10));
    h.settle(SETTLE);
    let face = |id: &lightcraft_catalog::PhotoId, score| crate::panels::person::Face { photo: id.0, index: 0, rect, score };
    let page = crate::panels::person::PersonPage {
        name: "Jane Doe".into(),
        total: 1,
        confirmed: vec![face(&ids[0], 0.0)].into(),
        more: ids[1..].iter().zip(scores).map(|(id, s)| face(id, *s)).collect(),
        ready: true,
        pending: 0,
        ..Default::default()
    };
    let set_page = move |h: &mut Headless| {
        h.app.caches.person_page =
            Some(("Jane Doe".into(), h.app.session.catalog.revision, h.app.session.face_index_generation(), 0.0, Arc::new(page.clone())));
        h.step();
    };
    set_page(&mut h);
    (h, ids, set_page)
}

/// A page opened with the name in other capitals than the catalog's keeps what ✓✓ selects past the next frame, ✓✓ then
/// unselects it, and Confirm names the faces as the catalog spells it.
#[test]
fn select_all_above_works_on_a_page_opened_in_other_capitals() {
    let (mut h, ids, _) = suggestions_page(&[0.9, 0.8, 0.7]);
    let t = Duration::from_secs(10);
    let page = h.app.caches.person_page.as_ref().expect("the page is shown").4.clone();
    h.request("engine.execute", json!({"command": "view.person", "params": {"name": "jane doe"}}), t);
    let show = |h: &mut Headless| {
        for _ in 0..3 {
            h.app.caches.person_page =
                Some(("jane doe".into(), h.app.session.catalog.revision, h.app.session.face_index_generation(), 0.0, page.clone()));
            h.step();
        }
    };
    show(&mut h);
    assert_eq!(h.app.ui.person_page.as_deref(), Some("jane doe"), "the page keeps the name it was opened with");
    let above = json!({"id": format!("more-face-above:{}:0", ids[2].0)});
    let click_above = |h: &mut Headless| {
        let r = h.request("ui.clickWidget", above.clone(), t);
        assert_eq!(r["ok"], true, "{r}");
        show(h);
        // a pause, so the next click is not the second of a double click
        for _ in 0..30 {
            h.step();
        }
    };
    let batch: std::collections::HashSet<_> = [(ids[1].0, 0), (ids[2].0, 0)].into();
    click_above(&mut h);
    assert_eq!(h.app.ui.more_selected.1, batch, "the selection survives a redraw");
    click_above(&mut h);
    assert!(h.app.ui.more_selected.1.is_empty(), "a second ✓✓ unselects it");
    click_above(&mut h);
    let r = h.request("ui.clickWidget", json!({"id": "person:confirmSelected"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let name = |i: usize| h.app.session.catalog.photo(ids[i]).unwrap().meta.regions[0].name.clone();
    assert_eq!([name(1), name(2), name(3)], [Some("Jane Doe".into()), Some("Jane Doe".into()), None]);
}

/// A photo opened from a page that was opened in other capitals than the catalog's comes back to that page, with what was
/// selected on it.
#[test]
fn escape_keeps_the_selection_of_a_page_opened_in_other_capitals() {
    let (mut h, ids, _) = suggestions_page(&[0.9, 0.8, 0.7]);
    let t = Duration::from_secs(10);
    let page = h.app.caches.person_page.as_ref().expect("the page is shown").4.clone();
    h.request("engine.execute", json!({"command": "view.person", "params": {"name": "jane doe"}}), t);
    let show = |h: &mut Headless| {
        for _ in 0..3 {
            let name = h.app.ui.person_page.clone().expect("a person's page");
            h.app.caches.person_page = Some((name, h.app.session.catalog.revision, h.app.session.face_index_generation(), 0.0, page.clone()));
            h.step();
        }
    };
    show(&mut h);
    let tile = |i: usize| format!("more-face:{}:0", ids[i].0);
    h.request("ui.clickWidget", json!({"id": tile(1)}), t);
    show(&mut h);
    // a pause, so the next click is not the second of a double click
    for _ in 0..30 {
        h.step();
    }
    show(&mut h);
    h.request("ui.clickWidget", json!({"id": tile(2), "count": 2}), t);
    h.step();
    assert_eq!(h.app.ui.view, crate::state::ViewMode::Detail, "the double click opened the photo");
    h.request("ui.key", json!({"key": "escape"}), t);
    show(&mut h);
    assert_eq!(h.app.ui.view, crate::state::ViewMode::People);
    assert_eq!(h.app.ui.more_selected.1, [(ids[1].0, 0)].into(), "the face selected before is still selected");
}

/// A click selects nothing on a face that has a name already, so a screen reader's click opens its photo.
#[test]
fn a_screen_readers_click_opens_a_confirmed_face() {
    let (mut h, ids, _) = suggestions_page(&[0.9]);
    h.view.ctx.enable_accesskit();
    h.step();
    h.step();
    h.events.push(egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
        action: egui::accesskit::Action::Click,
        target_tree: egui::accesskit::TreeId::ROOT,
        target_node: egui::Id::unique(("person-face", ids[0].0, 0_usize)).accesskit_id(),
        data: None,
    }));
    h.step();
    h.step();
    assert_eq!((h.app.ui.view, h.app.session.active()), (crate::state::ViewMode::Detail, Some(ids[0])));
}

/// A double click on the only selected face, while names that match the one typed are offered above the faces: its first
/// click ends that row, and the face must still be there for the second.
#[test]
fn offered_names_going_away_do_not_move_a_face_under_a_double_click() {
    use lightcraft_catalog::Op;
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let ids: Vec<_> = h.app.session.catalog.photos().map(|p| p.id).take(2).collect();
    for (id, name) in ids.iter().zip([None, Some("Jane Roe")]) {
        let mut meta = h.app.session.catalog.photo(*id).unwrap().meta.clone();
        meta.regions = vec![lightcraft_meta::Region {
            rect: lightcraft_geom::Rect { x0: 0.3, y0: 0.2, x1: 0.5, y1: 0.55 },
            kind: lightcraft_meta::RegionKind::Face,
            name: name.map(str::to_string),
            description: None,
        }];
        h.app.session.commit("setup", Op::SetMeta { id: *id, meta: Box::new(meta) }).unwrap();
    }
    h.request("engine.execute", json!({"command": "view.people"}), t);
    h.settle(SETTLE);
    let tile = format!("unnamed-face:{}:0", ids[0].0);
    let top = |h: &Headless| h.app.widgets.iter().rev().find(|(w, _)| *w == tile).map(|(_, r)| r.top()).expect("the face is shown");
    let without = top(&h);
    h.request("ui.clickWidget", json!({"id": tile}), t);
    for _ in 0..90 {
        h.step();
    }
    h.app.ui.unnamed_name = "jane".into();
    h.step();
    h.step();
    let with = top(&h);
    assert!(with > without, "the names take a row of their own");
    h.request("ui.clickWidget", json!({"id": tile}), t);
    h.step();
    assert!(h.app.ui.unnamed_selected.is_empty(), "the first click unselects it");
    assert_eq!(top(&h), with, "and it stays under the pointer");
    for _ in 0..90 {
        h.step();
    }
    assert_eq!(top(&h), without, "the row's space goes once no second click can come");
}

/// On a person page a click selects a suggestion and Shift-click a range, without naming anyone or opening a photo; the
/// bar's Confirm names the selected faces (only them) in one undo step and Hide hides them; a double click opens the photo.
#[test]
fn suggestions_are_selected_then_confirmed_or_hidden() {
    use crate::state::ViewMode;
    let (mut h, ids, set_page) = suggestions_page(&[0.9, 0.8, 0.7, 0.6]);
    let t = Duration::from_secs(10);
    let name = |h: &Headless, i: usize| h.app.session.catalog.photo(ids[i]).unwrap().meta.regions[0].name.clone();
    let click = |h: &mut Headless, id: String, shift: bool| {
        let r = h.request("ui.clickWidget", json!({"id": id, "shift": shift}), t);
        assert_eq!(r["ok"], true, "{id}: {r}");
        set_page(h);
        set_page(h);
        for _ in 0..30 {
            h.step();
        }
    };
    let tile = |i: usize| format!("more-face:{}:0", ids[i].0);
    click(&mut h, tile(1), false);
    click(&mut h, tile(3), true);
    assert_eq!(h.app.ui.more_selected.1.len(), 3, "the click and the Shift-click select the three faces from one to the other");
    assert_eq!(h.app.ui.view, ViewMode::People, "a click doesn't open the photo");
    assert_eq!(name(&h, 1), None, "and doesn't name anyone");
    let undo = h.app.session.undo.len();
    click(&mut h, "person:confirmSelected".into(), false);
    assert_eq!((1..=4).map(|i| name(&h, i)).collect::<Vec<_>>(), [Some("Jane Doe".into()), Some("Jane Doe".into()), Some("Jane Doe".into()), None]);
    assert_eq!(h.app.session.undo.len(), undo + 1, "one undo step");
    assert!(h.app.ui.more_selected.1.is_empty(), "the selection is done with");
    h.request("engine.execute", json!({"command": "edit.undo"}), t);
    set_page(&mut h);
    click(&mut h, tile(4), false);
    click(&mut h, "person:hideSelected".into(), false);
    assert!(h.app.ui.dismissed_faces.contains_key(&ids[4].0), "Hide hides it");
    assert_eq!(name(&h, 4), None, "without naming it");
    let r = h.request("ui.clickWidget", json!({"id": tile(2), "count": 2}), t);
    assert_eq!(r["ok"], true, "{r}");
    set_page(&mut h);
    assert_eq!((h.app.ui.view, h.app.session.active()), (ViewMode::Detail, Some(ids[2])), "a double click opens the photo");
    assert_eq!(name(&h, 2), None);
}

/// Looking at a suggestion doesn't select it: a double click opens its photo and leaves the selection as it was (its
/// first click selected the face, and the second puts that back). Selecting a face doesn't move the faces, so the second
/// click lands on the face the first one did.
#[test]
fn a_double_click_on_a_suggestion_opens_it_without_selecting_it() {
    use crate::state::ViewMode;
    let (mut h, ids, set_page) = suggestions_page(&[0.9, 0.8, 0.7]);
    let t = Duration::from_secs(10);
    let tile = |i: usize| format!("more-face:{}:0", ids[i].0);
    let rect = |h: &Headless, id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r);
    let before = rect(&h, &tile(2));
    assert!(before.is_some(), "the suggestion is shown");
    h.request("ui.clickWidget", json!({"id": tile(1)}), t);
    set_page(&mut h);
    set_page(&mut h);
    assert_eq!(rect(&h, &tile(2)), before, "selecting the first face moves no face");
    for _ in 0..30 {
        h.step();
    }
    // a double click as the pointer makes it: one click, a frame, and another
    h.request("ui.clickWidget", json!({"id": tile(2)}), t);
    set_page(&mut h);
    h.request("ui.clickWidget", json!({"id": tile(2)}), t);
    set_page(&mut h);
    assert_eq!((h.app.ui.view, h.app.session.active()), (ViewMode::Detail, Some(ids[2])), "the double click opens the photo");
    let selected: std::collections::HashSet<_> = [(ids[1].0, 0)].into();
    assert_eq!(h.app.ui.more_selected.1, selected, "the face looked at isn't selected; the one selected before still is");
}

/// A Shift-click range starts from the face clicked before, wherever the scan has moved it since: a suggestion added
/// before it isn't taken into the range.
#[test]
fn a_shift_click_range_starts_from_the_face_clicked_even_after_the_list_moves() {
    let (mut h, ids, set_page) = suggestions_page(&[0.9, 0.8, 0.7, 0.6]);
    let t = Duration::from_secs(10);
    let tile = |i: usize| format!("more-face:{}:0", ids[i].0);
    h.request("ui.clickWidget", json!({"id": tile(2)}), t);
    set_page(&mut h);
    for _ in 0..30 {
        h.step();
    }
    // the scan finds a better match: the fourth suggestion moves to the top, and the one clicked moves down a place
    let mut cached = h.app.caches.person_page.clone().expect("the page is shown");
    let mut page = (*cached.4).clone();
    let moved = page.more.remove(3);
    page.more.insert(0, moved);
    cached.4 = Arc::new(page);
    h.app.caches.person_page = Some(cached);
    h.step();
    h.step();
    h.request("ui.clickWidget", json!({"id": tile(3), "shift": true}), t);
    h.step();
    h.step();
    let selected: std::collections::HashSet<_> = [(ids[2].0, 0), (ids[3].0, 0)].into();
    assert_eq!(h.app.ui.more_selected.1, selected, "from the face clicked to the one Shift-clicked, and nothing before");
}

/// By keyboard, Space on a focused suggestion selects it (the focus stays) and Return opens its photo.
#[test]
fn a_suggestion_is_selected_and_opened_by_keyboard() {
    use crate::state::ViewMode;
    let (mut h, ids, set_page) = suggestions_page(&[0.9, 0.8]);
    let t = Duration::from_secs(10);
    let tile = egui::Id::unique(("more-face", ids[2].0, 0_usize));
    h.view.ctx.memory_mut(|m| m.request_focus(tile));
    set_page(&mut h);
    h.request("ui.key", json!({"key": "space"}), t);
    set_page(&mut h);
    assert!(h.app.ui.more_selected.1.contains(&(ids[2].0, 0)), "Space selects it");
    assert_eq!(h.app.ui.view, ViewMode::People);
    assert!(h.view.ctx.memory(|m| m.has_focus(tile)), "the focus stays on it");
    h.request("ui.key", json!({"key": "enter"}), t);
    set_page(&mut h);
    assert_eq!((h.app.ui.view, h.app.session.active()), (ViewMode::Detail, Some(ids[2])), "Return opens it");
}

/// The People view lists the unnamed faces below the named people: select some (a click each, or all), type a name,
/// press Enter, and they are all named at once, in one undo step; the new person appears among the named.
#[test]
fn unnamed_faces_are_selected_and_named_together() {
    use lightcraft_catalog::Op;
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let ids: Vec<_> = h.app.session.catalog.photos().map(|p| p.id).take(3).collect();
    let face = |x: f64, name: Option<&str>| lightcraft_meta::Region {
        rect: lightcraft_geom::Rect { x0: x, y0: 0.2, x1: x + 0.2, y1: 0.55 },
        kind: lightcraft_meta::RegionKind::Face,
        name: name.map(str::to_string),
        description: None,
    };
    for (id, regions) in [
        (ids[0], vec![face(0.1, Some("Jane Doe")), face(0.5, None)]),
        (ids[1], vec![face(0.3, None), face(0.6, None)]),
        (ids[2], vec![face(0.3, None)]),
    ] {
        let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
        meta.regions = regions;
        h.app.session.commit("setup", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    }
    h.request("engine.execute", json!({"command": "view.people"}), t);
    h.settle(SETTLE);
    h.step();
    h.step();
    let tiles = |h: &mut Headless| h.request("ui.widgets", json!({"filter": "unnamed-face:"}), t)["result"].as_array().map_or(0, Vec::len);
    // the named person is a card, and the four unnamed faces are tiles below
    let r = h.request("ui.clickWidget", json!({"id": "person:Jane Doe"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.request("engine.execute", json!({"command": "view.people"}), t);
    h.step();
    h.step();
    assert_eq!(tiles(&mut h), 4);
    // select two (nothing is named by selecting), and the naming bar appears
    for (id, i) in [(ids[1], 0), (ids[2], 0)] {
        let r = h.request("ui.clickWidget", json!({"id": format!("unnamed-face:{}:{i}", id.0)}), t);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
    }
    assert_eq!(h.app.ui.unnamed_selected.len(), 2);
    let bar = h.request("ui.widgets", json!({"filter": "unnamed:"}), t).to_string();
    assert!(bar.contains("unnamed:name") && bar.contains("unnamed:clear"), "{bar}");
    assert!(h.request("ui.widgets", json!({"filter": "field:unnamedName"}), t).to_string().contains("field:unnamedName"));
    // type a name and press Enter: both faces are named, in one undo step, and the selection is gone
    let undo = h.app.session.undo.len();
    h.request("ui.text", json!({"text": "Ann Example"}), t);
    h.step();
    h.request("ui.key", json!({"key": "enter"}), t);
    h.step();
    h.step();
    let named = |h: &Headless, id: lightcraft_catalog::PhotoId, i: usize| h.app.session.catalog.photo(id).unwrap().meta.regions[i].name.clone();
    assert_eq!((named(&h, ids[1], 0), named(&h, ids[2], 0)), (Some("Ann Example".to_string()), Some("Ann Example".to_string())));
    assert_eq!(named(&h, ids[1], 1), None, "a face that was not selected stays unnamed");
    assert_eq!(h.app.session.undo.len(), undo + 1, "one step for both");
    assert!(h.app.ui.unnamed_selected.is_empty() && h.app.ui.unnamed_name.is_empty());
    h.settle(SETTLE);
    h.step();
    assert_eq!(tiles(&mut h), 2, "the named faces left the unnamed list");
    assert_eq!(h.app.session.catalog.people().len(), 2, "and the new person is among the named");
    // select all, then clear: nothing is named
    h.request("ui.clickWidget", json!({"id": "unnamed:selectAll"}), t);
    h.step();
    h.step();
    assert_eq!(h.app.ui.unnamed_selected.len(), 2);
    h.request("ui.clickWidget", json!({"id": "unnamed:clear"}), t);
    h.step();
    assert!(h.app.ui.unnamed_selected.is_empty());
    // undo gives the two faces back
    h.request("engine.execute", json!({"command": "edit.undo"}), t);
    h.step();
    assert_eq!(named(&h, ids[1], 0), None);
}

/// A double click on an unnamed face opens its photo in the loupe, as in the grid (#1664); a single click still only
/// selects it, and Escape from that photo goes back to the People view.
#[test]
fn double_clicking_an_unnamed_face_opens_its_photo() {
    use crate::state::ViewMode;
    use lightcraft_catalog::Op;
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let ids: Vec<_> = h.app.session.catalog.photos().map(|p| p.id).take(2).collect();
    for id in &ids {
        let mut meta = h.app.session.catalog.photo(*id).unwrap().meta.clone();
        meta.regions = vec![lightcraft_meta::Region {
            rect: lightcraft_geom::Rect { x0: 0.3, y0: 0.2, x1: 0.5, y1: 0.55 },
            kind: lightcraft_meta::RegionKind::Face,
            name: None,
            description: None,
        }];
        h.app.session.commit("setup", Op::SetMeta { id: *id, meta: Box::new(meta) }).unwrap();
    }
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [ids[0].0]}}), t);
    h.request("engine.execute", json!({"command": "view.people"}), t);
    h.settle(SETTLE);
    h.step();
    h.step();
    let tile = format!("unnamed-face:{}:0", ids[1].0);
    // one click selects the face and stays in People
    let r = h.request("ui.clickWidget", json!({"id": tile}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!((h.app.ui.view, h.app.session.active()), (ViewMode::People, Some(ids[0])));
    assert_eq!(h.app.ui.unnamed_selected.len(), 1);
    h.request("ui.clickWidget", json!({"id": "unnamed:clear"}), t);
    // half a second of frames, so egui does not count the next two clicks as the third and fourth of one burst
    for _ in 0..30 {
        h.step();
    }
    // two open the photo the face is in
    let r = h.request("ui.clickWidget", json!({"id": tile, "count": 2}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!((h.app.ui.view, h.app.session.active()), (ViewMode::Detail, Some(ids[1])));
    assert_eq!(h.app.session.catalog.photo(ids[1]).unwrap().meta.regions[0].name, None, "nothing is named");
    // Escape goes back to the faces, not to the grid
    h.request("ui.key", json!({"key": "escape"}), t);
    h.step();
    assert_eq!((h.app.ui.view, h.app.ui.person_page.clone()), (ViewMode::People, None));
}

/// A double click on an unnamed face opens its photo without selecting it, and selecting a face doesn't move the faces.
#[test]
fn a_double_click_on_an_unnamed_face_opens_it_without_selecting_it() {
    use crate::state::ViewMode;
    use lightcraft_catalog::Op;
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let ids: Vec<_> = h.app.session.catalog.photos().map(|p| p.id).take(2).collect();
    for id in &ids {
        let mut meta = h.app.session.catalog.photo(*id).unwrap().meta.clone();
        meta.regions = vec![lightcraft_meta::Region {
            rect: lightcraft_geom::Rect { x0: 0.3, y0: 0.2, x1: 0.5, y1: 0.55 },
            kind: lightcraft_meta::RegionKind::Face,
            name: None,
            description: None,
        }];
        h.app.session.commit("setup", Op::SetMeta { id: *id, meta: Box::new(meta) }).unwrap();
    }
    h.request("engine.execute", json!({"command": "view.people"}), t);
    h.settle(SETTLE);
    h.step();
    let tile = |i: usize| format!("unnamed-face:{}:0", ids[i].0);
    let rect = |h: &Headless, id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r);
    let before = rect(&h, &tile(1));
    assert!(before.is_some(), "the face is shown");
    h.request("ui.clickWidget", json!({"id": tile(0)}), t);
    h.step();
    h.step();
    assert_eq!(rect(&h, &tile(1)), before, "selecting a face moves no face");
    for _ in 0..30 {
        h.step();
    }
    h.request("ui.clickWidget", json!({"id": tile(1)}), t);
    h.step();
    h.request("ui.clickWidget", json!({"id": tile(1)}), t);
    h.step();
    h.step();
    assert_eq!((h.app.ui.view, h.app.session.active()), (ViewMode::Detail, Some(ids[1])), "the double click opens the photo");
    let selected: std::collections::HashSet<_> = [(ids[0].0, 0)].into();
    assert_eq!(h.app.ui.unnamed_selected, selected, "the face looked at isn't selected; the one selected before still is");
}

/// A double click on an unnamed face puts back what its first click changed: the name being typed too, but not a face
/// that is no longer unnamed by the second click.
#[test]
fn a_double_click_on_an_unnamed_face_keeps_the_name_typed_and_drops_faces_gone_meanwhile() {
    use lightcraft_catalog::Op;
    let t = Duration::from_secs(10);
    for gone_meanwhile in [false, true] {
        let mut h = demo([1400.0, 900.0]);
        let ids: Vec<_> = h.app.session.catalog.photos().map(|p| p.id).take(2).collect();
        for id in &ids {
            let mut meta = h.app.session.catalog.photo(*id).unwrap().meta.clone();
            meta.regions = vec![lightcraft_meta::Region {
                rect: lightcraft_geom::Rect { x0: 0.3, y0: 0.2, x1: 0.5, y1: 0.55 },
                kind: lightcraft_meta::RegionKind::Face,
                name: None,
                description: None,
            }];
            h.app.session.commit("setup", Op::SetMeta { id: *id, meta: Box::new(meta) }).unwrap();
        }
        h.request("engine.execute", json!({"command": "view.people"}), t);
        h.settle(SETTLE);
        h.step();
        let tile = |i: usize| format!("unnamed-face:{}:0", ids[i].0);
        // face 0 is selected, alone or with face 1 (long before the double click, else it would be a triple click)
        h.request("ui.clickWidget", json!({"id": tile(0)}), t);
        for _ in 0..90 {
            h.step();
        }
        if gone_meanwhile {
            h.request("ui.clickWidget", json!({"id": tile(1)}), t);
            for _ in 0..90 {
                h.step();
            }
        }
        assert_eq!(h.app.ui.unnamed_selected.len(), if gone_meanwhile { 2 } else { 1 });
        h.app.ui.unnamed_name = "Jane".into();
        h.request("ui.clickWidget", json!({"id": tile(0)}), t);
        h.step();
        if gone_meanwhile {
            // (removed rather than named: a new person's card would move the faces)
            let mut meta = h.app.session.catalog.photo(ids[1]).unwrap().meta.clone();
            meta.regions.clear();
            h.app.session.commit("remove", Op::SetMeta { id: ids[1], meta: Box::new(meta) }).unwrap();
            h.step();
        } else {
            assert!(h.app.ui.unnamed_selected.is_empty(), "the first click unselects the face");
        }
        h.request("ui.clickWidget", json!({"id": tile(0)}), t);
        h.step();
        h.step();
        assert_eq!(h.app.ui.view, crate::state::ViewMode::Detail, "the double click opens the photo");
        assert_eq!(h.app.ui.unnamed_selected, [(ids[0].0, 0)].into(), "gone meanwhile: {gone_meanwhile}");
        assert_eq!(h.app.ui.unnamed_name, "Jane");
    }
}

/// A Shift-click on an unnamed face selects from the face last clicked, also when the list changed in between; if that
/// face is gone, it selects only the face clicked.
#[test]
fn a_shift_click_on_an_unnamed_face_starts_from_the_face_last_clicked_when_the_list_changed() {
    use lightcraft_catalog::Op;
    let t = Duration::from_secs(10);
    // the face removed between the clicks: one before the face last clicked, or that face
    for (gone, expected) in [(0, vec![1, 2]), (2, vec![1])] {
        let mut h = demo([1400.0, 900.0]);
        let ids: Vec<_> = h.app.session.catalog.photos().map(|p| p.id).take(4).collect();
        for id in &ids {
            let mut meta = h.app.session.catalog.photo(*id).unwrap().meta.clone();
            meta.regions = vec![lightcraft_meta::Region {
                rect: lightcraft_geom::Rect { x0: 0.3, y0: 0.2, x1: 0.5, y1: 0.55 },
                kind: lightcraft_meta::RegionKind::Face,
                name: None,
                description: None,
            }];
            h.app.session.commit("setup", Op::SetMeta { id: *id, meta: Box::new(meta) }).unwrap();
        }
        h.request("engine.execute", json!({"command": "view.people"}), t);
        h.settle(SETTLE);
        h.step();
        let tile = |i: usize| format!("unnamed-face:{}:0", ids[i].0);
        h.request("ui.clickWidget", json!({"id": tile(2)}), t);
        for _ in 0..90 {
            h.step();
        }
        let mut meta = h.app.session.catalog.photo(ids[gone]).unwrap().meta.clone();
        meta.regions.clear();
        h.app.session.commit("remove", Op::SetMeta { id: ids[gone], meta: Box::new(meta) }).unwrap();
        for _ in 0..3 {
            h.step();
        }
        let at = h.app.widgets.iter().find(|(w, _)| *w == tile(1)).map(|(_, r)| r.center()).unwrap();
        h.request("ui.click", json!({"x": at.x, "y": at.y, "shift": true}), t);
        for _ in 0..3 {
            h.step();
        }
        let expected: std::collections::HashSet<_> = expected.iter().map(|i: &usize| (ids[*i].0, 0)).collect();
        assert_eq!(h.app.ui.unnamed_selected, expected, "face {gone} removed");
    }
}

/// A new detection can put another face at a selected face's place among its photo's regions: that one is not selected
/// (it would be named), and a Shift-click range doesn't start from it.
#[test]
fn a_face_that_replaces_a_selected_unnamed_face_is_not_selected() {
    use lightcraft_catalog::Op;
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let ids: Vec<_> = h.app.session.catalog.photos().map(|p| p.id).take(3).collect();
    let set_face = |h: &mut Headless, id: lightcraft_catalog::PhotoId, x0: f64| {
        let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
        meta.regions = vec![lightcraft_meta::Region {
            rect: lightcraft_geom::Rect { x0, y0: 0.2, x1: x0 + 0.2, y1: 0.55 },
            kind: lightcraft_meta::RegionKind::Face,
            name: None,
            description: None,
        }];
        h.app.session.commit("setup", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    };
    for id in &ids {
        set_face(&mut h, *id, 0.3);
    }
    h.request("engine.execute", json!({"command": "view.people"}), t);
    h.settle(SETTLE);
    h.step();
    let tile = |i: usize| format!("unnamed-face:{}:0", ids[i].0);
    for i in [0, 1] {
        h.request("ui.clickWidget", json!({"id": tile(i)}), t);
        for _ in 0..90 {
            h.step();
        }
    }
    let selected = |i: &[usize]| i.iter().map(|i| (ids[*i].0, 0)).collect::<std::collections::HashSet<_>>();
    assert_eq!(h.app.ui.unnamed_selected, selected(&[0, 1]));
    set_face(&mut h, ids[1], 0.6);
    for _ in 0..3 {
        h.step();
    }
    assert_eq!(h.app.ui.unnamed_selected, selected(&[0]), "the new face isn't selected; the other one still is");
    let at = h.app.widgets.iter().find(|(w, _)| *w == tile(2)).map(|(_, r)| r.center()).unwrap();
    h.request("ui.click", json!({"x": at.x, "y": at.y, "shift": true}), t);
    for _ in 0..3 {
        h.step();
    }
    assert_eq!(h.app.ui.unnamed_selected, selected(&[0, 2]), "the range doesn't start from the new face");
}

/// By keyboard, Space on a focused unnamed face selects it (the focus stays, to go on to the next) and Return opens its
/// photo, as a double click does.
#[test]
fn an_unnamed_face_is_selected_and_opened_by_keyboard() {
    use crate::state::ViewMode;
    use lightcraft_catalog::Op;
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let id = h.app.session.catalog.photos().map(|p| p.id).next().unwrap();
    let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
    meta.regions = vec![lightcraft_meta::Region {
        rect: lightcraft_geom::Rect { x0: 0.3, y0: 0.2, x1: 0.5, y1: 0.55 },
        kind: lightcraft_meta::RegionKind::Face,
        name: None,
        description: None,
    }];
    h.app.session.commit("setup", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    h.request("engine.execute", json!({"command": "view.people"}), t);
    h.settle(SETTLE);
    h.step();
    let face = egui::Id::unique(("unnamed-face", id.0, 0_usize));
    h.view.ctx.memory_mut(|m| m.request_focus(face));
    h.step();
    h.request("ui.key", json!({"key": "space"}), t);
    h.step();
    h.step();
    assert_eq!(h.app.ui.unnamed_selected.len(), 1, "Space selects it");
    assert!(h.view.ctx.memory(|m| m.has_focus(face)), "the focus stays on it");
    // a screen reader hears it is selected, and the keyboard focus ring is painted over the picture
    h.view.ctx.enable_accesskit();
    h.step();
    h.step();
    let tree = h.view.accesskit.clone().expect("a tree");
    let node = tree.nodes.iter().find(|(_, n)| n.label() == Some("Unnamed face")).expect("the face is in the tree");
    assert_eq!(node.1.toggled(), Some(egui::accesskit::Toggled::True));
    let edge = crate::theme::Tokens::get(&h.view.ctx).photo_accent;
    let outlines: Vec<_> = h
        .view
        .painted_shapes()
        .into_iter()
        .filter_map(|s| if let egui::epaint::Shape::Rect(r) = s { Some(r) } else { None })
        .filter(|r| r.stroke.width > 0.0)
        .collect();
    let face_at = outlines.iter().position(|r| r.stroke.color == edge).expect("the selected face's outline");
    let around = outlines[face_at].rect;
    let ring_at = outlines.iter().position(|r| r.stroke.color != edge && r.rect.center().distance(around.center()) < 1.0).expect("the focus ring");
    assert!(face_at < ring_at, "the ring is over the face");
    h.request("ui.key", json!({"key": "enter"}), t);
    h.step();
    h.step();
    assert_eq!((h.app.ui.view, h.app.session.active()), (ViewMode::Detail, Some(id)), "Return opens it");
}

/// The name field under the unnamed faces is a shared text field: right-click ▸ Paste puts the
/// clipboard's name in, and Esc leaves the field and clears the selection, as Clear does.
#[test]
fn the_unnamed_faces_name_field_pastes_and_escape_clears() {
    use lightcraft_catalog::Op;
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let id = h.app.session.catalog.photos().map(|p| p.id).next().unwrap();
    let mut meta = h.app.session.catalog.photo(id).unwrap().meta.clone();
    meta.regions = vec![lightcraft_meta::Region {
        rect: lightcraft_geom::Rect { x0: 0.3, y0: 0.2, x1: 0.5, y1: 0.55 },
        kind: lightcraft_meta::RegionKind::Face,
        name: None,
        description: None,
    }];
    h.app.session.commit("setup", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    h.request("engine.execute", json!({"command": "view.people"}), t);
    h.settle(SETTLE);
    h.view.clipboard = "Wedding Guest".into();
    for (widget, button) in [
        (format!("unnamed-face:{}:0", id.0), "left"),
        ("field:unnamedName".to_string(), "left"),
        ("field:unnamedName".to_string(), "right"),
        ("field:unnamedName:paste".to_string(), "left"),
    ] {
        let r = h.request("ui.clickWidget", json!({"id": widget, "button": button}), t);
        assert_eq!(r["ok"], true, "{widget}: {r}");
        h.step();
        h.step();
        h.step();
    }
    assert_eq!(h.app.ui.unnamed_name, "Wedding Guest");
    assert_eq!(h.app.ui.unnamed_selected.len(), 1, "still naming");
    h.request("ui.key", json!({"key": "Escape"}), t);
    h.step();
    h.step();
    assert!(h.app.ui.unnamed_selected.is_empty() && h.app.ui.unnamed_name.is_empty(), "Esc cleared the selection and the name");
}

/// A screenful of faces larger than the picture cache's usual budget (96) is all kept: with a fixed budget the same few
/// tiles were evicted and re-requested every frame and stayed blank.
#[test]
fn a_screenful_of_small_faces_is_not_evicted_and_left_blank() {
    use lightcraft_catalog::Op;
    let mut h = demo([1500.0, 1000.0]);
    let t = Duration::from_secs(20);
    let ids: Vec<_> = h.app.session.catalog.photos().map(|p| p.id).collect();
    // seven unnamed faces in every photo of the demo library
    for id in &ids {
        let mut meta = h.app.session.catalog.photo(*id).unwrap().meta.clone();
        meta.regions = (0..7)
            .map(|k| lightcraft_meta::Region {
                rect: lightcraft_geom::Rect { x0: 0.05 + 0.12 * k as f64, y0: 0.2, x1: 0.15 + 0.12 * k as f64, y1: 0.45 },
                kind: lightcraft_meta::RegionKind::Face,
                name: None,
                description: None,
            })
            .collect();
        h.app.session.commit("setup", Op::SetMeta { id: *id, meta: Box::new(meta) }).unwrap();
    }
    // the smallest faces, so a lot of them fit on the screen
    h.request("ui.set", json!({"thumbSize": 90.0, "view": "people"}), t);
    // Lay out the faces before waiting for their workers; a global settle also waits for
    // unrelated work and hides a timed-out initial wait.
    for _ in 0..4 {
        h.step();
    }
    h.step();
    let drawn = h.request("ui.widgets", json!({"filter": "unnamed-face:"}), t)["result"].as_array().map_or(0, Vec::len);
    assert!(drawn > 96, "the test needs more faces on screen than the usual budget, got {drawn}");
    // the pictures are made and kept, well beyond the old budget (a few demo photos share a scene, so two faces can share a
    // picture: the count is a little under the number of tiles)
    let started = Instant::now();
    let timeout = Duration::from_secs(300);
    while h.app.renderer.variant_textures() < drawn - 20 {
        let left = timeout.saturating_sub(started.elapsed());
        assert!(
            !left.is_zero(),
            "variant renders did not finish: {} pictures for {drawn} faces, pending {:?}",
            h.app.renderer.variant_textures(),
            h.app.renderer.pending_slots()
        );
        // Coverage instrumentation makes the procedural scenes expensive. Wait for actual
        // worker progress instead of continuously rebuilding a full People-view frame.
        h.app.renderer.wait_for_worker(left.min(Duration::from_millis(250)));
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    let kept = h.app.renderer.variant_textures();
    assert!(kept > 96 + 30, "{kept} pictures kept for {drawn} faces on screen");
    // and they stay: many more frames, and none is evicted to be asked for again
    for _ in 0..30 {
        h.step();
    }
    assert!(h.app.renderer.variant_textures() >= kept, "{} pictures kept after more frames, {kept} before", h.app.renderer.variant_textures());
}

/// `ui.inspect` says how hard the face scan is allowed to work and whether the window counts as in front, so a slow
/// scan can be told from a stuck one.
#[test]
fn inspect_reports_the_face_scan_pace() {
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    h.settle(SETTLE);
    h.step();
    let r = h.request("ui.inspect", json!({}), t);
    let scan = &r["result"]["faceScan"];
    assert!(["pause", "light", "normal", "full"].contains(&scan["pace"].as_str().unwrap_or("")), "{scan}");
    assert!(scan["focused"].is_boolean() && scan["pending"].is_u64() && scan["indexed"].is_u64(), "{scan}");
}

/// Profile browser: live variant thumbnails, hover previews in the loupe without touching the
/// photo or its history, click applies, the star toggles the favourite.
#[test]
fn profile_browser_previews_on_hover_and_applies_on_click() {
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail"}), t);
    let r = h.request("engine.execute", json!({"command": "panel.profiles"}), t);
    assert_eq!(r["result"]["open"], true, "{r}");
    h.settle(SETTLE);
    let id = h.app.session.active().unwrap();
    let photo = |h: &Headless| h.app.session.catalog.photo(id).unwrap().clone();
    let before = photo(&h);
    h.step_until(SETTLE, |h| h.app.renderer.variant_textures() >= 6);
    assert!(h.app.renderer.variant_textures() >= 6, "variant thumbnails rendered: {}", h.app.renderer.variant_textures());
    // hover: the loupe shows the look, nothing is committed
    let r = h.request("ui.hoverWidget", json!({"id": "profileCell:lc.vivid"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    // the hover render can land after a quiet spell on a loaded machine (FreeBSD CI): wait for it
    h.step_until(SETTLE, |h| h.app.loupe_shown.map(|l| l.1) == Some("hover"));
    assert_eq!(h.app.hover_preview.as_ref().map(|p| p.label.as_str()), Some("Profile: Vivid"));
    assert_eq!(h.app.loupe_shown.map(|l| l.1), Some("hover"));
    let hover = h.app.renderer.textures.get(&crate::render::Slot::Hover).expect("hover render");
    assert_eq!(hover.photo, id);
    let after = photo(&h);
    assert_eq!((after.develop.clone(), after.history.len()), (before.develop.clone(), before.history.len()), "hover leaves the photo alone");
    assert_eq!(h.app.session.undo.len(), 0);
    // moving away ends the preview
    h.request("ui.move", json!({"x": 5, "y": 500}), t);
    h.step();
    assert!(h.app.hover_preview.is_none());
    // click applies (the photo had no History: its step goes over an Import step); the star toggles the favourite
    assert!(before.history.is_empty());
    h.request("ui.clickWidget", json!({"id": "profileCell:lc.vivid"}), t);
    assert_eq!(photo(&h).develop.profile.id, "lc.vivid");
    assert_eq!(photo(&h).history.len(), 2);
    h.request("ui.clickWidget", json!({"id": "profileStar:lc.portrait"}), t);
    assert_eq!(h.app.session.profile_favorites, ["lc.portrait"]);
    assert_eq!(photo(&h).develop.profile.id, "lc.vivid", "the star doesn't apply");
    h.settle(SETTLE);
}

/// Hovering the applied profile shows the applied look (no preview), not the last other profile hovered.
#[test]
fn hovering_the_applied_profile_drops_the_last_hover() {
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail"}), t);
    h.request("engine.execute", json!({"command": "panel.profiles"}), t);
    h.settle(SETTLE);
    h.request("ui.clickWidget", json!({"id": "profileCell:lc.vivid"}), t);
    h.request("ui.hoverWidget", json!({"id": "profileCell:lc.portrait"}), t);
    h.step();
    assert!(h.app.hover_preview.is_some(), "another profile previews");
    h.request("ui.hoverWidget", json!({"id": "profileCell:lc.vivid"}), t);
    h.step();
    assert!(h.app.hover_preview.is_none(), "the applied profile is shown, not the last hovered one");
}

/// A film pack of hundreds of imported LUTs: the browser builds only the cells in view (and
/// raises the variant-texture budget for them), not a tile for every profile every frame.
#[test]
fn profile_browser_with_a_large_lut_pack_builds_only_visible_cells() {
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    const PACK: &str = "VSCO Film";
    for i in 0..200 {
        h.app.session.lut_profiles.push(lightcraft_engine::cmd::lut_profiles::LutProfile {
            id: format!("lut:vsco-{i:03}"),
            name: format!("Portra {i:03}"),
            group: PACK.into(),
            file: String::new(),
            look: None,
            imported_as: None,
        });
    }
    h.request("ui.set", json!({"view": "detail"}), t);
    let r = h.request("engine.execute", json!({"command": "panel.profiles"}), t);
    assert_eq!(r["result"]["open"], true, "{r}");
    h.settle(SETTLE);
    h.step();
    let cells = |h: &Headless| h.app.widgets.iter().filter(|(w, _)| w.starts_with("profileCell:")).map(|(w, _)| w.clone()).collect::<Vec<_>>();
    let first = cells(&h);
    // built-in groups plus a window of rows, never the whole 200
    assert!(!first.is_empty(), "the browser builds cells");
    assert!(first.len() < 80, "{} cells built (not the whole pack)", first.len());
    assert!(h.app.renderer.variant_textures() < 80, "{} thumbnails", h.app.renderer.variant_textures());
    // scrolling brings the pack (and later pack rows) into view
    let r = h.request("ui.hoverWidget", json!({"id": first.first().cloned().unwrap_or_default()}), t);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..40 {
        h.request("ui.scroll", json!({"dy": -600}), t);
        h.step();
    }
    h.step();
    let later = cells(&h);
    assert!(later.iter().any(|w| w.starts_with("profileCell:lut:vsco-")), "the pack is listed after scrolling: {later:?}");
    let deep = later.iter().filter_map(|w| w.strip_prefix("profileCell:lut:vsco-")).filter_map(|n| n.parse::<usize>().ok()).max();
    assert!(deep.is_some_and(|n| n > 50), "scrolled pack rows: {deep:?}");
    assert!(later.len() < 80, "{} cells still built after scrolling", later.len());
    h.settle(SETTLE);
}

/// A focused profile cell stays built after it is scrolled far out of view, so keyboard focus
/// and its accessibility node are not dropped (the Keyword List's pattern).
#[test]
fn a_focused_profile_cell_stays_built_when_scrolled_out_of_view() {
    let mut h = demo([1400.0, 700.0]);
    let t = Duration::from_secs(10);
    for i in 0..60 {
        h.app.session.lut_profiles.push(lightcraft_engine::cmd::lut_profiles::LutProfile {
            id: format!("lut:pack-{i:03}"),
            name: format!("Look {i:03}"),
            group: "Film Pack".into(),
            file: String::new(),
            look: None,
            imported_as: None,
        });
    }
    h.request("ui.set", json!({"view": "detail"}), t);
    h.request("engine.execute", json!({"command": "panel.profiles"}), t);
    h.settle(SETTLE);
    h.step();
    let cells = |h: &Headless| h.app.widgets.iter().filter(|(w, _)| w.starts_with("profileCell:")).map(|(w, _)| w.clone()).collect::<Vec<_>>();
    let target = "profileCell:lc.color".to_string();
    let before = cells(&h);
    assert!(before.contains(&target), "built-in cell is in view: {before:?}");
    assert!(!before.iter().any(|w| w.starts_with("profileCell:lut:")), "the pack is still below the fold: {before:?}");
    crate::panels::profiles::Held::hold_for_test(&h.view.ctx, "", "lc.color");
    h.step();
    assert!(cells(&h).contains(&target), "still built while in view after hold: {:?}", cells(&h));
    // ui.scroll is a wheel at the pointer: hover the browser so the right panel takes it
    let r = h.request("ui.hoverWidget", json!({"id": target.clone()}), t);
    assert_eq!(r["ok"], true, "{r}");
    let mut after = Vec::new();
    for _ in 0..50 {
        h.request("ui.scroll", json!({"dy": -800}), t);
        h.step();
        after = cells(&h);
        // pack cells only appear once the wheel has actually moved the band
        if after.iter().any(|w| w.starts_with("profileCell:lut:")) {
            break;
        }
    }
    assert!(after.iter().any(|w| w.starts_with("profileCell:lut:")), "the scroll reached the pack (the wheel hit the browser): {after:?}");
    // "Still built" only proves `Held` retention if the target is *outside* the expanded band
    // (`clip_rect` expanded by the 48 pt overscan in `visible`). The panel body is the scroll
    // viewport stand-in: keep scrolling until the registered rect clears it by that overscan.
    let rect = |h: &Headless| h.app.widgets.iter().find(|(w, _)| w == &target).map(|(_, r)| *r);
    let panel = h.app.widgets.iter().find(|(w, _)| w == "panel:right_panel").map(|(_, r)| *r).expect("the right panel is laid out");
    for _ in 0..50 {
        let Some(tr) = rect(&h) else { break };
        if tr.bottom() <= panel.top() - 48.0 {
            break;
        }
        h.request("ui.scroll", json!({"dy": -800}), t);
        h.step();
        after = cells(&h);
    }
    let tr = rect(&h).expect("the focused cell is still registered (Held)");
    assert!(tr.bottom() <= panel.top() - 48.0, "the target row is outside the expanded band (48 pt overscan): {tr:?} panel {panel:?}");
    assert!(after.contains(&target), "the focused cell is still built after scrolling out of view: {target}; cells: {after:?}");
}

/// Alt+Shift+P opens the Profile Browser from the keymap default.
#[test]
fn alt_shift_p_opens_the_profile_browser() {
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail"}), t);
    h.settle(SETTLE);
    assert_eq!(crate::shortcuts::shortcut_of(&h.app.ui.settings.keymap, "panel.profiles"), Some("Alt+Shift+P"), "declared default");
    h.request("ui.key", json!({"key": "p", "alt": true, "shift": true}), t);
    h.settle(SETTLE);
    h.step();
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Profiles, "Alt+Shift+P opens the browser");
    h.settle(SETTLE);
}

/// Holding Alt+Shift+P past key-repeat must not flicker the browser: `panel.profiles` toggles
/// Profiles ⇄ Edit, so only a fresh press may fire it. egui marks `repeat` from `keys_down`
/// (first down is not a repeat; later downs while the key is held are), so the chord is held
/// across the ticks rather than released between them.
#[test]
fn alt_shift_p_ignores_key_repeat() {
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail"}), t);
    h.settle(SETTLE);
    // first down opens (egui: not a repeat); no up yet — the chord stays held
    h.request("ui.key", json!({"key": "p", "alt": true, "shift": true, "action": "down"}), t);
    h.settle(SETTLE);
    h.step();
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Profiles, "the first press opens the browser");
    // further downs while the key is held are key-repeat ticks and must not toggle
    for i in 0..5 {
        h.request("ui.key", json!({"key": "p", "alt": true, "shift": true, "action": "down"}), t);
        h.settle(SETTLE);
        h.step();
        assert_eq!(h.app.ui.right, crate::state::RightPanel::Profiles, "key repeat {i} must not toggle the browser closed while the chord is held");
    }
    // release, then a fresh press still toggles
    h.request("ui.key", json!({"key": "p", "alt": true, "shift": true, "action": "up"}), t);
    h.settle(SETTLE);
    h.request("ui.key", json!({"key": "p", "alt": true, "shift": true}), t);
    h.settle(SETTLE);
    h.step();
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Edit, "a second press toggles back to Edit when Tools is exposed");
}

/// The app rebuilds Alt+digit and Shift+Tab presses itself (egui never sees them), so it has to
/// tell their repeats apart: held, a rebound one must not flicker the browser either.
#[test]
fn held_rebuilt_chords_toggle_the_profile_browser_once() {
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let cases = [("Alt+3", json!({"key": "3", "alt": true})), ("Shift+Tab", json!({"key": "tab", "shift": true}))];
    for (shortcut, chord) in cases {
        h.request("ui.set", json!({"view": "detail", "right": "edit"}), t);
        h.settle(SETTLE);
        h.app.run("app.setShortcut", json!({"id": "panel.profiles", "shortcut": shortcut})).unwrap();
        h.settle(SETTLE);
        let mut down = chord.clone();
        down["action"] = json!("down");
        for i in 0..4 {
            h.request("ui.key", down.clone(), t);
            h.settle(SETTLE);
            h.step();
            assert_eq!(h.app.ui.right, crate::state::RightPanel::Profiles, "{shortcut}: held press {i}");
        }
        let mut up = chord.clone();
        up["action"] = json!("up");
        h.request("ui.key", up, t);
        h.settle(SETTLE);
        h.request("ui.key", chord, t);
        h.settle(SETTLE);
        h.step();
        assert_eq!(h.app.ui.right, crate::state::RightPanel::Edit, "{shortcut}: a second press toggles back");
    }
}

/// Rebinding `panel.profiles` to a clipboard chord must work even though the host routes
/// Cmd+C / Cmd+X / Cmd+V as clipboard events rather than key presses.
#[test]
fn rebound_clipboard_chords_open_the_profile_browser() {
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let cases = [("Cmd+C", egui::Event::Copy), ("Cmd+X", egui::Event::Cut), ("Cmd+V", egui::Event::Paste("text".into()))];
    for (shortcut, event) in cases {
        h.request("ui.set", json!({"view": "detail", "right": "edit"}), t);
        h.settle(SETTLE);
        h.app.run("app.setShortcut", json!({"id": "panel.profiles", "shortcut": shortcut})).unwrap();
        h.events.push(event);
        h.settle(SETTLE);
        h.step();
        assert_eq!(h.app.ui.right, crate::state::RightPanel::Profiles, "{shortcut} opens the browser through its routed clipboard event");
    }
}

/// The host's clipboard events carry no repeat flag, so a held clipboard chord still toggles on
/// each host repeat (egui-winit emits a fresh Clipboard event per repeat tick).
#[test]
fn held_clipboard_chords_have_no_repeat_flag() {
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "edit"}), t);
    h.settle(SETTLE);
    h.app.run("app.setShortcut", json!({"id": "panel.profiles", "shortcut": "Cmd+C"})).unwrap();
    h.events.push(egui::Event::Copy);
    h.settle(SETTLE);
    h.step();
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Profiles, "first copy opens the browser");
    h.events.push(egui::Event::Copy);
    h.settle(SETTLE);
    h.step();
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Edit, "a repeat copy toggles it back: clipboard events have no repeat flag");
}

/// Rebinding `panel.profiles` to Escape must work even though the runtime routes Escape as the
/// window's Cancel intent rather than a raw key press.
#[test]
fn escape_can_be_bound_to_panel_profiles() {
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "edit"}), t);
    h.settle(SETTLE);
    h.app.run("app.setShortcut", json!({"id": "panel.profiles", "shortcut": "Escape"})).unwrap();
    h.request("ui.key", json!({"key": "esc"}), t);
    h.settle(SETTLE);
    h.step();
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Profiles, "Escape opens the browser when rebound");
}

/// The preset applied to a photo is still marked (and its Amount slider back) after visiting
/// another photo, which shows none (issue #2392); an edit to the photo drops the mark.
#[test]
fn applied_preset_is_marked_again_on_returning_to_the_photo() {
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail"}), t);
    h.request("engine.execute", json!({"command": "panel.presets"}), t);
    h.settle(SETTLE);
    let a = h.app.session.active().unwrap();
    let b = h.app.session.visible_cloned().into_iter().find(|id| *id != a).unwrap();
    let has = |h: &Headless, w: &str| h.app.widgets.iter().any(|(id, _)| id == w);
    let marked = |h: &Headless| {
        let r = h.app.widgets.iter().find(|(id, _)| id == "presetApplied").map(|(_, r)| *r)?;
        h.app.widgets.iter().find(|(id, wr)| id.starts_with("preset:") && *wr == r).map(|(id, _)| id.clone())
    };
    let r = h.request("ui.clickWidget", json!({"id": "preset:lc.warm-glow"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(marked(&h).as_deref(), Some("preset:lc.warm-glow"));
    assert!(has(&h, "slider:presetAmount"));
    for (photo, want) in [(b, None), (a, Some("preset:lc.warm-glow"))] {
        h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [photo.0]}}), t);
        h.settle(SETTLE);
        h.step();
        assert_eq!(marked(&h).as_deref(), want, "on photo {photo:?}");
        assert_eq!(has(&h, "slider:presetAmount"), want.is_some(), "the Amount slider follows the mark");
    }
    h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "light.exposure", "value": 0.5}}), t);
    h.settle(SETTLE);
    h.step();
    assert_eq!(marked(&h), None, "an edit after the preset drops the mark");
}

/// A preset applied while the active photo lies outside the selection changes only the
/// selection, so the active photo isn't marked as having it.
#[test]
fn applied_preset_is_not_marked_on_an_active_photo_outside_the_selection() {
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail"}), t);
    h.request("engine.execute", json!({"command": "panel.presets"}), t);
    h.settle(SETTLE);
    let a = h.app.session.active().unwrap();
    let b = h.app.session.visible_cloned().into_iter().find(|id| *id != a).unwrap();
    h.app.session.selection.ids = vec![b];
    h.app.session.selection.active = Some(a);
    let before = h.app.session.develop_of(a).unwrap();
    let r = h.request("ui.clickWidget", json!({"id": "preset:lc.warm-glow"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h.step();
    assert_eq!(h.app.session.active(), Some(a));
    assert!(*h.app.session.develop_of(a).unwrap() == *before, "the active photo wasn't changed");
    assert!(!h.app.widgets.iter().any(|(id, _)| id == "presetApplied"), "nor marked");
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [b.0]}}), t);
    h.settle(SETTLE);
    h.step();
    assert!(h.app.widgets.iter().any(|(id, _)| id == "presetApplied"), "the selected photo is");
}

/// Presets column: resting on a preset previews it in the loupe without a history entry;
/// thumbnails are variant renders; Create Preset includes only the checked groups.
#[test]
fn preset_hover_previews_and_create_preset_groups() {
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail"}), t);
    h.request("engine.execute", json!({"command": "panel.presets"}), t);
    h.settle(SETTLE);
    let id = h.app.session.active().unwrap();
    let photo = |h: &Headless| h.app.session.catalog.photo(id).unwrap().clone();
    let before = photo(&h);
    h.request("ui.hoverWidget", json!({"id": "preset:lc.bw-high-contrast"}), t);
    h.settle(SETTLE);
    h.step_until(SETTLE, |h| h.app.loupe_shown.map(|l| l.1) == Some("hover"));
    assert_eq!(h.app.hover_preview.as_ref().map(|p| p.label.as_str()), Some("Preset: High Contrast B&W"));
    assert_eq!(h.app.loupe_shown.map(|l| l.1), Some("hover"));
    let after = photo(&h);
    assert_eq!(after.develop, before.develop);
    assert_eq!(after.history.len(), before.history.len(), "no history entry while hovering");
    assert!(h.app.session.undo.is_empty());
    // hovering down across group headers within the presets list retains the preview (no flicker)
    h.request("ui.hoverWidget", json!({"id": "presetGroup:Creative"}), t);
    h.step();
    assert_eq!(h.app.hover_preview.as_ref().map(|p| p.label.as_str()), Some("Preset: High Contrast B&W"));
    // hovering another preset switches smoothly to it
    h.request("ui.hoverWidget", json!({"id": "preset:lc.warm-glow"}), t);
    h.settle(SETTLE);
    h.step();
    assert_eq!(h.app.hover_preview.as_ref().map(|p| p.label.as_str()), Some("Preset: Warm Glow"));
    // thumbnails: variant textures for the visible presets
    h.app.ui.preset_thumbs = true;
    h.request("ui.move", json!({"x": 5, "y": 500}), t);
    h.settle(SETTLE);
    h.step();
    assert!(h.app.hover_preview.is_none());
    assert!(h.app.renderer.variant_textures() >= 5, "{}", h.app.renderer.variant_textures());
    // Create Preset with a group checklist: untick Light, keep Effects
    h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "light.exposure", "value": 0.5}}), t);
    h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "effects.clarity", "value": 25}}), t);
    h.app.ui.dialog = Some(crate::state::Dialog::create_preset());
    h.step();
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "presetInclude:light"}), t);
    assert_eq!(r["ok"], true, "{r}");
    match &h.app.ui.dialog {
        Some(crate::state::Dialog::CreatePreset { groups, .. }) => {
            assert!(!groups.iter().any(|g| g == "light") && groups.iter().any(|g| g == "effects"), "{groups:?}");
            assert!(!groups.iter().any(|g| g == "crop" || g == "masks"), "crop and masks off by default");
        }
        d => panic!("dialog: {d:?}"),
    }
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_eq!(r["ok"], true, "{r}");
    let p = h.app.session.presets.iter().find(|p| !p.builtin).expect("created").clone();
    assert!(p.settings.get("light").is_none() && p.settings["effects"]["clarity"] == 25.0, "{}", p.settings);
    h.settle(SETTLE);
}

/// A collection of thousands of presets (a Lightroom library imported whole) lists only the
/// rows in view: a few dozen widgets and thumbnails a frame, not one per preset (every frame
/// built all of them and froze the app for seconds); scrolling brings later rows in.
#[test]
fn presets_panel_with_thousands_of_presets_builds_only_visible_rows() {
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let many = (0..5000)
        .map(|i| lightcraft_develop::Preset {
            id: format!("user.big.{i}"),
            name: format!("Look {i}"),
            group: format!("Big {:02}", i / 500),
            settings: json!({"light": {"exposure": (i % 20) as f64 / 10.0}}),
            favorite: false,
            builtin: false,
        })
        .collect();
    assert_eq!(h.app.session.add_presets(many).len(), 5000);
    h.request("ui.set", json!({"view": "detail"}), t);
    h.request("engine.execute", json!({"command": "panel.presets"}), t);
    h.app.ui.preset_thumbs = true;
    h.settle(SETTLE);
    h.step();
    let rows = |h: &Headless| h.app.widgets.iter().filter(|(w, _)| w.starts_with("preset:")).map(|(w, _)| w.clone()).collect::<Vec<_>>();
    let first = rows(&h);
    assert!((5..60).contains(&first.len()), "{} rows built", first.len());
    assert!(h.app.renderer.variant_textures() < 60, "{} thumbnails", h.app.renderer.variant_textures());
    assert!(h.app.widgets.iter().any(|(w, _)| w == "presetGroup:Big 09"), "every group header is listed");
    let started = std::time::Instant::now();
    h.step();
    eprintln!("presets panel frame with 5000 presets: {:?}", started.elapsed());
    // scroll far down over the list: later presets come into view
    let r = h.request("ui.hoverWidget", json!({"id": first[first.len() / 2]}), t);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..20 {
        h.request("ui.scroll", json!({"dy": -2000}), t);
        h.step();
    }
    h.step();
    let later = rows(&h);
    assert!((5..60).contains(&later.len()), "{} rows built", later.len());
    let deep = later.iter().filter_map(|w| w.strip_prefix("preset:user.big.")).filter_map(|n| n.parse::<usize>().ok()).max();
    assert!(deep.is_some_and(|n| n > 500), "scrolled rows: {later:?}");
}

/// With `label` and `labels` both set (a saved single-label filter, or an agent), the filter
/// bar lights only the labels that pass both, and a click starts from those, not their union.
#[test]
fn filter_bar_labels_from_label_and_labels() {
    use lightcraft_catalog::ColorLabel;
    let mut h = demo([1400.0, 800.0]);
    let t = Duration::from_secs(10);
    h.request("engine.execute", json!({"command": "view.filterBar"}), t);
    h.app.session.execute("library.filter", &json!({"label": "red", "labels": ["red", "yellow"]})).unwrap();
    // a frame so the bar is laid out for the new filter before the click
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "filter:label-green"}), t);
    assert_eq!(r["ok"], true, "{r}");
    let f = h.app.session.filter.clone();
    assert_eq!((f.label, f.labels), (None, vec![ColorLabel::Red, ColorLabel::Green]));
    // nothing passes both: nothing is lit, so a click shows just that label
    h.app.session.execute("library.filter", &json!({"label": "red", "labels": ["yellow"]})).unwrap();
    h.step();
    h.request("ui.clickWidget", json!({"id": "filter:label-green"}), t);
    let f = h.app.session.filter.clone();
    assert_eq!((f.label, f.labels), (None, vec![ColorLabel::Green]));
    h.settle(SETTLE);
}

/// No label is one more choice of the label multi-select: a swatch clicked after it keeps it on, and clicking it again
/// leaves the swatches as they were (#5028).
#[test]
fn filter_bar_no_label_combines_with_the_swatches() {
    use lightcraft_catalog::ColorLabel;
    let mut h = demo([1400.0, 800.0]);
    let t = Duration::from_secs(10);
    h.request("engine.execute", json!({"command": "view.filterBar"}), t);
    for (w, labels, unlabeled) in
        [("filter:label-none", vec![], true), ("filter:label-red", vec![ColorLabel::Red], true), ("filter:label-none", vec![ColorLabel::Red], false)]
    {
        h.step();
        let r = h.request("ui.clickWidget", json!({"id": w}), t);
        assert_eq!(r["ok"], true, "{w}: {r}");
        let f = h.app.session.filter.clone();
        assert_eq!((f.label, f.labels, f.unlabeled), (None, labels, unlabeled), "after {w}");
    }
    h.settle(SETTLE);
}

/// The filter bar drives `library.filter` and saves the view as a smart album.
#[test]
fn filter_bar_filters_and_saves_a_smart_album() {
    let mut h = demo([1400.0, 800.0]);
    let t = Duration::from_secs(10);
    let all = h.app.session.visible_cloned().len();
    h.request("engine.execute", json!({"command": "view.filterBar"}), t);
    assert!(h.app.ui.filter_bar);
    for w in ["filter:star3", "filter:pick", "filter:label-red", "filter:label-red"] {
        let r = h.request("ui.clickWidget", json!({"id": w}), t);
        assert_eq!(r["ok"], true, "{w}: {r}");
    }
    let f = h.app.session.filter.clone();
    assert_eq!((f.rating, f.flag, &f.flags[..], f.label), (3, None, &[lightcraft_catalog::Flag::Pick][..], None), "a second click clears the label");
    let n = h.app.session.visible_cloned().len();
    assert!(n > 0 && n < all);
    h.request("ui.clickWidget", json!({"id": "button:filterSave"}), t);
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::NewSmartAlbum { .. })));
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_eq!(r["ok"], true, "{r}");
    let smart = h.app.session.catalog.albums().find(|a| a.is_smart()).expect("smart album").id;
    assert_eq!(h.app.session.catalog.album_count(smart), n);
    h.request("ui.clickWidget", json!({"id": "button:filterClear"}), t);
    assert_eq!(h.app.session.filter, Default::default());
    assert_eq!(h.app.session.visible_cloned().len(), all);
    h.settle(SETTLE);
}

/// The filter bar's flag buttons toggle on and off together, as Lightroom Classic's do (#2588):
/// Picked + Unflagged shows everything but the rejects, a second click turns one off, and a
/// filter saved with the old single flag shows its button lit and folds into the list.
#[test]
fn filter_bar_flags_combine() {
    use lightcraft_catalog::Flag;
    let mut h = demo([1400.0, 800.0]);
    let t = Duration::from_secs(10);
    let ids: Vec<u64> = h.app.session.catalog.photos().take(3).map(|p| p.id.0).collect();
    for (id, f) in ids.iter().zip(["pick", "reject", "none"]) {
        h.app.session.execute("photo.flag", &json!({"ids": [id], "flag": f})).unwrap();
    }
    let rejects = h.app.session.catalog.photos().filter(|p| p.in_library() && p.flag == Flag::Reject).count();
    let all = h.app.session.visible_cloned().len();
    h.request("engine.execute", json!({"command": "view.filterBar"}), t);
    for w in ["filter:none", "filter:pick"] {
        let r = h.request("ui.clickWidget", json!({"id": w}), t);
        assert_eq!(r["ok"], true, "{w}: {r}");
    }
    assert_eq!(h.app.session.filter.flags, vec![Flag::Pick, Flag::None]);
    assert_eq!(h.app.session.visible_cloned().len(), all - rejects);
    h.request("ui.clickWidget", json!({"id": "filter:none"}), t);
    assert_eq!(h.app.session.filter.flags, vec![Flag::Pick]);
    // an old single-flag filter: Unflagged joins it instead of replacing it
    h.app.session.execute("library.filter", &json!({"flag": "reject", "flags": []})).unwrap();
    h.request("ui.clickWidget", json!({"id": "filter:none"}), t);
    let f = h.app.session.filter.clone();
    assert_eq!((f.flag, f.flags), (None, vec![Flag::Reject, Flag::None]));
    // both set through the API: only Picked passes, so only Picked is lit and Unflagged joins it
    h.app.session.execute("library.filter", &json!({"flag": "pick", "flags": ["pick", "none"]})).unwrap();
    h.request("ui.clickWidget", json!({"id": "filter:none"}), t);
    let f = h.app.session.filter.clone();
    assert_eq!((f.flag, f.flags), (None, vec![Flag::Pick, Flag::None]));
    h.settle(SETTLE);
}

/// The photo grid shows date headers (registered as `group:<date>` widgets); clicking one
/// selects that day's photos; month headers when zoomed out; none when grouping is off.
#[test]
fn grid_groups_by_capture_date() {
    let mut h = demo([1300.0, 800.0]);
    let t = Duration::from_secs(10);
    h.settle(SETTLE);
    let groups = h.app.session.execute("library.groups", &json!({})).unwrap();
    let first = groups[0].clone();
    let key = first["key"].as_str().unwrap().to_string();
    let r = h.request("ui.clickWidget", json!({"id": format!("group:{key}")}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.session.selection.ids.len() as u64, first["count"].as_u64().unwrap());
    // zoomed out: month headers
    h.app.ui.thumb_size = 120.0;
    h.settle(SETTLE);
    let vis = h.app.session.visible_cloned();
    let month = h.app.session.catalog.date_runs(&vis, h.app.session.sort.key, lightcraft_catalog::GroupBy::Month);
    let r = h.request("ui.clickWidget", json!({"id": format!("group:{}", month[0].key)}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.request("engine.execute", json!({"command": "library.sort", "params": {"group": "none"}}), t);
    let r = h.request("ui.clickWidget", json!({"id": format!("group:{}", month[0].key)}), t);
    assert_eq!(r["ok"], false, "no headers: {r}");
    h.settle(SETTLE);
}

/// With Automatic grouping, neighbouring sparse days of a month share one header (the demo
/// library has one or two photos on each of its days): clicking it selects exactly its photos,
/// which sit together in the grid; asking for days gives a single day's header back.
#[test]
fn grid_folds_sparse_days_under_one_header() {
    use crate::state::ViewMode;
    let t = Duration::from_secs(10);
    for view in [ViewMode::PhotoGrid, ViewMode::SquareGrid] {
        let mut h = demo([1300.0, 800.0]);
        h.app.ui.view = view;
        h.settle(SETTLE);
        let vis = h.app.session.visible_cloned();
        let first = h.app.session.execute("library.groups", &json!({})).unwrap()[0].clone();
        let (start, count) = (first["start"].as_u64().unwrap() as usize, first["count"].as_u64().unwrap() as usize);
        let key = first["key"].as_str().unwrap().to_string();
        assert!(count > 2, "{view:?}: a header over several sparse days: {first}");
        assert!(key.len() < 10, "{view:?}: more than one day: {first}");
        let r = h.request("ui.clickWidget", json!({"id": format!("group:{key}")}), t);
        assert_eq!(r["ok"], true, "{view:?}: {r}");
        let mut selected: Vec<u64> = h.app.session.selection.ids.iter().map(|id| id.0).collect();
        let mut under: Vec<u64> = vis[start..start + count].iter().map(|id| id.0).collect();
        selected.sort_unstable();
        under.sort_unstable();
        assert_eq!(selected, under, "{view:?}");
        // its photos run on in one row, not one row per day
        let top = |h: &Headless, id: u64| h.app.widgets.iter().find(|(w, _)| *w == format!("thumb:{id}")).map(|(_, r)| r.top());
        let (a, b) = (top(&h, vis[start].0), top(&h, vis[start + 1].0));
        assert!(a.is_some() && a == b, "{view:?}: the first two photos share a row: {a:?} {b:?}");
        // days: the first header is one day
        h.request("engine.execute", json!({"command": "library.sort", "params": {"group": "day"}}), t);
        h.settle(SETTLE);
        let day = h.app.session.execute("library.groups", &json!({})).unwrap()[0].clone();
        let day_key = day["key"].as_str().unwrap().to_string();
        assert_eq!(day_key.len(), 10, "{view:?}: {day}");
        let r = h.request("ui.clickWidget", json!({"id": format!("group:{day_key}")}), t);
        assert_eq!(r["ok"], true, "{view:?}: {r}");
        assert_eq!(h.app.session.selection.ids.len() as u64, day["count"].as_u64().unwrap(), "{view:?}");
    }
}

/// Keywords: the left-panel tree filters (children included), opens levels, the rename dialog
/// renames library-wide, and the Keywords panel adds a suggestion.
#[test]
fn keyword_list_filters_renames_and_suggests() {
    // tall: the demo library's own keywords come first in the list
    let mut h = demo([1300.0, 1800.0]);
    // Host folders arrive asynchronously above Keywords. Keep this keyword fixture's
    // geometry independent of their existence and the background stat timing.
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        h.app.ui.hidden_locations.extend(
            ["Pictures", "Desktop", "Downloads", ""]
                .map(|sub| if sub.is_empty() { home.clone() } else { std::path::Path::new(&home).join(sub).to_string_lossy().to_string() }),
        );
    }
    let t = Duration::from_secs(10);
    let vis: Vec<u64> = h.app.session.visible_cloned().iter().map(|p| p.0).collect();
    let ex = |h: &mut Headless, c: &str, p: Value| h.request("engine.execute", json!({"command": c, "params": p}), Duration::from_secs(10));
    ex(&mut h, "photo.setMeta", json!({"ids": [vis[0], vis[1]], "addKeywords": ["travel|italy"]}));
    ex(&mut h, "photo.setMeta", json!({"ids": [vis[2]], "addKeywords": ["travel|france"]}));
    h.request("ui.set", json!({"leftPanel": true}), t);
    // clicks land on last frame's layout: let the keyword list settle first (on a loaded machine a
    // row could still move, and the click then hit its neighbour, e.g. "sunrise")
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "source:keyword:travel"}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.session.filter.keyword.as_deref(), Some("travel"));
    assert_eq!(h.app.session.visible_cloned().len(), 3);
    // open the level, filter by the child
    h.request("ui.clickWidget", json!({"id": "keywordToggle:travel"}), t);
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "source:keyword:travel|italy"}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.session.visible_cloned().len(), 2);
    h.app.ui.dialog = Some(crate::state::Dialog::RenameKeyword { from: "travel".into(), to: "trips".into() });
    h.settle(SETTLE);
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.session.filter.keyword.as_deref(), Some("trips|italy"));
    assert_eq!(h.app.session.visible_cloned().len(), 2);
    // Keywords panel: suggestions co-occurring with the photo's keywords
    h.request("engine.execute", json!({"command": "library.clearFilter"}), t);
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [vis[1]]}}), t);
    ex(&mut h, "photo.setMeta", json!({"ids": [vis[0]], "addKeywords": ["gelato"]}));
    h.request("ui.set", json!({"right": "keywords"}), t);
    assert!(h.settle(SETTLE), "keyword suggestions did not settle");
    let r = h.request("ui.clickWidget", json!({"id": "kwSuggest:gelato"}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.session.catalog.photo(lightcraft_catalog::PhotoId(vis[1])).unwrap().meta.keywords.contains(&"gelato".to_string()));
    h.settle(SETTLE);
}

/// Rename Keyword's name field is a shared text field. It opens with the name selected, so
/// typing replaces it, and Return renames; right-click ▸ Paste works too; Esc cancels the
/// dialog and renames nothing.
#[test]
fn the_rename_keyword_field_selects_pastes_and_cancels() {
    let mut h = demo([1200.0, 800.0]);
    let t = Duration::from_secs(10);
    let first = h.app.session.visible_cloned()[0].0;
    h.request("engine.execute", json!({"command": "photo.setMeta", "params": {"ids": [first], "addKeywords": ["travel"]}}), t);
    let keywords = |h: &Headless| h.app.session.catalog.photo(lightcraft_catalog::PhotoId(first)).unwrap().meta.keywords.clone();
    let open = |h: &mut Headless, name: &str| {
        h.app.ui.dialog = Some(crate::state::Dialog::RenameKeyword { from: name.into(), to: name.into() });
        h.settle(SETTLE);
    };
    let ask = |h: &mut Headless, method: &str, params: serde_json::Value| {
        let r = h.request(method, params.clone(), t);
        assert_eq!(r["ok"], true, "{method} {params}: {r}");
        h.settle(SETTLE);
    };
    // typing replaces the selected name
    open(&mut h, "travel");
    ask(&mut h, "ui.text", json!({"text": "trips"}));
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    assert!(keywords(&h).contains(&"trips".to_string()) && !keywords(&h).contains(&"travel".to_string()), "{:?}", keywords(&h));
    assert_eq!(h.app.ui.dialog, None);
    // the menu's Paste
    open(&mut h, "trips");
    h.view.clipboard = "weddings".into();
    ask(&mut h, "ui.clickWidget", json!({"id": "field:keywordName", "button": "right"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "field:keywordName:paste"}));
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    assert!(keywords(&h).contains(&"weddings".to_string()), "{:?}", keywords(&h));
    // Esc cancels
    open(&mut h, "weddings");
    ask(&mut h, "ui.text", json!({"text": "parties"}));
    ask(&mut h, "ui.key", json!({"key": "Escape"}));
    assert_eq!(h.app.ui.dialog, None, "Esc closed the dialog");
    assert!(keywords(&h).contains(&"weddings".to_string()), "renamed nothing: {:?}", keywords(&h));
}

/// Return confirms the one-field dialogs: New Album, Rename Album, New Smart Album, Merge
/// Keywords and a text prompt (here: renaming an album). Their name opens selected, so typing
/// replaces it. Return did nothing: the field took the focus back on every frame, so egui never
/// reported the focus Return gives up.
#[test]
fn return_confirms_the_one_field_dialogs() {
    use crate::state::Dialog;
    let mut h = demo([1200.0, 800.0]);
    let t = Duration::from_secs(10);
    let first = h.app.session.visible_cloned()[0].0;
    h.request("engine.execute", json!({"command": "photo.setMeta", "params": {"ids": [first], "addKeywords": ["holiday"]}}), t);
    let album = |h: &Headless, name: &str| h.app.session.catalog.albums().find(|a| a.name == name).map(|a| a.id.0);
    let garden = album(&h, "Garden").expect("the demo's Garden album");
    let confirm = |h: &mut Headless, dialog: Dialog, typed: &str| {
        h.app.ui.dialog = Some(dialog);
        h.settle(SETTLE);
        for (method, params) in [("ui.text", json!({"text": typed})), ("ui.key", json!({"key": "Enter"}))] {
            let r = h.request(method, params, t);
            assert_eq!(r["ok"], true, "{r}");
            h.settle(SETTLE);
        }
        assert_eq!(h.app.ui.dialog, None, "Return confirmed the dialog ({typed})");
    };
    confirm(&mut h, Dialog::NewAlbum { name: String::new(), folder: false, parent: None, include_selected: true, ids: None }, "Weddings");
    assert!(album(&h, "Weddings").is_some(), "New Album");
    confirm(&mut h, Dialog::RenameAlbum { id: garden, name: "Garden".into(), library: None }, "Flowers");
    assert_eq!(album(&h, "Flowers"), Some(garden), "Rename Album");
    confirm(&mut h, Dialog::NewSmartAlbum { name: "Smart Album".into(), parent: None }, "Everything");
    assert!(album(&h, "Everything").is_some(), "New Smart Album");
    confirm(&mut h, Dialog::MergeKeywords { from: vec!["holiday".into()], into: String::new() }, "travel");
    let keywords = h.app.session.catalog.photo(lightcraft_catalog::PhotoId(first)).unwrap().meta.keywords.clone();
    assert!(keywords.contains(&"travel".to_string()) && !keywords.contains(&"holiday".to_string()), "Merge Keywords: {keywords:?}");
    let prompt = Dialog::TextPrompt {
        title: "Rename Album".into(),
        hint: "Name".into(),
        value: "Flowers".into(),
        command: "album.rename".into(),
        params: json!({"id": garden}),
        key: "name".into(),
    };
    confirm(&mut h, prompt, "Botanical");
    assert_eq!(album(&h, "Botanical"), Some(garden), "the text prompt");
}

/// The sidebar's file-system checks run on worker threads and add rows when they land, which
/// moves every row below them: `busy()` counts them, so `settle` waits for them before a test
/// reads widget positions (a click aimed at a stale rect hits the neighbouring row).
#[test]
fn settle_waits_for_file_system_checks() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static RELEASE: AtomicBool = AtomicBool::new(false);
    fn slow_check(_: &str) -> bool {
        let t0 = Instant::now();
        while !RELEASE.load(Ordering::Acquire) && t0.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }
    let mut h = demo([800.0, 600.0]);
    h.settle(SETTLE);
    let check = |h: &mut Headless| {
        let raw = HeadlessView::raw_input(h.size, 1.0, 0.0, vec![]);
        let mut got = None;
        h.view.run(raw, |ui| got = crate::panels::left::fs_cached(ui, "test-slow", "x", f64::INFINITY, slow_check));
        got
    };
    assert_eq!(check(&mut h), None, "the answer is worked out off the UI thread");
    assert!(h.busy(), "a pending file-system check is pending work");
    RELEASE.store(true, Ordering::Release);
    assert!(h.settle(SETTLE));
    assert!(!h.busy());
    assert_eq!(check(&mut h), Some(true));
}

/// A file-system check that panics is no pending work for ever: the count drops (so `busy()` and `settle` go on) and the check can be asked again.
#[test]
fn a_file_system_check_that_panics_is_not_pending_for_ever() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    fn panics(_: &str) -> bool {
        ASKED.fetch_add(1, Ordering::SeqCst);
        panic!("a listing that dies");
    }
    let mut h = demo([800.0, 600.0]);
    h.settle(SETTLE);
    let check = |h: &mut Headless| {
        let raw = HeadlessView::raw_input(h.size, 1.0, 0.0, vec![]);
        h.view.run(raw, |ui| {
            let _ = crate::panels::left::fs_cached(ui, "test-panics", "x", 0.0, panics);
        });
    };
    check(&mut h);
    let t0 = Instant::now();
    while crate::panels::left::fs_cached_running(&h.view.ctx) > 0 && t0.elapsed() < crate::headless::test_wait(SETTLE) {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(crate::panels::left::fs_cached_running(&h.view.ctx), 0, "the dead check no longer counts as running");
    check(&mut h);
    let t0 = Instant::now();
    while ASKED.load(Ordering::SeqCst) < 2 && t0.elapsed() < crate::headless::test_wait(SETTLE) {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(ASKED.load(Ordering::SeqCst), 2, "and it is asked again, not stuck as running");
}

/// Photo > Rename Photos…: the dialog previews and renames the selection.
#[test]
fn rename_dialog_renames_the_selection() {
    let mut h = demo([1200.0, 800.0]);
    let t = Duration::from_secs(10);
    let vis: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": vis}}), t);
    let tree = h.request("ui.menu.tree", json!({}), t);
    assert!(tree.to_string().contains("Rename 2 Photos…"), "live menu label");
    h.request("engine.execute", json!({"command": "dialog.rename", "params": {"template": "Trip-{seq:2}", "start": 5}}), t);
    h.settle(SETTLE);
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_eq!(r["ok"], true, "{r}");
    let name = |id: u64| h.app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().file_name.clone();
    assert!(name(vis[0]).starts_with("Trip-05."), "{}", name(vis[0]));
    assert!(name(vis[1]).starts_with("Trip-06."), "{}", name(vis[1]));
    h.settle(SETTLE);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn export_previous_keeps_the_open_dialog_and_its_draft_in_the_headless_host() {
    use crate::state::Dialog;

    let base = tempfile::tempdir().unwrap();
    let mut h = demo([1400.0, 900.0]);
    h.app.session.last_export = Some(json!({"dir": base.path().join("missing"), "format": "png"}));
    h.app.run("dialog.export", json!({})).unwrap();
    let Some(Dialog::Export { dir, .. }) = &mut h.app.ui.dialog else { panic!("expected Export") };
    *dir = "unsaved folder".into();
    let err = h.app.run("app.exportPrevious", json!({})).unwrap_err();
    assert!(err.contains("Close the open dialog"), "{err}");
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::Export { dir, .. }) if dir == "unsaved folder"));
    h.app.ui.dialog = None;
    assert_eq!(h.app.run("app.exportPrevious", json!({})).unwrap()["dialog"], "export");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn export_previous_without_a_photo_does_not_open_a_folder_prompt() {
    let base = tempfile::tempdir().unwrap();
    let app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.app.session.last_export = Some(json!({"dir": base.path().join("missing"), "format": "png"}));
    assert_eq!(h.app.run("app.exportPrevious", json!({})).unwrap_err(), "no photo selected");
    assert!(h.app.ui.dialog.is_none());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_renamed_export_folder_prompts_for_a_replacement() {
    use crate::state::Dialog;
    use std::sync::atomic::{AtomicBool, Ordering};

    let base = tempfile::tempdir().unwrap();
    let previous = base.path().join("exports");
    std::fs::create_dir(&previous).unwrap();
    std::fs::rename(&previous, base.path().join("renamed")).unwrap();

    let wrote = Arc::new(AtomicBool::new(false));
    let writer = wrote.clone();
    let services = crate::Services {
        write: Some(Box::new(move |_, _| {
            writer.store(true, Ordering::Relaxed);
            Ok(())
        })),
        ..Default::default()
    };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    app.session.last_export = Some(json!({"dir": previous.to_str().unwrap(), "format": "png", "width": 32}));
    let visible = app.session.visible_cloned();
    let first = visible[0];
    app.run("library.select", json!({"ids": [first.0]})).unwrap();

    let started = app.run("app.exportPrevious", json!({})).unwrap();
    assert_eq!(started["background"], true);
    app.run("library.select", json!({"ids": [visible[1].0]})).unwrap();
    let busy = app.run("app.exportPrevious", json!({})).unwrap_err();
    assert!(busy.contains("already being checked"), "{busy}");
    let rows = app.session.activity.list();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].kind, rows[0].label.as_str(), rows[0].total), ("export", "Checking previous export folder", 0));
    assert!(!rows[0].cancellable);

    let ctx = egui::Context::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.ui.dialog.is_none() && Instant::now() < deadline {
        crate::tasks::poll(&mut app, &ctx);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!wrote.load(Ordering::Relaxed), "no files go to the old folder");
    assert!(app.session.activity.list().is_empty());
    assert!(matches!(&app.ui.dialog, Some(Dialog::Export { opts, dir, photos: Some((library, ids)), .. })
            if dir.is_empty() && opts.format == lightcraft_engine::export::ExportFormat::Png
                && *library == app.session.library_generation() && ids.as_slice() == [first]));
    let mut draft = app.ui.dialog.take().unwrap();
    let replacement = base.path().join("renamed");
    let Dialog::Export { dir, .. } = &mut draft else { panic!("expected the replacement Export dialog") };
    *dir = replacement.to_string_lossy().into_owned();
    let original = std::path::Path::new(&app.session.catalog.photo(first).unwrap().file_name).file_stem().unwrap().to_string_lossy().into_owned();
    let result = crate::dialogs::confirm_dialog(&mut app, &draft).unwrap();
    let files = result["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert!(files[0]["path"].as_str().is_some_and(|path| path.ends_with(&format!("{original}.png"))), "{files:?}");
    assert!(wrote.load(Ordering::Relaxed));
    app.run("dialog.export", json!({})).unwrap();
    assert!(matches!(&app.ui.dialog, Some(Dialog::Export { dir, photos: None, .. }) if std::path::Path::new(dir) == replacement));
}

/// A control caller of Export with Previous to a saved folder is answered once the folder has been checked: with the
/// files written, the Export dialog it opened, or the error, which the window still shows (issue #5729).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn export_previous_answers_a_control_caller_when_the_folder_check_ends() {
    use crate::control::{ControlRequest, Outcome};
    use std::sync::{Arc, Mutex};

    let base = tempfile::tempdir().unwrap();
    let previous = base.path().join("exports");
    std::fs::create_dir(&previous).unwrap();
    let written = Arc::new(Mutex::new(Vec::<String>::new()));
    let writer = written.clone();
    let services = crate::Services {
        write: Some(Box::new(move |path, _| {
            writer.lock().unwrap().push(path.to_owned());
            Ok(())
        })),
        ..Default::default()
    };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let last = json!({"dir": previous.to_str().unwrap(), "format": "png", "width": 32});
    app.session.last_export = Some(last.clone());
    let first = app.session.visible_cloned()[0];
    app.run("library.select", json!({"ids": [first.0]})).unwrap();
    let ctx = egui::Context::default();
    let t = Duration::from_secs(10);
    let ask = |app: &mut LightcraftApp| {
        let (request, reply) = ControlRequest::new("engine.execute", json!({"command": "app.exportPrevious"}));
        let outcome = crate::control::handle(app, &ctx, &request);
        assert!(matches!(outcome, Outcome::Later), "answered when the check ends, not with a background marker");
        reply
    };

    // the folder is there: the answer names the files written
    let reply = ask(&mut app);
    assert!(crate::tasks::wait(&mut app, &ctx, t));
    let answer = reply.try_recv().unwrap();
    assert_eq!(answer["ok"], true, "{answer}");
    let files = answer["result"]["files"].as_array().cloned().unwrap_or_default();
    assert_eq!(files.len(), 1, "{answer}");
    assert!(written.lock().unwrap().iter().any(|w| Some(w.as_str()) == files[0]["path"].as_str()), "{answer}");

    // the settings change during the check: the caller gets the refusal, and the window still says it
    written.lock().unwrap().clear();
    app.ui.toast = None;
    let reply = ask(&mut app);
    app.session.last_export = Some(json!({"dir": previous.to_str().unwrap(), "format": "jpeg"}));
    assert!(crate::tasks::wait(&mut app, &ctx, t));
    let answer = reply.try_recv().unwrap();
    assert_eq!(answer["ok"], false, "{answer}");
    let toast = app.ui.toast.take().map(|t| t.0).unwrap_or_default();
    assert!(!toast.is_empty() && answer["error"].as_str() == Some(toast.as_str()), "{answer} / {toast}");
    assert!(written.lock().unwrap().is_empty());

    // the saved folder is now a file: the caller gets the error, and the window still says it
    std::fs::remove_dir(&previous).unwrap();
    std::fs::write(&previous, b"not a folder").unwrap();
    app.session.last_export = Some(last.clone());
    let reply = ask(&mut app);
    assert!(crate::tasks::wait(&mut app, &ctx, t));
    let answer = reply.try_recv().unwrap();
    assert_eq!(answer["ok"], false, "{answer}");
    assert!(app.ui.toast.take().is_some_and(|t| answer["error"].as_str() == Some(t.0.as_str())), "{answer}");
    assert!(written.lock().unwrap().is_empty());

    // the folder is gone: the caller is told the Export dialog opened to choose another
    std::fs::remove_file(&previous).unwrap();
    let reply = ask(&mut app);
    assert!(crate::tasks::wait(&mut app, &ctx, t));
    let answer = reply.try_recv().unwrap();
    assert_eq!(answer["result"]["dialog"], "export", "{answer}");
    assert!(app.ui.dialog.is_some());
}

/// The Export dialog hands its batch to a worker thread: the UI keeps drawing frames, shows
/// progress, and reports the result when the files are written.
#[test]
fn export_dialog_keeps_its_width() {
    // A dialog row sized as "available width − a guessed button width" made the auto-sized
    // window grow a little every frame when the real button was wider (issue #8, Linux).
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    h.app.services.pick_folder = Some(Box::new(|| None));
    h.app.services.pick_files = Some(Box::new(Vec::new));
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), t);
    // the widest variant: watermark graphic and every optional row
    if let Some(crate::state::Dialog::Export { opts, .. }) = &mut h.app.ui.dialog {
        let mut wm = lightcraft_engine::export::Watermark { image: "logo.png".into(), ..Default::default() };
        wm.text.clear();
        opts.watermark = Some(wm);
    }
    let width = |h: &mut Headless| {
        let r = h.request("ui.widgets", json!({}), t);
        r["result"]
            .as_array()
            .and_then(|a| a.iter().find(|w| w["id"] == "dialog:window"))
            .map(|w| w["rect"][2].as_f64().unwrap())
            .expect("dialog on screen")
    };
    for _ in 0..5 {
        h.step();
    }
    let w0 = width(&mut h);
    for _ in 0..60 {
        h.step();
    }
    let w1 = width(&mut h);
    assert!((w1 - w0).abs() < 0.5, "the export dialog grew from {w0} to {w1}");
    assert!(w1 < 700.0, "{w1}");
}

/// With a watermark on, the Export dialog shows the first photo with the watermark on it.
#[test]
fn export_dialog_previews_the_watermark() {
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), t);
    let preview = |h: &mut Headless| {
        let r = h.request("ui.widgets", json!({}), t);
        r["result"].as_array().and_then(|a| a.iter().find(|w| w["id"] == "image:exportWatermarkPreview")).map(|w| w["rect"].clone())
    };
    h.settle(SETTLE);
    assert!(preview(&mut h).is_none(), "no preview without a watermark");
    if let Some(crate::state::Dialog::Export { opts, .. }) = &mut h.app.ui.dialog {
        opts.watermark = Some(lightcraft_engine::export::Watermark { text: "© LightCraft".into(), ..Default::default() });
    }
    let t0 = Instant::now();
    while preview(&mut h).is_none() && t0.elapsed() < crate::headless::test_wait(Duration::from_secs(30)) {
        h.step();
    }
    let rect = preview(&mut h).expect("the watermark preview is shown");
    assert!(rect[2].as_f64().unwrap() > 50.0 && rect[3].as_f64().unwrap() > 50.0, "{rect}");
}

/// Issue #1952: a previous export saved with a depth its format doesn't have (an API call made
/// before `app.export` refused it) opens at a depth the format offers, so the dialog's Export,
/// which has no depth to pick for JPEG, doesn't fail; a depth the format has is kept.
#[test]
fn export_dialog_drops_a_depth_the_format_lacks() {
    let mut h = demo([1200.0, 900.0]);
    let t = Duration::from_secs(10);
    let opened = |h: &mut Headless, last: Value| {
        h.app.ui.dialog = None;
        h.app.session.last_export = Some(last);
        h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), t);
        match &h.app.ui.dialog {
            Some(crate::state::Dialog::Export { opts, .. }) => opts.clone(),
            _ => panic!("the export dialog is open"),
        }
    };
    let o = opened(&mut h, json!({"format": "jpeg", "bitDepth": 16}));
    assert_eq!(o.bit_depth, None);
    lightcraft_engine::export::ExportOptions::from_params(&o.to_json()).expect("the dialog's settings export");
    assert_eq!(opened(&mut h, json!({"format": "tiff", "bitDepth": 32})).bit_depth, Some(32));
}

/// Review of #5085: a rights override given to an automation export does not prefill the Export
/// dialog, which has no field to show or clear it; Export with Previous still repeats it.
#[test]
fn an_automation_rights_override_does_not_prefill_the_export_dialog() {
    let mut h = demo([1600.0, 1000.0]);
    let t = Duration::from_secs(20);
    let written = Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
    let sink = written.clone();
    h.app.services.write = Some(Box::new(move |_: &str, b: &[u8]| {
        sink.lock().map_err(|e| e.to_string())?.push(b.to_vec());
        Ok(())
    }));
    // Export with Previous only repeats an export whose folder still exists; the writer is a fake, so nothing goes in it.
    let out = tempfile::tempdir().unwrap();
    let p = json!({"dir": out.path().to_str().unwrap(), "longEdge": 48, "quality": 77, "rights": {"creator": "Studio X"}});
    let r = h.request("engine.execute", json!({"command": "app.export", "params": p}), t);
    assert_eq!(r["ok"], true, "{r}");
    let creator = |bytes: &[u8]| lightcraft_meta::extract(bytes).artist;
    let first = written.lock().unwrap().pop().expect("the export wrote a file");
    assert_eq!(creator(&first).as_deref(), Some("Studio X"));

    let r = h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), t);
    assert_eq!(r["ok"], true, "{r}");
    let Some(crate::state::Dialog::Export { opts, .. }) = &h.app.ui.dialog else { panic!("no Export dialog") };
    assert_eq!(opts.quality, 77, "the dialog opens with the previous export's settings");
    assert_eq!(opts.rights, None, "but not with its hidden rights override");
    assert!(opts.to_json().get("rights").is_none());
    h.app.ui.dialog = None;

    let r = h.request("engine.execute", json!({"command": "app.exportPrevious", "params": {}}), t);
    assert_eq!(r["ok"], true, "{r}");
    let again = written.lock().unwrap().pop().expect("Export with Previous wrote a file");
    assert_eq!(creator(&again), creator(&first), "Export with Previous repeats the override");
}

/// Review of #5085: rights a preset brought into the Export dialog don't make it fail under
/// Metadata None. A rendered file then embeds no metadata; an Original export still writes the
/// override to its sidecar, as it does whatever the metadata policy.
#[test]
fn export_dialog_rights_under_metadata_none() {
    use lightcraft_engine::export::{ExportFormat, MetadataPolicy, RightsOverride};
    let dir = std::env::temp_dir().join(format!("lc-ui-rights-none-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let img = lightcraft_raster::Rgba8 { width: 32, height: 24, data: vec![[90, 120, 150, 255]; 32 * 24] };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(dir.join("a.png"), png).unwrap();
    let services = crate::Services { png: None, ..Default::default() };
    let mut h = Headless::new(LightcraftApp::new(lightcraft_engine::Session::with_demo().with_fs(), services), [1600.0, 1000.0], 1.0);
    let t = Duration::from_secs(20);
    let written = Arc::new(std::sync::Mutex::new(Vec::<(String, Vec<u8>)>::new()));
    let sink = written.clone();
    h.app.services.write_shared = Some(Arc::new(move |p: &str, b: &[u8]| {
        sink.lock().map_err(|e| e.to_string())?.push((p.to_string(), b.to_vec()));
        Ok(())
    }));
    let r = h.request("engine.execute", json!({"command": "library.import", "params": {"paths": [dir.join("a.png").to_string_lossy()]}}), t);
    assert_eq!(r["ok"], true, "{r}");
    let id = h.app.session.catalog.photos().find(|p| p.file_name == "a.png").expect("imported").id;
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0]}}), t);
    let export = |h: &mut Headless, format: ExportFormat| -> Vec<(String, Vec<u8>)> {
        written.lock().unwrap().clear();
        h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), t);
        let Some(crate::state::Dialog::Export { opts, full_size, dir, .. }) = &mut h.app.ui.dialog else { panic!("no Export dialog") };
        // as a preset with rights loads them; the dialog has no rights field
        opts.format = format;
        opts.metadata = MetadataPolicy::None;
        opts.rights = Some(Box::new(RightsOverride { creator: Some("Studio X".into()), ..Default::default() }));
        *full_size = true;
        *dir = "/lc-rights-none".into();
        let r = h.request("ui.dialog.confirm", json!({}), t);
        assert_eq!(r["ok"], true, "{format:?}: {r}");
        let t0 = Instant::now();
        while h.app.export.is_some() && t0.elapsed() < crate::headless::test_wait(Duration::from_secs(60)) {
            h.step();
        }
        let last = h.app.last_export_result.clone().unwrap_or_default();
        assert_eq!(last["files"].as_array().map(Vec::len), Some(1), "{format:?}: {last}");
        written.lock().unwrap().clone()
    };
    let jpeg = export(&mut h, ExportFormat::Jpeg);
    let (_, bytes) = jpeg.iter().find(|(p, _)| p.ends_with(".jpg")).expect("a JPEG");
    let back = lightcraft_meta::extract(bytes);
    assert!(back.artist.is_none(), "Metadata None embeds no creator: {back:?}");
    let original = export(&mut h, ExportFormat::Original);
    let (_, xmp) = original.iter().find(|(p, _)| p.ends_with(".xmp")).expect("the original's sidecar");
    let packet = lightcraft_meta::parse_xmp(std::str::from_utf8(xmp).unwrap()).unwrap().metadata;
    assert_eq!(packet.artist.as_deref(), Some("Studio X"), "the Original's sidecar carries the override");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #3033: with a size limit the dialog says the limit picks the quality, and warns when
/// the limit leaves too little data per pixel at the size the export writes: the cropped size,
/// worked out again when the crop changes but not on every frame.
#[test]
fn export_dialog_warns_when_a_size_limit_is_tight() {
    let mut h = demo([1200.0, 1400.0]);
    let t = Duration::from_secs(10);
    let shown = |h: &mut Headless, last: Value| {
        h.app.ui.dialog = None;
        h.app.session.last_export = Some(last);
        h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), t);
        h.step();
        let text = h.painted_text().join("\n");
        (text.contains("The limit picks the highest quality"), text.contains("smooth areas can turn blotchy"))
    };
    assert_eq!(shown(&mut h, json!({"format": "jpeg", "limitKb": 1})), (true, true), "1 KB is tight at any size");
    assert_eq!(shown(&mut h, json!({"format": "jpeg", "limitKb": 1024, "longEdge": 512})), (true, false));
    assert_eq!(shown(&mut h, json!({"format": "jpeg", "longEdge": 512})), (false, false), "no limit, nothing to say");

    // full size: a limit at 0.4 bits per pixel of the whole frame, which a crop to a quarter of it
    // leaves at 1.6
    h.app.session.selection.ids.clear();
    let id = h.app.session.selection.active.expect("an active photo");
    let p = h.app.session.catalog.photo(id).expect("the photo");
    let kb = (0.4 * f64::from(p.width) * f64::from(p.height) / 8192.0) as u64;
    let full = json!({"format": "jpeg", "limitKb": kb, "resize": null});
    assert_eq!(shown(&mut h, full.clone()), (true, true), "uncropped");
    let scans = h.app.caches.dialog_count_scans;
    h.step();
    h.step();
    assert_eq!(h.app.caches.dialog_count_scans, scans, "unchanged frames don't look the photos up again");
    let mut d = (*h.app.session.develop_of(id).expect("settings")).clone();
    d.crop.geometry.rect = lightcraft_geom::Rect { x0: 0.0, y0: 0.0, x1: 0.5, y1: 0.5 };
    h.app.session.set_develop(id, d, "Crop").expect("crop");
    assert_eq!(shown(&mut h, full), (true, false), "cropped to a quarter");
}

/// Issue #3033: the toast after a background export names the quality a size limit settled on.
#[test]
fn export_toast_names_the_quality_a_size_limit_settled_on() {
    let mut h = demo([1200.0, 900.0]);
    h.app.services.write_shared = Some(std::sync::Arc::new(|_: &str, _: &[u8]| Ok(())));
    let p = json!({"format": "jpeg", "quality": 90, "limitKb": 8, "width": 512, "dir": "/lc-test-out", "background": true});
    let r = h.request("engine.execute", json!({"command": "app.export", "params": p}), Duration::from_secs(10));
    assert_eq!(r["ok"], true, "{r}");
    let t0 = Instant::now();
    while h.app.export.is_some() && t0.elapsed() < Duration::from_secs(120) {
        h.step();
    }
    let toast = h.app.ui.toast.as_ref().map(|(m, ..)| m.clone()).unwrap_or_default();
    assert!(toast.contains("JPEG quality ") && toast.contains(" to fit the size limit"), "{toast}");
}

/// Issue #6736: an export that is not in the background ended at the first photo that failed, and its answer didn't
/// say what it had written. It goes on now, as the Export dialog's does, and says on screen what is missing.
#[test]
fn an_export_in_the_foreground_goes_on_after_a_photo_that_fails() {
    let mut h = demo([1200.0, 900.0]);
    let t = Duration::from_secs(20);
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    let p = json!({"ids": ids, "dir": "/lc-test-out", "longEdge": 32});
    let mut tried = 0;
    h.app.services.write = Some(Box::new(move |_: &str, _: &[u8]| {
        tried += 1;
        if tried == 2 { Err("the disk said no".into()) } else { Ok(()) }
    }));
    let r = h.request("engine.execute", json!({"command": "app.export", "params": p}), t);
    assert_eq!(r["ok"], true, "{r}");
    let files = r["result"]["files"].as_array().unwrap();
    assert_eq!(files.iter().map(|f| f["path"].is_string()).collect::<Vec<_>>(), [true, false, true], "{r}");
    assert!(files[1]["error"].as_str().is_some_and(|e| e.contains("the disk said no")), "{r}");
    let toast = h.app.ui.toast.as_ref().map(|(m, ..)| m.clone()).unwrap_or_default();
    assert!(toast.contains("the disk said no"), "{toast}");
    // no photo written, or the only one failed: an error
    h.app.services.write = Some(Box::new(|_: &str, _: &[u8]| Err("the disk said no".into())));
    for ids in [&ids[..], &ids[..1]] {
        let r = h.request("engine.execute", json!({"command": "app.export", "params": {"ids": ids, "dir": "/lc-test-out", "longEdge": 32}}), t);
        assert_eq!(r["ok"], false, "{r}");
        assert!(r["error"].as_str().unwrap().contains("the disk said no"), "{r}");
    }
}

/// Review of #1966: a `path` whose extension names no format exports JPEG here, so its
/// `bitDepth` is checked against JPEG's, not let through to an 8-bit file.
#[test]
fn export_checks_the_depth_of_the_format_a_bare_path_gets() {
    let mut h = demo([1200.0, 900.0]);
    let t = Duration::from_secs(10);
    let out = std::env::temp_dir().join(format!("lc-bare-path-depth-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();
    h.app.services.write = Some(Box::new(|p: &str, bytes: &[u8]| lightcraft_engine::export::write_file(p, bytes)));
    for name in ["output", "output.xyz"] {
        let p = json!({"path": out.join(name).to_string_lossy(), "longEdge": 32, "bitDepth": 10});
        let r = h.request("engine.execute", json!({"command": "app.export", "params": p}), t);
        assert_eq!(r["ok"], false, "{name}: {r}");
        assert!(r["error"].as_str().unwrap().contains("`bitDepth` must be 8 for jpeg"), "{name}: {r}");
    }
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0, "nothing written");
    // the format such a path gets is still JPEG
    let p = json!({"path": out.join("output").to_string_lossy(), "longEdge": 32, "bitDepth": 8});
    let r = h.request("engine.execute", json!({"command": "app.export", "params": p}), t);
    assert_eq!(r["ok"], true, "{r}");
    let written = std::fs::read_dir(&out).unwrap().next().unwrap().unwrap().path();
    assert!(std::fs::read(&written).unwrap().starts_with(&[0xFF, 0xD8]), "{written:?} is a JPEG");
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn export_dialog_runs_in_the_background() {
    let mut h = demo([1200.0, 900.0]);
    let t = Duration::from_secs(10);
    let written = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let w = written.clone();
    h.app.services.write_shared = Some(std::sync::Arc::new(move |p: &str, _: &[u8]| {
        std::thread::sleep(Duration::from_millis(150)); // a slow disk: the UI must not wait for it
        w.lock().unwrap().push(p.to_string());
        Ok(())
    }));
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": ids}}), t);
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), t);
    h.settle(SETTLE);
    if let Some(crate::state::Dialog::Export { full_size, resize, dir, .. }) = &mut h.app.ui.dialog {
        *full_size = false;
        *resize = lightcraft_engine::export::Resize::long_edge(64);
        *dir = "/lc-test-out".into();
    }
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.export.is_some(), "running in the background");
    let running = h.request("ui.inspect", json!({}), t);
    assert_eq!(running["result"]["export"]["running"]["total"], 3, "{}", running["result"]["export"]);
    // …and as a row in the activity stack (issue #345)
    assert_eq!(running["result"]["activity"][0]["kind"], "export", "{}", running["result"]["activity"]);
    let t0 = Instant::now();
    while h.app.export.is_some() && t0.elapsed() < crate::headless::test_wait(Duration::from_secs(60)) {
        h.step();
    }
    assert!(h.app.export.is_none(), "finished");
    let w = written.lock().unwrap().clone();
    assert_eq!(w.len(), 3, "{w:?}");
    assert!(w.iter().all(|p| p.starts_with("/lc-test-out/")));
    let after = h.request("ui.inspect", json!({}), t)["result"].clone();
    assert_eq!(after["activity"], json!([]), "the row is gone");
    let last = after["export"]["last"].clone();
    assert_eq!(last["files"].as_array().map(Vec::len), Some(3), "{last}");
    assert!(last["files"][0]["width"].as_u64().is_some_and(|w| w <= 64));
}

/// Issue #2965: an export asked for while another runs waits its turn instead of being refused ("an export is
/// already running"); it shows as a waiting row in the activity stack and runs when the first ends, and ✕ on a
/// waiting export drops it.
#[test]
fn a_second_export_waits_for_the_first() {
    let mut h = demo([1200.0, 900.0]);
    let t = Duration::from_secs(10);
    let (written, gate) = gated_writer(&mut h, "/lc-queue-a/");
    // where Photos is, every export also adds to it: the running one holds the Photos import, and the waiting
    // ones must still be queued, reserving Photos only when they start
    let photos = cfg!(target_os = "macos");
    h.app.session.apple_photos = Some(Arc::new(|_: &[String], _| {
        Ok(lightcraft_engine::apple_photos::Output { status: Some(0), stdout: String::new(), stderr: String::new() })
    }));
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    let export = |h: &mut Headless, ids: &[u64], dir: &str| {
        h.app.run("app.export", json!({"ids": ids, "dir": dir, "background": true, "longEdge": 64, "addToPhotos": photos}))
    };
    export(&mut h, &ids[..2], "/lc-queue-a").unwrap();
    assert!(h.app.export.is_some(), "the first runs in the background");
    let second = export(&mut h, &ids[2..], "/lc-queue-b").unwrap();
    assert_eq!((second["queued"].clone(), second["total"].clone()), (json!(1), json!(1)), "{second}");
    let third = export(&mut h, &ids[..1], "/lc-queue-c").unwrap();
    assert_eq!(third["queued"], 2, "{third}");
    let seen = h.request("ui.inspect", json!({}), t)["result"].clone();
    assert_eq!(seen["export"]["queued"], 2, "{}", seen["export"]);
    let rows = seen["activity"].as_array().cloned().unwrap_or_default();
    assert_eq!(rows.len(), 3, "the running export and the two waiting: {rows:?}");
    // ✕ on the last waiting one drops it
    let last = rows.iter().rev().find(|r| r["label"].as_str().is_some_and(|l| l.starts_with("Waiting to export"))).expect("a waiting row");
    h.app.run("activity.cancel", json!({"id": last["id"]})).unwrap();
    gate.store(true, std::sync::atomic::Ordering::SeqCst);
    h.step_until(Duration::from_secs(90), |h| !h.exporting());
    assert!(!h.exporting(), "all done");
    let w = written.lock().unwrap().clone();
    let (a, b, c) = (
        w.iter().filter(|p| p.starts_with("/lc-queue-a/")).count(),
        w.iter().filter(|p| p.starts_with("/lc-queue-b/")).count(),
        w.iter().filter(|p| p.starts_with("/lc-queue-c/")).count(),
    );
    assert_eq!((a, b, c), (2, 1, 0), "the first, then the waiting one; the dropped one never ran: {w:?}");
    let first_b = w.iter().position(|p| p.starts_with("/lc-queue-b/")).unwrap();
    assert!(w[..first_b].iter().filter(|p| p.starts_with("/lc-queue-a/")).count() == 2, "in turn: {w:?}");
    assert_eq!(h.request("ui.inspect", json!({}), t)["result"]["activity"], json!([]), "no rows left");
}

/// The first export of a queue test held at a gate: its files wait until the test opens it, so it is surely still
/// running while the others are asked for. Returns the paths written and the gate.
fn gated_writer(h: &mut Headless, held: &str) -> (Arc<std::sync::Mutex<Vec<String>>>, Arc<std::sync::atomic::AtomicBool>) {
    let written = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (w, g, held) = (written.clone(), gate.clone(), held.to_string());
    h.app.services.write_shared = Some(Arc::new(move |p: &str, _: &[u8]| {
        let t0 = Instant::now();
        while p.starts_with(&held) && !g.load(std::sync::atomic::Ordering::SeqCst) && t0.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(5));
        }
        w.lock().unwrap().push(p.to_string());
        Ok(())
    }));
    (written, gate)
}

/// Issue #2965: an export that would wait its turn but could never add to Apple Photos (no Photos in this session)
/// is refused when it is asked for, as it is when nothing runs, instead of being queued and failing later in a
/// toast.
#[test]
fn a_waiting_export_that_cannot_reach_apple_photos_is_refused_when_asked_for() {
    if !cfg!(target_os = "macos") {
        return; // Add to Apple Photos is refused for the platform elsewhere, queue or not
    }
    let mut h = demo([1200.0, 900.0]);
    let (written, gate) = gated_writer(&mut h, "/lc-refuse-a/");
    h.app.session.apple_photos = None;
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    h.app.run("app.export", json!({"ids": [ids[0]], "dir": "/lc-refuse-a", "background": true, "longEdge": 64})).unwrap();
    assert!(h.app.export.is_some(), "the first runs in the background");
    let refused = h.app.run("app.export", json!({"ids": [ids[1]], "dir": "/lc-refuse-b", "background": true, "longEdge": 64, "addToPhotos": true}));
    let why = refused.expect_err("refused when asked for");
    assert!(why.contains(lightcraft_engine::apple_photos::unavailable()), "{why}");
    assert!(h.app.export_queue.is_empty(), "nothing waits");
    gate.store(true, std::sync::atomic::Ordering::SeqCst);
    h.step_until(Duration::from_secs(60), |h| !h.exporting());
    let w = written.lock().unwrap().clone();
    assert!(w.iter().any(|p| p.starts_with("/lc-refuse-a/")) && !w.iter().any(|p| p.starts_with("/lc-refuse-b/")), "{w:?}");
}

/// Issue #2965: `queued` counts the exports still waiting. One whose ✕ was pressed no longer counts, even before
/// a frame has gone by to take it out of the queue.
#[test]
fn a_dropped_waiting_export_is_not_counted_as_queued() {
    let mut h = demo([1200.0, 900.0]);
    let (_, gate) = gated_writer(&mut h, "/lc-count-a/");
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(1).map(|p| p.0).collect();
    let export = |h: &mut Headless, dir: &str| h.app.run("app.export", json!({"ids": ids, "dir": dir, "background": true, "longEdge": 64}));
    export(&mut h, "/lc-count-a").unwrap();
    assert_eq!(export(&mut h, "/lc-count-b").unwrap()["queued"], 1);
    let rows = h.app.session.activity.list();
    // the newer export row (oldest first: the running one comes before it); none of its photos started yet
    let waiting = rows.iter().filter(|r| r.kind == "export").nth(1).expect("a waiting row");
    assert!(waiting.done < waiting.total, "{waiting:?}");
    h.app.run("activity.cancel", json!({"id": waiting.id})).unwrap();
    assert_eq!(crate::export_task::waiting(&h.app), 0, "the dropped export doesn't wait");
    // and ui.inspect says so before a frame has taken it out of the queue
    let inspect = crate::control::inspect(&h.app, &egui::Context::default());
    assert_eq!(inspect["export"]["queued"], 0, "{}", inspect["export"]);
    assert_eq!(export(&mut h, "/lc-count-c").unwrap()["queued"], 1, "only this one waits");
    gate.store(true, std::sync::atomic::Ordering::SeqCst);
    h.step_until(Duration::from_secs(60), |h| !h.exporting());
}

/// Issue #2965: a waiting export that adds to Apple Photos waits while another import holds Photos (its row
/// says so) instead of being dropped, and starts when Photos is free.
#[test]
fn a_waiting_export_waits_for_apple_photos() {
    if !cfg!(target_os = "macos") {
        return; // Add to Apple Photos is refused before anything is queued elsewhere
    }
    let mut h = demo([1200.0, 900.0]);
    let t = Duration::from_secs(10);
    let (written, gate) = gated_writer(&mut h, "/lc-photos-a/");
    let runner: lightcraft_engine::apple_photos::Runner =
        Arc::new(|_: &[String], _| Ok(lightcraft_engine::apple_photos::Output { status: Some(0), stdout: String::new(), stderr: String::new() }));
    h.app.session.apple_photos = Some(runner.clone());
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    h.app.run("app.export", json!({"ids": [ids[0]], "dir": "/lc-photos-a", "background": true, "longEdge": 64})).unwrap();
    let queued =
        h.app.run("app.export", json!({"ids": [ids[1]], "dir": "/lc-photos-b", "background": true, "longEdge": 64, "addToPhotos": true})).unwrap();
    assert_eq!(queued["queued"], 1, "{queued}");
    // another import takes Photos while the first export runs
    let held = h.app.session.apple_photos_imports.reserve(runner, "").unwrap();
    gate.store(true, std::sync::atomic::Ordering::SeqCst);
    let t0 = Instant::now();
    while h.app.export.is_some() && t0.elapsed() < Duration::from_secs(60) {
        h.step();
    }
    for _ in 0..10 {
        h.step();
    }
    assert!(h.app.export.is_none(), "the first export ended");
    assert_eq!(h.app.export_queue.len(), 1, "the Photos export still waits, it was not dropped");
    let rows = h.request("ui.inspect", json!({}), t)["result"]["activity"].clone();
    assert!(rows.to_string().contains("waiting for Apple Photos"), "{rows}");
    // a later export, asked for while nothing runs and the Photos export waits, queues behind it:
    // an ordinary one, and another to Photos, which takes no reservation of its own meanwhile
    let later = h.app.run("app.export", json!({"ids": [ids[0]], "dir": "/lc-photos-c", "background": true, "longEdge": 64})).unwrap();
    assert_eq!(later["queued"], 2, "{later}");
    let photos_later =
        h.app.run("app.export", json!({"ids": [ids[0]], "dir": "/lc-photos-d", "background": true, "longEdge": 64, "addToPhotos": true}));
    assert_eq!(photos_later.as_ref().map(|r| r["queued"].clone()).ok(), Some(json!(3)), "{photos_later:?}");
    for _ in 0..10 {
        h.step();
    }
    assert!(h.app.export.is_none(), "nothing jumps the waiting Photos export");
    assert!(!written.lock().unwrap().iter().any(|p| p.starts_with("/lc-photos-c/") || p.starts_with("/lc-photos-d/")), "nothing written yet");
    // Photos free again: they start and run, in the order asked for
    drop(held);
    h.step_until(Duration::from_secs(60), |h| !h.exporting());
    assert!(!h.exporting());
    let w = written.lock().unwrap().clone();
    assert_eq!(w.iter().filter(|p| p.starts_with("/lc-photos-b/")).count(), 1, "{w:?}");
    let at = |dir: &str| w.iter().position(|p| p.starts_with(dir)).unwrap_or_else(|| panic!("{dir} written: {w:?}"));
    assert!(at("/lc-photos-b/") < at("/lc-photos-c/") && at("/lc-photos-c/") < at("/lc-photos-d/"), "in the order asked for: {w:?}");
}

/// The first export of a queue test ends while Apple Photos is held by another import, so the export queued behind
/// it, which adds to Photos, is left waiting with nothing running. Returns the reservation that holds Photos and the
/// paths written; the waiting export writes to `/lc-<name>-b/`.
fn an_export_left_waiting_for_apple_photos(
    h: &mut Headless,
    name: &str,
) -> (lightcraft_engine::apple_photos::Reservation, Arc<std::sync::Mutex<Vec<String>>>, Vec<u64>) {
    let (written, gate) = gated_writer(h, &format!("/lc-{name}-a/"));
    let runner: lightcraft_engine::apple_photos::Runner =
        Arc::new(|_: &[String], _| Ok(lightcraft_engine::apple_photos::Output { status: Some(0), stdout: String::new(), stderr: String::new() }));
    h.app.session.apple_photos = Some(runner.clone());
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    h.app.run("app.export", json!({"ids": [ids[0]], "dir": format!("/lc-{name}-a"), "background": true, "longEdge": 64})).unwrap();
    let queued = h
        .app
        .run("app.export", json!({"ids": [ids[1]], "dir": format!("/lc-{name}-b"), "background": true, "longEdge": 64, "addToPhotos": true}))
        .unwrap();
    assert_eq!(queued["queued"], 1, "{queued}");
    let held = h.app.session.apple_photos_imports.reserve(runner, "").unwrap();
    gate.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.export.is_none()), "the first export ended");
    assert_eq!(h.app.export_queue.len(), 1, "the Photos export waits");
    (held, written, ids)
}

/// Issue #2965: an export waiting for Apple Photos with nothing running is still work in progress. `settle` (what
/// snapshot scripts wait on) doesn't call the run idle, which would end it and drop an export it already answered
/// `queued` for.
#[test]
fn settle_waits_for_an_export_waiting_for_apple_photos() {
    if !cfg!(target_os = "macos") {
        return; // Add to Apple Photos is refused before anything is queued elsewhere
    }
    let mut h = demo([1200.0, 900.0]);
    let (held, written, _) = an_export_left_waiting_for_apple_photos(&mut h, "settle");
    assert!(h.busy() && h.exporting(), "an export still waits");
    assert!(!h.settle(Duration::from_millis(300)), "not settled while the export waits");
    drop(held);
    assert!(h.settle(Duration::from_secs(60)), "settles once the waiting export has run");
    assert!(!h.exporting());
    let w = written.lock().unwrap().clone();
    assert!(w.iter().any(|p| p.starts_with("/lc-settle-b/")), "the waiting export wrote its file: {w:?}");
}

/// Issue #2965: Print to PDF and Contact Sheet don't start ahead of an export waiting for Apple Photos (they are
/// refused, as while an export runs, and their menu items are off); once it has run they start again.
#[test]
fn print_and_contact_sheet_do_not_jump_an_export_waiting_for_apple_photos() {
    if !cfg!(target_os = "macos") {
        return; // Add to Apple Photos is refused before anything is queued elsewhere
    }
    let mut h = demo([1200.0, 900.0]);
    let (held, _, ids) = an_export_left_waiting_for_apple_photos(&mut h, "pdf");
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [ids[0]]}}), Duration::from_secs(10));
    assert!(h.app.session.active().is_some());
    for cmd in ["app.print", "app.contactSheet"] {
        assert!(!crate::menus::ui_enabled(&h.app, cmd), "{cmd} is off while an export waits");
        let r = h.app.run(cmd, json!({"ids": [ids[0]], "path": "/lc-pdf-c/out.pdf"}));
        assert!(r.as_ref().is_err_and(|e| e.contains("waiting")), "{cmd} says an export waits, not that one runs: {r:?}");
        assert!(h.app.export.is_none(), "{cmd} did not start");
    }
    drop(held);
    assert!(h.step_until(Duration::from_secs(60), |h| !h.exporting()), "the waiting export ran");
    assert!(crate::menus::ui_enabled(&h.app, "app.print"));
    h.app.run("app.print", json!({"ids": [ids[0]], "path": "/lc-pdf-c/out.pdf"})).expect("print starts now");
    assert!(h.app.export.is_some(), "the print runs");
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.export.is_none()));
}

/// Issue #2965: a file catalogued while an export waits is protected when it starts. A waiting export aimed, with
/// Overwrite, at a file that became an original meanwhile writes nothing over it and says why.
#[test]
fn a_waiting_export_does_not_overwrite_a_file_catalogued_while_it_waited() {
    let dir = std::env::temp_dir().join(format!("lc-ui-export-queue-grow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("trip")).unwrap();
    let img = lightcraft_raster::Rgba8::from_fn(24, 16, |x, y| [(x * 9) as u8, (y * 13) as u8, 80, 255]);
    let bytes = lightcraft_engine::export::encode_image(&img, &Default::default()).unwrap();
    let (first, later) = (dir.join("trip/a.jpg"), dir.join("trip/b.jpg"));
    std::fs::write(&first, &bytes).unwrap();
    // other pixels: an import skips a duplicate of a photo already in the library
    let other = lightcraft_raster::Rgba8::from_fn(24, 16, |x, y| [(y * 11) as u8, 40, (x * 7) as u8, 255]);
    let theirs = lightcraft_engine::export::encode_image(&other, &Default::default()).unwrap();
    std::fs::write(&later, &theirs).unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.execute("library.import", &json!({"paths": [first.to_string_lossy()]})).unwrap();
    let id = session.catalog.photos().next().unwrap().id.0;
    let mut h = Headless::new(LightcraftApp::new(session, crate::Services { png: None, ..Default::default() }), [1200.0, 900.0], 1.0);
    let (written, gate) = gated_writer(&mut h, "/lc-grow-a/");
    h.app.run("app.export", json!({"ids": [id], "dir": "/lc-grow-a", "background": true, "longEdge": 16})).unwrap();
    let target = later.to_string_lossy().to_string();
    let queued = h.app.run("app.export", json!({"ids": [id], "path": target, "conflict": "overwrite", "background": true, "longEdge": 16})).unwrap();
    assert_eq!(queued["queued"], 1, "{queued}");
    // b.jpg becomes an original while the export waits
    h.app.session.execute("library.import", &json!({"paths": [target]})).unwrap();
    assert_eq!(h.app.session.catalog.photos().count(), 2);
    gate.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(h.step_until(Duration::from_secs(60), |h| !h.exporting()), "both ended");
    let w = written.lock().unwrap().clone();
    assert!(w.iter().any(|p| p.starts_with("/lc-grow-a/")), "the first export wrote: {w:?}");
    assert!(!w.contains(&target), "nothing was written over the new original: {w:?}");
    let last = h.app.last_export_result.clone().unwrap_or_default();
    assert!(last.to_string().contains("original"), "the waiting export says why it wrote nothing: {last}");
    assert_eq!(std::fs::read(&later).unwrap(), theirs, "the new original is untouched");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #2965: another library opened while an export waits doesn't take away the protection of
/// the originals of the library it was asked for in. A waiting export aimed at its own photo's original, with
/// Overwrite, is refused when it starts in the other library, as it would have been in its own.
#[test]
fn a_waiting_export_keeps_its_library_s_originals_after_a_library_switch() {
    let dir = std::env::temp_dir().join(format!("lc-ui-export-queue-switch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("trip")).unwrap();
    let original = dir.join("trip/a.jpg");
    let img = lightcraft_raster::Rgba8::from_fn(24, 16, |x, y| [(x * 9) as u8, (y * 13) as u8, 80, 255]);
    let bytes = lightcraft_engine::export::encode_image(&img, &Default::default()).unwrap();
    std::fs::write(&original, &bytes).unwrap();
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.execute("library.import", &json!({"paths": [original.to_string_lossy()]})).unwrap();
    let id = session.catalog.photos().next().unwrap().id.0;
    let mut h = Headless::new(LightcraftApp::new(session, crate::Services { png: None, ..Default::default() }), [1200.0, 900.0], 1.0);
    let (written, gate) = gated_writer(&mut h, "/lc-switch-a/");
    h.app.run("app.export", json!({"ids": [id], "dir": "/lc-switch-a", "background": true, "longEdge": 16})).unwrap();
    let queued = h
        .app
        .run("app.export", json!({"ids": [id], "path": original.to_string_lossy(), "conflict": "overwrite", "background": true, "longEdge": 16}))
        .unwrap();
    assert_eq!(queued["queued"], 1, "{queued}");
    h.app.run("app.openLibrary", json!({"path": dir.join("other").to_string_lossy()})).unwrap();
    assert_eq!(h.app.export_queue.len(), 1, "the waiting export outlives the switch");
    gate.store(true, std::sync::atomic::Ordering::SeqCst);
    h.step_until(Duration::from_secs(60), |h| !h.exporting());
    assert!(!h.exporting(), "both ended");
    let w = written.lock().unwrap().clone();
    let target = original.to_string_lossy().to_string();
    assert!(w.iter().any(|p| p.starts_with("/lc-switch-a/")), "the first export wrote: {w:?}");
    assert!(!w.contains(&target), "nothing was written over the original: {w:?}");
    let last = h.app.last_export_result.clone().unwrap_or_default();
    assert!(last.to_string().contains("original"), "the waiting export says why it wrote nothing: {last}");
    assert_eq!(std::fs::read(&original).unwrap(), bytes, "the original is untouched");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #2965: waiting exports that can't start when their turn comes say so where automation looks. It was told
/// `queued` for each, so `export.last` carries the error, and one toast stays on screen for all that failed together.
#[test]
fn waiting_exports_that_cannot_start_say_why_in_export_last() {
    let mut h = demo([1200.0, 900.0]);
    let (written, gate) = gated_writer(&mut h, "/lc-nostart-a/");
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(1).map(|p| p.0).collect();
    let export = |h: &mut Headless, dir: &str| h.app.run("app.export", json!({"ids": ids, "dir": dir, "background": true, "longEdge": 64}));
    export(&mut h, "/lc-nostart-a").unwrap();
    assert_eq!(export(&mut h, "/lc-nostart-b").unwrap()["queued"], 1);
    assert_eq!(export(&mut h, "/lc-nostart-c").unwrap()["queued"], 2);
    // the writer goes away while they wait (the running export keeps its own): neither can start
    h.app.services.write_shared = None;
    gate.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(h.step_until(Duration::from_secs(60), |h| !h.exporting()), "the first ended and the queue emptied");
    let w = written.lock().unwrap().clone();
    assert!(w.iter().all(|p| p.starts_with("/lc-nostart-a/")), "only the first wrote: {w:?}");
    let inspect = crate::control::inspect(&h.app, &egui::Context::default());
    let last = &inspect["export"]["last"];
    assert!(last["error"].as_str().is_some_and(|e| !e.is_empty()), "export.last says the waiting export failed: {last}");
    assert_eq!(last["files"], json!([]), "{last}");
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains('2'), "one toast counts both failures: {toast}");
}

/// Issue #2965: waiting exports each hold their prepared photos, so no more of them wait than the activity line
/// takes; one more is refused and says why.
#[test]
fn no_more_exports_wait_than_the_activity_line_takes() {
    let mut h = demo([1200.0, 900.0]);
    let (_, gate) = gated_writer(&mut h, "/lc-cap-a/");
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(1).map(|p| p.0).collect();
    let export = |h: &mut Headless, dir: &str| h.app.run("app.export", json!({"ids": ids, "dir": dir, "background": true, "longEdge": 16}));
    export(&mut h, "/lc-cap-a").unwrap();
    for n in 1..=lightcraft_engine::activity::MAX_WAITING {
        assert_eq!(export(&mut h, "/lc-cap-b").unwrap()["queued"], n);
    }
    let refused = export(&mut h, "/lc-cap-c");
    assert!(refused.as_ref().is_err_and(|e| e.contains("waiting")), "{refused:?}");
    assert_eq!(crate::export_task::waiting(&h.app), lightcraft_engine::activity::MAX_WAITING, "the refused one doesn't wait");
    h.app.run("activity.cancel", json!({"all": true})).unwrap();
    gate.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(h.step_until(Duration::from_secs(60), |h| !h.exporting()));
}

/// Issue #236: the Export dialog's Add to Apple Photos is there on macOS only; there the
/// background export hands the files it wrote to Photos (a fake runner: tests never start
/// osascript or Photos) and the toast says how it went.
#[test]
fn export_dialog_adds_to_apple_photos_on_macos() {
    let mut h = demo([1200.0, 1100.0]);
    let t = Duration::from_secs(10);
    let out = std::env::temp_dir().join(format!("lc-photos-dialog-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    h.app.services.write_shared = Some(Arc::new(|p: &str, bytes: &[u8]| lightcraft_engine::export::write_file(p, bytes)));
    let calls = Arc::new(std::sync::Mutex::new(Vec::<Vec<String>>::new()));
    let c = calls.clone();
    h.app.session.apple_photos = Some(Arc::new(move |args: &[String], _| {
        c.lock().unwrap().push(args.to_vec());
        Ok(lightcraft_engine::apple_photos::Output { status: Some(0), stdout: "A/L0/001\nB/L0/001\n".into(), stderr: String::new() })
    }));
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": ids}}), t);
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), t);
    h.settle(SETTLE);
    let shown = h.request("ui.widgets", json!({"filter": "exportAddToPhotos"}), t)["result"].as_array().map_or(0, Vec::len);
    assert_eq!(shown > 0, cfg!(target_os = "macos"), "the option is offered where Photos is");
    if !cfg!(target_os = "macos") {
        return;
    }
    h.request("ui.clickWidget", json!({"id": "exportAddToPhotos"}), t);
    h.settle(SETTLE);
    if let Some(crate::state::Dialog::Export { opts, full_size, resize, dir, .. }) = &mut h.app.ui.dialog {
        assert!(opts.add_to_photos, "the checkbox turns it on");
        opts.photos_album = "Trip “2026”".into();
        *full_size = false;
        *resize = lightcraft_engine::export::Resize::long_edge(48);
        *dir = out.to_string_lossy().into_owned();
    }
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_eq!(r["ok"], true, "{r}");
    let t0 = Instant::now();
    while h.app.export.is_some() && t0.elapsed() < crate::headless::test_wait(Duration::from_secs(60)) {
        h.step();
    }
    let last = h.request("ui.inspect", json!({}), t)["result"]["export"]["last"].clone();
    let written: Vec<String> = last["files"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap().to_string()).collect();
    assert_eq!(written.len(), 2, "{last}");
    assert_eq!(last["applePhotos"]["imported"], 2, "{last}");
    assert_eq!(last["applePhotos"]["album"], "Trip “2026”");
    let args = calls.lock().unwrap().clone();
    assert_eq!(args.len(), 1);
    assert_eq!(args[0][args[0].len() - 2..], written[..], "the files written go to Photos");
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains("2 added to Apple Photos album “Trip “2026””"), "{toast}");
    // Export with Previous repeats it
    assert_eq!(h.app.session.last_export.as_ref().unwrap()["addToPhotos"], true);
    let _ = std::fs::remove_dir_all(&out);
}

/// Codex review of #643: the progress line while Photos imports was translated on the export's
/// worker thread, whose language is always English.
#[test]
fn the_photos_progress_line_is_in_the_users_language() {
    if !cfg!(target_os = "macos") {
        return;
    }
    let mut h = demo([1200.0, 900.0]);
    let t = Duration::from_secs(10);
    let out = std::env::temp_dir().join(format!("lc-photos-language-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    h.app.ui.language = crate::i18n::Locale::De;
    crate::i18n::set_language(crate::i18n::Locale::De);
    h.app.services.write_shared = Some(Arc::new(|p: &str, bytes: &[u8]| lightcraft_engine::export::write_file(p, bytes)));
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = std::sync::Mutex::new(held);
    let (entered, photos_asked) = std::sync::mpsc::channel::<()>();
    let entered = std::sync::Mutex::new(entered);
    h.app.session.apple_photos = Some(Arc::new(move |_: &[String], _| {
        let _ = entered.lock().unwrap().send(());
        let _ = held.lock().unwrap().recv_timeout(Duration::from_secs(30));
        Ok(lightcraft_engine::apple_photos::Output { status: Some(0), stdout: "ID\n".into(), stderr: String::new() })
    }));
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(1).map(|p| p.0).collect();
    let params = json!({"ids": ids, "dir": out, "longEdge": 48, "addToPhotos": true, "background": true});
    let r = h.request("engine.execute", json!({"command": "app.export", "params": params}), t);
    assert_eq!(r["ok"], true, "{r}");
    // Photos has been asked, and the window hasn't drawn a frame since (Codex review of #643):
    // the export's row already has no ✕, and a cancel is refused rather than half-honoured
    photos_asked.recv_timeout(Duration::from_secs(60)).expect("the export asks Photos");
    let row = h.app.session.activity.list().into_iter().find(|r| r.kind == "export").expect("the export's row");
    assert!(!row.cancellable, "{row:?}");
    assert!(h.app.session.activity.cancel(row.id).is_err(), "Photos can't be stopped once asked");
    let current = h.app.export.as_ref().map(|e| e.progress.lock().unwrap().1.clone()).unwrap_or_default();
    assert_eq!(current, crate::i18n::Locale::De.tr("Adding to Apple Photos…"));
    // the row says so on the next frame (issue #345)
    h.step();
    let row = h.app.session.activity.list().into_iter().find(|r| r.kind == "export").expect("the export's row");
    assert_eq!((row.detail.as_str(), row.cancellable), ("Wird zu Apple Fotos hinzugefügt…", false), "{row:?}");
    release.send(()).unwrap();
    let t0 = Instant::now();
    while h.app.export.is_some() && t0.elapsed() < crate::headless::test_wait(Duration::from_secs(90)) {
        h.step();
    }
    let last = h.app.last_export_result.clone().expect("the export reports");
    assert_eq!((last["cancelled"].as_bool(), last["applePhotos"]["imported"].as_u64()), (Some(false), Some(1)), "{last}");
    crate::i18n::set_language(crate::i18n::Locale::En);
    let _ = std::fs::remove_dir_all(&out);
}

/// Issue #236 review: control requests run on the UI thread, which must not wait minutes for
/// Photos. `export.addToPhotos` and `app.export {addToPhotos}` without `background` answer at
/// once with the running job; the app announces the outcome when Photos is done.
#[test]
fn a_slow_photos_import_never_blocks_the_window() {
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(30);
    let out = std::env::temp_dir().join(format!("lc-photos-slow-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();
    let file = out.join("a.jpg");
    std::fs::write(&file, b"jpeg").unwrap();
    h.app.services.write = Some(Box::new(|p: &str, bytes: &[u8]| lightcraft_engine::export::write_file(p, bytes)));
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    h.app.session.apple_photos_background = true; // as the desktop app sets it
    h.app.session.apple_photos = Some(Arc::new(move |args: &[String], _| {
        // a regression (Photos on the UI thread) fails the timing below instead of hanging
        let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(20));
        let n = args.len() - args.iter().position(|a| a == lightcraft_engine::apple_photos::MARKER).unwrap() - 2;
        Ok(lightcraft_engine::apple_photos::Output { status: Some(0), stdout: "ID\n".repeat(n), stderr: String::new() })
    }));
    let t0 = Instant::now();
    let r = h.request("engine.execute", json!({"command": "export.addToPhotos", "params": {"paths": [file.to_string_lossy()], "album": "Slow"}}), t);
    assert!(t0.elapsed() < Duration::from_secs(5), "answered at once: {r}");
    assert_eq!(r["result"]["running"], true, "{r}");
    go.send(()).unwrap();
    while !h.app.ui.toast.as_ref().is_some_and(|t| t.0.contains("Apple Photos")) {
        assert!(t0.elapsed() < crate::headless::test_wait(Duration::from_secs(20)), "the outcome is announced");
        h.step();
    }
    assert_eq!(h.app.ui.toast.as_ref().unwrap().0, "1 added to Apple Photos album “Slow”");
    if cfg!(target_os = "macos") {
        let t1 = Instant::now();
        let p = json!({"dir": out.to_string_lossy(), "longEdge": 32, "addToPhotos": true});
        let r = h.request("engine.execute", json!({"command": "app.export", "params": p}), t);
        assert!(t1.elapsed() < Duration::from_secs(10), "the export answers without waiting for Photos: {r}");
        assert_eq!(r["result"]["applePhotos"]["running"], true, "{r}");
        assert_eq!(r["result"]["applePhotos"]["job"], 2, "{r}");
        go.send(()).unwrap();
        while !h.app.ui.toast.as_ref().is_some_and(|t| t.0.starts_with("1 added to Apple Photos") && !t.0.contains("Slow")) {
            assert!(t1.elapsed() < crate::headless::test_wait(Duration::from_secs(20)), "the outcome is announced");
            h.step();
        }
    }
    let _ = std::fs::remove_dir_all(&out);
}

/// Review of #236: a headless run (snapshot scripts) ending while an import it started with
/// `wait: false` is still running waits for it, on every exit path (dropping the `Headless`).
#[test]
fn a_headless_run_waits_for_its_photos_import_before_ending() {
    let mut h = demo([800.0, 600.0]);
    let t = Duration::from_secs(10);
    let dir = std::env::temp_dir().join(format!("lc-photos-headless-drop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a.jpg");
    std::fs::write(&file, b"jpeg").unwrap();
    let marker = dir.join("imported");
    let m = marker.clone();
    // Photos "imports" when `go` arrives (at most 20 s): released 0.8 s into the drop below
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    h.app.session.apple_photos = Some(Arc::new(move |_: &[String], _| {
        let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(20));
        std::fs::write(&m, b"done").unwrap();
        Ok(lightcraft_engine::apple_photos::Output { status: Some(0), stdout: "ID\n".into(), stderr: String::new() })
    }));
    let r = h.request("engine.execute", json!({"command": "export.addToPhotos", "params": {"paths": [file.to_string_lossy()], "wait": false}}), t);
    assert_eq!(r["result"]["running"], true, "{r}");
    assert!(!marker.exists(), "still importing");
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(800));
        let _ = go.send(());
    });
    drop(h);
    assert!(marker.exists(), "the import finished before the run ended");
    release.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Review of #236: a snapshot that ends (an error in its script, say) while its background
/// export is still writing waits through the writing and then the import the export starts.
#[test]
fn a_headless_run_waits_for_its_exports_photos_import() {
    if !cfg!(target_os = "macos") {
        return; // addToPhotos is refused before exporting elsewhere
    }
    let mut h = demo([800.0, 600.0]);
    let t = Duration::from_secs(10);
    let dir = std::env::temp_dir().join(format!("lc-photos-headless-export-drop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let marker = dir.join("imported");
    h.app.services.write_shared = Some(Arc::new(|p: &str, bytes: &[u8]| {
        std::thread::sleep(Duration::from_millis(300)); // a slow disk: still writing at the drop
        lightcraft_engine::export::write_file(p, bytes)
    }));
    let m = marker.clone();
    h.app.session.apple_photos = Some(Arc::new(move |_: &[String], _| {
        std::thread::sleep(Duration::from_millis(500));
        std::fs::write(&m, b"done").unwrap();
        Ok(lightcraft_engine::apple_photos::Output { status: Some(0), stdout: "ID\n".into(), stderr: String::new() })
    }));
    let p = json!({"dir": dir.join("out").to_string_lossy(), "longEdge": 32, "addToPhotos": true, "background": true});
    let r = h.request("engine.execute", json!({"command": "app.export", "params": p}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.session.apple_photos_imports.running().is_some(), "reserved while writing");
    drop(h);
    assert!(marker.exists(), "the export's import finished before the run ended");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Review of #236: a background export adding to Photos holds the import from before it
/// writes. While its files are being written, `export.addToPhotos` is refused with the
/// export's job number; the export then adds its files under that job.
#[test]
fn a_background_export_holds_photos_while_it_writes() {
    if !cfg!(target_os = "macos") {
        return; // addToPhotos is refused before exporting elsewhere
    }
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    let out = std::env::temp_dir().join(format!("lc-photos-hold-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();
    let other = out.join("other.jpg");
    std::fs::write(&other, b"jpeg").unwrap();
    // the writer waits for `go`: the export is still writing while we try another import
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    h.app.services.write_shared = Some(Arc::new(move |p: &str, bytes: &[u8]| {
        let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(20));
        lightcraft_engine::export::write_file(p, bytes)
    }));
    let calls = Arc::new(std::sync::Mutex::new(Vec::<Vec<String>>::new()));
    let c = calls.clone();
    h.app.session.apple_photos_background = true;
    h.app.session.apple_photos = Some(Arc::new(move |args: &[String], _| {
        c.lock().unwrap().push(args.to_vec());
        Ok(lightcraft_engine::apple_photos::Output { status: Some(0), stdout: "ID\n".into(), stderr: String::new() })
    }));
    let p = json!({"dir": out.join("export").to_string_lossy(), "longEdge": 32, "addToPhotos": true, "photosAlbum": "Held", "background": true});
    let r = h.request("engine.execute", json!({"command": "app.export", "params": p}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.export.is_some(), "writing in the background");
    let r = h.request("engine.execute", json!({"command": "export.addToPhotos", "params": {"paths": [other.to_string_lossy()]}}), t);
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().unwrap().contains("An export is about to add its files to Apple Photos (import 1)"), "{r}");
    go.send(()).unwrap();
    let t0 = Instant::now();
    while h.app.export.is_some() {
        assert!(t0.elapsed() < crate::headless::test_wait(Duration::from_secs(20)), "the export finishes");
        h.step();
    }
    let last = h.app.last_export_result.clone().unwrap();
    assert_eq!((last["applePhotos"]["job"].as_u64(), last["applePhotos"]["imported"].as_u64()), (Some(1), Some(1)), "{last}");
    let args = calls.lock().unwrap().clone();
    assert_eq!(args.len(), 1, "only the export's files went to Photos");
    assert!(args[0].last().unwrap().contains("export"), "{:?}", args[0].last());
    let _ = std::fs::remove_dir_all(&out);
}

/// Dragging grid photos onto an album row adds them to the album.
#[test]
fn drag_photos_onto_an_album() {
    let mut h = demo([1300.0, 900.0]);
    let t = Duration::from_secs(10);
    h.request("engine.execute", json!({"command": "view.leftPanel"}), t);
    let r = h.request("engine.execute", json!({"command": "album.create", "params": {"name": "Dropped"}}), t);
    let album = r["result"]["id"].as_u64().unwrap_or_else(|| panic!("{r}"));
    h.settle(SETTLE);
    let rect = |h: &mut Headless, id: &str| {
        let w = h.request("ui.widgets", json!({"filter": id}), t);
        let r =
            w["result"].as_array().and_then(|a| a.iter().find(|x| x["id"] == id)).map(|x| x["rect"].clone()).unwrap_or_else(|| panic!("{id}: {w}"));
        let f = |i: usize| r[i].as_f64().unwrap();
        (f(0) + f(2) / 2.0, f(1) + f(3) / 2.0)
    };
    let first = h.app.session.visible_cloned()[0].0;
    let (x, y) = rect(&mut h, &format!("thumb:{first}"));
    let (tx, ty) = rect(&mut h, &format!("source:album:{album}"));
    let r = h.request("ui.drag", json!({"x": x, "y": y, "toX": tx, "toY": ty, "steps": 12}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let members = h.app.session.catalog.album(lightcraft_catalog::AlbumId(album)).unwrap().photos.clone();
    assert_eq!(members, vec![lightcraft_catalog::PhotoId(first)]);
    assert!(h.app.ui.dragging_photos.is_none(), "the drag ended");
}

/// Custom Order: dragging a thumbnail onto the left half of another one in a regular album
/// moves it there, and the sort becomes Custom Order (Lightroom Classic's drag to reorder).
#[test]
fn drag_photos_to_reorder_an_album() {
    let mut h = demo([1300.0, 900.0]);
    let t = Duration::from_secs(10);
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(4).map(|p| p.0).collect();
    let r = h.request("engine.execute", json!({"command": "album.create", "params": {"name": "Story"}}), t);
    let album = r["result"]["id"].as_u64().unwrap_or_else(|| panic!("{r}"));
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [ids[0]]}}), t);
    h.request("engine.execute", json!({"command": "album.addPhotos", "params": {"id": album, "ids": ids}}), t);
    h.request("engine.execute", json!({"command": "library.source", "params": {"kind": "album", "id": album}}), t);
    h.request("engine.execute", json!({"command": "library.sort", "params": {"key": "fileName", "ascending": true}}), t);
    h.settle(SETTLE);
    let shown: Vec<u64> = h.app.session.visible_cloned().iter().map(|p| p.0).collect();
    let rect = |h: &mut Headless, id: &str| {
        let w = h.request("ui.widgets", json!({"filter": id}), t);
        let r =
            w["result"].as_array().and_then(|a| a.iter().find(|x| x["id"] == id)).map(|x| x["rect"].clone()).unwrap_or_else(|| panic!("{id}: {w}"));
        let f = |i: usize| r[i].as_f64().unwrap();
        (f(0), f(1), f(2), f(3))
    };
    let (x, y, w, hh) = rect(&mut h, &format!("thumb:{}", shown[3]));
    let (tx, ty, _, th) = rect(&mut h, &format!("thumb:{}", shown[1]));
    let r = h.request("ui.drag", json!({"x": x + w / 2.0, "y": y + hh / 2.0, "toX": tx + 6.0, "toY": ty + th / 2.0, "steps": 12}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.session.sort.key, lightcraft_catalog::SortKey::Custom);
    let now: Vec<u64> = h.app.session.visible_cloned().iter().map(|p| p.0).collect();
    assert_eq!(now, vec![shown[0], shown[3], shown[1], shown[2]]);
    assert!(h.app.ui.dragging_photos.is_none(), "the drag ended");
    // exporting the selection numbers it in Custom Order, however it was selected
    let out = std::env::temp_dir().join(format!("lc-ui-custom-order-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    h.app.services.write_shared = Some(Arc::new(|p: &str, bytes: &[u8]| lightcraft_engine::export::write_file(p, bytes)));
    let picked: Vec<u64> = now.iter().rev().copied().collect();
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": picked}}), t);
    let p = json!({"dir": out.to_string_lossy(), "longEdge": 32, "naming": "{seq}_{name}", "background": true});
    let r = h.request("engine.execute", json!({"command": "app.export", "params": p}), t);
    assert_eq!(r["ok"], true, "{r}");
    let t0 = Instant::now();
    while h.app.export.is_some() {
        assert!(t0.elapsed() < Duration::from_secs(30), "the export finishes");
        h.step();
    }
    for (i, id) in now.iter().enumerate() {
        let name = h.app.session.catalog.photo(lightcraft_catalog::PhotoId(*id)).unwrap().file_name.clone();
        let stem = name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s).to_string();
        let want = format!("{:03}_{stem}", i + 1);
        let found = std::fs::read_dir(&out).unwrap().filter_map(|e| e.ok()).any(|e| e.file_name().to_string_lossy().starts_with(&want));
        assert!(found, "{want} in {:?}", std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name()).collect::<Vec<_>>());
    }
    let _ = std::fs::remove_dir_all(&out);
}

/// Issue #10: a raw shown from its embedded JPEG (an undecodable raw variant) says so — a badge
/// on its grid thumbnail, a pill on the loupe, a notice in Edit and Info — and other photos
/// show none of it.
#[test]
fn preview_only_raw_shows_badge_and_notices() {
    let mut h = demo([1300.0, 900.0]);
    let t = Duration::from_secs(10);
    let vis = h.app.session.visible_cloned();
    let (po, other) = (vis[0], vis[1]);
    let ph = h.app.session.catalog.photo(po).unwrap().clone();
    h.app
        .session
        .catalog
        .apply(lightcraft_catalog::Op::SetContent {
            id: po,
            width: ph.width,
            height: ph.height,
            file_size: ph.file_size,
            content_hash: ph.content_hash.clone(),
            preview_only: Some("Nikon Huffman-compressed NEF (no clean-room description available)".into()),
            preview_checked: lightcraft_catalog::APP_VERSION.into(),
        })
        .unwrap();
    h.settle(SETTLE);
    let ids = |h: &mut Headless, filter: &str| -> Vec<String> {
        let w = h.request("ui.widgets", json!({"filter": filter}), t);
        w["result"].as_array().unwrap_or_else(|| panic!("{w}")).iter().filter_map(|x| x["id"].as_str().map(str::to_string)).collect()
    };
    let badges = ids(&mut h, "badge:previewOnly:");
    assert_eq!(badges, vec![format!("badge:previewOnly:{}", po.0)], "only the preview-only photo has the badge");
    // the loupe and the Edit panel
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [po.0]}}), t);
    h.request("ui.set", json!({"view": "detail"}), t);
    h.app.ui.right = crate::state::RightPanel::Edit;
    h.settle(SETTLE);
    let n = ids(&mut h, "notice:previewOnly:");
    assert!(n.contains(&"notice:previewOnly:loupe".to_string()) && n.contains(&"notice:previewOnly:edit".to_string()), "{n:?}");
    // with a Reload from Disk button (issue #662)
    assert_eq!(ids(&mut h, "button:reloadPreviewOnly:"), vec!["button:reloadPreviewOnly:edit".to_string()]);
    // Info
    h.app.ui.right = crate::state::RightPanel::Info;
    h.settle(SETTLE);
    assert!(ids(&mut h, "notice:previewOnly:").contains(&"notice:previewOnly:info".to_string()));
    assert_eq!(ids(&mut h, "button:reloadPreviewOnly:"), vec!["button:reloadPreviewOnly:info".to_string()]);
    // …which re-reads the file and says what came of it (a demo photo has none to re-read)
    let r = h.request("ui.clickWidget", json!({"id": "button:reloadPreviewOnly:info"}), t);
    assert_eq!(r["ok"], true, "{r}");
    // Read the timed toast before settling advances the simulated clock past its expiry.
    assert_eq!(h.app.ui.toast.clone().map(|x| x.0).as_deref(), Some("This raw variant still can't be decoded"));
    // a regular photo: no notice
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [other.0]}}), t);
    h.app.ui.right = crate::state::RightPanel::Edit;
    h.settle(SETTLE);
    assert!(ids(&mut h, "notice:previewOnly:").is_empty());
}

/// Issue #650: the preview-only notice of a raw variant LightCraft can't decode yet says how to submit a
/// sample file, with a link reached and opened by keyboard (through the host's `open_url`) that exposes
/// its role and name; a codec refused for licensing, or a file that is most likely damaged or over a size limit,
/// gets no such link.
#[test]
fn preview_only_notice_offers_a_sample_link_only_where_a_sample_helps() {
    let opened: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let seen = opened.clone();
    let services = crate::Services {
        png: None,
        open_url: Some(Box::new(move |url: &str| {
            seen.lock().unwrap().push(url.to_string());
            Ok(())
        })),
        ..Default::default()
    };
    let mut h = Headless::new(LightcraftApp::new(lightcraft_engine::Session::with_demo(), services), [1300.0, 900.0], 1.0);
    h.view.ctx.enable_accesskit();
    let t = Duration::from_secs(10);
    let po = h.app.session.visible_cloned()[0];
    let mark = |h: &mut Headless, why: &str| {
        let ph = h.app.session.catalog.photo(po).unwrap().clone();
        h.app
            .session
            .catalog
            .apply(lightcraft_catalog::Op::SetContent {
                id: po,
                width: ph.width,
                height: ph.height,
                file_size: ph.file_size,
                content_hash: ph.content_hash.clone(),
                preview_only: Some(why.into()),
                preview_checked: lightcraft_catalog::APP_VERSION.into(),
            })
            .unwrap();
    };
    mark(&mut h, "compression 99 (no description available)");
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [po.0]}}), t);
    h.request("ui.set", json!({"view": "detail", "right": "info"}), t);
    h.settle(SETTLE);
    assert!(h.app.widgets.iter().any(|(id, _)| id == "link:rawSample:info"), "the Info notice links to the sample site");
    // Tab reaches the link, which is a named link, and Enter opens it
    let focused_label = |h: &Headless| {
        let tree = h.view.accesskit.as_ref()?;
        tree.nodes.iter().find(|(id, _)| *id == tree.focus).and_then(|(_, n)| n.label().map(str::to_string).map(|l| (n.role(), l)))
    };
    let mut reached = None;
    for _ in 0..200 {
        h.request("ui.key", json!({"key": "Tab"}), t);
        h.step();
        if let Some((role, _)) = focused_label(&h).filter(|(_, l)| l.starts_with("Submit a sample")) {
            reached = Some(role);
            break;
        }
    }
    assert_eq!(reached, Some(egui::accesskit::Role::Link), "Tab reaches the sample link, exposed as a link with its label");
    h.request("ui.key", json!({"key": "Enter"}), t);
    h.settle(Duration::from_secs(2));
    assert_eq!(*opened.lock().unwrap(), vec![lightcraft_engine::files::RAW_SAMPLE_URL.to_string()]);
    // a codec refused for licensing, a damaged file, one over a size limit and a CR3 with corrupt data: the notice
    // stays, with no sample link
    for why in [
        "Nikon High Efficiency NEF (HE / HE★, a JPEG XS-based codec with no public specification)",
        "corrupt raw data: bad strip",
        "limit exceeded: lossless JPEG frame larger than expected",
        "CR3 corrupt raw data: bad box",
    ] {
        mark(&mut h, why);
        h.settle(SETTLE);
        assert!(h.app.widgets.iter().any(|(id, _)| id == "notice:previewOnly:info"), "{why}");
        assert!(!h.app.widgets.iter().any(|(id, _)| id.starts_with("link:rawSample:")), "no sample link: {why}");
    }
}

/// Issue #650: the sample link of a file-backed raw waits for its original to be found there, without a frame
/// waiting on the file system: none while the first check hangs, one once the file is found, none while it is
/// missing, one again when it is back.
#[test]
fn preview_only_sample_link_waits_for_a_known_online_original() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    let mut h = Headless::new(
        LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services { png: None, ..Default::default() }),
        [1300.0, 900.0],
        1.0,
    );
    h.step();
    h.step();
    assert!(h.app.session.media.availability.is_background(), "the app checks files off the UI thread");
    let ui_thread = std::thread::current().id();
    let path = "/volume/DSC_0001.cr3".to_owned();
    // the probe says whether the original is there, holds its first check while `gate` is set, and records who asked
    let there = Arc::new(AtomicBool::new(true));
    let gate: Arc<std::sync::Mutex<Option<mpsc::Receiver<()>>>> = Arc::default();
    let on_ui = Arc::new(AtomicBool::new(false));
    let (release, wait) = mpsc::channel();
    *gate.lock().unwrap() = Some(wait);
    let (t, g, u) = (there.clone(), gate.clone(), on_ui.clone());
    h.app.session.media.availability.set_probe(Arc::new(move |_: &str| {
        u.fetch_or(std::thread::current().id() == ui_thread, Ordering::SeqCst);
        if let Some(wait) = g.lock().unwrap().take() {
            let _ = wait.recv_timeout(Duration::from_secs(60));
        }
        t.load(Ordering::SeqCst)
    }));
    let po = h.app.session.visible_cloned()[0];
    let ph = h.app.session.catalog.photo(po).unwrap().clone();
    let source = lightcraft_catalog::Source::File { path: path.clone() };
    h.app
        .session
        .catalog
        .apply(lightcraft_catalog::Op::Relink { id: po, file_name: "DSC_0001.cr3".into(), source, format: None, kind: None })
        .unwrap();
    h.app
        .session
        .catalog
        .apply(lightcraft_catalog::Op::SetContent {
            id: po,
            width: ph.width,
            height: ph.height,
            file_size: ph.file_size,
            content_hash: ph.content_hash.clone(),
            preview_only: Some("compression 99 (no description available)".into()),
            preview_checked: lightcraft_catalog::APP_VERSION.into(),
        })
        .unwrap();
    let t = Duration::from_secs(10);
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [po.0]}}), t);
    h.request("ui.set", json!({"view": "detail", "right": "info"}), t);
    let link = |h: &Headless| h.app.widgets.iter().any(|(id, _)| id == "link:rawSample:info");
    let notice = |h: &Headless| h.app.widgets.iter().any(|(id, _)| id == "notice:previewOnly:info");
    for _ in 0..20 {
        h.step();
    }
    assert!(notice(&h), "the notice shows while the original is looked for");
    assert!(!link(&h), "no sample link while the first check hangs");
    release.send(()).unwrap();
    assert!(h.step_until(Duration::from_secs(30), link), "the link once the original is found");
    there.store(false, Ordering::SeqCst);
    h.app.session.media.availability.invalidate(&path);
    assert!(h.step_until(Duration::from_secs(30), |h| h.app.session.media.availability.known(&path) == Some(false)));
    h.step();
    assert!(notice(&h) && !link(&h), "no sample link for a missing original");
    there.store(true, Ordering::SeqCst);
    h.app.session.media.availability.invalidate(&path);
    assert!(h.step_until(Duration::from_secs(30), link), "the link again once it is back");
    assert!(!on_ui.load(Ordering::SeqCst), "no file check ran on the UI thread");
}

#[test]
fn crop_default_browsing_is_read_only_and_drag_is_one_edit() {
    let mut h = demo([1200.0, 800.0]);
    let photos: Vec<_> = h.app.session.visible_cloned().into_iter().filter(|id| !h.app.session.catalog.photo(*id).unwrap().is_edited()).collect();
    h.app.run("library.select", json!({"ids": [photos[0].0]})).unwrap();
    h.app.ui.right = crate::state::RightPanel::Crop;
    h.app.run("crop.aspect", json!({"aspect": "1x1"})).unwrap();
    let saved = serde_json::to_value(&h.app.ui).unwrap();
    for &photo in &photos[1..3] {
        h.app.run("library.select", json!({"ids": [photo.0]})).unwrap();
        let before = h.app.session.catalog.photo(photo).unwrap().clone();
        let undo = h.app.session.undo.len();
        h.settle(SETTLE);
        let after = h.app.session.catalog.photo(photo).unwrap();
        assert_eq!(after.develop, before.develop);
        assert_eq!(after.history.len(), before.history.len());
        assert!(!after.is_edited());
        assert_eq!(h.app.session.undo.len(), undo);
        assert_eq!(h.app.crop_tool_aspect(), Some((100, 100)));
    }
    let photo = photos[2];
    let before = h.app.session.develop_of(photo).unwrap();
    let undo = h.app.session.undo.len();
    h.app.run("develop.beginInteraction", json!({"label": "Crop"})).unwrap();
    h.app.begin_crop().unwrap();
    h.app.run("crop.drag", json!({"handle": "bottomRight", "from": [0.8, 0.8], "to": [0.7, 0.7]})).unwrap();
    h.app.run("develop.endInteraction", json!({})).unwrap();
    assert_eq!(h.app.session.develop_of(photo).unwrap().crop.aspect, Some((100, 100)));
    assert_eq!(h.app.session.undo.len(), undo + 1);
    h.app.run("edit.undo", json!({})).unwrap();
    assert_eq!(h.app.session.develop_of(photo).unwrap(), before);
    h.app.ui = serde_json::from_value(saved).unwrap();
    assert_eq!(h.app.crop_tool_aspect(), Some((100, 100)));
    h.app.run("crop.aspect", json!({"aspect": "toggle"})).unwrap();
    assert_eq!(h.app.ui.crop_default_aspect, Some(json!("free")));
    assert_eq!(h.app.session.develop_of(photo).unwrap(), before);
    h.app.ui.crop_default_aspect = Some(json!("original"));
    let p = h.app.session.catalog.photo(photo).unwrap();
    assert_eq!(h.app.crop_tool_aspect(), Some((p.width * 100, p.height * 100)));
    h.settle(SETTLE);
    assert_eq!(h.app.session.develop_of(photo).unwrap(), before);
}

/// Issue #3029: a ratio picked on one photo is the one the crop tool offers on the next. The box
/// drawn on an untouched photo has that ratio too (not the photo's full frame), browsing still
/// doesn't edit the photo, and Return crops it to the box shown.
#[test]
fn crop_box_on_the_next_photo_shows_the_remembered_ratio() {
    let mut h = demo([1200.0, 800.0]);
    let t = Duration::from_secs(10);
    let photos: Vec<_> = h.app.session.visible_cloned().into_iter().filter(|id| !h.app.session.catalog.photo(*id).unwrap().is_edited()).collect();
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [photos[0].0]}}), t);
    h.request("ui.set", json!({"view": "detail"}), t);
    h.request("engine.execute", json!({"command": "panel.crop"}), t);
    h.app.run("crop.aspect", json!({"aspect": "4x5"})).unwrap();
    h.app.run("tool.done", json!({})).unwrap();
    h.settle(SETTLE);
    let photo = photos[1];
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [photo.0]}}), t);
    let before = h.app.session.catalog.photo(photo).unwrap().clone();
    let undo = h.app.session.undo.len();
    h.request("engine.execute", json!({"command": "panel.crop"}), t);
    h.settle(SETTLE);
    let after = h.app.session.catalog.photo(photo).unwrap();
    assert_eq!(after.develop, before.develop, "browsing doesn't edit the photo");
    assert_eq!(after.history.len(), before.history.len());
    assert_eq!(h.app.session.undo.len(), undo);
    let (aw, ah) = h.app.crop_tool_aspect().expect("the remembered ratio");
    let shown = f64::from(aw) / f64::from(ah);
    let same = |a: f64, b: f64| (a - b).abs() < 0.02 || (1.0 / a - b).abs() < 0.02;
    let corner = |h: &Headless, i: usize| {
        h.app.widgets.iter().find(|(w, _)| *w == format!("cropHandle:{i}")).map(|(_, r)| r.center()).expect("a corner handle")
    };
    let (tl, br) = (corner(&h, 0), corner(&h, 2));
    let drawn = f64::from((br.x - tl.x) / (br.y - tl.y));
    assert!(same(shown, drawn), "the dropdown says {shown:.3} but the crop box is {drawn:.3}");
    // Return crops to the box shown
    h.request("engine.execute", json!({"command": "tool.done"}), t);
    h.settle(SETTLE);
    let p = h.app.session.catalog.photo(photo).unwrap();
    let r = p.develop.crop.geometry.rect;
    let cropped = r.width() * f64::from(p.width) / (r.height() * f64::from(p.height));
    assert!(same(shown, cropped), "the dropdown says {shown:.3} but the crop is {cropped:.3}");
}

/// While cropping: O cycles the guides, ⇧O mirrors them, A locks / unlocks the aspect.
#[test]
fn crop_keys() {
    let mut h = demo([1200.0, 800.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail"}), t);
    h.request("engine.execute", json!({"command": "panel.crop"}), t);
    assert_eq!(h.app.ui.crop_overlay, crate::state::CropOverlay::Thirds);
    let mask_overlay = h.app.ui.mask_overlay;
    h.request("ui.key", json!({"key": "O"}), t);
    assert_eq!(h.app.ui.crop_overlay, crate::state::CropOverlay::Grid);
    h.request("ui.key", json!({"key": "O", "shift": true}), t);
    assert_eq!(h.app.ui.crop_overlay_orient, 1);
    assert_eq!(h.app.ui.mask_overlay, mask_overlay, "O doesn't toggle the mask overlay while cropping");
    // an untouched photo starts locked to its own shape (#991): A unlocks, A again locks
    let locked = |h: &Headless| h.app.crop_tool_aspect().is_some();
    assert!(locked(&h));
    h.request("ui.key", json!({"key": "A"}), t);
    assert!(!locked(&h));
    assert_eq!(h.app.ui.crop_default_aspect, Some(json!("free")));
    h.request("ui.key", json!({"key": "A"}), t);
    assert!(locked(&h));
    assert!(!h.app.ui.visualize_spots);
}

/// Bring a right-panel field into the visible panel before clicking it. The Info panel is a
/// scroll area: 0.37's roomier text rows push the place fields below a 1000-point window, and a
/// click at an off-screen rect would leave the previous field focused.
fn click_field_in_view(h: &mut Headless, key: &str, timeout: Duration) {
    let id = format!("field:{key}");
    let panel = h.app.widgets.iter().find(|(w, _)| w == "panel:right_panel").map(|(_, r)| *r).expect("the right panel is laid out");
    let rect = h.app.widgets.iter().find(|(w, _)| *w == id).map(|(_, r)| *r).expect("the field is laid out");
    if !panel.contains(rect.center()) {
        let dy = (panel.center().y - rect.center().y).clamp(-4000.0, 4000.0);
        assert_eq!(h.request("ui.move", json!({"x": panel.center().x, "y": panel.center().y}), timeout)["ok"], true);
        assert_eq!(h.request("ui.scroll", json!({"dy": dy}), timeout)["ok"], true);
        h.settle(timeout);
    }
    let rect = h.app.widgets.iter().find(|(w, _)| *w == id).map(|(_, r)| *r).expect("the field is laid out");
    assert!(panel.contains(rect.center()), "the field must be scrolled into view before clicking: {rect:?} in {panel:?}");
    let r = h.request("ui.clickWidget", json!({"id": id}), timeout);
    assert_eq!(r["ok"], true, "{r}");
}

#[test]
fn info_groups_labels_with_their_own_fields_and_keeps_rating_and_named_colours_together() {
    let mut h = demo([1300.0, 1100.0]);
    h.view.ctx.enable_accesskit();
    h.request("ui.set", json!({"view":"detail", "right":"info", "rightWidth": crate::state::RIGHT_WIDTH.min}), SETTLE);
    h.settle(SETTLE);
    let rect = |name: &str| h.app.widgets.iter().find(|(id, _)| id == name).unwrap_or_else(|| panic!("missing {name}")).1;
    let title = rect("field:title");
    let caption = rect("field:caption");
    let label = h
        .view
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "Caption" && t.pos.y > title.bottom() && t.pos.y < caption.top() => {
                Some(egui::Rect::from_min_size(t.pos, t.galley.size()))
            }
            _ => None,
        })
        .expect("visible Caption label");
    assert!(label.top() - title.bottom() > caption.top() - label.bottom(), "the label belongs with the caption field");
    assert!(caption.height() > title.height() && rect("field:extendedDescription").height() > caption.height());
    let stars = rect("star:info:5");
    assert!(stars.top() > rect("info:camera").bottom());
    let tree = h.view.accesskit.as_ref().unwrap();
    for colour in lightcraft_catalog::ColorLabel::ALL {
        let name = format!("{colour:?}");
        let swatch = rect(&format!("label:{}", name.to_lowercase()));
        assert!(stars.y_range().contains(swatch.center().y) && swatch.left() >= stars.right(), "{name} {swatch:?} vs {stars:?}");
        assert!(rect("panel:right_panel").contains_rect(swatch));
        assert!(tree.nodes.iter().any(|(_, node)| node.label().is_some_and(|s| s.starts_with(name.as_str()))), "{name}");
    }
}

/// Info panel: typing into a field survives frames and is saved when it loses focus; the new
/// accessibility and place fields reach the photo.
#[test]
fn info_fields_keep_typing_and_save() {
    let mut h = demo([1300.0, 1000.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "info"}), t);
    h.settle(SETTLE);
    for (key, text) in [("altText", "A lake at dawn"), ("usageTerms", "Editorial use only"), ("city", "Zermatt")] {
        click_field_in_view(&mut h, key, t);
        h.request("ui.key", json!({"key": "A", "cmd": true}), t);
        h.request("ui.text", json!({"text": text}), t);
        h.step();
        h.step();
        // still being edited: not saved yet, not lost either
        h.request("ui.key", json!({"key": "Tab"}), t);
        h.settle(Duration::from_secs(5));
    }
    let m = &h.app.session.catalog.photo(h.app.session.active().unwrap()).unwrap().meta;
    assert_eq!((m.alt_text.as_str(), m.city.as_str()), ("A lake at dawn", "Zermatt"));
    assert_eq!(m.usage_terms, "Editorial use only");
    // the copyright status picker is on the panel too
    let w = h.request("ui.widgets", json!({"filter": "copyrightStatus"}), t);
    assert!(w["result"].to_string().contains("field:copyrightStatus"), "{w}");
}

/// The Film group of the Info panel: a typed film stock is saved when the field loses focus, and a film field where
/// the selected photos differ is marked mixed.
#[test]
fn info_film_fields_save_and_mark_mixed() {
    let mut h = demo([1300.0, 1000.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "info"}), t);
    h.settle(SETTLE);
    click_field_in_view(&mut h, "filmStock", t);
    h.request("ui.key", json!({"key": "A", "cmd": true}), t);
    h.request("ui.text", json!({"text": "Ilford HP5 Plus"}), t);
    h.step();
    h.step();
    h.request("ui.key", json!({"key": "Tab"}), t);
    h.settle(Duration::from_secs(5));
    let id = h.app.session.active().unwrap();
    assert_eq!(h.app.session.catalog.photo(id).unwrap().meta.film_stock, "Ilford HP5 Plus");

    let ids: Vec<lightcraft_catalog::PhotoId> = h.app.session.visible_cloned().into_iter().take(2).collect();
    let other = h.app.session.catalog.photo(ids[1]).unwrap().meta.clone();
    assert_ne!(other.film_stock, "Ilford HP5 Plus");
    let shown = h.app.session.catalog.photo(id).unwrap().meta.clone();
    let mixed = crate::panels::right::mixed_meta(&h.app.session.catalog, &ids, &shown);
    assert!(mixed.contains(&"filmStock") && !mixed.contains(&"filmCamera"), "{mixed:?}");
}

/// Info panel fields are shared text fields. The caption takes several lines: Return starts a
/// new one and only leaving the field saves it. Esc gives up an edit (the title stays as it
/// was, nothing saved), and right-click ▸ Paste works there too.
#[test]
fn info_fields_take_lines_esc_and_the_menu() {
    let mut h = demo([1300.0, 1000.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "info"}), t);
    h.settle(SETTLE);
    let meta = |h: &Headless| h.app.session.catalog.photo(h.app.session.active().unwrap()).unwrap().meta.clone();
    let ask = |h: &mut Headless, method: &str, params: serde_json::Value| {
        let r = h.request(method, params.clone(), t);
        assert_eq!(r["ok"], true, "{method} {params}: {r}");
        h.step();
        h.step();
    };
    let (title, undo) = (meta(&h).title, h.app.session.undo.len());
    // the caption: two lines, saved on leaving
    ask(&mut h, "ui.clickWidget", json!({"id": "field:caption"}));
    ask(&mut h, "ui.key", json!({"key": "A", "cmd": true}));
    ask(&mut h, "ui.text", json!({"text": "Harbour at dusk"}));
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    ask(&mut h, "ui.text", json!({"text": "Lisbon, 2026"}));
    assert_eq!(h.app.session.undo.len(), undo, "Return in the caption saves nothing yet");
    ask(&mut h, "ui.key", json!({"key": "Tab"}));
    assert_eq!(meta(&h).caption, "Harbour at dusk\nLisbon, 2026");
    // the title: Esc gives the edit up
    let undo = h.app.session.undo.len();
    ask(&mut h, "ui.clickWidget", json!({"id": "field:title"}));
    ask(&mut h, "ui.text", json!({"text": " (draft)"}));
    ask(&mut h, "ui.key", json!({"key": "Escape"}));
    h.settle(SETTLE);
    assert_eq!((meta(&h).title, h.app.session.undo.len()), (title, undo), "Esc saved nothing");
    // the menu
    h.view.clipboard = "Wedding in Sintra".into();
    ask(&mut h, "ui.clickWidget", json!({"id": "field:title"}));
    ask(&mut h, "ui.key", json!({"key": "A", "cmd": true}));
    ask(&mut h, "ui.clickWidget", json!({"id": "field:title", "button": "right"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "field:title:paste"}));
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    assert_eq!(meta(&h).title, "Wedding in Sintra");
}

/// With several photos selected the Info panel offers Target Photo / Selected Photos. Target
/// Photo (the default) shows the active photo's values. Selected Photos leaves a field whose
/// values differ empty, so what is typed there is what every selected photo gets, and keeps
/// the value of a field they share; leaving a mixed field untouched saves nothing.
#[test]
fn info_shows_metadata_for_the_selected_photos() {
    let mut h = demo([1300.0, 1000.0]);
    let t = Duration::from_secs(10);
    let ask = |h: &mut Headless, method: &str, params: serde_json::Value| {
        let r = h.request(method, params.clone(), t);
        assert_eq!(r["ok"], true, "{method} {params}: {r}");
        h.step();
        h.step();
        r
    };
    let exec = |h: &mut Headless, command: &str, params: serde_json::Value| {
        ask(h, "engine.execute", json!({"command": command, "params": params}))["result"].clone()
    };
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    let (a, b) = (lightcraft_catalog::PhotoId(ids[0]), lightcraft_catalog::PhotoId(ids[1]));
    let meta = |h: &Headless, id| h.app.session.catalog.photo(id).unwrap().meta.clone();
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[0]], "title": "Dawn", "copyrightStatus": "copyrighted"}));
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[1]], "title": "Dusk"}));
    exec(&mut h, "photo.setMeta", json!({"ids": ids, "creator": "Ana"}));
    h.request("ui.set", json!({"view": "detail", "right": "info"}), t);
    exec(&mut h, "library.select", json!({"ids": ids, "active": ids[0]}));
    h.settle(SETTLE);
    let buttons = |h: &mut Headless| h.request("ui.widgets", json!({"filter": "infoFor"}), t)["result"].to_string();
    assert!(buttons(&mut h).contains("button:infoFor-selected"), "the choice shows with two photos selected");
    assert!(h.app.ui.settings.info_selected_photos, "Selected Photos by default");
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[0]], "title": "Dawn!"}));
    // Target Photo and back to Selected Photos, from their buttons
    ask(&mut h, "ui.clickWidget", json!({"id": "button:infoFor-target"}));
    assert!(!h.app.ui.settings.info_selected_photos);
    ask(&mut h, "ui.clickWidget", json!({"id": "button:infoFor-selected"}));
    assert!(h.app.ui.settings.info_selected_photos);
    // a mixed field left untouched saves nothing
    let undo = h.app.session.undo.len();
    click_field_in_view(&mut h, "title", t);
    ask(&mut h, "ui.key", json!({"key": "Tab"}));
    h.settle(SETTLE);
    assert_eq!((meta(&h, a).title, meta(&h, b).title, h.app.session.undo.len()), ("Dawn!".into(), "Dusk".into(), undo));
    // neither does switching the choice while a field is being edited, either way
    for on in [false, true] {
        click_field_in_view(&mut h, "title", t);
        exec(&mut h, "view.infoSelectedPhotos", json!({"on": on}));
        ask(&mut h, "ui.key", json!({"key": "Tab"}));
        h.settle(SETTLE);
        assert_eq!((meta(&h, a).title, meta(&h, b).title, h.app.session.undo.len()), ("Dawn!".into(), "Dusk".into(), undo), "{on}");
    }
    // the mixed title starts empty; the shared creator keeps its value
    for (key, typed, want) in [("title", "Harbor", "Harbor"), ("creator", " Silva", "Ana Silva")] {
        click_field_in_view(&mut h, key, t);
        ask(&mut h, "ui.key", json!({"key": "End"}));
        ask(&mut h, "ui.text", json!({"text": typed}));
        ask(&mut h, "ui.key", json!({"key": "Tab"}));
        h.settle(SETTLE);
        let got = |h: &Headless, id| if key == "title" { meta(h, id).title } else { meta(h, id).creator };
        assert_eq!((got(&h, a), got(&h, b)), (want.to_string(), want.to_string()), "{key}");
    }
    // a mixed field typed in and left empty clears it on every selected photo
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[0]], "caption": "Old"}));
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[1]], "caption": "Other"}));
    h.settle(SETTLE);
    click_field_in_view(&mut h, "caption", t);
    ask(&mut h, "ui.text", json!({"text": "x"}));
    ask(&mut h, "ui.key", json!({"key": "Backspace"}));
    ask(&mut h, "ui.key", json!({"key": "Tab"}));
    h.settle(SETTLE);
    assert_eq!((meta(&h, a).caption, meta(&h, b).caption), (String::new(), String::new()));
    // GPS: one photo's place and Show on Map only while the selected photos share it
    let map = |h: &mut Headless| h.request("ui.widgets", json!({"filter": "showOnMap"}), t)["result"].to_string().contains("showOnMap");
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[0]], "gps": [41.15, -8.61]}));
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[1]], "gps": [38.72, -9.14]}));
    h.settle(SETTLE);
    assert!(!map(&mut h), "places differ");
    exec(&mut h, "photo.setMeta", json!({"ids": ids, "gps": [41.15, -8.61]}));
    h.settle(SETTLE);
    assert!(map(&mut h), "a shared place");
    // the command: refuses a value that isn't true or false, and turns Target Photo back on
    let r = h.request("engine.execute", json!({"command": "view.infoSelectedPhotos", "params": {"on": "yes"}}), t);
    assert_ne!(r["ok"], true, "{r}");
    assert!(h.app.ui.settings.info_selected_photos);
    assert_eq!(exec(&mut h, "view.infoSelectedPhotos", json!({"on": false}))["on"], false);
    assert!(!h.app.ui.settings.info_selected_photos);
    assert_eq!(exec(&mut h, "view.infoSelectedPhotos", json!({}))["on"], true, "no params toggles");
    // the choice is saved with the app settings; settings saved before it read as Selected Photos
    exec(&mut h, "view.infoSelectedPhotos", json!({"on": false}));
    let saved = serde_json::to_value(&h.app.ui.settings).unwrap();
    assert_eq!(saved["infoSelectedPhotos"], false);
    let read: crate::state::AppSettings = serde_json::from_value(saved).unwrap();
    assert!(!read.info_selected_photos);
    let old: crate::state::AppSettings = serde_json::from_value(json!({"filmNames": false})).unwrap();
    assert!(old.info_selected_photos);
    // one photo selected: no choice to make
    exec(&mut h, "library.select", json!({"ids": [ids[0]]}));
    h.settle(SETTLE);
    assert!(!buttons(&mut h).contains("infoFor-"), "{}", buttons(&mut h));
}

/// With several photos selected and the settings as they come, an edit to a field where the
/// photos differ starts from an empty field: the photos get what was typed, not the active
/// photo's value with the typing added.
#[test]
fn info_edits_of_a_multi_selection_start_from_mixed_fields_by_default() {
    let mut h = demo([1300.0, 1000.0]);
    let t = Duration::from_secs(10);
    let ask = |h: &mut Headless, method: &str, params: serde_json::Value| {
        let r = h.request(method, params.clone(), t);
        assert_eq!(r["ok"], true, "{method} {params}: {r}");
        h.step();
        h.step();
    };
    let exec = |h: &mut Headless, command: &str, params: serde_json::Value| {
        ask(h, "engine.execute", json!({"command": command, "params": params}));
    };
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    let caption = |h: &Headless, i: usize| h.app.session.catalog.photo(lightcraft_catalog::PhotoId(ids[i])).unwrap().meta.caption.clone();
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[0]], "caption": "Dawn"}));
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[1]], "caption": "Dusk"}));
    h.request("ui.set", json!({"view": "detail", "right": "info"}), t);
    exec(&mut h, "library.select", json!({"ids": ids, "active": ids[0]}));
    h.settle(SETTLE);
    click_field_in_view(&mut h, "caption", t);
    ask(&mut h, "ui.key", json!({"key": "End"}));
    ask(&mut h, "ui.text", json!({"text": "Harbor"}));
    ask(&mut h, "ui.key", json!({"key": "Tab"}));
    h.settle(SETTLE);
    assert_eq!((caption(&h, 0), caption(&h, 1)), ("Harbor".into(), "Harbor".into()));
}

/// Target Photo edits the photo it shows: with several photos selected, a field's edit is
/// saved to the active photo alone.
#[test]
fn info_target_photo_edits_only_the_photo_it_shows() {
    let mut h = demo([1300.0, 1000.0]);
    let t = Duration::from_secs(10);
    let ask = |h: &mut Headless, method: &str, params: serde_json::Value| {
        let r = h.request(method, params.clone(), t);
        assert_eq!(r["ok"], true, "{method} {params}: {r}");
        h.step();
        h.step();
    };
    let exec = |h: &mut Headless, command: &str, params: serde_json::Value| {
        ask(h, "engine.execute", json!({"command": command, "params": params}));
    };
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    let caption = |h: &Headless, i: usize| h.app.session.catalog.photo(lightcraft_catalog::PhotoId(ids[i])).unwrap().meta.caption.clone();
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[0]], "caption": "Dawn"}));
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[1]], "caption": "Dusk"}));
    h.request("ui.set", json!({"view": "detail", "right": "info"}), t);
    exec(&mut h, "library.select", json!({"ids": ids, "active": ids[0]}));
    exec(&mut h, "view.infoSelectedPhotos", json!({"on": false}));
    h.settle(SETTLE);
    click_field_in_view(&mut h, "caption", t);
    ask(&mut h, "ui.key", json!({"key": "End"}));
    ask(&mut h, "ui.text", json!({"text": "!"}));
    ask(&mut h, "ui.key", json!({"key": "Tab"}));
    h.settle(SETTLE);
    assert_eq!((caption(&h, 0), caption(&h, 1)), ("Dawn!".into(), "Dusk".into()));
}

/// The fields the Info panel marks as mixed: each text field, the copyright status and GPS
/// where a selected photo differs from the photo the panel shows, and none for one photo.
#[test]
fn info_mixed_fields_are_the_ones_that_differ() {
    let mut s = lightcraft_engine::Session::with_demo();
    let ids: Vec<u64> = s.visible_cloned().iter().take(3).map(|p| p.0).collect();
    let all = |key: &str, v: serde_json::Value| json!({"ids": ids, key: v});
    // (every field the panel compares starts the same on the three photos)
    let fields =
        ["title", "caption", "altText", "extendedDescription", "copyright", "usageTerms", "copyrightUrl", "creator", "location", "state", "country"];
    for key in fields {
        s.execute("photo.setMeta", &all(key, json!(""))).unwrap();
    }
    for (key, v) in [("title", json!("Same")), ("city", json!("Porto")), ("copyrightStatus", json!("copyrighted")), ("gps", json!([41.15, -8.61]))] {
        s.execute("photo.setMeta", &all(key, v)).unwrap();
    }
    let photos: Vec<lightcraft_catalog::PhotoId> = ids.iter().map(|&i| lightcraft_catalog::PhotoId(i)).collect();
    let shown = s.catalog.photo(photos[0]).unwrap().meta.clone();
    assert!(crate::panels::right::mixed_meta(&s.catalog, &photos, &shown).is_empty());
    assert!(crate::panels::right::mixed_meta(&s.catalog, &photos[..1], &shown).is_empty());
    s.execute("photo.setMeta", &json!({"ids": [ids[2]], "city": "Lisbon", "caption": "x", "gps": [38.72, -9.14]})).unwrap();
    s.execute("photo.setMeta", &json!({"ids": [ids[1]], "copyrightStatus": "publicDomain"})).unwrap();
    let mut mixed = crate::panels::right::mixed_meta(&s.catalog, &photos, &shown);
    mixed.sort_unstable();
    assert_eq!(mixed, ["caption", "city", "copyrightStatus", "gps"]);
}

/// Selected Photos with the active photo outside the selection: the fields show what the
/// selected photos share, not the active photo's values.
#[test]
fn info_selected_photos_ignore_an_active_photo_outside_the_selection() {
    let mut h = demo([1300.0, 1000.0]);
    let t = Duration::from_secs(10);
    let ask = |h: &mut Headless, method: &str, params: serde_json::Value| {
        let r = h.request(method, params.clone(), t);
        assert_eq!(r["ok"], true, "{method} {params}: {r}");
        h.step();
        h.step();
    };
    let exec = |h: &mut Headless, command: &str, params: serde_json::Value| {
        ask(h, "engine.execute", json!({"command": command, "params": params}));
    };
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    let title = |h: &Headless, i: usize| h.app.session.catalog.photo(lightcraft_catalog::PhotoId(ids[i])).unwrap().meta.title.clone();
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[0], ids[1]], "title": "Same"}));
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[2]], "title": "Other"}));
    h.request("ui.set", json!({"view": "detail", "right": "info"}), t);
    exec(&mut h, "library.select", json!({"ids": [ids[0], ids[1]], "active": ids[2]}));
    exec(&mut h, "view.infoSelectedPhotos", json!({"on": true}));
    h.settle(SETTLE);
    click_field_in_view(&mut h, "title", t);
    ask(&mut h, "ui.key", json!({"key": "End"}));
    ask(&mut h, "ui.text", json!({"text": "!"}));
    ask(&mut h, "ui.key", json!({"key": "Tab"}));
    h.settle(SETTLE);
    assert_eq!((title(&h, 0), title(&h, 1), title(&h, 2)), ("Same!".into(), "Same!".into(), "Other".into()));
}

/// An Info field saves to the photos selected when its edit started, also when the selection
/// changes while the field is being edited.
#[test]
fn info_field_saves_to_the_photos_selected_when_the_edit_started() {
    // (tall enough for the GPS field to show without scrolling)
    let mut h = demo([1300.0, 1800.0]);
    let t = Duration::from_secs(10);
    let ask = |h: &mut Headless, method: &str, params: serde_json::Value| {
        let r = h.request(method, params.clone(), t);
        assert_eq!(r["ok"], true, "{method} {params}: {r}");
        h.step();
        h.step();
    };
    let exec = |h: &mut Headless, command: &str, params: serde_json::Value| {
        ask(h, "engine.execute", json!({"command": command, "params": params}));
    };
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(4).map(|p| p.0).collect();
    let meta = |h: &Headless, i: usize| h.app.session.catalog.photo(lightcraft_catalog::PhotoId(ids[i])).unwrap().meta.clone();
    exec(&mut h, "photo.setMeta", json!({"ids": ids, "title": "Same", "gps": ""}));
    h.request("ui.set", json!({"view": "detail", "right": "info"}), t);
    exec(&mut h, "library.select", json!({"ids": [ids[0], ids[1]], "active": ids[0]}));
    h.settle(SETTLE);
    click_field_in_view(&mut h, "title", t);
    ask(&mut h, "ui.key", json!({"key": "End"}));
    ask(&mut h, "ui.text", json!({"text": "!"}));
    exec(&mut h, "library.select", json!({"ids": [ids[2]]}));
    ask(&mut h, "ui.key", json!({"key": "Tab"}));
    h.settle(SETTLE);
    assert_eq!((meta(&h, 0).title, meta(&h, 1).title, meta(&h, 2).title), ("Same!".into(), "Same!".into(), "Same".into()));
    // GPS too (the new selection is two photos as well, so the panel keeps its layout)
    exec(&mut h, "library.select", json!({"ids": [ids[0], ids[1]], "active": ids[0]}));
    h.settle(SETTLE);
    click_field_in_view(&mut h, "gps", t);
    ask(&mut h, "ui.text", json!({"text": "41.15, -8.61"}));
    exec(&mut h, "library.select", json!({"ids": [ids[2], ids[3]], "active": ids[2]}));
    ask(&mut h, "ui.key", json!({"key": "Tab"}));
    h.settle(SETTLE);
    let gps: Vec<bool> = (0..4).map(|i| meta(&h, i).gps.is_some()).collect();
    assert_eq!(gps, [true, true, false, false]);
    // Esc gives a GPS edit up
    exec(&mut h, "library.select", json!({"ids": [ids[0], ids[1]], "active": ids[0]}));
    h.settle(SETTLE);
    let before = meta(&h, 0).gps;
    click_field_in_view(&mut h, "gps", t);
    ask(&mut h, "ui.key", json!({"key": "End"}));
    ask(&mut h, "ui.text", json!({"text": "5"}));
    ask(&mut h, "ui.key", json!({"key": "Escape"}));
    ask(&mut h, "ui.key", json!({"key": "Tab"}));
    h.settle(SETTLE);
    assert_eq!((meta(&h, 0).gps, meta(&h, 1).gps), (before, before));
}

/// Local: a folder's photos show without joining the library; the breadcrumb, Include
/// subfolders and Add to My Photos work from the grid header.
#[test]
fn browse_a_local_folder() {
    let mut h = demo([1300.0, 900.0]);
    let t = Duration::from_secs(10);
    let dir = std::env::temp_dir().join(format!("lc-ui-browse-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("inner")).unwrap();
    let img = lightcraft_raster::Rgba8::from_fn(24, 16, |x, y| [(x * 9) as u8, (y * 12) as u8, 80, 255]);
    let o = lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() };
    for (i, p) in [dir.join("a.png"), dir.join("inner/b.png")].iter().enumerate() {
        let mut img = img.clone();
        img.data[0][0] = i as u8; // different bytes per file
        std::fs::write(p, lightcraft_engine::export::encode_image(&img, &o).unwrap()).unwrap();
    }
    let library_before = h.app.session.catalog.photos().filter(|p| !p.local).count();
    let r = h.request("engine.execute", json!({"command": "library.browse", "params": {"path": dir.to_string_lossy()}}), t);
    // the folder is read in the background: the view switches at once, the photos follow
    assert_eq!(r["result"]["scanning"], true, "{r}");
    assert_eq!(h.app.session.source, lightcraft_engine::LibrarySource::Folder);
    h.settle(SETTLE);
    assert!(h.app.scan.is_none() && h.app.import.is_none());
    assert_eq!(h.app.session.visible_cloned().len(), 1);
    assert!(h.settle(SETTLE), "a thumbnail that can't load must not keep the renderer busy");
    // this test session has no file hooks: the thumbnail fails once, is remembered, and isn't retried
    let id = h.app.session.visible_cloned()[0];
    assert!(h.app.renderer.failure(crate::render::Slot::Thumb(id)).is_some());
    let done = h.app.renderer.completed;
    for _ in 0..30 {
        h.step();
    }
    assert_eq!(h.app.renderer.completed, done, "no retry loop");
    let w = h.request("ui.widgets", json!({"filter": "crumb:"}), t);
    assert!(w["result"].as_array().is_some_and(|a| !a.is_empty()), "breadcrumb: {w}");
    assert_eq!(h.request("ui.clickWidget", json!({"id": "check:includeSubfolders"}), t)["ok"], true);
    h.settle(SETTLE);
    assert_eq!(h.app.session.visible_cloned().len(), 2);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:addToLibrary"}), t)["ok"], true);
    h.settle(SETTLE);
    assert_eq!(h.app.session.catalog.photos().filter(|p| !p.local).count(), library_before + 2);
    // Truncated ancestors remain clickable and still open the original, unabridged path.
    let inner = dir.join("inner");
    h.request("engine.execute", json!({"command": "library.browse", "params": {"path": inner.to_string_lossy()}}), t);
    h.settle(SETTLE);
    let parent_index = dir.to_string_lossy().split(['/', '\\']).filter(|p| !p.is_empty()).count() - 1;
    assert_eq!(h.request("ui.clickWidget", json!({"id": format!("crumb:{parent_index}")}), t)["ok"], true);
    h.settle(SETTLE);
    // the same folder, whatever the platform's separators (issue #538)
    assert_eq!(std::path::Path::new(&h.app.session.browse.as_ref().unwrap().path), dir.as_path());
    let _ = std::fs::remove_dir_all(&dir);
}

fn hide_rects(h: &mut Headless) -> Vec<(String, Vec<f64>)> {
    let w = h.request("ui.widgets", json!({"filter": "source:local:"}), Duration::from_secs(10));
    w["result"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (x["id"].as_str().unwrap().to_string(), x["rect"].as_array().unwrap().iter().filter_map(|v| v.as_f64()).collect()))
        .collect()
}

fn hide_ids(h: &mut Headless) -> Vec<String> {
    hide_rects(h).into_iter().map(|(id, _)| id).collect()
}

fn hide_menu(h: &mut Headless) -> Vec<String> {
    let w = h.request("ui.widgets", json!({"filter": "local:restoreHidden:"}), Duration::from_secs(10));
    w["result"].as_array().unwrap().iter().map(|x| x["id"].as_str().unwrap().to_string()).collect()
}

/// Hides `path` through the command and settles the frames.
fn hide_path(h: &mut Headless, path: &str) {
    let r = h.request("engine.execute", json!({"command": "local.hide", "params": {"path": path}}), Duration::from_secs(10));
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

/// Keeps and browses `path` the way Browse Folder… does; returns whether anything was hidden before.
fn hide_browse_and_hide(h: &mut Headless, path: &str, size: [f32; 2]) -> bool {
    let t = Duration::from_secs(10);
    // Browse Folder… browses the picked folder and keeps it in Local within one frame; a
    // request runs frames, so keep it first (no frame sees it browsed but not yet kept)
    let r = h.request("engine.execute", json!({"command": "local.addRoot", "params": {"path": path}}), t);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "library.browse", "params": {"path": path}}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let row = format!("source:local:{path}");
    assert!(h.step_until(t, |h| h.app.widgets.iter().any(|(w, _)| *w == row)), "the browsed folder is listed: {:?}", hide_ids(h));
    // the "Show hidden locations" row appears only while something is hidden
    let hidden_before = !h.app.ui.hidden_locations.is_empty();
    assert_eq!(hide_ids(h).iter().any(|i| i == "source:local:restoreHidden"), hidden_before);
    // hide it while it is still being browsed
    hide_path(h, path);
    // give any listing a reveal would wait for time to arrive
    for _ in 0..20 {
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    h.settle(SETTLE);
    let after = hide_rects(h);
    let after_ids: Vec<&str> = after.iter().map(|(id, _)| id.as_str()).collect();
    assert!(!after_ids.contains(&format!("source:local:{path}").as_str()), "{after_ids:?}");
    let restore = after.iter().find(|(id, _)| id == "source:local:restoreHidden").map(|(_, r)| r.clone());
    let restore = restore.unwrap_or_else(|| panic!("no restore row: {after_ids:?}"));
    assert!(restore[1] >= 0.0 && restore[1] + restore[3] <= f64::from(size[1]), "the restore row is in view: {restore:?} {after_ids:?}");
    assert!(h.app.session.browse.is_some(), "hiding does not stop browsing");
    hidden_before
}

/// A second hidden place: the row lists them, and each comes back on its own (issue #2114:
/// the row used to bring every hidden place back at once).
fn hide_second_place_restores_alone(h: &mut Headless, path: &str, path2: &str) {
    let t = Duration::from_secs(10);
    for (command, params) in [("local.addRoot", json!({"path": path2})), ("local.hide", json!({"path": path2}))] {
        let r = h.request("engine.execute", json!({"command": command, "params": params}), t);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.settle(SETTLE);
    assert!(hide_menu(h).is_empty(), "the list opens from the row");
    assert_eq!(h.request("ui.clickWidget", json!({"id": "source:local:restoreHidden"}), t)["ok"], true);
    h.settle(SETTLE);
    let items = hide_menu(h);
    assert!(items.contains(&format!("local:restoreHidden:{path}")) && items.contains(&"local:restoreHidden:all".to_string()), "{items:?}");
    assert_eq!(h.request("ui.clickWidget", json!({"id": format!("local:restoreHidden:{path}")}), t)["ok"], true);
    h.settle(SETTLE);
    assert!(!h.app.ui.hidden_locations.iter().any(|x| x == path), "{:?}", h.app.ui.hidden_locations);
    assert!(h.app.ui.hidden_locations.iter().any(|x| x == path2), "the other place stays hidden");
    assert!(hide_ids(h).iter().any(|i| i == "source:local:restoreHidden"), "still something to restore");
}

fn hide_restore_all_then_single(h: &mut Headless, path: &str, path2: &str, hidden_before: bool) {
    let t = Duration::from_secs(10);
    // two hidden again: Restore All brings every one back
    hide_path(h, path);
    assert!(h.app.ui.hidden_locations.len() >= 2, "{:?}", h.app.ui.hidden_locations);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "source:local:restoreHidden"}), t)["ok"], true);
    h.settle(SETTLE);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "local:restoreHidden:all"}), t)["ok"], true);
    h.settle(SETTLE);
    assert!(h.app.ui.hidden_locations.is_empty(), "{:?}", h.app.ui.hidden_locations);
    assert!(!hide_ids(h).iter().any(|i| i == "source:local:restoreHidden"), "nothing left to restore");
    // one hidden: the row brings it back itself, no list
    hide_path(h, path2);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "source:local:restoreHidden"}), t)["ok"], true);
    h.settle(SETTLE);
    assert!(hide_menu(h).is_empty(), "no list for a single hidden place");
    assert!(h.app.ui.hidden_locations.is_empty(), "{:?}", h.app.ui.hidden_locations);
    if !hidden_before {
        // (with Home hidden for this test, the folder is back inside Home's tree instead)
        assert!(hide_ids(h).contains(&format!("source:local:{path}")));
    }
}

#[test]
fn queued_browse_transitions_reveal_a_previously_collapsed_local_branch() {
    let root = std::env::temp_dir().join(format!("lc-queued-browse-{}", std::process::id()));
    let child = root.join("child");
    std::fs::create_dir_all(&child).unwrap();
    let mut h = Headless::new(
        LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, local_places: Some(Vec::new()), ..Default::default() }),
        [1400.0, 1400.0],
        1.0,
    );
    let t = Duration::from_secs(30);
    assert_eq!(h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true}), t)["ok"], true);
    h.app.run("local.addRoot", json!({"path": root})).unwrap();
    assert_eq!(h.request("engine.execute", json!({"command": "library.browse", "params": {"path": child}}), t)["ok"], true);
    assert!(h.settle(t));
    assert_eq!(h.request("engine.execute", json!({"command": "folder.collapseAll", "params": {"kind": "local", "path": root}}), t)["ok"], true);
    let row = format!("source:local:{}", child.display());
    h.step();
    assert!(!h.app.widgets.iter().any(|(id, _)| id == &row), "explicit collapse remains closed");
    let away = h.send("engine.execute", json!({"command": "library.source", "params": {"kind": "all"}})).unwrap();
    let back = h.send("engine.execute", json!({"command": "library.browse", "params": {"path": child}})).unwrap();
    h.step();
    assert_eq!(away.try_recv().unwrap()["ok"], true);
    assert_eq!(back.try_recv().unwrap()["ok"], true);
    assert!(h.step_until(t, |h| h.app.widgets.iter().any(|(id, _)| id == &row)), "the new visit reveals the ancestor");
    let _ = std::fs::remove_dir_all(root);
}

/// Local: Remove from Local hides a sidebar location (nothing on disk changes) and the
/// "Show hidden locations" row puts it back. The folder is browsed and kept the way Browse
/// Folder… does it, in the temporary folder — on Windows beneath Home, whose tree must not
/// open down to the hidden folder and push the restore row out of view.
#[test]
fn local_location_can_be_hidden_and_restored() {
    let size = [1300.0, 900.0];
    let mut h = demo(size);
    let t = Duration::from_secs(10);
    let dir = std::env::temp_dir().join(format!("lc-ui-hide-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.to_string_lossy().to_string();
    h.request("ui.set", json!({"leftPanel": true}), t);
    h.hide_home_above(&dir);
    let hidden_before = hide_browse_and_hide(&mut h, &path, size);
    assert!(dir.is_dir(), "the folder itself is untouched");
    let dir2 = std::env::temp_dir().join(format!("lc-ui-hide-{}-b", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir2);
    std::fs::create_dir_all(&dir2).unwrap();
    let path2 = dir2.to_string_lossy().to_string();
    hide_second_place_restores_alone(&mut h, &path, &path2);
    hide_restore_all_then_single(&mut h, &path, &path2, hidden_before);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

/// Local: a kept folder stays a root while its subfolders (and other locations) are
/// browsed — the subfolder is highlighted inside its tree, its siblings stay listed — and
/// the kept folders survive a save/load of the UI state (a restart).
#[test]
fn kept_local_root_stays_while_browsing_below_and_elsewhere() {
    let mut h = demo([1300.0, 1400.0]);
    let t = Duration::from_secs(10);
    let base = std::env::temp_dir().join(format!("lc-ui-roots-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    for d in ["Photos/2026/20260101", "Photos/2026/20260114", "Other"] {
        std::fs::create_dir_all(base.join(d)).unwrap();
    }
    let s = |p: std::path::PathBuf| p.to_string_lossy().to_string();
    // joined by component: the sidebar's ids spell paths with the platform's separator
    let year = base.join("Photos").join("2026");
    let (photos, day1, day2, other) = (s(base.join("Photos")), s(year.join("20260101")), s(year.join("20260114")), s(base.join("Other")));
    h.hide_home_above(&base);
    let exec = |h: &mut Headless, c: &str, p: Value| h.request("engine.execute", json!({"command": c, "params": p}), t);
    let rects = |h: &mut Headless| -> std::collections::HashMap<String, f64> {
        let w = h.request("ui.widgets", json!({"filter": "lc-ui-roots-"}), t);
        w["result"].as_array().unwrap().iter().map(|x| (x["id"].as_str().unwrap().to_string(), x["rect"][0].as_f64().unwrap_or(0.0))).collect()
    };
    h.request("ui.set", json!({"leftPanel": true}), t);
    // Home may also own this temporary directory. Keep the fixture tree
    // independent of the user's real folders and their async listings.
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        assert_eq!(exec(&mut h, "local.hide", json!({"path": home}))["ok"], true);
    }
    assert_eq!(exec(&mut h, "local.addRoot", json!({"path": photos}))["ok"], true);
    assert_eq!(exec(&mut h, "local.addRoot", json!({"path": format!("{photos}/")}))["result"]["roots"].as_array().map(Vec::len), Some(1));
    exec(&mut h, "library.browse", json!({"path": day1}));
    h.settle(SETTLE);
    h.step();
    let row = format!("source:local:{day2}");
    assert!(h.step_until(t, |h| h.app.widgets.iter().any(|(w, _)| *w == row)), "the sibling listing did not arrive");
    let r = rects(&mut h);
    assert!(r.contains_key(&format!("source:local:{photos}")), "the kept root stays: {r:?}");
    assert!(r.contains_key(&format!("source:local:{day2}")), "the sibling stays reachable: {r:?}");
    let (root_x, child_x) = (r[&format!("folderToggle:{photos}")], r[&format!("folderToggle:{day1}")]);
    assert!(child_x > root_x, "the browsed folder is inside the root's tree, not a root of its own ({child_x} vs {root_x})");
    assert_eq!(h.request("ui.clickWidget", json!({"id": format!("source:local:{day2}")}), t)["ok"], true);
    h.settle(SETTLE);
    assert_eq!(h.app.session.browse.as_ref().map(|b| b.path.clone()), Some(day2.clone()), "the sibling is browsed");
    // another location: the kept root stays listed
    assert_eq!(exec(&mut h, "library.browse", json!({"path": other}))["ok"], true);
    h.settle(SETTLE);
    h.step();
    let row = format!("source:local:{other}");
    assert!(h.step_until(t, |h| h.app.widgets.iter().any(|(w, _)| *w == row)), "the other location did not arrive");
    let r = rects(&mut h);
    assert!(r.contains_key(&format!("source:local:{photos}")) && r.contains_key(&format!("source:local:{other}")), "{r:?}");
    // restart: the kept roots come back with the saved UI state
    let saved = serde_json::to_string(&h.app.ui).unwrap();
    let back: crate::state::UiState = serde_json::from_str(&saved).unwrap();
    assert_eq!(back.local_roots, vec![photos.clone()]);
    let _ = std::fs::remove_dir_all(&base);
    h.settle(SETTLE);
}

/// Versions panel: resting on a version previews it in the loupe without changing the photo;
/// a click restores it.
#[test]
fn versions_preview_on_hover_and_restore_on_click() {
    let mut h = demo([1300.0, 900.0]);
    let t = Duration::from_secs(10);
    let exec = |h: &mut Headless, c: &str, p: Value| h.request("engine.execute", json!({"command": c, "params": p}), t);
    h.request("ui.set", json!({"view": "detail", "right": "versions"}), t);
    exec(&mut h, "develop.set", json!({"values": {"light.exposure": 1.0}}));
    exec(&mut h, "version.create", json!({"name": "Bright"}));
    exec(&mut h, "develop.set", json!({"values": {"light.exposure": -1.0}}));
    h.settle(SETTLE);
    let exposure = |h: &Headless| h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().light.exposure;
    assert_eq!(h.request("ui.hoverWidget", json!({"id": "version:0"}), t)["ok"], true);
    h.step();
    assert_eq!(h.app.hover_preview.as_ref().map(|p| p.settings.light.exposure), Some(1.0));
    assert_eq!(exposure(&h), -1.0, "hovering changes nothing");
    assert_eq!(h.request("ui.clickWidget", json!({"id": "version:0"}), t)["ok"], true);
    h.settle(Duration::from_secs(5));
    assert_eq!(exposure(&h), 1.0);
}

/// ↑ / ↓ over a slider nudge it (one undo step each); ⇧Z picks and moves to the next photo.
#[test]
fn slider_nudge_and_pick_advance() {
    let mut h = demo([1300.0, 900.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "edit"}), t);
    h.settle(SETTLE);
    let exposure = |h: &Headless| h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().light.exposure;
    assert_eq!(h.request("ui.hoverWidget", json!({"id": "slider:light.exposure"}), t)["ok"], true);
    h.request("ui.key", json!({"key": "Up"}), t);
    h.request("ui.key", json!({"key": "Up", "shift": true}), t);
    assert!((exposure(&h) - 0.30).abs() < 1e-9, "{}", exposure(&h));
    h.request("ui.key", json!({"key": "Down"}), t);
    assert!((exposure(&h) - 0.25).abs() < 1e-9, "{}", exposure(&h));
    let first = h.app.session.active().unwrap();
    h.request("ui.key", json!({"key": "Z", "shift": true}), t);
    assert_eq!(h.app.session.catalog.photo(first).unwrap().flag, lightcraft_catalog::Flag::Pick);
    assert_ne!(h.app.session.active(), Some(first), "advanced");
}

/// Click a slider's value and type one (issue #322): Return sets it as one undo step, Esc
/// keeps the old value, and the keys typed don't reach the shortcuts (1 = one star).
#[test]
fn slider_values_can_be_typed() {
    let mut h = demo([1300.0, 900.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "edit"}), t);
    h.settle(SETTLE);
    let active = h.app.session.active().unwrap();
    let exposure = |h: &Headless| h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().light.exposure;
    let rating = |h: &Headless| h.app.session.catalog.photo(active).unwrap().rating;
    let (undo0, rating0) = (h.app.session.undo.len(), rating(&h));
    assert_eq!(h.request("ui.clickWidget", json!({"id": "sliderValue:light.exposure"}), t)["ok"], true);
    h.request("ui.text", json!({"text": "1,5"}), t);
    for key in ["right", "left"] {
        h.request("ui.key", json!({"key": key}), t);
        assert_eq!(h.app.session.active(), Some(active), "the numeric field owns {key}");
    }
    h.request("ui.key", json!({"key": "Enter"}), t);
    assert!((exposure(&h) - 1.5).abs() < 1e-9, "{}", exposure(&h));
    assert_eq!(h.app.session.undo.len(), undo0 + 1, "one undo step");
    assert_eq!(rating(&h), rating0, "typing 1 set no rating");
    // Esc keeps the value
    assert_eq!(h.request("ui.clickWidget", json!({"id": "sliderValue:light.exposure"}), t)["ok"], true);
    h.request("ui.text", json!({"text": "-2"}), t);
    h.request("ui.key", json!({"key": "Escape"}), t);
    assert!((exposure(&h) - 1.5).abs() < 1e-9, "{}", exposure(&h));
    // something that isn't a number changes nothing
    assert_eq!(h.request("ui.clickWidget", json!({"id": "sliderValue:light.exposure"}), t)["ok"], true);
    h.request("ui.text", json!({"text": "bright"}), t);
    h.request("ui.key", json!({"key": "Enter"}), t);
    assert!((exposure(&h) - 1.5).abs() < 1e-9, "{}", exposure(&h));
    assert_eq!(h.app.session.undo.len(), undo0 + 1);
}

#[test]
fn arrow_keys_over_a_slider_value_separate_photo_navigation_and_edits() {
    let mut h = demo([1300.0, 900.0]);
    let t = Duration::from_secs(10);
    let ids = h.app.session.visible_cloned();
    h.app.run("library.select", json!({"ids": [ids[0].0]})).unwrap();
    h.request("ui.set", json!({"view": "detail", "right": "edit"}), t);
    h.settle(SETTLE);

    // A previous click left the slider focused. Moving over its number doesn't start text entry.
    assert_eq!(h.request("ui.clickWidget", json!({"id": "slider:light.exposure"}), t)["ok"], true);
    assert_eq!(h.request("ui.hoverWidget", json!({"id": "sliderValue:light.exposure"}), t)["ok"], true);
    assert!(crate::widgets::slider_has_focus(&h.view.ctx));
    let first_exposure = h.app.session.develop_of(ids[0]).unwrap().light.exposure;
    h.request("ui.key", json!({"key": "right"}), t);
    assert_eq!(h.app.session.active(), Some(ids[1]));
    assert_eq!(h.app.session.develop_of(ids[0]).unwrap().light.exposure, first_exposure, "the focused slider did not move");

    assert_eq!(h.request("ui.clickWidget", json!({"id": "slider:light.exposure"}), t)["ok"], true);
    assert_eq!(h.request("ui.hoverWidget", json!({"id": "sliderValue:light.contrast"}), t)["ok"], true);
    assert!(crate::widgets::slider_has_focus(&h.view.ctx));
    let light = |h: &Headless| h.app.session.develop_of(ids[1]).unwrap().light;
    let before = light(&h);
    let contrast_spec = lightcraft_develop::controls::find("light.contrast").unwrap();
    let undo0 = h.app.session.undo.len();
    h.request("ui.key", json!({"key": "up"}), t);
    assert_eq!(h.app.session.active(), Some(ids[1]));
    assert_eq!(light(&h).exposure, before.exposure);
    assert_eq!(light(&h).contrast, crate::widgets::nudged(contrast_spec, before.contrast, 1.0));
    assert_eq!(h.app.session.undo.len(), undo0 + 1, "one undo step per press");
    h.request("ui.key", json!({"key": "down"}), t);
    assert!((light(&h).contrast - before.contrast).abs() < 1e-9);
    assert_eq!(h.app.session.undo.len(), undo0 + 2, "one undo step per press");

    let contrast = |h: &Headless| h.app.session.develop_of(ids[1]).unwrap().light.contrast;
    let before = contrast(&h);
    let contrast_spec = lightcraft_develop::controls::find("light.contrast").unwrap();
    for (key, repeat) in [(egui::Key::ArrowUp, true), (egui::Key::ArrowLeft, false)] {
        h.events.push(egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat, modifiers: egui::Modifiers::NONE });
    }
    h.step();
    assert_eq!(h.app.session.active(), Some(ids[0]));
    assert_eq!(contrast(&h), crate::widgets::nudged(contrast_spec, before, 1.0), "the vertical nudge still reaches the slider");
}

/// The mask panel uses its own slider rows. Switching photos must leave the local edit on the source.
#[test]
fn a_focused_mask_slider_allows_photo_navigation() {
    let mut h = demo([1300.0, 1200.0]);
    let t = Duration::from_secs(10);
    let ids = h.app.session.visible_cloned();
    h.app.run("library.select", json!({"ids": [ids[0].0]})).unwrap();
    h.request("ui.set", json!({"view": "detail", "right": "masking"}), t);
    h.app.run("mask.add", json!({"kind": "linear"})).unwrap();
    h.settle(SETTLE);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "slider:exposure"}), t)["ok"], true);
    assert!(crate::widgets::slider_has_focus(&h.view.ctx));
    let exposure = |h: &Headless| h.app.session.develop_of(ids[0]).unwrap().masks[0].adjust.exposure;
    let before = exposure(&h);
    h.request("ui.key", json!({"key": "up"}), t);
    let adjusted = exposure(&h);
    assert!(adjusted > before);
    h.request("ui.key", json!({"key": "right"}), t);
    assert_eq!(h.app.session.active(), Some(ids[1]));
    assert_eq!(exposure(&h), adjusted);
}

/// Shift+Up over a value is five nudges and one undo step; the focused slider does not also move.
#[test]
fn shift_up_over_a_slider_value_is_five_nudges_in_one_undo_step() {
    let mut h = demo([1300.0, 900.0]);
    let t = Duration::from_secs(10);
    let photo = h.app.session.visible_cloned()[0];
    h.app.run("library.select", json!({"ids": [photo.0]})).unwrap();
    h.request("ui.set", json!({"view": "detail", "right": "edit"}), t);
    h.settle(SETTLE);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "slider:light.exposure"}), t)["ok"], true);
    assert_eq!(h.request("ui.hoverWidget", json!({"id": "sliderValue:light.contrast"}), t)["ok"], true);
    let contrast_spec = lightcraft_develop::controls::find("light.contrast").unwrap();
    let light = |h: &Headless| h.app.session.develop_of(photo).unwrap().light;
    let before = light(&h);
    let undo0 = h.app.session.undo.len();
    h.events.push(egui::Event::Key {
        key: egui::Key::ArrowUp,
        physical_key: Some(egui::Key::ArrowUp),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::SHIFT,
    });
    h.step();
    assert_eq!(light(&h).contrast, crate::widgets::nudged(contrast_spec, before.contrast, 5.0));
    assert_eq!(light(&h).exposure, before.exposure);
    assert_eq!(h.app.session.undo.len(), undo0 + 1);
}

#[test]
fn focusing_the_previous_slider_from_the_photo_reveals_the_last_open_control() {
    let mut h = demo([1280.0, 620.0]);
    let t = Duration::from_secs(10);
    let photo = h.app.session.visible_cloned()[0];
    h.app.run("library.select", json!({"ids":[photo]})).unwrap();
    assert_eq!(h.request("ui.set", json!({"view":"detail","right":"edit"}), t)["ok"], true);
    h.settle(SETTLE);
    let response = h.app.run("develop.focusPreviousControl", json!({})).unwrap();
    let name = format!("slider:{}", response["control"].as_str().unwrap());
    let hit = |h: &Headless| h.app.widget_hits.iter().find(|(id, _)| id == &name).unwrap().1;
    let before = hit(&h);
    assert!(!before.interact_rect.is_positive(), "{name} starts below the visible panel");
    h.settle(SETTLE);
    let now = hit(&h);
    assert!(now.interact_rect.is_positive(), "{name} should scroll into view");
    let focused = craft::ui::runtime::focus::focused_rec(&h.view.ctx).expect("a real focus stop");
    assert_eq!(focused.stop.id, now.id);
    assert_eq!(h.app.session.active(), Some(photo));
}

#[test]
fn focused_slider_keys_follow_real_focus_instead_of_the_hovered_value() {
    use egui::{Key, Modifiers};
    let press = |h: &mut Headless, key, modifiers| {
        h.events.push(egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers });
        h.step();
        h.events.push(egui::Event::Key { key, physical_key: Some(key), pressed: false, repeat: false, modifiers });
        h.step();
    };
    let focused = |h: &Headless, name: &str| {
        let rec = craft::ui::runtime::focus::focused_rec(&h.view.ctx).expect("focused control");
        assert!(!rec.stop.text);
        assert!(h.app.widget_hits.iter().any(|(id, hit)| id == name && hit.id == rec.stop.id), "{name}");
    };
    let mut h = demo([1300.0, 900.0]);
    let t = Duration::from_secs(10);
    let photo = h.app.session.visible_cloned()[0];
    h.app.run("library.select", json!({"ids": [photo.0]})).unwrap();
    h.request("ui.set", json!({"view": "detail", "right": "edit"}), t);
    h.settle(SETTLE);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "slider:light.exposure"}), t)["ok"], true);
    assert_eq!(h.request("ui.hoverWidget", json!({"id": "sliderValue:light.exposure"}), t)["ok"], true);
    let light = |h: &Headless| h.app.session.develop_of(photo).unwrap().light;
    let before = light(&h);
    let undo = h.app.session.undo.len();
    press(&mut h, Key::Period, Modifiers::NONE);
    focused(&h, "slider:light.contrast");
    press(&mut h, Key::Plus, Modifiers::NONE);
    let small = light(&h).contrast - before.contrast;
    assert!(small > 0.0);
    press(&mut h, Key::Minus, Modifiers::SHIFT);
    assert!(light(&h).contrast < before.contrast);
    assert_eq!(light(&h).exposure, before.exposure);
    assert_eq!(h.app.session.undo.len(), undo + 2);
    h.app.run("edit.undo", json!({})).unwrap();
    assert_eq!(light(&h).contrast, before.contrast + small);
    press(&mut h, Key::Comma, Modifiers::NONE);
    focused(&h, "slider:light.exposure");
    assert!(h.app.run("develop.nudgeFocused", json!({"delta": 0.5})).is_err());
    let r = h.request("engine.execute", json!({"command": "develop.nudgeFocused", "params": {"delta": -2}}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(light(&h).exposure < before.exposure);
    crate::shortcuts::assign(&mut h.app.ui.settings.keymap, "develop.focusNextControl", Some("Shift+K")).unwrap();
    press(&mut h, Key::Period, Modifiers::NONE);
    focused(&h, "slider:light.exposure");
    press(&mut h, Key::K, Modifiers::SHIFT);
    focused(&h, "slider:light.contrast");
}

/// A click leaves the track focused. Only vertical arrows should edit it, even away from the row.
#[test]
fn a_focused_slider_keeps_up_down_and_leaves_left_right_to_the_photos() {
    let mut h = demo([1300.0, 900.0]);
    let t = Duration::from_secs(10);
    let ids = h.app.session.visible_cloned();
    h.app.run("library.select", json!({"ids": [ids[0].0]})).unwrap();
    h.request("ui.set", json!({"view": "detail", "right": "edit"}), t);
    h.settle(SETTLE);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "slider:light.exposure"}), t)["ok"], true);
    assert!(crate::widgets::slider_has_focus(&h.view.ctx));
    let exposure = |h: &Headless| h.app.session.develop_of(ids[0]).unwrap().light.exposure;
    let before = exposure(&h);
    h.request("ui.key", json!({"key": "up"}), t);
    assert_eq!(h.app.session.active(), Some(ids[0]));
    assert!(exposure(&h) > before);
    h.request("ui.key", json!({"key": "down"}), t);
    assert!((exposure(&h) - before).abs() < 1e-9);

    h.request("ui.move", json!({"x": 500.0, "y": 400.0}), t);
    assert!(crate::widgets::slider_has_focus(&h.view.ctx));
    let edits = h.app.session.undo.len();
    h.request("ui.key", json!({"key": "right"}), t);
    assert_eq!(h.app.session.active(), Some(ids[1]));
    assert!((exposure(&h) - before).abs() < 1e-9);
    h.request("ui.key", json!({"key": "left"}), t);
    assert_eq!(h.app.session.active(), Some(ids[0]));
    assert_eq!(h.app.session.undo.len(), edits, "navigation must not edit either photo");

    // Quick successive presses can arrive together. The edit belongs to the photo still on screen.
    h.settle(SETTLE);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "slider:light.exposure"}), t)["ok"], true);
    assert!(crate::widgets::slider_has_focus(&h.view.ctx));
    let before = exposure(&h);
    let next = h.app.session.develop_of(ids[1]).unwrap().light.exposure;
    for key in [egui::Key::ArrowUp, egui::Key::ArrowRight] {
        h.events.push(egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
    }
    h.step();
    assert_eq!(h.app.session.active(), Some(ids[1]));
    assert!(exposure(&h) > before);
    assert_eq!(h.app.session.develop_of(ids[1]).unwrap().light.exposure, next);
}

/// Unbinding Previous Photo leaves Left to the track. A simultaneous Right must wait for that edit.
#[test]
fn an_unbound_slider_arrow_edits_the_source_before_the_bound_arrow_navigates() {
    check_unbound_slider_arrow("edit", "light.exposure");
}

#[test]
fn an_unbound_slider_arrow_does_not_change_the_next_photos_geometry() {
    check_unbound_slider_arrow("crop", "geometry.vertical");
}

fn check_unbound_slider_arrow(panel: &str, control: &str) {
    let mut h = demo([1300.0, 1200.0]);
    let t = Duration::from_secs(10);
    let ids = h.app.session.visible_cloned();
    let (source, next) = (ids[1], ids[2]);
    h.app.run("library.select", json!({"ids": [source.0]})).unwrap();
    h.request("ui.set", json!({"view": "detail", "right": panel}), t);
    if panel == "crop" {
        h.app.ui.crop_manual_open = true;
    }
    h.settle(SETTLE);
    crate::shortcuts::assign(&mut h.app.ui.settings.keymap, "library.previous", None).unwrap();
    assert_eq!(h.request("ui.clickWidget", json!({"id": format!("slider:{control}")}), t)["ok"], true);
    assert!(crate::widgets::slider_has_focus(&h.view.ctx));
    let value = |h: &Headless, id| lightcraft_develop::controls::get(&h.app.session.develop_of(id).unwrap(), control).unwrap();
    let initial = value(&h, source);
    h.request("ui.key", json!({"key": "left"}), t);
    assert_eq!(h.app.session.active(), Some(source));
    assert!(value(&h, source) < initial, "unbound Left alone adjusts the slider");
    let (before, untouched) = (value(&h, source), value(&h, next));
    for key in [egui::Key::ArrowLeft, egui::Key::ArrowRight] {
        h.events.push(egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
    }
    h.step();
    h.settle(SETTLE);
    assert_eq!(value(&h, next), untouched, "Left must not edit the destination");
    assert_eq!(h.app.session.active(), Some(next), "Right must still navigate");
    assert!(value(&h, source) < before, "Left must reach the focused slider");
}

/// The hover targets of the frame that navigated still belong to the old photo; an Up in the very next frame (no repaint
/// between) must nudge the new photo's value, not be lost on the old photo's row.
#[test]
fn up_over_a_slider_value_right_after_navigating_nudges_the_new_photo() {
    let mut h = demo([1300.0, 900.0]);
    let t = Duration::from_secs(10);
    let ids = h.app.session.visible_cloned();
    h.app.run("library.select", json!({"ids": [ids[0].0]})).unwrap();
    h.request("ui.set", json!({"view": "detail", "right": "edit"}), t);
    h.settle(SETTLE);
    assert_eq!(h.request("ui.hoverWidget", json!({"id": "sliderValue:light.exposure"}), t)["ok"], true);
    let key = |key| egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
    h.events.push(key(egui::Key::ArrowUp));
    h.events.push(key(egui::Key::ArrowRight));
    h.step();
    assert_eq!(h.app.session.active(), Some(ids[1]));
    let exposure = |h: &Headless| h.app.session.develop_of(ids[1]).unwrap().light.exposure;
    let before = exposure(&h);
    h.events.push(key(egui::Key::ArrowUp));
    h.step();
    assert_eq!(h.app.session.active(), Some(ids[1]));
    assert!(exposure(&h) > before, "the press right after the navigation reaches the new photo");
}

#[test]
fn an_hdr_slider_value_is_nudged_before_navigation_to_an_sdr_photo() {
    let mut h = demo([1300.0, 1200.0]);
    let t = Duration::from_secs(10);
    let ids = h.app.session.visible_cloned();
    h.app.run("library.select", json!({"ids": [ids[1].0]})).unwrap();
    h.app.run("develop.hdr", json!({"enabled": true})).unwrap();
    h.request("ui.set", json!({"view": "detail", "right": "edit", "openSections": ["light"]}), t);
    if !h.app.ui.flyout_open("sdrRendition") {
        h.app.ui.toggle_flyout("sdrRendition");
    }
    h.settle(SETTLE);

    assert_eq!(h.request("ui.hoverWidget", json!({"id": "sliderValue:hdr.sdrBrightness"}), t)["ok"], true);
    let brightness = |h: &Headless| h.app.session.develop_of(ids[1]).unwrap().hdr.sdr_brightness;
    let before = brightness(&h);
    for (key, repeat) in [(egui::Key::ArrowUp, true), (egui::Key::ArrowLeft, false)] {
        h.events.push(egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat, modifiers: egui::Modifiers::NONE });
    }
    h.step();
    assert_eq!(h.app.session.active(), Some(ids[0]));
    assert!(brightness(&h) > before, "the HDR photo receives its brightness change before leaving it");
    assert!(!h.app.session.develop_of(ids[0]).unwrap().hdr.enabled);
}

#[test]
fn a_disabled_slider_value_does_not_capture_the_focused_sliders_arrow_key() {
    let mut h = demo([1300.0, 1200.0]);
    let t = Duration::from_secs(10);
    let photo = h.app.session.visible_cloned()[0];
    h.app.run("library.select", json!({"ids": [photo.0]})).unwrap();
    h.request("ui.set", json!({"view": "detail", "right": "edit", "openSections": ["light", "lensBlur"]}), t);
    h.settle(SETTLE);

    assert_eq!(h.request("ui.clickWidget", json!({"id": "slider:light.exposure"}), t)["ok"], true);
    assert_eq!(h.request("ui.hoverWidget", json!({"id": "sliderValue:lensBlur.amount"}), t)["ok"], true);
    assert!(crate::widgets::slider_has_focus(&h.view.ctx));
    let exposure = |h: &Headless| h.app.session.develop_of(photo).unwrap().light.exposure;
    let before = exposure(&h);
    let blur = |h: &Headless| h.app.session.develop_of(photo).unwrap().lens_blur.amount;
    let blur_before = blur(&h);
    h.request("ui.key", json!({"key": "up"}), t);
    assert!(exposure(&h) > before, "a disabled readout leaves the focused slider in control");
    assert_eq!(blur(&h), blur_before, "a disabled readout nudges nothing");
}

/// Reset takes precedence over the value being typed when its button is clicked.
#[test]
fn reset_button_wins_over_an_active_numeric_draft() {
    let mut h = demo([960.0, 600.0]);
    let t = Duration::from_secs(10);
    let ask = |h: &mut Headless, method: &str, params: serde_json::Value| {
        let r = h.request(method, params, t);
        assert_eq!(r["ok"], true, "{method}: {r}");
        r["result"].clone()
    };
    ask(&mut h, "engine.execute", json!({"command": "app.gpu", "params": {"enabled": false}}));
    ask(&mut h, "ui.set", json!({"settings": {"gpu": false, "previewEdge": 1280}, "presets": false}));
    ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [1], "active": 1}}));
    ask(
        &mut h,
        "ui.set",
        json!({"view": "detail", "right": "edit", "leftPanel": false, "rightWidth": 330, "openSections": ["light"], "histogram": false}),
    );
    let active = h.app.session.active().unwrap();
    for (text, terminal) in [("0.75", "Enter"), ("-1,5", "Escape")] {
        ask(&mut h, "ui.clickWidget", json!({"id": "sliderValue:light.exposure"}));
        ask(&mut h, "ui.text", json!({"text": text}));
        ask(&mut h, "ui.key", json!({"key": terminal}));
        let value = ask(&mut h, "engine.execute", json!({"command": "develop.get", "params": {}}));
        assert_eq!(value["light"]["exposure"].as_f64(), Some(0.75), "{terminal}: {value}");
    }
    ask(&mut h, "ui.clickWidget", json!({"id": "sliderValue:light.exposure"}));
    ask(&mut h, "ui.text", json!({"text": "2.0"}));
    // the framework value field's text part holds the focus while the draft is typed
    assert!(craft::ui::runtime::focus::focused_rec(&h.view.ctx).is_some_and(|rec| rec.stop.text), "the value field has the focus");
    assert!(h.app.widgets.iter().any(|(id, _)| id == "sliderField:light.exposure"));
    assert!(h.painted_text().iter().any(|text| text == "2.0"), "the replacement draft must be visible before Reset");
    assert_eq!(h.app.session.develop_of(active).unwrap().light.exposure, 0.75, "the draft is not committed yet");
    ask(&mut h, "ui.clickWidget", json!({"id": "button:reset"}));
    let reset = ask(&mut h, "engine.execute", json!({"command": "develop.get", "params": {}}));
    assert_eq!(
        reset["light"]["exposure"].as_f64(),
        Some(0.0),
        "Reset must win over the active numeric draft: {reset}; history={:?}; last_inverse={:?}; focus={:?}",
        h.app.session.undo.iter().map(|entry| entry.label.as_str()).collect::<Vec<_>>(),
        h.app.session.undo.last().map(|entry| &entry.op),
        h.view.ctx.memory(|m| m.focused()),
    );
}

/// A slider's typed value is a shared text field: right-click ▸ Paste replaces the value
/// (selected when the field opens) and Return applies it; the menu doesn't close the field.
#[test]
fn a_slider_value_pastes_from_its_menu() {
    let mut h = demo([1300.0, 900.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "edit"}), t);
    h.settle(SETTLE);
    h.view.clipboard = "0.75".into();
    for (id, button) in
        [("sliderValue:light.exposure", "left"), ("sliderField:light.exposure", "right"), ("sliderField:light.exposure:paste", "left")]
    {
        let r = h.request("ui.clickWidget", json!({"id": id, "button": button}), t);
        assert_eq!(r["ok"], true, "{id}: {r}");
        h.settle(SETTLE);
    }
    h.request("ui.key", json!({"key": "Enter"}), t);
    h.settle(SETTLE);
    let exposure = h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().light.exposure;
    assert!((exposure - 0.75).abs() < 1e-9, "{exposure}");
}

/// The eye on a section header switches the section off and on again, one undo step each
/// (issue #316).
#[test]
fn section_eye_switches_a_section_off() {
    let mut h = demo([1300.0, 900.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "edit"}), t);
    h.settle(SETTLE);
    let light_on = |h: &Headless| h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().section_enabled("light");
    for expected in [false, true] {
        // the eye shows while the pointer is on the header
        assert_eq!(h.request("ui.hoverWidget", json!({"id": "section:light"}), t)["ok"], true);
        assert_eq!(h.request("ui.clickWidget", json!({"id": "sectionEye:light"}), t)["ok"], true);
        assert_eq!(light_on(&h), expected);
    }
    assert!(h.app.ui.section_open("light"), "the click didn't fold the section");
}

/// The Masking panel has a Grain slider (0..100, from 0) that sets the selected mask's local grain.
#[test]
fn masking_panel_has_a_grain_slider() {
    let mut h = demo([1300.0, 2200.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "masking"}), t);
    h.request("engine.execute", json!({"command": "mask.add", "params": {"kind": "radial"}}), t);
    h.settle(SETTLE);
    let grain = |h: &Headless| h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().masks[0].adjust.grain;
    // the slider sits in the Effects group, folded at first
    h.app.ui.toggle_mask_group("maskEffectsGroup");
    h.settle(SETTLE);
    assert_eq!(grain(&h), 0.0);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "slider:grain", "fx": 0.6}), t)["ok"], true);
    assert!(grain(&h) > 40.0 && grain(&h) < 80.0, "{}", grain(&h));
    assert_eq!(h.request("ui.clickWidget", json!({"id": "slider:grain", "fx": 0.0}), t)["ok"], true);
    assert_eq!(grain(&h), 0.0, "the slider stops at 0");
}

/// Grain Size and Roughness work when only a mask adds grain (Amount 0), and stay off when nothing does.
#[test]
fn grain_size_is_enabled_by_local_grain() {
    let mut h = demo([1300.0, 2600.0]);
    let t = Duration::from_secs(10);
    h.app.ui.open_sections = vec!["effects".to_string()];
    h.request("ui.set", json!({"view": "detail", "right": "edit"}), t);
    h.settle(SETTLE);
    let size = |h: &Headless| h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().grain.size;
    let nudge = |h: &mut Headless| {
        assert_eq!(h.request("ui.hoverWidget", json!({"id": "sliderValue:grain.size"}), t)["ok"], true);
        h.request("ui.key", json!({"key": "Up"}), t);
        h.settle(SETTLE);
    };
    let before = size(&h);
    nudge(&mut h);
    assert_eq!(size(&h), before, "off without any grain");
    h.request("engine.execute", json!({"command": "mask.add", "params": {"kind": "radial"}}), t);
    h.request("engine.execute", json!({"command": "mask.adjust", "params": {"values": {"grain": 50}}}), t);
    h.request("ui.set", json!({"right": "edit"}), t);
    h.settle(SETTLE);
    nudge(&mut h);
    assert_ne!(size(&h), before, "on with a mask's grain");
}

/// Return commits a tool panel back to Edit; elsewhere it does nothing.
#[test]
fn return_commits_the_crop_tool() {
    let mut h = demo([1200.0, 800.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail"}), t);
    h.request("engine.execute", json!({"command": "panel.crop"}), t);
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Crop);
    h.request("ui.key", json!({"key": "Enter"}), t);
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Edit);
    h.request("ui.key", json!({"key": "Enter"}), t);
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Edit, "no-op outside tools");
}

/// ⌘Q (File → Quit LightCraft) closes the window.
#[test]
fn cmd_q_quits() {
    let mut h = demo([900.0, 600.0]);
    assert!(!h.quit_requested());
    h.request("ui.key", json!({"key": "Q", "cmd": true}), Duration::from_secs(10));
    h.step();
    h.step();
    assert!(h.quit_requested());
}

/// File → Import from Folder… on a folder that was browsed in Local offers its photos, adding
/// them in place (they aren't "In library" yet), and confirming brings them into the library.
#[test]
fn import_from_folder_offers_the_photos_browsed_in_local() {
    let mut h = demo([1300.0, 900.0]);
    let t = Duration::from_secs(10);
    let dir = std::env::temp_dir().join(format!("lc-ui-browsed-import-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let img = lightcraft_raster::Rgba8::from_fn(24, 16, |x, y| [(x * 9) as u8, (y * 12) as u8, 80, 255]);
    let o = lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() };
    for (i, name) in ["a.png", "b.png"].iter().enumerate() {
        let mut img = img.clone();
        img.data[0][0] = i as u8; // different bytes per file
        std::fs::write(dir.join(name), lightcraft_engine::export::encode_image(&img, &o).unwrap()).unwrap();
    }
    let library_before = h.app.session.catalog.photos().filter(|p| !p.local).count();
    let r = h.request("engine.execute", json!({"command": "library.browse", "params": {"path": dir.to_string_lossy()}}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.session.catalog.photos().filter(|p| p.local).count(), 2, "both browsed");
    let r = h.request("engine.execute", json!({"command": "file.addFolder", "params": {"path": dir.to_string_lossy()}}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let Some(crate::state::Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("no import review: {:?}", h.app.ui.dialog) };
    assert_eq!(opts.candidates.len(), 2);
    assert!(opts.candidates.iter().all(|c| c.duplicate.is_none()), "browsed is not \"In library\": {:?}", opts.candidates);
    assert_eq!(opts.selected_paths().len(), 2, "both offered, checked");
    assert_eq!(h.request("ui.dialog.confirm", json!({}), t)["ok"], true);
    h.settle(SETTLE);
    assert_eq!(h.app.session.catalog.photos().filter(|p| !p.local).count(), library_before + 2, "both joined the library");
    assert_eq!(h.app.session.catalog.photos().filter(|p| p.local).count(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// File → Import from Folder… opens the import review for a folder (searched recursively).
#[test]
fn add_folder_opens_the_import_review() {
    let mut h = demo([1200.0, 900.0]);
    let t = Duration::from_secs(10);
    let dir = std::env::temp_dir().join(format!("lc-addfolder-{}", std::process::id()));
    let sub = dir.join("day 2");
    std::fs::create_dir_all(&sub).unwrap();
    let img = lightcraft_raster::Rgba8::from_fn(24, 16, |x, y| [(x * 9) as u8, (y * 12) as u8, 80, 255]);
    let png = lightcraft_engine::export::encode_image(
        &img,
        &lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() },
    )
    .unwrap();
    std::fs::write(dir.join("a.png"), &png).unwrap();
    std::fs::write(sub.join("b.png"), &png).unwrap();
    let r = h.request("engine.execute", json!({"command": "file.addFolder", "params": {"path": dir.to_string_lossy()}}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let Some(crate::state::Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("no import review: {:?}", h.app.ui.dialog) };
    assert_eq!(opts.candidates.len(), 2, "both files, the subfolder's too");
    assert!(!opts.copy, "a folder is added in place by default");
    // the review names its source; scanning doesn't save a Local location
    assert_eq!(opts.sources, vec![dir.to_string_lossy().to_string()]);
    let name = dir.file_name().unwrap().to_string_lossy().to_string();
    assert_eq!(crate::import::source_summary(&opts.sources), format!("Folder “{name}” (and its subfolders)"));
    let r = h.request("ui.widgets", json!({}), t);
    assert!(r.to_string().contains("label:importSource"), "source shown");
    assert!(h.app.ui.local_roots.is_empty(), "no Local shortcut saved");
    // The source facts were cached by a worker with the source-language default. They must
    // still be rendered in German after switching, with the folder name kept verbatim.
    assert_eq!(h.request("engine.execute", json!({"command": "app.language.german"}), t)["ok"], true);
    h.settle(SETTLE);
    fn texts(shape: &egui::epaint::Shape, out: &mut Vec<String>) {
        match shape {
            egui::epaint::Shape::Text(shape) => out.push(shape.galley.job.text.clone()),
            egui::epaint::Shape::Vec(shapes) => shapes.iter().for_each(|shape| texts(shape, out)),
            egui::epaint::Shape::PaintChunk(chunk) => chunk.iter().for_each(|clipped| texts(&clipped.shape, out)),
            _ => {}
        }
    }
    let mut painted = Vec::new();
    for shape in &h.view.shapes {
        texts(&shape.shape, &mut painted);
    }
    assert!(painted.iter().any(|text| text == &format!("Ordner „{name}“ (und seine Unterordner)")), "{painted:?}");
    for label in ["Quelle", "Übertragen", "Stichwörter", "Vorgabe"] {
        assert!(painted.iter().any(|text| text == label), "{label}: {painted:?}");
    }
    assert_eq!(h.request("engine.execute", json!({"command": "app.language.english"}), t)["ok"], true);
    // a camera / card folder: copied into the library by default
    h.app.ui.dialog = None;
    let r = h.request("engine.execute", json!({"command": "file.addFromDevice", "params": {"path": sub.to_string_lossy()}}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h.step_until(SETTLE, |h| matches!(h.app.ui.dialog, Some(crate::state::Dialog::Import { .. })));
    let Some(crate::state::Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("no import review") };
    assert!(opts.copy);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Switching Settings tabs keeps the window's top edge (and its tab row) where it is and never makes it
/// narrower or taller, though the tabs hold different amounts: the window is one size on every tab.
#[test]
fn settings_tabs_keep_the_window_in_place() {
    let mut h = demo([1300.0, 820.0]);
    let t = Duration::from_secs(10);
    let window = |h: &Headless| h.app.widgets.iter().find(|(w, _)| w == "dialog:window").map(|(_, r)| *r).expect("the dialog");
    let r = h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "general"}}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let first = window(&h);
    let mut heights = Vec::new();
    for tab in ["display", "import", "performance", "general", "interface", "display"] {
        h.request("ui.clickWidget", json!({"id": format!("button:settingsTab-{tab}")}), t);
        h.settle(SETTLE);
        let now = window(&h);
        assert!((now.top() - first.top()).abs() < 1.0, "{tab}: top {} → {}", first.top(), now.top());
        assert!(now.width() >= first.width() - 1.0, "{tab}: width {} → {}", first.width(), now.width());
        heights.push(now.height());
    }
    assert!(heights.iter().all(|h| (h - first.height()).abs() < 1.0), "the tabs keep the height of {}: {heights:?}", first.height());
}

/// Settings → Import → "Show the import review when a camera or card is connected": a card that
/// was already in doesn't ask, a new one opens Import from Device (copying), and a busy window
/// asks once it's free.
#[test]
fn a_connected_card_opens_the_import_review() {
    let mut h = demo([1200.0, 900.0]);
    let t = Duration::from_secs(10);
    let root = std::env::temp_dir().join(format!("lc-card-{}", std::process::id()));
    let dcim = root.join("DCIM/100NIKON");
    std::fs::create_dir_all(&dcim).unwrap();
    let img = lightcraft_raster::Rgba8::from_fn(8, 8, |x, y| [(x * 9) as u8, (y * 12) as u8, 80, 255]);
    let o = lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() };
    std::fs::write(dcim.join("DSC_0001.png"), lightcraft_engine::export::encode_image(&img, &o).unwrap()).unwrap();
    let card = lightcraft_engine::devices::Device {
        name: "NIKON Z 8".into(),
        path: root.join("DCIM").to_string_lossy().to_string(),
        root: root.to_string_lossy().to_string(),
        camera: None,
    };
    h.app.ui.dialog = None;
    // first look: the card was already in
    crate::import::cards_seen(&mut h.app, vec![card.clone()]);
    assert!(h.app.scan.is_none() && h.app.ui.dialog.is_none(), "a card that was already in doesn't ask");
    crate::import::cards_seen(&mut h.app, vec![card.clone()]);
    assert!(h.app.scan.is_none());
    // taken out, then put back while another dialog is open: it waits
    crate::import::cards_seen(&mut h.app, Vec::new());
    h.app.ui.dialog = Some(crate::state::Dialog::About);
    crate::import::cards_seen(&mut h.app, vec![card.clone()]);
    assert!(h.app.scan.is_none(), "a busy window isn't interrupted");
    h.app.ui.dialog = None;
    crate::import::cards_seen(&mut h.app, vec![card.clone()]);
    assert!(h.app.scan.is_some(), "the card is scanned once the window is free");
    assert!(h.step_until(t, |h| matches!(h.app.ui.dialog, Some(crate::state::Dialog::Import { .. }))));
    let Some(crate::state::Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("no import review") };
    assert!(opts.copy, "a card is copied into the library");
    // with the option off nothing is remembered, so turning it on again starts with a first look
    assert!(!h.app.session.import_defaults.show_on_card);
    h.step();
    assert!(h.app.ui.known_cards.is_none());
    let _ = std::fs::remove_dir_all(&root);
}

/// A camera that doesn't mount as a disk (PTP/MTP, issue #1005) is known by its id, not by a
/// volume root (it has none), and connecting one starts fetching its new photos.
#[test]
fn a_connected_camera_starts_a_fetch() {
    let mut h = demo([1200.0, 900.0]);
    let camera =
        |id: &str| lightcraft_engine::devices::Device { name: "X100T".into(), path: String::new(), root: String::new(), camera: Some(id.into()) };
    h.app.ui.dialog = None;
    crate::import::cards_seen(&mut h.app, vec![camera("cam-a")]);
    assert!(h.app.camera.is_none(), "a camera that was already in doesn't ask");
    // a second camera with the same (empty) root is still new
    crate::import::cards_seen(&mut h.app, vec![camera("cam-a"), camera("cam-b")]);
    assert!(h.app.camera.is_some(), "a new camera starts a fetch");
    assert_eq!(h.app.ui.known_cards.as_deref(), Some(&["cam-a".to_string(), "cam-b".to_string()][..]));
    // while the fetch runs, nothing else is started
    crate::import::cards_seen(&mut h.app, vec![camera("cam-a"), camera("cam-b"), camera("cam-c")]);
    assert_eq!(h.app.ui.known_cards.as_ref().map(Vec::len), Some(2), "a busy window waits");
}

/// The folder scan runs in the background: the request returns at once and the review opens
/// when the scan finishes (a folder on a network share must not freeze the window).
/// Clicking the folder being read again keeps the running read (and its progress).
#[test]
fn browsing_the_same_folder_again_does_not_restart() {
    let mut h = demo([1200.0, 900.0]);
    let t = Duration::from_secs(10);
    let dir = std::env::temp_dir().join(format!("lc-browse-again-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let img = lightcraft_raster::Rgba8::from_fn(8, 8, |x, y| [(x * 9) as u8, (y * 12) as u8, 80, 255]);
    let o = lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() };
    std::fs::write(dir.join("a.png"), lightcraft_engine::export::encode_image(&img, &o).unwrap()).unwrap();
    let gate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let started = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (g, n) = (gate.clone(), started.clone());
    h.app.session.media.file_probe = Some(std::sync::Arc::new(move |_: &str| {
        n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // bounded, so a test that fails before opening the gate doesn't leave the scan spinning
        let end = std::time::Instant::now() + Duration::from_secs(60);
        while !g.load(std::sync::atomic::Ordering::Relaxed) && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(lightcraft_engine::media::ProbeInfo { format: "PNG".into(), ..Default::default() })
    }));
    let browse = |h: &mut Headless| h.request("engine.execute", json!({"command": "library.browse", "params": {"path": dir.to_string_lossy()}}), t);
    assert_eq!(browse(&mut h)["result"]["scanning"], true);
    assert!(h.step_until(t, |_| started.load(std::sync::atomic::Ordering::Relaxed) > 0), "the first read did not start");
    assert_eq!(browse(&mut h)["result"]["scanning"], true);
    gate.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(h.settle(SETTLE));
    assert_eq!(started.load(std::sync::atomic::Ordering::Relaxed), 1, "the second click must not start another read");
    assert_eq!(h.app.session.visible_cloned().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Browsing a folder from the UI (read on a worker thread) records it as browsed, as `library.browse` does:
/// untouched Local photos are only forgotten from folders not browsed for the set number of days.
#[test]
fn browsing_from_the_ui_records_the_folder() {
    let mut h = demo([1200.0, 900.0]);
    let t = Duration::from_secs(10);
    let dir = std::env::temp_dir().join(format!("lc-browse-stamp-{}", std::process::id()));
    let day = dir.join("2026/10/14");
    std::fs::create_dir_all(&day).unwrap();
    let img = lightcraft_raster::Rgba8::from_fn(8, 8, |x, y| [(x * 9) as u8, (y * 12) as u8, 80, 255]);
    let o = lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() };
    std::fs::write(day.join("a.png"), lightcraft_engine::export::encode_image(&img, &o).unwrap()).unwrap();
    let root = dir.to_string_lossy().trim_end_matches(['/', '\\']).to_string();
    let day_s = day.to_string_lossy().to_string();
    assert!(h.app.session.catalog.last_browsed(&root).is_none());
    let r = h.request("engine.execute", json!({"command": "library.browse", "params": {"path": root, "subfolders": true}}), t);
    assert_eq!(r["result"]["scanning"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.session.visible_cloned().len(), 1);
    assert!(h.app.session.catalog.last_browsed(&root).is_some(), "the browsed folder");
    assert!(h.app.session.catalog.last_browsed(&day_s).is_some(), "the folder its photo is in");
    // browsed again: a subfolder with only photos the library knows (nothing to import) still
    // counts as browsed
    h.app.session.catalog.apply(lightcraft_catalog::Op::SetBrowsed { folder: day_s.clone(), at: None }).unwrap();
    assert!(h.app.session.catalog.last_browsed(&day_s).is_none());
    let r = h.request("engine.execute", json!({"command": "library.browse", "params": {"path": root, "subfolders": true}}), t);
    assert_eq!(r["result"]["scanning"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.session.visible_cloned().len(), 1);
    assert!(h.app.session.catalog.last_browsed(&day_s).is_some(), "a folder of known photos only");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Browsing a folder again from the sidebar forgets the untouched Local records of files deleted from it by
/// another app, as `library.browse` does (issue #1392).
#[test]
fn browsing_again_from_the_ui_forgets_deleted_files() {
    let mut h = demo([1200.0, 900.0]);
    let t = Duration::from_secs(10);
    let dir = std::env::temp_dir().join(format!("lc-browse-gone-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let img = lightcraft_raster::Rgba8::from_fn(8, 8, |x, y| [(x * 9) as u8, (y * 12) as u8, 80, 255]);
    let o = lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() };
    let png = lightcraft_engine::export::encode_image(&img, &o).unwrap();
    std::fs::write(dir.join("a.png"), &png).unwrap();
    std::fs::write(dir.join("b.png"), &png).unwrap();
    let path = dir.to_string_lossy().to_string();
    let browse = |h: &mut Headless| {
        let r = h.request("engine.execute", json!({"command": "library.browse", "params": {"path": path}}), t);
        assert_eq!(r["result"]["scanning"], true, "{r}");
        h.settle(SETTLE);
    };
    browse(&mut h);
    assert_eq!(h.app.session.visible_cloned().len(), 2);
    // another app deletes the photo that isn't selected (a selected or open one stays, shown as missing)
    let held: Vec<lightcraft_catalog::PhotoId> =
        h.app.session.selection.ids.iter().copied().chain(h.app.session.selection.active).chain(h.app.session.previous_active).collect();
    let name = |id: &lightcraft_catalog::PhotoId| h.app.session.catalog.photo(*id).map(|p| p.file_name.clone()).unwrap_or_default();
    let gone = if held.iter().any(|id| name(id) == "b.png") { "a.png" } else { "b.png" };
    std::fs::remove_file(dir.join(gone)).unwrap();
    // a later session: the browse's "Add 2 Photos" step is no longer in the undo history (photos it refers to
    // are kept, like selected ones)
    h.app.session.undo.clear();
    h.app.session.redo.clear();
    // the folder clicked again in the sidebar
    browse(&mut h);
    assert_eq!(h.app.session.visible_cloned().len(), 1, "the deleted file's record is forgotten");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn add_folder_scans_in_the_background() {
    let mut h = demo([1200.0, 900.0]);
    let t = Duration::from_secs(10);
    let dir = std::env::temp_dir().join(format!("lc-scanbg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let img = lightcraft_raster::Rgba8::from_fn(8, 8, |x, y| [(x * 9) as u8, (y * 12) as u8, 80, 255]);
    let png = lightcraft_engine::export::encode_image(
        &img,
        &lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() },
    )
    .unwrap();
    std::fs::write(dir.join("a.png"), &png).unwrap();
    let r = h.request("engine.execute", json!({"command": "file.addFolder", "params": {"path": dir.to_string_lossy()}}), t);
    assert_eq!(r["result"]["scanning"], true, "{r}");
    assert!(h.app.scan.is_some() || h.app.ui.dialog.is_some());
    h.settle(SETTLE);
    assert!(h.app.scan.is_none());
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::Import { .. })));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Cancel closes the scan at once and opens no review; Add from Device while a scan runs is
/// refused and leaves the running scan's options alone.
#[test]
fn folder_scan_cancel_and_busy() {
    let mut h = demo([1200.0, 900.0]);
    let t = Duration::from_secs(10);
    let dir = std::env::temp_dir().join(format!("lc-scancancel-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let img = lightcraft_raster::Rgba8::from_fn(8, 8, |x, y| [(x * 9) as u8, (y * 12) as u8, 80, 255]);
    let png = lightcraft_engine::export::encode_image(
        &img,
        &lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() },
    )
    .unwrap();
    std::fs::write(dir.join("a.png"), &png).unwrap();
    // a scan that can't finish until the test lets it: the probe waits on a flag
    let gate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let g = gate.clone();
    h.app.session.media.file_probe = Some(std::sync::Arc::new(move |_: &str| {
        // bounded, so a test that fails before opening the gate doesn't leave the scan spinning
        let end = std::time::Instant::now() + Duration::from_secs(60);
        while !g.load(std::sync::atomic::Ordering::Relaxed) && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(lightcraft_engine::media::ProbeInfo { format: "PNG".into(), ..Default::default() })
    }));
    let r = h.request("engine.execute", json!({"command": "file.addFolder", "params": {"path": dir.to_string_lossy()}}), t);
    assert_eq!(r["result"]["scanning"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "file.addFromDevice", "params": {"path": dir.to_string_lossy()}}), t);
    assert_ne!(r["ok"], true, "a second scan is refused: {r}");
    assert!(!h.app.scan.as_ref().unwrap().copy, "the running scan keeps its options");
    let r = h.request("ui.inspect", json!({}), t);
    assert!(r["result"]["scan"].is_object(), "{r}");
    // Cancel is the ✕ of the scan's row in the activity stack (shown once it is half a second old)
    let id = h.app.session.activity.list().first().map(|t| t.id).expect("a scan row");
    let cross = format!("activity:cancel:{id}");
    assert!(h.step_until(t, |h| h.app.widgets.iter().any(|(w, _)| *w == cross)), "the row shows");
    let r = h.request("ui.clickWidget", json!({"id": cross}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.scan.is_none(), "✕ closes the scan at once");
    gate.store(true, std::sync::atomic::Ordering::Relaxed);
    h.settle(SETTLE);
    assert!(h.app.ui.dialog.is_none(), "a cancelled scan opens no review");
    let _ = std::fs::remove_dir_all(&dir);
}

/// ⇧⌘V opens Paste Selected Settings (prefilled with the copied groups); unchecking a group
/// leaves it alone. ⌘F puts typing into the search field.
#[test]
fn paste_selected_settings_and_find() {
    let mut h = demo([1200.0, 900.0]);
    let t = Duration::from_secs(10);
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    let exec = |h: &mut Headless, c: &str, p: Value| h.request("engine.execute", json!({"command": c, "params": p}), t);
    exec(&mut h, "library.select", json!({"ids": [ids[0]]}));
    exec(&mut h, "develop.set", json!({"values": {"light.exposure": 1.0, "color.vibrance": 30}}));
    exec(&mut h, "develop.copy", json!({"groups": ["light", "color"]}));
    exec(&mut h, "library.select", json!({"ids": [ids[1]]}));
    h.request("ui.key", json!({"key": "V", "cmd": true, "shift": true}), t);
    h.settle(SETTLE);
    let Some(crate::state::Dialog::PasteSettings { groups }) = &h.app.ui.dialog else { panic!("dialog not open: {:?}", h.app.ui.dialog) };
    assert_eq!(groups, &["light", "color"]);
    let r = h.request("ui.clickWidget", json!({"id": "pasteGroup:color"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.request("ui.dialog.confirm", json!({}), t)["ok"], true);
    let d = h.app.session.develop_of(lightcraft_catalog::PhotoId(ids[1])).unwrap();
    assert_eq!((d.light.exposure, d.color.vibrance), (1.0, 0.0));
    // ⌘F, then typing filters the grid by text
    h.request("ui.set", json!({"view": "grid"}), t);
    h.request("ui.key", json!({"key": "F", "cmd": true}), t);
    h.settle(SETTLE);
    h.request("ui.text", json!({"text": "zz-no-such-photo"}), t);
    h.settle(SETTLE);
    assert_eq!(h.app.ui.search, "zz-no-such-photo");
    assert!(h.app.session.visible_cloned().is_empty());
}

/// Info panel → Edit Capture Time…: a time-zone shift moves the selected photos.
#[test]
fn capture_time_dialog_shifts_time_zone() {
    let mut h = demo([1200.0, 900.0]);
    let t = Duration::from_secs(10);
    let id = h.app.session.visible_cloned()[0];
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0]}}), t);
    h.request("ui.set", json!({"view": "detail", "right": "info"}), t);
    let before = h.app.session.catalog.photo(id).unwrap().captured.clone().unwrap();
    // The dock header leaves less vertical space; bring the metadata action into view.
    let panel = h.app.widgets.iter().find(|(id, _)| id == "panel:right_panel").unwrap().1;
    let clipped_action = h.app.widgets.iter().find(|(id, _)| id == "icon:editCaptureTime").unwrap().1;
    assert!(!panel.contains_rect(clipped_action), "the capture-time action starts below the visible panel: {clipped_action:?}");
    h.request("ui.move", json!({"x": panel.center().x, "y": panel.center().y}), t);
    h.request("ui.scroll", json!({"dy": -160.0}), t);
    h.settle(SETTLE);
    let action = h.app.widgets.iter().find(|(id, _)| id == "icon:editCaptureTime").unwrap().1;
    assert!(panel.contains_rect(action), "capture-time action must be visible before clicking: {action:?} in {panel:?}");
    let r = h.request("ui.clickWidget", json!({"id": "icon:editCaptureTime"}), t);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.clickWidget", json!({"id": "button:captureMode-2"}), t);
    assert_eq!(r["ok"], true, "{r}");
    if let Some(crate::state::Dialog::CaptureTime { zone, .. }) = &mut h.app.ui.dialog {
        *zone = -3.0;
    } else {
        panic!("dialog not open: {:?}", h.app.ui.dialog);
    }
    h.settle(SETTLE);
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_eq!(r["ok"], true, "{r}");
    let after = h.app.session.catalog.photo(id).unwrap().captured.clone().unwrap();
    let secs = lightcraft_catalog::dates::iso_seconds;
    assert_eq!(secs(&after).unwrap() - secs(&before).unwrap(), -3 * 3600);
    h.settle(SETTLE);
}

/// Colour labels: Info-panel swatches set/clear the label, the names dialog renames them and
/// the Photo menu shows the names.
#[test]
fn label_swatches_and_names() {
    let mut h = demo([1200.0, 900.0]);
    let t = Duration::from_secs(10);
    let id = h.app.session.visible_cloned()[0];
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0]}}), t);
    h.request("ui.set", json!({"view": "detail", "right": "info"}), t);
    let r = h.request("ui.clickWidget", json!({"id": "label:green"}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.session.catalog.photo(id).unwrap().label, Some(lightcraft_catalog::ColorLabel::Green));
    h.request("engine.execute", json!({"command": "dialog.labelNames"}), t);
    if let Some(crate::state::Dialog::LabelNames { names, .. }) = &mut h.app.ui.dialog {
        names[2] = "Approved".into();
    } else {
        panic!("no dialog");
    }
    h.settle(SETTLE);
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_eq!(r["ok"], true, "{r}");
    let tree = h.request("ui.menu.tree", json!({}), t).to_string();
    assert!(tree.contains("Approved (Green)"), "menu shows the name");
    h.request("ui.clickWidget", json!({"id": "label:green"}), t);
    assert_eq!(h.app.session.catalog.photo(id).unwrap().label, None, "clicking the current label clears it");
    h.settle(SETTLE);
}

/// File → Import Photos… opens the import review: candidates with thumbnails, the duplicate is
/// unchecked; unchecking a cell and confirming imports the rest in batches, into a new album
/// with keywords, as one undo step.
#[test]
fn import_review_dialog() {
    let dir = std::env::temp_dir().join(format!("lc-ui-import-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..5u8 {
        let (w, h) = (40usize, 30usize);
        let data: Vec<[u8; 4]> = (0..w * h).map(|k| [(k % w * 6) as u8, i * 40, (k / w * 8) as u8, 255]).collect();
        let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(dir.join(format!("img{i}.png")), png).unwrap();
    }
    std::fs::copy(dir.join("img0.png"), dir.join("img0-copy.png")).unwrap();
    let services = crate::Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo().with_fs(), services);
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    let t = Duration::from_secs(10);
    let n0 = h.app.session.catalog.len();
    let undo0 = h.app.session.undo.len();
    let r = h.request("engine.execute", json!({"command": "file.addPhotos", "params": {"paths": [dir.to_string_lossy()]}}), t);
    assert_eq!(r["result"]["scanning"], true, "{r}");
    h.settle(SETTLE);
    h.step_until(SETTLE, |h| matches!(h.app.ui.dialog, Some(crate::state::Dialog::Import { .. })));
    h.step_until(SETTLE, |h| h.app.renderer.textures.keys().filter(|s| matches!(s, crate::render::Slot::Import(_))).count() >= 5);
    let Some(crate::state::Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("no import review") };
    assert_eq!(opts.candidates.len(), 6);
    assert_eq!(opts.candidates.iter().filter(|c| c.duplicate.is_some()).count(), 1);
    assert!(h.app.renderer.textures.keys().filter(|s| matches!(s, crate::render::Slot::Import(_))).count() >= 5, "thumbnails");
    // uncheck the first photo; name a new album and keywords
    let r = h.request("ui.clickWidget", json!({"id": "import:0"}), t);
    assert_eq!(r["ok"], true, "{r}");
    if let Some(crate::state::Dialog::Import { opts }) = &mut h.app.ui.dialog {
        assert_eq!(opts.selected_paths().len(), 4, "duplicate and unchecked photo left out");
        opts.new_album = Some("Card 1".into());
        opts.keywords = "cardone, 2026".into();
    } else {
        panic!("no import dialog");
    }
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.import.is_none(), "finished");
    assert_eq!(h.app.session.catalog.len(), n0 + 4);
    let album = h.app.session.catalog.albums().find(|a| a.name == "Card 1").expect("album").id;
    assert_eq!(h.app.session.catalog.album_count(album), 4);
    assert!(h.app.session.catalog.photos().filter(|p| p.meta.keywords.contains(&"cardone".to_string())).count() == 4);
    assert_eq!(h.app.session.undo.len(), undo0 + 1, "one undo step");
    h.request("engine.execute", json!({"command": "edit.undo"}), t);
    assert_eq!(h.app.session.catalog.len(), n0);
    h.settle(SETTLE);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Set a folder's modification time (Windows opens a folder for attributes, with backup semantics).
fn set_folder_time(dir: &std::path::Path, at: std::time::SystemTime) {
    #[cfg(windows)]
    let handle = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().write(true).access_mode(0x100).custom_flags(0x0200_0000).open(dir)
    };
    #[cfg(not(windows))]
    let handle = std::fs::File::open(dir);
    handle.unwrap().set_modified(at).unwrap();
}

/// A review's listing belongs to the import that review starts. Given a review that was
/// cancelled, when a sidecar appears in its folder (the folder's time put back as it was, as a
/// volume with coarse folder times would show it) and its file is imported another way (a folder
/// given by name is walked afresh, so only a named file could meet the old listing),
/// then the sidecar is read.
#[test]
fn a_cancelled_reviews_listing_is_not_used_by_another_import() {
    let dir = std::env::temp_dir().join(format!("lc-ui-import-cancelled-review-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[9, 9, 9, 255]; 64] };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(dir.join("a.png"), png).unwrap();
    // (old enough for the scan to vouch for the folder's time)
    set_folder_time(&dir, std::time::SystemTime::now() - Duration::from_secs(3600));
    let services = crate::Services { png: None, ..Default::default() };
    let mut h = Headless::new(LightcraftApp::new(lightcraft_engine::Session::with_demo().with_fs(), services), [1300.0, 900.0], 1.0);
    let t = Duration::from_secs(10);
    let r = h.request("engine.execute", json!({"command": "file.addPhotos", "params": {"paths": [dir.to_string_lossy()]}}), t);
    assert_eq!(r["result"]["scanning"], true, "{r}");
    h.settle(SETTLE);
    h.step_until(SETTLE, |h| matches!(h.app.ui.dialog, Some(crate::state::Dialog::Import { .. })));
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::Import { .. })), "the review is open");
    assert!(h.app.review_listed.is_some(), "the review holds its listing");
    h.request("ui.dialog.cancel", json!({}), t);
    assert!(h.app.review_listed.is_none(), "cancelling the review drops the listing");
    let was = std::fs::metadata(&dir).unwrap().modified().unwrap();
    std::fs::write(
        dir.join("a.xmp"),
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4"/></rdf:RDF></x:xmpmeta>"#,
    )
    .unwrap();
    set_folder_time(&dir, was);
    let r = h.request("engine.execute", json!({"command": "library.import", "params": {"paths": [dir.join("a.png").to_string_lossy()]}}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let p = h.app.session.catalog.photos().find(|p| p.file_name == "a.png").expect("imported");
    assert_eq!(p.rating, 4, "the sidecar that appeared after the review is read");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A review waiting behind the open one keeps its own listing. Given a review that is open, when
/// another scan finishes (it waits for the dialog to close), then the open review still holds the
/// folders its own scan listed, and the waiting one's are kept for when it opens.
#[test]
fn a_waiting_reviews_listing_does_not_replace_the_open_ones() {
    let make = |tag: &str| {
        let dir = std::env::temp_dir().join(format!("lc-ui-import-waiting-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[9, 9, 9, 255]; 64] };
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(dir.join("a.png"), png).unwrap();
        set_folder_time(&dir, std::time::SystemTime::now() - Duration::from_secs(3600));
        dir
    };
    let (first, second) = (make("first"), make("second"));
    let services = crate::Services { png: None, ..Default::default() };
    let mut h = Headless::new(LightcraftApp::new(lightcraft_engine::Session::with_demo().with_fs(), services), [1300.0, 900.0], 1.0);
    let t = Duration::from_secs(10);
    let r = h.request("engine.execute", json!({"command": "file.addPhotos", "params": {"paths": [first.to_string_lossy()]}}), t);
    assert_eq!(r["result"]["scanning"], true, "{r}");
    h.step_until(SETTLE, |h| matches!(h.app.ui.dialog, Some(crate::state::Dialog::Import { .. })));
    let listed = |h: &Headless| format!("{:?}", h.app.review_listed);
    assert!(listed(&h).contains("-first-"), "the open review holds its own listing: {}", listed(&h));
    let r = h.request("engine.execute", json!({"command": "file.addPhotos", "params": {"paths": [second.to_string_lossy()]}}), t);
    assert_eq!(r["result"]["scanning"], true, "{r}");
    h.step_until(SETTLE, |h| h.app.scan.is_none());
    h.settle(SETTLE);
    assert!(h.app.review_pending.is_some(), "the second review waits behind the open one");
    assert!(listed(&h).contains("-first-") && !listed(&h).contains("-second-"), "the open review keeps its listing: {}", listed(&h));
    // cancelled, the first review makes room for the waiting one, which brings its own listing
    h.request("ui.dialog.cancel", json!({}), t);
    h.step_until(SETTLE, |h| h.app.review_pending.is_none());
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::Import { .. })), "the waiting review opens");
    assert!(listed(&h).contains("-second-") && !listed(&h).contains("-first-"), "it holds its own listing: {}", listed(&h));
    let _ = std::fs::remove_dir_all(&first);
    let _ = std::fs::remove_dir_all(&second);
}

/// The import review offers what to do with files that are in Recently Deleted (issues #298,
/// #706): they are checked, to be restored, by default; Leave them unchecks them; confirming
/// restores the photo (with its edits) or, with Import as new, imports the file afresh.
#[test]
fn import_review_offers_recently_deleted_files() {
    for (choice, tag) in [("restore", "r"), ("fresh", "f")] {
        let dir = std::env::temp_dir().join(format!("lc-ui-import-trash-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..2u8 {
            let data: Vec<[u8; 4]> = (0..40 * 30).map(|k| [(k % 40 * 6) as u8, i * 90, 7, 255]).collect();
            let img = lightcraft_raster::Rgba8 { width: 40, height: 30, data };
            let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
            std::fs::write(dir.join(format!("img{i}.png")), png).unwrap();
        }
        let services = crate::Services { png: None, ..Default::default() };
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new().with_fs(), services);
        app.ui.view = crate::state::ViewMode::PhotoGrid;
        let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
        let t = Duration::from_secs(10);
        let r = h.request("engine.execute", json!({"command": "library.import", "params": {"paths": [dir.join("img0.png").to_string_lossy()]}}), t);
        let id = r["result"]["imported"][0].as_u64().unwrap();
        h.request("engine.execute", json!({"command": "photo.rate", "params": {"ids": [id], "rating": 3}}), t);
        h.request("engine.execute", json!({"command": "photo.delete", "params": {"ids": [id]}}), t);
        h.request("engine.execute", json!({"command": "file.addPhotos", "params": {"paths": [dir.to_string_lossy()]}}), t);
        h.step_until(SETTLE, |h| matches!(h.app.ui.dialog, Some(crate::state::Dialog::Import { .. })));
        let Some(crate::state::Dialog::Import { opts }) = &mut h.app.ui.dialog else { panic!("no import review") };
        assert_eq!(opts.on_deleted, "restore", "the default brings a deleted photo back");
        assert_eq!(opts.selected_paths().len(), 2, "the trashed file is checked from the start: it will be restored");
        opts.set_on_deleted("");
        assert_eq!(opts.selected_paths().len(), 1, "Leave them: only the new file");
        opts.set_on_deleted(choice);
        assert_eq!(opts.selected_paths().len(), 2, "the trashed file is checked again once a choice is made");
        // a per-cell choice survives switching between the two options, and "Leave them" unchecks
        let trashed = (0..opts.candidates.len()).find(|i| opts.is_trashed(*i)).unwrap();
        opts.checked[trashed] = false;
        opts.set_on_deleted(if choice == "restore" { "fresh" } else { "restore" });
        assert_eq!(opts.selected_paths().len(), 1, "still unchecked");
        opts.set_on_deleted("");
        assert_eq!(opts.selected_paths().len(), 1);
        opts.set_on_deleted(choice);
        assert_eq!(opts.selected_paths().len(), 2);
        let r = h.request("ui.dialog.confirm", json!({}), t);
        assert_eq!(r["ok"], true, "{r}");
        // frames until the import has finished, so its (timed) toast is read before it expires
        let t0 = std::time::Instant::now();
        while h.app.import.is_some() && t0.elapsed() < crate::headless::test_wait(Duration::from_secs(30)) {
            h.step();
        }
        assert!(h.app.import.is_none(), "finished");
        let toast = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
        let photos = &h.app.session.catalog;
        assert_eq!(photos.photos().filter(|p| !p.deleted).count(), 2, "{choice}");
        let old = photos.photo(lightcraft_catalog::PhotoId(id));
        if choice == "restore" {
            assert!(toast.contains("1 restored"), "{toast}");
            assert!(old.is_some_and(|p| !p.deleted && p.rating == 3), "restored with its edits");
            assert_eq!(photos.len(), 2);
        } else {
            assert!(old.is_none(), "the trashed record is gone");
            assert_eq!(photos.len(), 2);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// With "Leave them", a file in Recently Deleted is left unchecked but a click on its checkbox
/// (or on its "In Recently Deleted" badge) still checks it, and importing it restores the
/// photo (issue #1285).
#[test]
fn import_review_checks_a_recently_deleted_file_by_hand() {
    let dir = std::env::temp_dir().join(format!("lc-ui-import-trash-click-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..2u8 {
        let data: Vec<[u8; 4]> = (0..40 * 30).map(|k| [(k % 40 * 6) as u8, i * 90, 7, 255]).collect();
        let img = lightcraft_raster::Rgba8 { width: 40, height: 30, data };
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(dir.join(format!("img{i}.png")), png).unwrap();
    }
    let services = crate::Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::new().with_fs(), services);
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    let t = Duration::from_secs(10);
    let r = h.request("engine.execute", json!({"command": "library.import", "params": {"paths": [dir.join("img0.png").to_string_lossy()]}}), t);
    let id = r["result"]["imported"][0].as_u64().unwrap();
    h.request("engine.execute", json!({"command": "photo.rate", "params": {"ids": [id], "rating": 3}}), t);
    h.request("engine.execute", json!({"command": "photo.delete", "params": {"ids": [id]}}), t);
    h.request("engine.execute", json!({"command": "file.addPhotos", "params": {"paths": [dir.to_string_lossy()]}}), t);
    h.step_until(SETTLE, |h| matches!(h.app.ui.dialog, Some(crate::state::Dialog::Import { .. })));
    let Some(crate::state::Dialog::Import { opts }) = &mut h.app.ui.dialog else { panic!("no import review") };
    let trashed = (0..opts.candidates.len()).find(|i| opts.is_trashed(*i)).expect("a file in Recently Deleted");
    opts.set_on_deleted("");
    h.settle(SETTLE);
    let checked = |h: &Headless| matches!(&h.app.ui.dialog, Some(crate::state::Dialog::Import { opts }) if opts.checked[trashed]);
    assert!(!checked(&h), "Leave them: unchecked");
    let cell = |h: &mut Headless| {
        let r = h.request("ui.widgets", json!({"filter": format!("import:{trashed}")}), t);
        let w = r["result"].as_array().and_then(|a| a.iter().find(|w| w["id"] == format!("import:{trashed}"))).cloned().expect("cell on screen");
        [0usize, 1, 2, 3].map(|i| w["rect"][i].as_f64().unwrap())
    };
    // the checkbox: 16 pt, 6 pt in from the cell's top-left corner
    let [x, y, ..] = cell(&mut h);
    h.request("ui.click", json!({"x": x + 14.0, "y": y + 14.0}), t);
    h.settle(SETTLE);
    assert!(checked(&h), "a click on the checkbox checks the file");
    // the badges ("Will be restored" at the top right, "In Recently Deleted" under the
    // checkbox) don't swallow the click either
    let [x, y, w, _] = cell(&mut h);
    h.request("ui.click", json!({"x": x + w - 14.0, "y": y + 12.0}), t);
    h.settle(SETTLE);
    assert!(!checked(&h), "a click on the badge unchecks it again");
    h.request("ui.click", json!({"x": x + w - 14.0, "y": y + 34.0}), t);
    h.settle(SETTLE);
    assert!(checked(&h));
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_eq!(r["ok"], true, "{r}");
    let t0 = std::time::Instant::now();
    while h.app.import.is_some() && t0.elapsed() < crate::headless::test_wait(Duration::from_secs(30)) {
        h.step();
    }
    assert!(h.app.import.is_none(), "finished");
    let photos = &h.app.session.catalog;
    assert!(photos.photo(lightcraft_catalog::PhotoId(id)).is_some_and(|p| !p.deleted && p.rating == 3), "restored with its edits");
    assert_eq!(photos.photos().filter(|p| !p.deleted).count(), 2);
    assert_eq!(photos.len(), 2, "restored, not imported a second time");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The import review opens bigger than the old fixed 6 × 2.5 grid and can be resized by its
/// corner: the photo grid takes the new height, and the window then keeps its size (issue #337).
#[test]
fn import_review_dialog_resizes() {
    let mut h = demo([1400.0, 1000.0]);
    let t = Duration::from_secs(10);
    let candidates = (0..60)
        .map(|i| lightcraft_engine::import::ImportCandidate {
            path: format!("/lc-test/img{i}.png"),
            name: format!("img{i}.png"),
            error: Some("not read in this test".into()),
            ..Default::default()
        })
        .collect();
    h.app.ui.dialog = Some(crate::state::Dialog::Import { opts: Box::new(crate::import::ImportDialog::new(candidates)) });
    let rect = |h: &mut Headless| {
        let r = h.request("ui.widgets", json!({}), t);
        let w = r["result"].as_array().and_then(|a| a.iter().find(|w| w["id"] == "dialog:window")).expect("dialog on screen");
        [0usize, 1, 2, 3].map(|i| w["rect"][i].as_f64().unwrap())
    };
    for _ in 0..10 {
        h.step();
    }
    let r0 = rect(&mut h);
    assert!(r0[3] > 600.0, "{r0:?}");
    // the Copy options add rows below the grid: the grid makes room, the window doesn't grow
    for copy in [true, false] {
        if let Some(crate::state::Dialog::Import { opts }) = &mut h.app.ui.dialog {
            opts.copy = copy;
        }
        for _ in 0..10 {
            h.step();
        }
        let r = rect(&mut h);
        assert!((r[3] - r0[3]).abs() < 0.5, "copy {copy}: {r0:?} → {r:?}");
    }
    let (x, y) = (r0[0] + r0[2] - 3.0, r0[1] + r0[3] - 3.0);
    h.request("ui.drag", json!({"x": x, "y": y, "toX": x + 160.0, "toY": y + 120.0, "steps": 12}), t);
    for _ in 0..10 {
        h.step();
    }
    let r1 = rect(&mut h);
    assert!(r1[2] > r0[2] + 100.0 && r1[3] > r0[3] + 80.0, "dragging the corner resized it: {r0:?} → {r1:?}");
    for _ in 0..60 {
        h.step();
    }
    let r2 = rect(&mut h);
    assert!((r2[2] - r1[2]).abs() < 0.5 && (r2[3] - r1[3]).abs() < 0.5, "the dialog kept its size: {r1:?} → {r2:?}");
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::Import { .. })), "still open");
}

/// Adding a file again (dropped on the window, no review) whose photo is in Recently Deleted
/// brings the photo back, selected in All Photos, and says so (issue #706) — it is not
/// skipped as a duplicate; the trash view's menus offer Restore and Delete Permanently, and a
/// re-add of a photo that is in the library selects it in All Photos.
#[test]
fn readding_a_deleted_photo_shows_it_in_recently_deleted() {
    let dir = std::env::temp_dir().join(format!("lc-ui-readd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let img = lightcraft_raster::Rgba8 { width: 16, height: 12, data: vec![[200, 120, 40, 255]; 16 * 12] };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    let file = dir.join("flower.png");
    std::fs::write(&file, png).unwrap();
    let paths = vec![file.to_string_lossy().to_string()];
    let services = crate::Services { png: None, ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo().with_fs(), services);
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    let t = Duration::from_secs(10);
    // frames until the import has finished, so its (timed) toast is read before it expires
    let finish_import = |h: &mut Headless| {
        let t0 = std::time::Instant::now();
        while h.app.import.is_some() && t0.elapsed() < crate::headless::test_wait(Duration::from_secs(30)) {
            h.step();
        }
        assert!(h.app.import.is_none(), "import finished");
    };
    crate::import::start_paths(&mut h.app, paths.clone()).unwrap();
    h.settle(SETTLE);
    let id = h.app.session.selection.active.expect("imported photo selected");
    let n0 = h.app.session.catalog.len();
    h.request("engine.execute", json!({"command": "photo.delete", "params": {"ids": [id.0]}}), t);
    assert!(h.app.session.catalog.photo(id).unwrap().deleted);
    let photo_items = |app: &LightcraftApp| -> Vec<String> {
        let bar = crate::menubar::menu_bar(app);
        let items = &bar.iter().find(|(title, _)| title == "Photo").expect("Photo menu").1;
        items.iter().filter_map(|n| if let crate::menubar::MenuNode::Item { id, .. } = n { Some(id.clone()) } else { None }).collect()
    };
    assert!(!photo_items(&h.app).contains(&"photo.restore".to_string()), "Restore only for deleted photos");

    crate::import::start_paths(&mut h.app, paths.clone()).unwrap();
    finish_import(&mut h);
    assert!(!h.app.session.catalog.photo(id).unwrap().deleted, "re-adding the file restores the photo");
    assert_eq!(h.app.session.catalog.len(), n0, "no second record");
    assert_eq!(h.app.session.source, lightcraft_engine::LibrarySource::All);
    assert_eq!(h.app.session.selection.ids, vec![id], "the restored photo is selected");
    let toast = h.app.ui.toast.clone().expect("toast").0;
    assert!(toast.contains("Restored 1 photo from Recently Deleted"), "{toast}");
    assert!(!photo_items(&h.app).contains(&"photo.restore".to_string()));
    // undo of the re-add puts it back in Recently Deleted; the trash view's menus offer Restore
    h.request("engine.execute", json!({"command": "edit.undo"}), t);
    assert!(h.app.session.catalog.photo(id).unwrap().deleted, "one undo step");
    h.request("engine.execute", json!({"command": "library.source", "params": {"kind": "recentlyDeleted"}}), t);
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0]}}), t);
    h.settle(SETTLE);
    assert_eq!(h.app.session.source, lightcraft_engine::LibrarySource::RecentlyDeleted);
    let items = photo_items(&h.app);
    assert!(items.contains(&"photo.restore".to_string()) && items.contains(&"photo.deletePermanently".to_string()), "{items:?}");
    assert!(!items.contains(&"photo.delete".to_string()), "{items:?}");
    // a right-click on its filmstrip thumbnail opens the photo menu
    h.request("ui.set", json!({"view": "detail"}), t);
    h.settle(SETTLE);
    let cell = h.app.widgets.iter().find(|(w, _)| *w == format!("film:{}", id.0)).map(|(_, r)| *r).expect("filmstrip cell");
    assert!(!craft::ui::runtime::overlay::any_open(&h.view.ctx, craft::ui::runtime::overlay::OpenFilter::Any));
    let r = h.request("ui.click", json!({"x": cell.center().x, "y": cell.center().y, "button": "right"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(craft::ui::runtime::overlay::any_open(&h.view.ctx, craft::ui::runtime::overlay::OpenFilter::Any), "filmstrip context menu");

    // Empty Recently Deleted is offered while the trash is the source
    assert!(photo_items(&h.app).contains(&"library.emptyRecentlyDeleted".to_string()));
    let r = h.request("ui.menu.invoke", json!({"id": "photo.restore"}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert!(!h.app.session.catalog.photo(id).unwrap().deleted, "restored");
    crate::import::start_paths(&mut h.app, paths).unwrap();
    finish_import(&mut h);
    assert_eq!(h.app.session.source, lightcraft_engine::LibrarySource::All);
    assert_eq!(h.app.session.selection.ids, vec![id]);
    let toast = h.app.ui.toast.clone().expect("toast").0;
    assert!(toast.contains("All Photos"), "{toast}");
    assert!(!photo_items(&h.app).contains(&"library.emptyRecentlyDeleted".to_string()), "Empty is for the trash view only");

    // deleted permanently, the file imports afresh as a new photo
    h.request("engine.execute", json!({"command": "photo.delete", "params": {"ids": [id.0]}}), t);
    h.request("engine.execute", json!({"command": "photo.deletePermanently", "params": {"ids": [id.0]}}), t);
    assert!(h.app.session.catalog.photo(id).is_none());
    crate::import::start_paths(&mut h.app, vec![file.to_string_lossy().to_string()]).unwrap();
    h.settle(SETTLE);
    let fresh = h.app.session.selection.active.expect("re-imported photo selected");
    assert_ne!(fresh, id);
    assert!(!h.app.session.catalog.photo(fresh).unwrap().deleted);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Importing while an album is shown (issue #1446): the new photos aren't in it, so the view
/// switches to All Photos with the first of them active, instead of an active photo the grid
/// and the filmstrip don't show.
#[test]
fn an_import_from_an_album_view_shows_the_first_new_photo() {
    let dir = std::env::temp_dir().join(format!("lc-ui-import-show-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..3u8 {
        let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[i * 40, 3, 9, 255]; 64] };
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(dir.join(format!("IMG_{i:02}.png")), png).unwrap();
    }
    let mut h = demo([1300.0, 900.0]);
    let t = Duration::from_secs(10);
    let album = h.app.session.catalog.albums().find(|a| !a.folder && !a.is_smart()).map(|a| a.id.0).expect("a demo album");
    let r = h.request("engine.execute", json!({"command": "library.source", "params": {"kind": "album", "id": album}}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let before: Vec<lightcraft_catalog::PhotoId> = h.app.session.catalog.photos().map(|p| p.id).collect();
    let r = h.request("engine.execute", json!({"command": "file.addPhotos", "params": {"paths": [dir.to_string_lossy()]}}), t);
    assert_eq!(r["result"]["scanning"], true, "{r}");
    h.step_until(SETTLE, |h| matches!(h.app.ui.dialog, Some(crate::state::Dialog::Import { .. })));
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.import.is_none(), "finished");
    let active = h.app.session.selection.active.expect("a photo is active");
    assert!(!before.contains(&active), "the active photo is a new one: {active:?}");
    assert_eq!(h.app.session.source, lightcraft_engine::LibrarySource::All);
    assert!(h.app.session.visible_cloned().contains(&active), "the grid shows the active photo");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Import dialog, copy mode: a chosen destination, one folder, renamed copies numbered across
/// the import's batches.
#[test]
fn import_copy_renames_into_destination() {
    let base = std::env::temp_dir().join(format!("lc-ui-import-copy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (src, dest) = (base.join("card"), base.join("out"));
    std::fs::create_dir_all(&src).unwrap();
    // more files than a batch holds (see `batch_size`)
    for i in 0..20u8 {
        let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[i * 12, 3, 9, 255]; 64] };
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(src.join(format!("IMG_{i:02}.png")), png).unwrap();
    }
    let dest_s = dest.to_string_lossy().to_string();
    let services = crate::Services { png: None, pick_folder: Some(Box::new(move || Some(dest_s.clone()))), ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo().with_fs(), services);
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    let t = Duration::from_secs(10);
    let r = h.request("engine.execute", json!({"command": "file.addPhotos", "params": {"paths": [src.to_string_lossy()]}}), t);
    assert_eq!(r["result"]["scanning"], true, "{r}");
    h.settle(SETTLE);
    h.step_until(SETTLE, |h| matches!(h.app.ui.dialog, Some(crate::state::Dialog::Import { .. })));
    let Some(crate::state::Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("no import review") };
    assert_eq!(opts.candidates.len(), 20);
    for id in ["button:importCopy", "button:importDest"] {
        let r = h.request("ui.clickWidget", json!({"id": id}), t);
        assert_eq!(r["ok"], true, "{id}: {r}");
    }
    if let Some(crate::state::Dialog::Import { opts }) = &mut h.app.ui.dialog {
        assert!(opts.copy);
        assert_eq!(opts.destination, dest.to_string_lossy(), "Choose… sets the folder");
        opts.organize = "flat".into();
        opts.rename = "Trip-{seq:2}".into();
    } else {
        panic!("no import dialog");
    }
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.import.is_none(), "finished");
    let mut names: Vec<String> = std::fs::read_dir(&dest).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    names.sort();
    let want: Vec<String> = (1..=20).map(|i| format!("Trip-{i:02}.png")).collect();
    assert_eq!(names, want, "numbered across batches of {}", lightcraft_engine::import::batch_size());
    let _ = std::fs::remove_dir_all(&base);
}

/// Import dialog, Copy with **Backup to**: Choose… sets the backup folder, the import copies each
/// file there under the same name as in the destination, and the summary says how many were backed up.
#[test]
fn import_copy_with_a_backup_folder() {
    let base = std::env::temp_dir().join(format!("lc-ui-import-backup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (src, dest, backup) = (base.join("card"), base.join("out"), base.join("backup"));
    std::fs::create_dir_all(&src).unwrap();
    for i in 0..3u8 {
        let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[i * 50, 7, 9, 255]; 64] };
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(src.join(format!("IMG_{i:02}.png")), png).unwrap();
    }
    let backup_s = backup.to_string_lossy().to_string();
    let services = crate::Services { png: None, pick_folder: Some(Box::new(move || Some(backup_s.clone()))), ..Default::default() };
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo().with_fs(), services);
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    let t = Duration::from_secs(10);
    let r = h.request("engine.execute", json!({"command": "file.addPhotos", "params": {"paths": [src.to_string_lossy()]}}), t);
    assert_eq!(r["result"]["scanning"], true, "{r}");
    h.settle(SETTLE);
    h.step_until(SETTLE, |h| matches!(h.app.ui.dialog, Some(crate::state::Dialog::Import { .. })));
    for id in ["button:importCopy", "button:importBackup"] {
        let r = h.request("ui.clickWidget", json!({"id": id}), t);
        assert_eq!(r["ok"], true, "{id}: {r}");
    }
    if let Some(crate::state::Dialog::Import { opts }) = &mut h.app.ui.dialog {
        assert_eq!(opts.backup, backup.to_string_lossy(), "Choose… sets the backup folder");
        opts.destination = dest.to_string_lossy().to_string();
        opts.organize = "flat".into();
        opts.rename = "Trip-{seq:2}".into();
    } else {
        panic!("no import dialog");
    }
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.import.is_none(), "finished");
    let names = |d: &std::path::Path| {
        let mut v: Vec<String> = std::fs::read_dir(d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        v.sort();
        v
    };
    assert_eq!(names(&dest).len(), 3);
    assert_eq!(names(&backup), names(&dest), "the backup has the destination's names");
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert!(toast.contains("3 backed up"), "{toast}");
    let _ = std::fs::remove_dir_all(&base);
}

/// A backup folder inside the destination is refused when the import is confirmed, before the
/// dialog creates the new album it names: a refused import leaves no empty album behind.
#[test]
fn a_refused_backup_folder_creates_no_album() {
    let base = std::env::temp_dir().join(format!("lc-ui-import-backup-refused-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (src, dest) = (base.join("card"), base.join("out"));
    std::fs::create_dir_all(&src).unwrap();
    let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[90, 7, 9, 255]; 64] };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(src.join("IMG_01.png"), png).unwrap();
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo().with_fs(), crate::Services::default());
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    let t = Duration::from_secs(10);
    let r = h.request("engine.execute", json!({"command": "file.addPhotos", "params": {"paths": [src.to_string_lossy()]}}), t);
    assert_eq!(r["result"]["scanning"], true, "{r}");
    h.settle(SETTLE);
    h.step_until(SETTLE, |h| matches!(h.app.ui.dialog, Some(crate::state::Dialog::Import { .. })));
    if let Some(crate::state::Dialog::Import { opts }) = &mut h.app.ui.dialog {
        opts.set_transfer(true, false);
        opts.destination = dest.to_string_lossy().to_string();
        opts.backup = dest.join("bk").to_string_lossy().to_string();
        opts.new_album = Some("Backup refused".into());
    } else {
        panic!("no import dialog");
    }
    let albums = h.app.session.catalog.albums().count();
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_eq!(r["ok"], false, "refused: {r}");
    assert!(r.to_string().contains("outside the destination"), "{r}");
    assert_eq!(h.app.session.catalog.albums().count(), albums, "no album was created");
    assert!(h.app.import.is_none(), "nothing started");
    let _ = std::fs::remove_dir_all(&base);
}

/// The instant this machine reads as the tests' clock time: an undated file takes the file's
/// date in the host's zone, so a fixed epoch would file it on the day before west of UTC.
fn filed_at() -> u64 {
    lightcraft_engine::import::local_instant("2026-01-14T05:58:48").and_then(|s| u64::try_from(s).ok()).unwrap_or(0)
}

/// Import review, Copy, Folders → Custom template…: the default `{date:%Y}/{date:%Y%m%d}`
/// files copies under `2026/20260114/`, the example line shows the full destination, and a
/// template that would climb out of the destination is refused.
#[test]
fn import_copy_into_a_custom_folder_template() {
    let base = std::env::temp_dir().join(format!("lc-ui-import-tpl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (src, dest) = (base.join("card"), base.join("out"));
    std::fs::create_dir_all(&src).unwrap();
    let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[40, 3, 9, 255]; 64] };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(src.join("IMG_01.png"), png).unwrap();
    // Undated files are filed by the file's date, read in the host's zone (issue #2284), so
    // the file is pinned to the instant this machine reads as 2026-01-14T05:58:48.
    let when = std::time::UNIX_EPOCH + Duration::from_secs(filed_at());
    std::fs::File::options().write(true).open(src.join("IMG_01.png")).unwrap().set_modified(when).unwrap();
    let dest_s = dest.to_string_lossy().to_string();
    let services = crate::Services { png: None, pick_folder: Some(Box::new(move || Some(dest_s.clone()))), ..Default::default() };
    let mut session = lightcraft_engine::Session::with_demo().with_fs();
    session.clock = Box::new(|| "2026-01-14T05:58:48".to_string());
    let mut app = LightcraftApp::new(session, services);
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    let mut h = Headless::new(app, [1300.0, 1000.0], 1.0);
    let t = Duration::from_secs(10);
    let r = h.request("engine.execute", json!({"command": "file.addPhotos", "params": {"paths": [src.to_string_lossy()]}}), t);
    assert_eq!(r["result"]["scanning"], true, "{r}");
    h.settle(SETTLE);
    for id in ["button:importCopy", "button:importDest"] {
        let r = h.request("ui.clickWidget", json!({"id": id}), t);
        assert_eq!(r["ok"], true, "{id}: {r}");
    }
    if let Some(crate::state::Dialog::Import { opts }) = &mut h.app.ui.dialog {
        opts.organize = "custom".into();
        opts.folder_template = "../{date:%Y}".into();
    }
    h.step();
    // refused: the dialog stays open, nothing is imported
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_ne!(r["ok"], true, "{r}");
    assert!(h.app.import.is_none());
    let Some(crate::state::Dialog::Import { opts }) = &mut h.app.ui.dialog else { panic!("dialog closed") };
    opts.folder_template = crate::import::DEFAULT_FOLDER_TEMPLATE.into();
    let opts = opts.clone();
    let sep = std::path::MAIN_SEPARATOR;
    let example = crate::import::example_destination(&h.app, &opts).expect("example");
    assert_eq!(example, format!("{}{sep}2026{sep}20260114{sep}IMG_01.png", dest.to_string_lossy()));
    h.step();
    let r = h.request("ui.widgets", json!({}), t);
    assert!(r.to_string().contains("label:importExample"), "example shown");
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(dest.join("2026").join("20260114").join("IMG_01.png").is_file());
    let _ = std::fs::remove_dir_all(&base);
}

/// Import review, Move: an explicit choice with its explanation, the confirm button says
/// Move; the files land in the folder template, renamed, and leave the card.
#[test]
fn import_move_into_a_folder_template() {
    let base = std::env::temp_dir().join(format!("lc-ui-import-move-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (src, dest) = (base.join("card"), base.join("Photos"));
    std::fs::create_dir_all(&src).unwrap();
    for i in 0..2u8 {
        let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[40 + i, 3, 9, 255]; 64] };
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(src.join(format!("IMG_0{i}.png")), png).unwrap();
        let when = std::time::UNIX_EPOCH + Duration::from_secs(filed_at());
        std::fs::File::options().write(true).open(src.join(format!("IMG_0{i}.png"))).unwrap().set_modified(when).unwrap();
    }
    let dest_s = dest.to_string_lossy().to_string();
    let services = crate::Services { png: None, pick_folder: Some(Box::new(move || Some(dest_s.clone()))), ..Default::default() };
    let mut session = lightcraft_engine::Session::with_demo().with_fs();
    session.clock = Box::new(|| "2026-01-14T05:58:48".to_string());
    let mut app = LightcraftApp::new(session, services);
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    let mut h = Headless::new(app, [1300.0, 1000.0], 1.0);
    let t = Duration::from_secs(10);
    let r = h.request("engine.execute", json!({"command": "file.addPhotos", "params": {"paths": [src.to_string_lossy()]}}), t);
    assert_eq!(r["result"]["scanning"], true, "{r}");
    h.settle(SETTLE);
    for id in ["button:importMove", "button:importDest"] {
        let r = h.request("ui.clickWidget", json!({"id": id}), t);
        assert_eq!(r["ok"], true, "{id}: {r}");
    }
    let Some(crate::state::Dialog::Import { opts }) = &mut h.app.ui.dialog else { panic!("no import dialog") };
    assert!(opts.copy && opts.move_files, "Move chosen");
    opts.organize = "custom".into();
    opts.folder_template = crate::import::DEFAULT_FOLDER_TEMPLATE.into();
    opts.rename = "{date:%Y%m%d}_{seq:3}".into();
    let opts = opts.clone();
    let sep = std::path::MAIN_SEPARATOR;
    let example = crate::import::example_destination(&h.app, &opts).expect("example");
    assert_eq!(example, format!("{}{sep}2026{sep}20260114{sep}20260114_001.png", dest.to_string_lossy()));
    h.step();
    let r = h.request("ui.widgets", json!({}), t);
    assert!(r.to_string().contains("label:importModeHelp"), "the Move explanation is shown");
    assert!(!r.to_string().contains("check:importDng"), "no Copy as DNG when moving");
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.import.is_none(), "finished");
    let day = dest.join("2026").join("20260114");
    assert!(day.join("20260114_001.png").is_file() && day.join("20260114_002.png").is_file());
    assert_eq!(std::fs::read_dir(&src).unwrap().count(), 0, "moved off the card");
    let _ = std::fs::remove_dir_all(&base);
}

/// Import review, Copy: Tags beside the Rename field lists the template tags; clicking one
/// inserts it at the text cursor (not appended, not replacing the template).
#[test]
fn import_rename_tags_insert_at_the_cursor() {
    let dir = std::env::temp_dir().join(format!("lc-ui-import-tags-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let img = lightcraft_raster::Rgba8 { width: 8, height: 8, data: vec![[90, 3, 9, 255]; 64] };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(dir.join("IMG_0007.png"), png).unwrap();
    let lib = dir.join("lib");
    let mut session = lightcraft_engine::Session::with_demo().with_fs();
    session.open_library(&lib, false).unwrap();
    let mut app = LightcraftApp::new(session, crate::Services { png: None, ..Default::default() });
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    let mut h = Headless::new(app, [1300.0, 1000.0], 1.0);
    let t = Duration::from_secs(10);
    let r = h.request("engine.execute", json!({"command": "file.addPhotos", "params": {"paths": [dir.join("IMG_0007.png").to_string_lossy()]}}), t);
    assert_eq!(r["result"]["scanning"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "button:importCopy"}), t);
    assert_eq!(r["ok"], true, "{r}");
    if let Some(crate::state::Dialog::Import { opts }) = &mut h.app.ui.dialog {
        opts.rename = "Trip-_x".into();
    }
    // Paint the edited template before locating the Tags button in the resized dialog.
    assert!(h.settle(SETTLE), "Copy dialog layout should settle before locating Tags");
    // the cursor sits after "Trip-" (on the framework Rename field's text part, where the field keeps it)
    let id = crate::text_field::text_id(egui::Id::unique("import-rename"));
    let mut st = egui::text_edit::TextEditState::default();
    st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(5))));
    st.store(&h.view.ctx, id);
    let r = h.request("ui.clickWidget", json!({"id": "button:importRenameTags"}), t);
    assert_eq!(r["ok"], true, "{r}");
    let seq3 = lightcraft_engine::rename::TOKENS.iter().position(|x| x.tag == "{seq:3}").unwrap();
    let r = h.request("ui.clickWidget", json!({"id": format!("button:importRenameTag-{seq3}")}), t);
    assert_eq!(r["ok"], true, "{r}");
    let Some(crate::state::Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("no import dialog") };
    assert_eq!(opts.rename, "Trip-{seq:3}_x", "inserted at the cursor");
    // a second tag goes after the first (the cursor moved past it)
    let r = h.request("ui.clickWidget", json!({"id": "button:importRenameTag-0"}), t);
    assert_eq!(r["ok"], true, "{r}");
    let Some(crate::state::Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("no import dialog") };
    assert_eq!(opts.rename, "Trip-{seq:3}{name}_x");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Help ▸ About: the About, Contributors and Models tabs switch and paint (credits are
/// compiled in).
#[test]
fn about_dialog_tabs_show_the_credits() {
    // an empty library: the dialog needs no photos, and no decodes compete with other tests
    let services = crate::Services { png: None, ..Default::default() };
    let mut h = Headless::new(LightcraftApp::new(lightcraft_engine::Session::new(), services), [1300.0, 820.0], 1.0);
    let t = Duration::from_secs(10);
    let r = h.request("ui.menu.invoke", json!({"id": "app.about"}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.dialog, Some(crate::state::Dialog::About));
    let tree =
        |h: &Headless| craft::ui::runtime::inspect::recorded(&h.view.ctx, egui::Id::unique("about-app-contract")).expect("SDK About was painted");
    for (tab, evidence) in [("Models", "Models"), ("Contributors", "Contributors"), ("About", "Join the ArtCraft Discord")] {
        for _ in 0..5 {
            h.step();
        }
        let nodes = tree(&h);
        let target = nodes
            .elements
            .iter()
            .find(|node| node.facts.as_ref().is_some_and(|f| f.role == "Tab" && f.name.as_deref() == Some(tab) && f.interactive && !f.disabled))
            .unwrap_or_else(|| panic!("missing enabled SDK tab {tab}"));
        let at = target.rect.center();
        assert_eq!(h.request("ui.click", json!({"x":at.x,"y":at.y}), t)["ok"], true);
        for _ in 0..4 {
            h.step();
        }
        if tab == "Contributors" {
            // Initially the grab bag is visible. "Table" is a view selector, not the table name.
            let nodes = tree(&h);
            let at = nodes
                .elements
                .iter()
                .find(|node| node.facts.as_ref().is_some_and(|f| f.name.as_deref() == Some("Table") && f.interactive && !f.disabled))
                .expect("Table view selector")
                .rect
                .center();
            assert_eq!(h.request("ui.click", json!({"x":at.x,"y":at.y}), t)["ok"], true);
            for _ in 0..4 {
                h.step();
            }
        }
        assert!(
            tree(&h)
                .elements
                .iter()
                .any(|node| node.facts.as_ref().is_some_and(|f| f.name.as_deref() == Some(evidence) && (tab == "About" || f.role == "Table"))),
            "missing content after clicking {tab}"
        );
        assert_eq!(h.app.ui.dialog, Some(crate::state::Dialog::About));
    }
    let img = h.snapshot(SETTLE);
    assert_eq!(img.size, [1300, 820]);
    let nodes = tree(&h);
    let ok = nodes
        .elements
        .iter()
        .find(|node| node.facts.as_ref().is_some_and(|f| f.name.as_deref() == Some("OK") && f.interactive && !f.disabled))
        .expect("real SDK footer")
        .rect
        .center();
    assert_eq!(h.request("ui.click", json!({"x":ok.x,"y":ok.y}), t)["ok"], true);
    assert!(h.step_until(t, |frame| frame.app.ui.dialog.is_none()), "SDK OK closes the application dialog");
}

/// Settings ▸ Display / `app.displayProfile`: previews are shown through the monitor profile
/// (the loupe rendered for the display, thumbnails converted from sRGB, the histogram still
/// sRGB); a file that can't be used is an error, or, as the setting, reported with previews
/// left sRGB.
#[test]
fn display_profile_converts_previews() {
    use crate::render::Slot;
    let dir = std::env::temp_dir().join(format!("lightcraft-display-ui-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // The command, the saved setting and the loader must agree on the exact filename.
    let p3 = dir.join("p3.icc\u{a0}");
    std::fs::write(&p3, lightcraft_codecs::icc::write_named(lightcraft_codecs::NamedSpace::DisplayP3)).unwrap();
    let bad = dir.join("bad.icc");
    std::fs::write(&bad, b"not a profile").unwrap();
    let (p3, bad) = (p3.to_string_lossy().to_string(), bad.to_string_lossy().to_string());

    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail"}), t);
    let thumb_slot = |h: &Headless| h.app.renderer.textures.keys().copied().filter(|s| matches!(s, Slot::Thumb(_))).min_by_key(|s| format!("{s:?}"));
    let ready = |h: &Headless| {
        h.app.renderer.textures.get(&Slot::Main).is_some_and(|t| t.pixels.is_some())
            && thumb_slot(h).is_some()
            && !h.app.renderer.is_pending(Slot::Main)
    };
    assert!(h.step_until(SETTLE, ready));
    h.settle(SETTLE);
    let rgba = |c: &egui::ColorImage| lightcraft_raster::Rgba8 {
        width: c.size[0],
        height: c.size[1],
        data: c.pixels.iter().map(|p| p.to_array()).collect(),
    };
    let tex = |h: &Headless, s: Slot| rgba(h.app.renderer.textures.get(&s).and_then(crate::render::Tex::cpu_image).as_deref().unwrap());
    let thumb = thumb_slot(&h).unwrap();
    let (main0, thumb0) = (tex(&h, Slot::Main), tex(&h, thumb));
    let hist0 = h.app.renderer.textures[&Slot::Main].histogram.clone().unwrap();

    // the command loads it (and keeps it as the setting); textures are made again
    let r = h.request("engine.execute", json!({"command": "app.displayProfile", "params": {"path": p3}}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["kind"], "matrix");
    assert_eq!(h.app.ui.settings.display_profile, p3);
    let d = h.app.renderer.display().cloned().unwrap();
    assert!(h.step_until(SETTLE, |h| ready(h) && h.app.renderer.textures.contains_key(&thumb)));
    h.settle(SETTLE);
    let (main1, thumb1) = (tex(&h, Slot::Main), tex(&h, thumb));
    let mut want = thumb0.clone();
    d.profile.from_srgb(&mut want).unwrap();
    let max_diff = |a: &lightcraft_raster::Rgba8, b: &lightcraft_raster::Rgba8| {
        a.data.iter().zip(&b.data).flat_map(|(p, q)| (0..3).map(move |k| (p[k] as i32 - q[k] as i32).abs())).max().unwrap_or(0)
    };
    assert_eq!((thumb1.width, thumb1.height), (thumb0.width, thumb0.height));
    assert!(max_diff(&thumb1, &want) <= 1, "thumbnails are converted from sRGB: {}", max_diff(&thumb1, &want));
    assert_ne!(thumb1, thumb0);
    // the loupe: rendered for the display; colours sRGB holds look as they did
    assert_eq!((main1.width, main1.height), (main0.width, main0.height));
    assert_ne!(main1, main0);
    let mut main_want = main0.clone();
    d.profile.from_srgb(&mut main_want).unwrap();
    let mean = main1.data.iter().zip(&main_want.data).map(|(p, q)| (0..3).map(|k| (p[k] as f64 - q[k] as f64).abs()).sum::<f64>()).sum::<f64>()
        / (3 * main1.data.len()) as f64;
    assert!(mean < 1.5, "{mean}");
    let hist1 = h.app.renderer.textures[&Slot::Main].histogram.clone().unwrap();
    assert_eq!(hist1.total, hist0.total, "the histogram stays sRGB");

    // a bad file: an error, nothing changes
    let r = h.request("engine.execute", json!({"command": "app.displayProfile", "params": {"path": bad}}), t);
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(h.app.renderer.display_id(), Some(d.id()));
    assert_eq!(h.app.ui.settings.display_profile, p3);
    // …chosen as the setting (Settings ▸ Display), it is reported and previews go back to sRGB
    h.app.ui.settings.display_profile = bad.clone();
    h.step();
    assert!(h.app.display_error.as_deref().is_some_and(|e| e.contains("not a valid ICC profile")), "{:?}", h.app.display_error);
    assert_eq!(h.app.renderer.display_id(), None);
    // the Display tab shows it
    let r = h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "display"}}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    // none: sRGB again
    let r = h.request("engine.execute", json!({"command": "app.displayProfile", "params": {"path": null}}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert!(r["result"]["path"].is_null());
    assert!(h.app.ui.settings.display_profile.is_empty() && h.app.display_error.is_none());
    assert!(h.step_until(SETTLE, |h| ready(h) && h.app.renderer.textures.contains_key(&thumb)));
    h.settle(SETTLE);
    assert_eq!(tex(&h, thumb), thumb0, "back to the sRGB thumbnail");
    let _ = std::fs::remove_dir_all(&dir);
}

/// With no profile chosen, previews follow the profile of the screen showing the window (the
/// host's `screen_profile`: macOS doesn't colour-manage the window, issue #787), read again so
/// a move to another screen is followed. A chosen profile wins; choosing none goes back to the
/// screen's at once; a screen without a profile is sRGB.
#[test]
fn previews_follow_the_screen_profile_while_none_is_chosen() {
    use lightcraft_codecs::{NamedSpace, icc::write_named};
    use std::sync::{Arc, Mutex};
    let id = |space| lightcraft_engine::display::Display::from_bytes("", &write_named(space)).unwrap().id();
    let dir = std::env::temp_dir().join(format!("lightcraft-screen-profile-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let chosen = dir.join("prophoto.icc");
    std::fs::write(&chosen, write_named(NamedSpace::ProPhoto)).unwrap();
    let chosen = chosen.to_string_lossy().to_string();

    let screen = Arc::new(Mutex::new(Some(write_named(NamedSpace::DisplayP3))));
    let mut h = demo([1000.0, 700.0]);
    let read = screen.clone();
    h.app.services.screen_profile = Some(crate::ScreenProfile::Poll(Box::new(move || read.lock().unwrap().clone().map(Arc::new))));
    let t = Duration::from_secs(10);
    h.step();
    assert_eq!(h.app.renderer.display_id(), Some(id(NamedSpace::DisplayP3)), "the screen's profile");
    let r = h.request("engine.execute", json!({"command": "app.displayProfile", "params": {}}), t);
    assert_eq!((r["result"]["screen"].clone(), r["result"]["path"].clone()), (json!(true), Value::Null), "{r}");
    assert!(h.app.ui.settings.display_profile.is_empty(), "nothing is saved as the setting");

    // the window moves to another screen
    *screen.lock().unwrap() = Some(write_named(NamedSpace::AdobeRgb));
    assert!(h.step_until(SETTLE, |h| h.app.renderer.display_id() == Some(id(NamedSpace::AdobeRgb))));

    // a chosen profile wins over the screen's
    let r = h.request("engine.execute", json!({"command": "app.displayProfile", "params": {"path": chosen}}), t);
    assert_eq!(r["ok"], true, "{r}");
    *screen.lock().unwrap() = Some(write_named(NamedSpace::DisplayP3));
    for _ in 0..90 {
        h.step();
    }
    assert_eq!(h.app.renderer.display_id(), Some(id(NamedSpace::ProPhoto)));

    // none chosen again: the screen's profile, at once
    let r = h.request("engine.execute", json!({"command": "app.displayProfile", "params": {"path": null}}), t);
    assert_eq!(r["result"]["screen"], true, "{r}");
    assert_eq!(h.app.renderer.display_id(), Some(id(NamedSpace::DisplayP3)));

    // a screen without a profile: sRGB
    *screen.lock().unwrap() = None;
    assert!(h.step_until(SETTLE, |h| h.app.renderer.display_id().is_none()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pushed_screen_profiles_follow_the_display_setting() {
    use lightcraft_codecs::{NamedSpace, icc::write_named};
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    let dir = std::env::temp_dir().join(format!("lightcraft-screen-profile-watch-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let chosen = dir.join("prophoto.icc");
    std::fs::write(&chosen, write_named(NamedSpace::ProPhoto)).unwrap();
    let chosen = chosen.to_string_lossy().into_owned();
    let profile: Rc<RefCell<Option<Arc<Vec<u8>>>>> = Rc::new(RefCell::new(None));
    let modes: Rc<RefCell<Vec<bool>>> = Rc::new(RefCell::new(Vec::new()));
    let mut h = demo([1000.0, 700.0]);
    h.app.ui.settings.display_profile = chosen.clone();
    h.app.services.screen_profile = Some(crate::ScreenProfile::Watch(Box::new({
        let (profile, modes) = (Rc::clone(&profile), Rc::clone(&modes));
        move |automatic| {
            let mut modes = modes.borrow_mut();
            if modes.last() != Some(&automatic) {
                modes.push(automatic);
            }
            if !automatic {
                profile.borrow_mut().take();
            }
            RefCell::borrow(&profile).clone()
        }
    })));
    h.step();
    assert_eq!(*RefCell::borrow(&modes), [false], "an explicit profile from preferences never enables the watcher");
    let explicit = h.app.renderer.display_id().unwrap();

    h.app.ui.settings.display_profile.clear();
    h.step();
    assert_eq!(*RefCell::borrow(&modes), [false, true]);
    assert!(h.app.renderer.display_id().is_none(), "sRGB while the watcher starts");
    *profile.borrow_mut() = Some(Arc::new(write_named(NamedSpace::DisplayP3)));
    h.step();
    let automatic = h.app.renderer.display_id().unwrap();
    assert_ne!(automatic, explicit);

    let reply = h.app.run("app.displayProfile", json!({"path": null})).unwrap();
    assert_eq!(reply["screen"], true, "choosing automatic again retains the live snapshot");
    assert_eq!(h.app.renderer.display_id(), Some(automatic));
    h.app.run("app.displayProfile", json!({"path": chosen})).unwrap();
    assert_eq!(*RefCell::borrow(&modes), [false, true, false], "the command pauses the watcher immediately");
    assert_eq!(h.app.renderer.display_id(), Some(explicit));
    h.app.run("app.displayProfile", json!({"path": null})).unwrap();
    assert_eq!(*RefCell::borrow(&modes), [false, true, false, true]);
    assert!(h.app.renderer.display_id().is_none(), "re-enabling discards the earlier profile");
    *profile.borrow_mut() = Some(Arc::new(write_named(NamedSpace::DisplayP3)));
    h.step();
    assert_eq!(h.app.renderer.display_id(), Some(automatic));
    *profile.borrow_mut() = None;
    h.step();
    assert!(h.app.renderer.display_id().is_none(), "profile removal returns to sRGB");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Settings (⌘,): tabs switch, app settings change the UI state, library settings go through
/// the engine; the delete confirmation guards ⌫.
#[test]
fn settings_dialog_by_keyboard_and_clicks() {
    let mut h = demo([1300.0, 820.0]);
    let t = Duration::from_secs(10);
    let r = h.request("ui.key", json!({"key": ",", "cmd": true}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.dialog, Some(crate::state::Dialog::Settings { tab: "general".into() }));
    for tab in ["import", "performance", "display", "interface", "general"] {
        let r = h.request("ui.clickWidget", json!({"id": format!("button:settingsTab-{tab}")}), t);
        assert_eq!(r["ok"], true, "{tab}: {r}");
        assert_eq!(h.app.ui.dialog, Some(crate::state::Dialog::Settings { tab: tab.into() }));
    }
    // General: confirm before delete (on by default), startup view
    assert!(h.app.ui.settings.confirm_delete);
    h.request("ui.clickWidget", json!({"id": "check:settings.confirmDelete"}), t);
    assert!(!h.app.ui.settings.confirm_delete);
    h.request("ui.clickWidget", json!({"id": "check:settings.confirmDelete"}), t);
    assert!(h.app.ui.settings.confirm_delete);
    h.request("ui.clickWidget", json!({"id": "button:settingsStartup-2"}), t);
    assert_eq!(h.app.ui.settings.startup_view, crate::state::StartupView::Detail);
    // Interface: filmstrip names off, grid badges always
    h.request("ui.clickWidget", json!({"id": "button:settingsTab-interface"}), t);
    // Appearance cards (one row per theme, with its favorite star) sit above these controls;
    // scroll the compact settings viewport past them.
    h.request("ui.hoverWidget", json!({"id": "radio:theme-charcoal"}), t);
    h.request("ui.scroll", json!({"dy": -700.0}), t);
    for _ in 0..4 {
        h.step();
    }
    h.app.ui.settings.film_names = true; // not the default: the click turns it off
    h.request("ui.clickWidget", json!({"id": "check:settings.filmNames"}), t);
    assert!(!h.app.ui.settings.film_names);
    h.request("ui.clickWidget", json!({"id": "button:settingsGridBadges-1"}), t);
    assert_eq!(h.app.ui.settings.grid_badges, crate::state::GridBadges::Always);
    // Back to the top of the tab, deterministically: a large wheel delta clamps the scroll
    // offset to 0 no matter how tall the appearance cards are (the -700 wheel above animates,
    // so undoing it by an equal and opposite delta can leave a residual offset on fonts whose
    // metrics differ — FreeBSD's, for one — which would clip the rows at the top of the
    // next tab).
    h.request("ui.scroll", json!({"dy": 100000.0}), t);
    for _ in 0..4 {
        h.step();
    }
    // Performance: the thumbnail cache size goes to the library preferences
    h.request("ui.clickWidget", json!({"id": "button:settingsTab-performance"}), t);
    h.request("ui.clickWidget", json!({"id": "button:settingsCache-0"}), t);
    assert_eq!(h.app.session.cache_mb, 512);
    h.request("ui.clickWidget", json!({"id": "button:settingsPreview-3"}), t);
    assert_eq!(h.app.ui.settings.preview_limit, 3840);
    {
        // the memory budget is process-wide: this test's turn to change it, and it goes back
        // to what it was (not the default) when the guard drops, also on a failed assertion
        // (issue #3065). The change lasts these few frames.
        use lightcraft_engine::memory::{budget, cache_share, default_budget};
        let _budget = crate::test_budget::BudgetGuard::hold();
        // the session's own share, set apart from the 1024 MB choice's: only the command
        // changes it, whatever another test does to the process-wide budget
        h.app.session.media.set_budget(cache_share(1024 << 20) + (1 << 20));
        h.request("ui.clickWidget", json!({"id": "button:settingsMemory-2"}), t);
        assert_eq!(h.app.ui.settings.memory_mb, 1024);
        h.step();
        assert_eq!(h.app.session.media.budget(), cache_share(1024 << 20), "the session's caches follow");
        assert_eq!(budget(), 1024 << 20, "applied through app.memoryBudget");
        h.request("ui.clickWidget", json!({"id": "button:settingsMemory-0"}), t);
        h.step();
        // automatic sends `mb: 0`: the engine's own default, not rounded to a whole MB (#3072)
        let automatic = default_budget();
        assert_eq!(h.app.session.media.budget(), cache_share(automatic), "back to automatic");
        assert_eq!(budget(), automatic, "back to automatic");
    }
    // Import: per-camera defaults
    h.request("ui.clickWidget", json!({"id": "button:settingsTab-import"}), t);
    h.request("ui.clickWidget", json!({"id": "check:settings.perCamera"}), t);
    assert!(h.app.session.import_defaults.per_camera);
    let img = h.snapshot(SETTLE);
    assert_eq!(img.size, [1300, 820]);
    // Escape closes; ⌫ now asks first
    h.request("ui.key", json!({"key": "escape"}), t);
    assert_eq!(h.app.ui.dialog, None);
    let active = h.app.session.active().unwrap();
    h.request("ui.key", json!({"key": "delete"}), t);
    assert_eq!(h.app.ui.dialog, Some(crate::state::Dialog::ConfirmDelete { count: 1 }));
    assert!(!h.app.session.catalog.photo(active).unwrap().deleted);
    let r = h.request("ui.dialog.confirm", json!({}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.session.catalog.photo(active).unwrap().deleted);
    // app settings survive a save/load round trip of the UI state (ui.json)
    let saved = serde_json::to_string(&h.app.ui).unwrap();
    let back = serde_json::from_str::<crate::UiState>(&saved).unwrap().sanitized();
    assert_eq!(back.settings, h.app.ui.settings);
    assert_eq!(back.view, crate::state::ViewMode::Detail, "startup view applied on load");
    h.settle(SETTLE);
}

#[test]
fn composition_grid_tracks_the_photo_without_editing_it_or_replacing_crop_guides() {
    // Inspect the lines themselves. A guide at one third of the *visible* area would slip
    // across the photo when panning. A second stroke may outline a guide for contrast.
    fn thirds(h: &Headless) -> bool {
        let r = h.app.image_rect.unwrap();
        let close = |a: f32, b: f32| (a - b).abs() < 2.0;
        [1.0 / 3.0, 2.0 / 3.0].into_iter().all(|f| {
            let q = r.min + r.size() * f;
            let mut vertical = false;
            let mut horizontal = false;
            for shape in &h.view.shapes {
                if let egui::Shape::LineSegment { points: [a, b], .. } = &shape.shape {
                    vertical |= close(a.x, q.x) && close(b.x, q.x) && close(a.y, r.top()) && close(b.y, r.bottom());
                    horizontal |= close(a.y, q.y) && close(b.y, q.y) && close(a.x, r.left()) && close(b.x, r.right());
                }
            }
            vertical && horizontal
        })
    }

    let mut h = demo([1100.0, 740.0]);
    let ids = h.app.session.visible_cloned();
    h.app.run("library.select", json!({"ids": [ids[0].0, ids[1].0]})).unwrap();
    h.app.run("view.detail", json!({})).unwrap();
    h.settle(SETTLE);
    let id = h.app.session.active().unwrap();
    let before = h.app.session.catalog.photo(id).unwrap().clone();
    let undo = h.app.session.undo.len();
    let cmd = "view.compositionGrid";
    assert!(!thirds(&h));
    let reply = h.request("engine.execute", json!({"command": cmd}), SETTLE);
    assert_eq!(reply["result"]["on"], true, "{reply}");
    h.step();
    assert!(thirds(&h));
    assert_eq!(crate::menus::menubar::checked(&h.app, cmd), Some(true));
    assert!(h.app.run(cmd, json!({"on": "yes"})).is_err());
    let fit = h.app.image_rect.unwrap();
    h.app.run("view.navigate", json!({"zoom": {"percent": 125}, "pan": [0.42, 0.6]})).unwrap();
    h.settle(SETTLE);
    assert_ne!(h.app.image_rect, Some(fit));
    assert!(thirds(&h), "the guides follow the zoomed and panned photo");

    h.app.ui.crop_overlay = crate::state::CropOverlay::None;
    h.app.run("panel.crop", json!({})).unwrap();
    h.settle(SETTLE);
    assert!(!thirds(&h), "Crop has its own guides");
    h.app.run("panel.crop", json!({})).unwrap();
    h.app.run("view.survey", json!({})).unwrap();
    h.settle(SETTLE);
    assert!(thirds(&h), "Survey draws guides on the photo inside its tile");
    h.app.run(cmd, json!({"on": false})).unwrap();
    h.step();
    assert!(!thirds(&h));
    let after = h.app.session.catalog.photo(id).unwrap();
    assert_eq!(after.develop, before.develop);
    assert_eq!(after.history.len(), before.history.len());
    assert_eq!(h.app.session.undo.len(), undo);
}

/// F: full-screen preview (arrows step, I cycles the info overlay, Esc exits); ⌘I cycles the
/// overlay in Detail; ⇧⌘F (⌃⌘F on macOS) asks the host for window full screen.
#[test]
fn full_screen_preview_and_info_overlay_by_keyboard() {
    use crate::state::InfoOverlay;
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    let vis: Vec<u64> = h.app.session.visible_cloned().iter().map(|p| p.0).collect();
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [vis[0]]}}), t);
    h.request("ui.key", json!({"key": "f"}), t);
    assert!(h.app.ui.fullscreen);
    h.request("ui.key", json!({"key": "right"}), t);
    assert_eq!(h.app.session.active().map(|p| p.0), Some(vis[1]));
    let right = h.app.ui.right;
    h.request("ui.key", json!({"key": "i"}), t);
    assert_eq!(h.app.ui.info_overlay, InfoOverlay::Basic);
    assert_eq!(h.app.ui.right, right, "I doesn't open the Info panel in full screen");
    let img = h.snapshot(SETTLE);
    // no chrome: the frame's corners are black
    for (x, y) in [(2usize, 2usize), (997, 2), (2, 697), (997, 697)] {
        let c = img.pixels[y * 1000 + x];
        assert!(c.r() < 8 && c.g() < 8 && c.b() < 8, "({x},{y}) = {c:?}");
    }
    assert!(h.app.widgets.iter().any(|(w, _)| w == "canvas:infoOverlay"));
    h.request("ui.key", json!({"key": "escape"}), t);
    assert!(!h.app.ui.fullscreen);
    assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid, "Esc leaves full screen only, back to where it was entered");
    h.request("ui.set", json!({"view": "detail"}), t);
    h.request("ui.key", json!({"key": "i", "cmd": true}), t);
    assert_eq!(h.app.ui.info_overlay, InfoOverlay::Exposure);
    h.request("ui.key", json!({"key": "i", "cmd": true}), t);
    assert_eq!(h.app.ui.info_overlay, InfoOverlay::Off);
    // ⌃⌘F on macOS (the system's key), ⇧⌘F elsewhere
    let window_full_screen = json!({"key": "f", "cmd": true, "ctrl": cfg!(target_os = "macos"), "shift": !cfg!(target_os = "macos")});
    h.request("ui.key", window_full_screen.clone(), t);
    assert!(h.app.window_is_fullscreen);
    h.request("ui.key", window_full_screen, t);
    assert!(!h.app.window_is_fullscreen);
    h.settle(SETTLE);
}

/// #911 (toast labels only): cycling the overlay announces each mode in the UI language.
#[test]
fn info_overlay_toasts_are_painted_in_the_users_language() {
    use crate::i18n::Locale;

    struct RestoreLanguage(Locale);
    impl Drop for RestoreLanguage {
        fn drop(&mut self) {
            crate::i18n::set_language(self.0);
        }
    }
    let _restore = RestoreLanguage(crate::i18n::language());
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    assert_eq!(h.request("ui.set", json!({"view": "detail", "infoOverlay": "off"}), t)["ok"], true);
    for (command, locale) in [("app.language.german", Locale::De), ("app.language.french", Locale::Fr), ("app.language.english", Locale::En)] {
        assert_eq!(h.request("engine.execute", json!({"command": command}), t)["ok"], true);
        assert_eq!(h.app.ui.language, locale);
        assert_eq!(crate::i18n::language(), locale);
        for (mode, key) in [("basic", "Info Overlay: File"), ("exposure", "Info Overlay: Exposure"), ("off", "Info Overlay Off")] {
            let expected = locale.tr(key);
            assert_eq!(h.request("ui.key", json!({"key": "i", "cmd": true}), t)["ok"], true);
            assert_eq!(serde_json::to_value(h.app.ui.info_overlay).unwrap(), json!(mode));
            assert_eq!(h.app.ui.toast.as_ref().expect("overlay toast").0, expected);
            h.step();
            let painted = h.painted_text();
            assert!(painted.iter().any(|text| text == expected), "{painted:?}");
        }
    }
}

/// ⌘J opens View ▸ Loupe Overlay ▸ View Options…; its menus choose Info 1's and Info 2's lines, Use Defaults puts
/// them back, and `view.viewOptions` sets them for an agent (refusing a line it doesn't know).
#[test]
fn view_options_choose_the_info_overlay_lines() {
    use crate::state::{LoupeInfo, LoupeInfoField as F};
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail"}), t);
    assert_eq!(h.request("ui.key", json!({"key": "j", "cmd": true}), t)["ok"], true);
    assert_eq!(h.app.ui.dialog, Some(crate::state::Dialog::ViewOptions));
    h.step();
    assert_eq!(h.request("ui.clickWidget", json!({"id": "combo:viewOptionsInfo1Line2"}), t)["ok"], true);
    h.step();
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:viewOptionsInfo1Line2-lens"}), t)["ok"], true);
    h.step();
    assert_eq!(h.app.ui.settings.loupe_info.info1, [F::FileName, F::Lens, F::Dimensions]);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:viewOptionsDefaults1"}), t)["ok"], true);
    h.step();
    assert_eq!(h.app.ui.settings.loupe_info.info1, LoupeInfo::INFO1);

    let r = h.request("engine.execute", json!({"command": "view.viewOptions", "params": {"info2": ["camera", "none", "fileName"]}}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.settings.loupe_info.info2, [F::Camera, F::None, F::FileName]);
    let r = h.request("engine.execute", json!({"command": "view.viewOptions", "params": {"info2": ["rating", "none", "none"]}}), t);
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(h.app.ui.settings.loupe_info.info2, [F::Camera, F::None, F::FileName], "a refused change changes nothing");
}

/// View Options' Show Briefly When Photo Changes: a tick box under each Info (ticking one
/// unticks the other) and `view.viewOptions {briefly}`; with the overlay off, the loupe shows
/// the chosen Info after → changes the photo, and hides it again a few seconds later.
#[test]
fn show_briefly_when_photo_changes_in_view_options() {
    use crate::state::{BRIEF_INFO_SECS, InfoOverlay};
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail"}), t);
    assert_eq!(h.request("ui.key", json!({"key": "j", "cmd": true}), t)["ok"], true);
    h.step();
    assert_eq!(h.request("ui.clickWidget", json!({"id": "check:viewOptions.briefly2"}), t)["ok"], true);
    h.step();
    assert_eq!(h.app.ui.settings.loupe_info.briefly, InfoOverlay::Exposure);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "check:viewOptions.briefly1"}), t)["ok"], true);
    h.step();
    assert_eq!(h.app.ui.settings.loupe_info.briefly, InfoOverlay::Basic, "one Info at most");
    h.app.ui.dialog = None;
    h.step();

    let overlay = |h: &Headless| h.app.widgets.iter().any(|(w, _)| w == "canvas:infoOverlay");
    assert_eq!(h.app.ui.info_overlay, InfoOverlay::Off);
    h.time += BRIEF_INFO_SECS + 1.0;
    h.step();
    h.step();
    assert!(!overlay(&h), "hidden once the time has passed");
    let before = h.app.session.active();
    h.request("ui.key", json!({"key": "right"}), t);
    assert_ne!(h.app.session.active(), before);
    h.step();
    assert!(overlay(&h), "shown after → changes the photo");
    h.time += BRIEF_INFO_SECS + 1.0;
    h.step();
    h.step();
    assert!(!overlay(&h), "and hidden again");

    let r = h.request("engine.execute", json!({"command": "view.viewOptions", "params": {"briefly": "off"}}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["loupeInfo"]["briefly"], "off", "{r}");
    h.request("ui.key", json!({"key": "right"}), t);
    h.step();
    assert!(!overlay(&h), "off: nothing shows when the photo changes");
    let r = h.request("engine.execute", json!({"command": "view.viewOptions", "params": {"briefly": "info3"}}), t);
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(h.app.ui.settings.loupe_info.briefly, InfoOverlay::Off, "a refused change changes nothing");
}

#[test]
fn click_zoom_numeric_patch_selects_fixed_unless_overridden() {
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    for (patch, expected) in [(json!({"clickZoom": 200, "clickZoomLastUsed": true}), json!("lastUsed")), (json!({"clickZoom": 200}), json!(2))] {
        let reply = h.request("ui.set", patch, t);
        assert_eq!(reply["ok"], true, "{reply}");
        assert_eq!(h.app.run("view.clickZoom", json!({})).unwrap()["ratio"], expected);
    }
}

/// A click on the image zooms to the chosen click-zoom ratio (1:1 by default), animating the
/// loupe while rendering once at the final size; Z uses the same ratio; a second click returns to Fit.
#[test]
fn click_zoom_ratio_animates() {
    use crate::render::Slot;
    use crate::state::Zoom;
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "none"}), t);
    h.settle(SETTLE);
    assert_eq!(h.app.ui.click_zoom_mode(), crate::state::ClickZoom::Fixed(100), "1:1 by default");
    let r = h.request("engine.execute", json!({"command": "view.clickZoom", "params": {"ratio": 3}}), t);
    assert_eq!(r["result"]["ratio"], 3, "{r}");
    let r = h.request("engine.execute", json!({"command": "view.clickZoom", "params": {"ratio": 5}}), t);
    assert_ne!(r["ok"], true, "{r}");
    let fit = h.app.image_rect.unwrap();
    h.request("ui.clickWidget", json!({"id": "canvas:image", "fx": 0.5, "fy": 0.5}), t);
    assert_eq!(h.app.ui.zoom, Zoom::Percent(300.0));
    assert!(h.app.ui.zoom_anim, "animation started");
    // every animation frame asks for the same (final-size) render
    let mut keys = std::collections::HashSet::new();
    for _ in 0..40 {
        h.step();
        keys.extend(h.app.renderer.wanted(Slot::Main));
        if !h.app.ui.zoom_anim {
            break;
        }
    }
    assert_eq!(keys.len(), 1, "one render for the whole animation: {keys:?}");
    h.settle(SETTLE);
    assert!(!h.app.ui.zoom_anim, "animation finished");
    assert!(h.app.image_rect.unwrap().width() > fit.width());
    h.request("ui.clickWidget", json!({"id": "canvas:image", "fx": 0.5, "fy": 0.5}), t);
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    // Z zooms to the same ratio as a click
    h.request("ui.key", json!({"key": "z"}), t);
    assert_eq!(h.app.ui.zoom, Zoom::Percent(300.0));
    h.request("ui.key", json!({"key": "z"}), t);
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    h.settle(SETTLE);
}

/// A hover preview gets the loupe's display fit: it is the size the photo is drawn at, as the
/// loupe render is, not a preview-level render the GPU shrinks.
#[test]
fn a_hover_preview_is_fitted_to_the_drawn_size() {
    use crate::render::Slot;
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail"}), t);
    h.request("engine.execute", json!({"command": "panel.profiles"}), t);
    h.settle(SETTLE);
    h.step_until(SETTLE, |h| !h.app.renderer.is_pending(Slot::Main));
    let r = h.request("ui.hoverWidget", json!({"id": "profileCell:lc.vivid"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.step_until(SETTLE, |h| h.app.loupe_shown.map(|l| l.1) == Some("hover"));
    let size = |s: Slot| h.app.renderer.textures.get(&s).map(|t| t.size);
    let (main, hover) = (size(Slot::Main).expect("loupe render"), size(Slot::Hover).expect("hover render"));
    assert!(main[0].max(main[1]) < lightcraft_engine::SourceLevel::Preview.max_edge(), "the loupe render is fitted: {main:?}");
    assert!(hover[0].abs_diff(main[0]) <= 1 && hover[1].abs_diff(main[1]) <= 1, "hover {hover:?} vs loupe {main:?}");
}

/// Zoomed in under a window render, the hidden whole-frame render stays canvas-sized instead of
/// rising to the preview level.
#[test]
fn a_zoomed_view_keeps_its_whole_frame_render_canvas_sized() {
    use crate::render::Slot;
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "none"}), t);
    h.settle(SETTLE);
    h.request("ui.clickWidget", json!({"id": "canvas:image", "fx": 0.5, "fy": 0.5}), t);
    h.settle(SETTLE);
    assert_eq!(h.app.ui.zoom, crate::state::Zoom::Percent(100.0));
    h.step_until(SETTLE, |h| !h.app.renderer.is_pending(Slot::Main));
    let main = h.app.renderer.textures.get(&Slot::Main).expect("whole-frame render").size;
    assert!(main[0].max(main[1]) < lightcraft_engine::SourceLevel::Preview.max_edge(), "{main:?}");
}

#[test]
fn trackpad_navigation_keeps_the_image_cursor_between_events() {
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "none", "filmstrip": false}), t);
    h.request("engine.execute", json!({"command": "view.zoom100"}), t);
    h.settle(SETTLE);
    let anchor = h.app.canvas_rect.unwrap().center();
    h.request("ui.move", json!({"x": anchor.x, "y": anchor.y}), t);
    for (tool, expected) in [
        ("", egui::CursorIcon::Grab),
        ("wbPicker", egui::CursorIcon::Crosshair),
        ("mixerPicker", egui::CursorIcon::Crosshair),
        ("colorRange", egui::CursorIcon::Crosshair),
        ("pointColor", egui::CursorIcon::Crosshair),
        ("negBase", egui::CursorIcon::Crosshair),
        ("negGray", egui::CursorIcon::Crosshair),
        ("tat:curve", egui::CursorIcon::ResizeVertical),
    ] {
        h.app.ui.tool = tool.into();
        for event in [
            None,
            Some(egui::Event::Zoom(1.01)),
            None,
            Some(egui::Event::Zoom(1.01)),
            Some(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(10.0, -10.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::NONE,
            }),
            None,
        ] {
            let raw = HeadlessView::raw_input(h.size, h.pixels_per_point, h.time, event.into_iter().collect());
            let mut cursor = egui::CursorIcon::Default;
            h.view.run(raw, |ui| {
                h.app.logic(ui.ctx());
                h.app.ui(ui);
                cursor = ui.ctx().output(|output| output.cursor_icon);
            });
            h.time += FRAME_DT;
            assert_eq!(cursor, expected, "cursor changed between navigation events with tool {tool:?}");
        }
    }
}

#[test]
fn trackpad_pinch_anchors_fractional_zoom_and_scroll_pans() {
    use crate::state::Zoom;
    let mut h = demo([1000.0, 700.0]);
    h.pixels_per_point = 2.0;
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "none", "leftPanel": false, "filmstrip": false}), t);
    h.request("engine.execute", json!({"command": "view.zoom100"}), t);
    h.settle(SETTLE);
    let before = h.app.image_rect.unwrap();
    let anchor = h.app.canvas_rect.unwrap().center() + egui::vec2(30.0, -20.0);
    h.request("ui.move", json!({"x": anchor.x, "y": anchor.y}), t);
    let point = (anchor - before.min) / before.size();
    h.request("ui.zoom", json!({"factor": 1.001}), t);
    let after = h.app.image_rect.unwrap();
    assert!((after.width() / before.width() - 1.001).abs() < 0.00001);
    assert!(((anchor - after.min) / after.size() - point).length() < 0.00001, "point under pointer moved");
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(p) if (p - 100.1).abs() < 0.001), "{:?}", h.app.ui.zoom);
    assert!(!h.app.ui.zoom_anim, "pinch follows the fingers immediately");

    h.request("ui.scroll", json!({"dx": 40.0, "dy": -30.0}), t);
    for _ in 0..40 {
        h.step();
    }
    let panned = h.app.image_rect.unwrap();
    assert!(panned.left() > after.left() && panned.top() < after.top(), "two-finger pan must move both axes");
    h.request("ui.scroll", json!({"dx": 100000.0, "dy": -100000.0}), t);
    for _ in 0..40 {
        h.step();
    }
    let edge = h.app.image_rect.unwrap();
    let area = h.app.canvas_rect.unwrap().shrink(24.0);
    assert!((edge.left() - area.left()).abs() < 0.01 && (edge.bottom() - area.bottom()).abs() < 0.01, "{edge:?} vs {area:?}");

    h.request("ui.zoom", json!({"factor": 1e20}), t);
    assert_eq!(h.app.ui.zoom, Zoom::Percent(crate::state::MAX_ZOOM));
    h.request("ui.zoom", json!({"factor": 0.000001}), t);
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    assert_eq!(h.app.ui.pan, (0.5, 0.5));
    // Panel / toolbar gestures must not move the image.
    h.request("ui.move", json!({"x": 10, "y": 10}), t);
    h.request("ui.zoom", json!({"factor": 2}), t);
    h.request("ui.scroll", json!({"dx": 100, "dy": 100}), t);
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    assert_eq!(h.app.ui.pan, (0.5, 0.5));
}

#[test]
fn primary_pan_keeps_its_region_until_motion_settles() {
    use crate::region::{HOLD_SECS, SNAP};
    use crate::render::Slot;

    let mut h = demo([1100.0, 650.0]);
    let setup = h.request("ui.set", json!({"view": "detail", "right": "none", "leftPanel": false, "filmstrip": false}), Duration::from_secs(10));
    assert_eq!(setup["ok"], true, "{setup}");
    h.app.run("view.navigate", json!({"zoom": {"percent": 100.0}, "pan": [0.5, 0.5]})).unwrap();
    assert!(h.step_until(SETTLE, |h| h.app.region_view.is_some() && !h.app.renderer.is_pending(Slot::Region)));
    let first = h.app.region_view.unwrap();
    assert_eq!(h.app.renderer.textures.get(&Slot::Region).map(|tex| tex.key), Some(first.key));

    let canvas = h.app.canvas_rect.unwrap();
    let start = canvas.center() - egui::vec2(canvas.width() * 0.28, 0.0);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    h.events.push(egui::Event::PointerMoved(start));
    h.step();
    h.events.push(button(start, true));
    h.step();
    let start_left = h.app.image_rect.unwrap().left();
    let mut at = start;
    for _ in 0..6 {
        at.x += canvas.width() * 0.56 / 6.0;
        h.time += HOLD_SECS / 4.0;
        h.events.push(egui::Event::PointerMoved(at));
        h.step();
        h.step();
        assert_eq!(h.app.renderer.wanted(Slot::Region), Some(first.key), "a moving pan requested an intermediate region");
    }
    assert!(h.app.image_rect.unwrap().left() - start_left > (2 * SNAP) as f32, "the drag must cross region grid boundaries");
    h.events.push(button(at, false));
    h.step();
    assert_eq!(h.app.renderer.wanted(Slot::Region), Some(first.key));

    h.time += HOLD_SECS;
    assert!(
        h.step_until(SETTLE, |h| {
            h.app.region_view.is_some_and(|view| {
                view.window.x < first.window.x && h.app.renderer.textures.get(&Slot::Region).is_some_and(|tex| tex.key == view.key)
            })
        }),
        "the sharp region did not follow the settled pan"
    );
}

#[test]
fn mouse_wheel_zooms_the_loupe_with_and_without_ctrl() {
    use crate::state::Zoom;
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "none", "leftPanel": false, "filmstrip": false}), t);
    h.settle(SETTLE);
    for (unit, y, modifiers) in [
        (egui::MouseWheelUnit::Line, 1.0, egui::Modifiers::NONE),
        (egui::MouseWheelUnit::Line, 1.0, egui::Modifiers::CTRL),
        (egui::MouseWheelUnit::Point, 50.0, egui::Modifiers::CTRL),
    ] {
        h.request("ui.set", json!({"zoom": "fit", "pan": [0.5, 0.5]}), t);
        h.request("ui.hoverWidget", json!({"id": "canvas:image"}), t);
        h.app.synthetic.push(egui::Event::MouseWheel {
            unit,
            delta: egui::vec2(0.0, y),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers,
        });
        for _ in 0..10 {
            h.step();
        }
        assert!(matches!(h.app.ui.zoom, Zoom::Percent(_)), "wheel {unit:?} {modifiers:?} must zoom in, got {:?}", h.app.ui.zoom);
    }
}

#[test]
fn trackpad_navigation_works_in_tools_compare_reference_and_before_after() {
    use crate::state::Zoom;
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "leftPanel": false, "filmstrip": false}), t);
    h.settle(SETTLE);
    let active = h.app.session.active().unwrap();
    let settings = h.app.session.catalog.photo(active).unwrap().develop.clone();
    for right in ["crop", "masking", "remove", "redEye", "none"] {
        h.request("ui.set", json!({"right": right, "zoom": "fit", "pan": [0.5, 0.5]}), t);
        h.request("ui.hoverWidget", json!({"id": "canvas:image"}), t);
        h.request("ui.zoom", json!({"factor": 2}), t);
        assert!(matches!(h.app.ui.zoom, Zoom::Percent(_)), "pinch in {right}");
        assert_eq!(h.app.session.catalog.photo(active).unwrap().develop, settings, "navigation must not edit the photo");
    }
    h.request("ui.set", json!({"fullscreen": true, "zoom": "fit"}), t);
    h.request("ui.hoverWidget", json!({"id": "canvas:image"}), t);
    h.request("ui.zoom", json!({"factor": 2}), t);
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(_)), "full-screen pinch");

    h.request("ui.set", json!({"fullscreen": false, "zoom": "fit", "beforeAfter": "sideBySide"}), t);
    let canvas = h.app.canvas_rect.unwrap();
    h.request("ui.move", json!({"x": canvas.left() + canvas.width() * 0.25, "y": canvas.center().y}), t);
    h.request("ui.zoom", json!({"factor": 2}), t);
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(_)), "pinch over the Before pane");
    let detail_zoom = h.app.ui.zoom;

    h.request("ui.set", json!({"beforeAfter": "off", "zoom": "fit"}), t);
    h.request("engine.execute", json!({"command": "view.compare"}), t);
    // The left Compare pane must navigate too; zoom/pan are shared with the right pane.
    let canvas = h.app.canvas_rect.unwrap();
    h.request("ui.move", json!({"x": canvas.left() + canvas.width() * 0.25, "y": canvas.center().y}), t);
    h.request("ui.zoom", json!({"factor": 3}), t);
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(_)), "Compare pinch");
    let pan = h.app.ui.pan;
    h.request("ui.scroll", json!({"dx": -50, "dy": -50}), t);
    assert_ne!(h.app.ui.pan, pan, "Compare pan");

    h.request("ui.set", json!({"zoom": "fit", "pan": [0.5, 0.5]}), t);
    let reply = h.request("engine.execute", json!({"command": "view.reference"}), t);
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(h.app.ui.view, crate::state::ViewMode::Reference);
    h.request("ui.move", json!({"x": canvas.left() + canvas.width() * 0.25, "y": canvas.center().y}), t);
    h.request("ui.zoom", json!({"factor": 4}), t);
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(_)), "Reference pinch");

    h.app.run("view.detail", json!({})).unwrap();
    h.app.run("view.zoomFit", json!({})).unwrap();
    h.app.run("view.clickZoom", json!({"ratio": "lastUsed"})).unwrap();
    h.app.run("view.zoomToggle", json!({})).unwrap();
    assert_eq!(h.app.ui.zoom, detail_zoom, "Compare and Reference keep Detail's manual level");

    // Z zooms to that level in the other views too, which show the same Last Used choice (issue #6959)
    for view in ["view.compare", "view.reference"] {
        h.app.run("view.zoomFit", json!({})).unwrap();
        h.app.run(view, json!({})).unwrap();
        assert_ne!(h.app.ui.view, crate::state::ViewMode::Detail);
        h.app.run("view.zoomToggle", json!({})).unwrap();
        assert_eq!(h.app.ui.zoom, detail_zoom, "{view}");
    }
}

#[test]
fn navigation_rejects_invalid_input_and_preserves_old_zoom_state() {
    use crate::state::Zoom;
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    assert_eq!(serde_json::from_value::<Zoom>(json!({"percent": 100})).unwrap(), Zoom::Percent(100.0));
    for factor in [json!(0), json!(-1), json!(1e308), json!("big"), Value::Null] {
        let r = h.request("ui.zoom", json!({"factor": factor}), t);
        assert_eq!(r["ok"], false, "{r}");
    }
    for params in [
        json!({"zoom": {"percent": -1}}),
        json!({"zoom": {"percent": 1e308}}),
        json!({"zoom": "oops"}),
        json!({"zoom": {"percent": 123.4}, "pan": [-1, 0.5]}),
        json!({"pan": [0.5, 1e308]}),
        json!({"pan": [0.5]}),
    ] {
        assert!(h.app.run("view.navigate", params).is_err());
        assert_eq!(h.app.ui.zoom, Zoom::Fit, "failed request changed zoom");
        assert_eq!(h.app.ui.pan, (0.5, 0.5), "failed request changed pan");
    }
    h.app.run("view.navigate", json!({"zoom": {"percent": 123.4}, "pan": [0.4, 0.6]})).unwrap();
    assert_eq!(h.app.ui.zoom, Zoom::Percent(123.4));
    assert_eq!(h.app.ui.pan, (0.4, 0.6));
    h.app.run("view.zoomIn", json!({})).unwrap();
    assert_eq!(h.app.ui.zoom, Zoom::Percent(200.0));
    h.app.run("view.zoomOut", json!({})).unwrap();
    assert_eq!(h.app.ui.zoom, Zoom::Percent(100.0));
    h.app.run("view.navigate", json!({"zoom": {"percent": 800.0}})).unwrap();
    h.app.run("view.zoomIn", json!({})).unwrap();
    assert_eq!(h.app.ui.zoom, Zoom::Percent(crate::state::MAX_ZOOM));
    h.app.run("view.zoomIn", json!({})).unwrap();
    assert_eq!(h.app.ui.zoom, Zoom::Percent(crate::state::MAX_ZOOM));
    h.app.run("view.navigate", json!({"zoom": {"percent": crate::state::MAX_ZOOM}})).unwrap();
    assert_eq!(h.app.ui.zoom, Zoom::Percent(crate::state::MAX_ZOOM));
    assert!(h.app.run("view.navigate", json!({"zoom": {"percent": crate::state::MAX_ZOOM + 1.0}})).is_err());
    assert_eq!(h.app.ui.zoom, Zoom::Percent(crate::state::MAX_ZOOM));

    let area = egui::Rect::from_min_size(egui::pos2(100.0, 100.0), egui::vec2(1000.0, 700.0));
    for pan in [(0.0, 0.0), (1.0, 1.0)] {
        let image = crate::panels::detail::fit_rect(area, 10.0, Zoom::Percent(100.0), [4000, 400], 1.0, pan);
        assert_eq!(image.center().y, area.center().y, "smaller axis must stay centred");
        assert!(image.left() <= area.left() && image.right() >= area.right(), "pan exposed space outside the photo");
    }
}

/// The Navigator appears when zoomed in; clicking it pans to that point.
#[test]
fn navigator_pans_the_zoomed_loupe() {
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "none"}), t);
    h.settle(SETTLE);
    assert!(!h.app.widgets.iter().any(|(w, _)| w == "canvas:navigator"), "hidden at Fit");
    h.request("engine.execute", json!({"command": "view.zoom100"}), t);
    h.settle(SETTLE);
    assert!(h.app.widgets.iter().any(|(w, _)| w == "canvas:navigator"), "navigator shown when zoomed");
    h.request("ui.clickWidget", json!({"id": "canvas:navigator", "fx": 0.1, "fy": 0.2}), t);
    let (u, v) = h.app.ui.pan;
    assert!((u - 0.1).abs() < 0.03 && (v - 0.2).abs() < 0.03, "pan {:?}", h.app.ui.pan);
    assert_eq!(h.app.ui.zoom, crate::state::Zoom::Percent(100.0), "the click didn't reach the loupe (which would zoom out)");
    h.settle(SETTLE);
    let nav = h.app.widgets.iter().rev().find(|(w, _)| w == "canvas:navigator").map(|(_, r)| *r).unwrap();
    let to = nav.min + egui::vec2(nav.width() * 0.8, nav.height() * 0.7);
    h.request("ui.dragWidget", json!({"id": "canvas:navigator", "fx": 0.5, "fy": 0.5, "toX": to.x, "toY": to.y}), t);
    let (u, v) = h.app.ui.pan;
    assert!((u - 0.8).abs() < 0.03 && (v - 0.7).abs() < 0.03, "drag pan {:?}", h.app.ui.pan);
    h.request("engine.execute", json!({"command": "view.navigator"}), t);
    h.settle(SETTLE);
    assert!(!h.app.widgets.iter().any(|(w, _)| w == "canvas:navigator"), "toggled off");
}

/// Issue #6408: a Navigator drag asks for no region at each new pan, only once the pointer rests
/// (the button may still be down). A click is one jump, so its region is not held back.
#[test]
fn a_navigator_drag_keeps_its_region_until_motion_settles() {
    use crate::region::{HOLD_SECS, SNAP};
    use crate::render::Slot;

    let mut h = demo([1100.0, 650.0]);
    let setup = h.request("ui.set", json!({"view": "detail", "right": "none", "leftPanel": false, "filmstrip": false}), Duration::from_secs(10));
    assert_eq!(setup["ok"], true, "{setup}");
    h.app.run("view.navigate", json!({"zoom": {"percent": 100.0}, "pan": [0.5, 0.5]})).unwrap();
    let sharp = |h: &Headless| {
        let view = h.app.region_view?;
        h.app.renderer.textures.get(&Slot::Region).is_some_and(|tex| tex.key == view.key).then_some(view)
    };
    assert!(h.step_until(SETTLE, |h| sharp(h).is_some() && !h.app.renderer.is_pending(Slot::Region)));
    let first = sharp(&h).unwrap();

    let nav = h.app.widgets.iter().rev().find(|(w, _)| w == "canvas:navigator").map(|(_, r)| *r).unwrap();
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    let mut at = nav.center();
    h.events.push(egui::Event::PointerMoved(at));
    h.step();
    h.events.push(button(at, true));
    h.step();
    let start_left = h.app.image_rect.unwrap().left();
    // longer in all than one hold, so each move has to extend it
    for _ in 0..6 {
        at.x -= nav.width() * 0.25 / 6.0;
        h.time += HOLD_SECS / 4.0;
        h.events.push(egui::Event::PointerMoved(at));
        h.step();
        h.step();
        assert_eq!(h.app.renderer.wanted(Slot::Region), Some(first.key), "a moving drag requested an intermediate region");
    }
    assert!(h.app.image_rect.unwrap().left() - start_left > (2 * SNAP) as f32, "the drag must cross region grid boundaries");

    h.time += HOLD_SECS;
    assert!(h.step_until(SETTLE, |h| sharp(h).is_some_and(|view| view.window.x < first.window.x)), "a paused drag did not get its sharp region");
    let paused = sharp(&h).unwrap();

    // along the map's border the photo is at its edge already: the pointer moves, the view doesn't
    at.x = nav.left() + 4.0;
    h.events.push(egui::Event::PointerMoved(at));
    h.step();
    assert!(h.app.size_hold.holding(h.time), "the drag reached the photo's edge");
    h.time += HOLD_SECS;
    at.x = nav.left() + 1.0;
    h.events.push(egui::Event::PointerMoved(at));
    h.step();
    assert!(!h.app.size_hold.holding(h.time), "motion that draws nothing new must not hold the renders");
    h.events.push(button(at, false));
    h.step();

    h.request("ui.clickWidget", json!({"id": "canvas:navigator", "fx": 0.75, "fy": 0.5}), Duration::from_secs(10));
    assert!(!h.app.size_hold.holding(h.view.ctx.input(|i| i.time)), "a click must not hold the renders");
    assert!(h.step_until(SETTLE, |h| sharp(h).is_some_and(|view| view.window.x > paused.window.x)), "the click did not get its sharp region");
}

/// While an edit renders, the loupe shows the last render: it says "Rendering…" once that has
/// lasted a moment (not at once after a spell away from the loupe, when no frames were drawn),
/// and stops when the render lands.
#[test]
fn the_loupe_says_rendering_while_an_edit_renders() {
    use crate::render::Slot;
    use std::{cell::Cell, rc::Rc};
    let pill = |h: &Headless| h.app.widgets.iter().any(|(w, _)| w == "loupe:rendering");
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "none"}), t);
    h.settle(SETTLE);
    assert!(!pill(&h), "a finished render");
    let open = Rc::new(Cell::new(false));
    h.app.renderer.set_offload(Box::new(super::RenderGate::new(open.clone())));
    // half a second in the grid: the loupe draws no frames
    h.request("ui.set", json!({"view": "photoGrid"}), t);
    for _ in 0..30 {
        h.step();
    }
    h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "light.exposure", "value": 0.5}}), t);
    h.request("ui.set", json!({"view": "detail"}), t);
    for _ in 0..12 {
        h.step();
    }
    assert!(h.app.renderer.is_pending(Slot::Main), "the edit's render is held");
    assert!(!pill(&h), "not at once");
    for _ in 0..30 {
        h.step();
    }
    assert!(pill(&h), "the last render is on screen and the edit's is on its way");
    open.set(true);
    assert!(h.step_until(SETTLE, |h| !pill(h)), "gone once the render lands");
    assert!(!h.app.renderer.is_pending(Slot::Main));
}

/// View Options' Show message when loading or rendering photos (on by default): turned off in
/// the window, the loupe does not say "Rendering…" for the first moments of an edit's render (only one that stays slow says so: see the next test); `view.viewOptions
/// {loupeMessages}` turns it back on for an agent (refusing a value that is not true or false).
#[test]
fn view_options_turn_the_rendering_message_off() {
    use crate::render::Slot;
    use std::{cell::Cell, rc::Rc};
    let pill = |h: &Headless| h.app.widgets.iter().any(|(w, _)| w == "loupe:rendering");
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "none"}), t);
    h.settle(SETTLE);
    assert!(h.app.ui.settings.loupe_messages, "on by default");
    assert_eq!(h.request("ui.key", json!({"key": "j", "cmd": true}), t)["ok"], true);
    h.step();
    assert_eq!(h.request("ui.clickWidget", json!({"id": "check:viewOptions.loupeMessages"}), t)["ok"], true);
    h.step();
    assert!(!h.app.ui.settings.loupe_messages, "the tick box turns it off");
    h.app.ui.dialog = None;
    let open = Rc::new(Cell::new(false));
    h.app.renderer.set_offload(Box::new(super::RenderGate::new(open.clone())));
    h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "light.exposure", "value": 0.5}}), t);
    for _ in 0..45 {
        h.step();
    }
    assert!(h.app.renderer.is_pending(Slot::Main), "the edit's render is held");
    assert!(!pill(&h), "no message while it is off");

    let r = h.request("engine.execute", json!({"command": "view.viewOptions", "params": {"loupeMessages": "yes"}}), t);
    assert_eq!(r["ok"], false, "{r}");
    assert!(!h.app.ui.settings.loupe_messages, "a refused change changes nothing");
    let r = h.request("engine.execute", json!({"command": "view.viewOptions", "params": {"loupeMessages": true}}), t);
    assert_eq!(r["result"]["loupeMessages"], true, "{r}");
    assert_eq!(h.app.ui.dialog, None, "a value sets it without opening the window");
    assert!(h.step_until(SETTLE, pill), "the message shows again while the render is held");
    open.set(true);
    assert!(h.step_until(SETTLE, |h| !pill(h)), "gone once the render lands");
}

/// With the message off, a render that is still on its way after a long wait (several seconds, not the
/// half second the message waits) says "Rendering…" anyway: the old photo on screen with no sign of work
/// looks like a frozen app. A short wait stays quiet, as the setting asks.
#[test]
fn a_render_that_stays_slow_says_so_even_with_the_message_off() {
    use crate::render::Slot;
    use std::{cell::Cell, rc::Rc};
    let pill = |h: &Headless| h.app.widgets.iter().any(|(w, _)| w == "loupe:rendering");
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "none"}), t);
    h.settle(SETTLE);
    h.app.ui.settings.loupe_messages = false;
    let open = Rc::new(Cell::new(false));
    h.app.renderer.set_offload(Box::new(super::RenderGate::new(open.clone())));
    h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "light.exposure", "value": 0.5}}), t);
    for _ in 0..45 {
        h.step();
    }
    assert!(h.app.renderer.is_pending(Slot::Main), "the edit's render is held");
    assert!(!pill(&h), "a short wait stays quiet with the message off");
    assert!(h.step_until(SETTLE, pill), "a long wait says so");
    open.set(true);
    assert!(h.step_until(SETTLE, |h| !pill(h)), "gone once the render lands");
}

/// With nothing to show yet, the loupe says "Rendering…" in its middle only while View Options'
/// Show message when loading or rendering photos is on.
#[test]
fn an_empty_loupe_says_rendering_only_with_the_message_on() {
    use std::{cell::Cell, rc::Rc};
    for on in [true, false] {
        let mut h = demo([1000.0, 700.0]);
        let t = Duration::from_secs(10);
        h.app.ui.settings.loupe_messages = on;
        h.app.renderer.set_offload(Box::new(super::RenderGate::new(Rc::new(Cell::new(false)))));
        h.request("ui.set", json!({"view": "detail", "right": "none"}), t);
        // drop every texture (quick previews and thumbnails land outside the gate) until a
        // frame has nothing to show
        let empty = (0..60).any(|_| {
            h.app.renderer.textures.clear();
            h.step();
            h.app.loupe_shown.map(|l| l.1) == Some("none")
        });
        assert!(empty, "a frame with nothing rendered");
        let said = h.painted_text().iter().any(|text| text == "Rendering…");
        assert_eq!(said, on, "message on: {on}");
    }
}

/// With the message off, a render that stays slow over an empty canvas says so anyway, but not at once.
#[test]
fn a_slow_render_over_an_empty_loupe_says_so_even_with_the_message_off() {
    use std::{cell::Cell, rc::Rc};
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    h.app.ui.settings.loupe_messages = false;
    h.app.renderer.set_offload(Box::new(super::RenderGate::new(Rc::new(Cell::new(false)))));
    h.request("ui.set", json!({"view": "detail", "right": "none"}), t);
    let start = h.time();
    let late = (0..600).any(|_| {
        h.app.renderer.textures.clear();
        h.step();
        h.app.loupe_shown.map(|l| l.1) == Some("none") && h.painted_text().iter().any(|text| text == "Rendering…")
    });
    assert!(late, "a long wait over an empty canvas says so");
    assert!(h.time() - start > 1.0, "but not at once");
}

/// A render that fails while the loupe shows a stand-in (the embedded JPEG, a thumbnail) left
/// the stand-in up as if it were the photo: the loupe says the photo can't be opened, with the
/// error on hover, and keeps saying so while a library change retries it.
#[test]
fn the_loupe_says_so_when_the_render_behind_a_stand_in_fails() {
    use crate::render::Slot;
    use std::{cell::Cell, rc::Rc};
    let has = |h: &Headless, id: &str| h.app.widgets.iter().any(|(w, _)| w == id);
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "none"}), t);
    h.settle(SETTLE);
    assert!(!has(&h, "loupe:renderFailed"));
    let first = h.app.session.active().expect("a photo is open").0;
    // every loupe render fails, as an undecodable raw's would; the rest render
    let open = Rc::new(Cell::new(true));
    h.app.renderer.set_offload(Box::new(super::RenderGate::failing(open.clone(), |s| s == Slot::Main)));
    let other = h.app.session.visible_cloned().get(1).copied().expect("a second photo").0;
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [other], "active": other}}), t);
    assert!(h.step_until(SETTLE, |h| has(h, "loupe:renderFailed")), "the failure is said");
    let shown = h.app.loupe_shown.map(|l| l.1);
    assert!(!matches!(shown, Some("render" | "none")), "over a stand-in: {shown:?}");
    assert!(!has(&h, "loupe:rendering"));
    let r = h.request("ui.inspect", json!({}), t);
    assert_eq!(r["result"]["loupe"]["failed"], "no decoder for this raw", "{}", r["result"]["loupe"]);
    // a library change (here a rating) retries it: the failure stays said, no "Rendering…"
    open.set(false);
    h.request("engine.execute", json!({"command": "photo.rate", "params": {"rating": 2}}), t);
    for _ in 0..45 {
        h.step();
    }
    assert!(h.app.renderer.is_pending(Slot::Main), "the retry is held");
    assert!(has(&h, "loupe:renderFailed") && !has(&h, "loupe:rendering"), "no blink while it retries");
    // back on a photo that rendered: nothing to say
    open.set(true);
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [first], "active": first}}), t);
    h.app.renderer.set_offload(Box::new(super::RenderGate::new(open.clone())));
    assert!(h.step_until(SETTLE, |h| h.app.loupe_shown.is_some_and(|l| l.1 == "render") && !has(h, "loupe:renderFailed")));
}

#[test]
fn screenshot_request_is_answered_without_a_window() {
    let mut h = demo([800.0, 500.0]);
    let r = h.request("ui.screenshot", json!({}), SETTLE);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["width"], 800);
    assert_eq!(r["result"]["height"], 500);
    let r = h.request("ui.resize", json!({"width": 640, "height": 400}), Duration::from_secs(5));
    assert_eq!(r["ok"], true);
    let r = h.request("ui.screenshot", json!({"headless": true}), SETTLE);
    assert_eq!(r["result"]["width"], 640, "{r}");
}

/// Note 47: stepping in the loupe to a photo whose preview was built shows that preview as the
/// photo (fitted to the loupe, no render), and standard previews are built at the loupe's size.
#[test]
fn the_loupe_shows_built_previews_without_rendering_again() {
    use crate::render::Slot;
    use lightcraft_engine::media::QuickSource;
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    // nothing prepared ahead here: what the loupe shows comes from the build alone
    h.request(
        "engine.execute",
        json!({"command": "prefs.setBackgroundPrep", "params": {"settings": {"library": {"ahead": 0, "previews": false}}}}),
        t,
    );
    h.request("ui.set", json!({"view": "detail", "right": "none"}), t);
    h.settle(SETTLE);
    let edge = h.app.session.loupe_edge;
    assert!(edge > 100, "the loupe said its size: {edge}");
    let ids = h.app.session.visible_cloned();
    let all: Vec<u64> = ids.iter().map(|i| i.0).collect();
    let r = h.request("engine.execute", json!({"command": "library.buildPreviews", "params": {"wait": true, "edge": edge, "ids": all}}), t);
    assert_eq!(r["result"]["done"], ids.len(), "{r}");
    let next = ids.get(1).copied().expect("a second photo");
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [next.0], "active": next.0}}), t);
    assert!(h.step_until(SETTLE, |h| h.app.renderer.textures.get(&Slot::Main).is_some_and(|t| t.photo == next)));
    let main = h.app.renderer.textures.get(&Slot::Main).unwrap();
    assert_eq!(main.quick, Some(QuickSource::Cached), "the built preview is the loupe's picture");
    let r = h.request("ui.inspect", json!({}), t);
    assert!(r["result"]["perf"]["previewCache"]["memEntries"].as_u64().unwrap_or(0) > 0, "{}", r["result"]["perf"]["previewCache"]);
}

/// Editing, the loupe renders the photo from its source even when a built preview of it is cached
/// (CodeRabbit on #3077): the cached view would show at once but leave the source undecoded, and
/// the first slider draft would wait for it.
#[test]
fn editing_renders_the_loupe_from_its_source_not_a_built_preview() {
    use crate::render::Slot;
    use lightcraft_engine::media::QuickSource;
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    h.request(
        "engine.execute",
        json!({"command": "prefs.setBackgroundPrep", "params": {"settings": {"library": {"ahead": 0, "previews": false}, "develop": {"ahead": 0}}}}),
        t,
    );
    h.request("ui.set", json!({"view": "detail", "right": "none"}), t);
    h.settle(SETTLE);
    let edge = h.app.session.loupe_edge;
    let ids = h.app.session.visible_cloned();
    let all: Vec<u64> = ids.iter().map(|i| i.0).collect();
    let r = h.request("engine.execute", json!({"command": "library.buildPreviews", "params": {"wait": true, "edge": edge, "ids": all}}), t);
    assert_eq!(r["result"]["done"], ids.len(), "{r}");
    h.request("ui.set", json!({"right": "edit"}), t);
    let next = ids.get(1).copied().expect("a second photo");
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [next.0], "active": next.0}}), t);
    assert!(h.step_until(SETTLE, |h| h.app.renderer.textures.get(&Slot::Main).is_some_and(|t| t.photo == next)));
    let main = h.app.renderer.textures.get(&Slot::Main).unwrap();
    assert_ne!(main.quick, Some(QuickSource::Cached), "rendered from the source while editing");
}

/// The loupe holds background preparation back only while its render is on the way (CodeRabbit on
/// #3077): once the photo is shown, the frames that follow don't renew the hold.
#[test]
fn a_shown_loupe_render_does_not_hold_background_preparation() {
    use crate::render::Slot;
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail", "right": "none"}), t);
    let id = h.app.session.active().expect("an active photo");
    let signals = || crate::panels::detail::FOREGROUND_SIGNALS.with(std::cell::Cell::get);
    let before = signals();
    assert!(
        h.step_until(SETTLE, |h| h.app.renderer.textures.get(&Slot::Main).is_some_and(|t| t.photo == id) && !h.app.renderer.is_pending(Slot::Main))
    );
    assert!(signals() > before, "the hold was asked for while the render was on its way");
    let shown = signals();
    for _ in 0..10 {
        h.step();
    }
    assert_eq!(signals(), shown, "no hold while the render is on screen");
}

/// The app-wide background preparation settings are kept with the app settings (`ui.json`):
/// the saved ones reach the session at launch, and a change made through the command is saved.
#[test]
fn app_wide_preparation_settings_are_saved_with_the_app_settings() {
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    let mut saved = lightcraft_engine::prep::PrepSettings::default();
    saved.library.ahead = 3;
    // (as if read from ui.json before the first frame)
    h.app.ui.settings.background_prep = saved;
    h.app.prep_synced = false;
    h.step();
    assert_eq!(h.app.session.prep.app, saved, "the saved settings reach the session");
    h.request("engine.execute", json!({"command": "prefs.setBackgroundPrep", "params": {"settings": {"library": {"ahead": 10}}}}), t);
    h.step();
    assert_eq!(h.app.ui.settings.background_prep.library.ahead, 10, "a change is kept with the app settings");
    assert_eq!(h.app.session.prep.app.library.ahead, 10);
}

/// Note 48: the loupe prepares as many photos ahead as the settings say, a few at a time, and
/// none when that is off.
#[test]
fn the_loupe_prepares_the_photos_ahead_the_settings_ask_for() {
    let mut h = demo([1000.0, 700.0]);
    let t = Duration::from_secs(10);
    let n = h.app.session.visible_cloned().len();
    assert!(n >= 4, "the demo has photos to step through");
    h.request("engine.execute", json!({"command": "prefs.setBackgroundPrep", "params": {"settings": {"library": {"ahead": 3}}}}), t);
    h.request("ui.set", json!({"view": "detail", "right": "none"}), t);
    h.settle(SETTLE);
    for _ in 0..40 {
        h.step();
    }
    h.settle(SETTLE);
    // the first photo: three ahead (no photo behind it)
    assert_eq!(h.app.renderer.prefetch_slots_asked(), 3.min(n - 1));
    h.app.renderer.forget_all();
    h.request("engine.execute", json!({"command": "prefs.setBackgroundPrep", "params": {"settings": {"library": {"ahead": 0}}}}), t);
    for _ in 0..40 {
        h.step();
    }
    h.settle(SETTLE);
    assert_eq!(h.app.renderer.prefetch_slots_asked(), 0, "off: nothing prepared ahead");
}

/// A size typed in the Export dialog is the size exported: the pixel fields kept only multiples
/// of 16, so 1080 became 1088 and 3000 became 3008 (issue #3300).
#[test]
fn export_sizes_keep_the_pixels_typed() {
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    h.request("engine.execute", json!({"command": "dialog.export", "params": {}}), t);
    h.settle(SETTLE);
    let type_value = |h: &mut Headless, id: &str, text: &str| {
        let r = h.request("ui.clickWidget", json!({"id": id}), t);
        assert_eq!(r["ok"], true, "{id}: {r}");
        h.request("ui.text", json!({"text": text}), t);
        h.request("ui.key", json!({"key": "Enter"}), t);
        h.settle(SETTLE);
    };
    let resize = |h: &Headless| match &h.app.ui.dialog {
        Some(crate::state::Dialog::Export { resize, .. }) => *resize,
        _ => panic!("the dialog closed"),
    };
    if let Some(crate::state::Dialog::Export { full_size, resize, .. }) = &mut h.app.ui.dialog {
        *full_size = false;
        *resize = lightcraft_engine::export::Resize::long_edge(2048);
    }
    h.settle(SETTLE);
    type_value(&mut h, "sliderValue:export.sizePx", "3000");
    assert_eq!(resize(&h).value, 3000.0);
    if let Some(crate::state::Dialog::Export { resize, .. }) = &mut h.app.ui.dialog {
        resize.mode = lightcraft_engine::export::ResizeMode::WidthHeight;
        resize.height = 2048;
    }
    h.settle(SETTLE);
    type_value(&mut h, "sliderValue:export.sizeW", "1080");
    type_value(&mut h, "sliderValue:export.sizeH", "1350");
    assert_eq!((resize(&h).value, resize(&h).height), (1080.0, 1350));
}

/// A frame of the loupe costs what the screen shows, not what the view holds: with thousands of photos in
/// view the filmstrip and the look-ahead work on the shared list (no copy of it per frame) and the strip
/// draws only the cells near its viewport, following the active photo all the same.
#[test]
fn a_loupe_frame_does_not_copy_the_view_or_walk_all_of_it() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    const N: u64 = 3000;
    let mut h = demo([1400.0, 900.0]);
    let t = Duration::from_secs(10);
    let first = h.app.session.catalog.photos().map(|p| p.id.0).max().unwrap_or(0) + 1;
    let ops: Vec<Op> = (0..N)
        .map(|i| {
            let name = format!("IMG_{i:05}.jpg");
            let p = Photo::new(PhotoId(first + i), Source::File { path: name.clone() }, &name, "JPG", 600, 400, "2026-10-01T00:00:00");
            Op::AddPhoto { photo: Box::new(p) }
        })
        .collect();
    h.app.session.commit("setup", Op::Batch { ops }).unwrap();
    let vis = h.app.session.visible_shared().1;
    assert!(vis.len() >= N as usize, "a big view: {}", vis.len());
    let active = vis[vis.len() / 2];
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [active.0], "active": active.0}}), t);
    h.request("ui.set", json!({"view": "detail", "filmstrip": true}), t);
    h.settle(SETTLE);
    for _ in 0..4 {
        h.step();
    }
    let copies = h.app.session.visible_copies();
    for _ in 0..6 {
        h.step();
    }
    assert_eq!(h.app.session.visible_copies(), copies, "a frame with the loupe open copies the visible list");
    let cells: Vec<String> = h.app.widgets.iter().filter(|(w, _)| w.starts_with("film:")).map(|(w, _)| w.clone()).collect();
    assert!(!cells.is_empty() && cells.len() < 100, "only the cells near the viewport are drawn: {}", cells.len());
    assert!(cells.contains(&format!("film:{}", active.0)), "the strip followed the active photo");
}

/// One rule for every settle and wait in this crate's tests: native runs keep the timeout they
/// ask for; coverage runs (much slower) wait five times as long, once.
#[test]
fn coverage_runs_stretch_settle_timeouts_and_native_runs_keep_them() {
    let two_minutes = Duration::from_secs(120);
    assert_eq!(coverage_timeout(two_minutes, false), two_minutes);
    assert_eq!(coverage_timeout(two_minutes, true), Duration::from_secs(600));
    assert_eq!(coverage_timeout(Duration::MAX, true), Duration::MAX, "saturates, never overflows");
}

/// Bengali: no craft-fonts face covers it, so drawing it makes an installed OS fallback ask for a face.
#[cfg(not(target_arch = "wasm32"))]
const BENGALI: &str = "নমস্কার পৃথিবী";

/// Stands in for the system's fonts: offers no files and records which scripts the OS fallback asked
/// for, so the routing tests behave the same on every host, whatever fonts it has installed.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct AskedScripts(std::sync::Mutex<Vec<String>>);

#[cfg(not(target_arch = "wasm32"))]
impl AskedScripts {
    fn asked(&self, script: &str) -> bool {
        self.0.lock().is_ok_and(|asked| asked.iter().any(|s| s == script))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl craft::ui::fonts::FontCandidates for AskedScripts {
    fn files(&self, script: &str, _han: Option<craft::i18n::Han>) -> Vec<std::path::PathBuf> {
        if let Ok(mut asked) = self.0.lock() {
            asked.push(script.to_owned());
        }
        vec![]
    }
    fn covers(&self, _data: &[u8], _c: char) -> Option<u32> {
        None
    }
}

/// A host whose app draws Bengali in the search field, with the OS fallback's candidates replaced by a
/// recorder. `None` when craft-fonts covers Bengali, so the fallback would never be asked.
#[cfg(not(target_arch = "wasm32"))]
fn bengali_search(headless_host: bool) -> Option<(Headless, std::sync::Arc<AskedScripts>)> {
    if lightcraft_engine::CRAFT_FONTS.iter().any(|f| f.covers("Beng")) {
        lightcraft_testkit::skip!(Fonts, "craft-fonts covers Bengali, so no OS fallback face is asked for");
        return None;
    }
    let mut h = demo([1200.0, 760.0]);
    assert!(h.app.headless_host);
    h.app.headless_host = headless_host;
    let asked = std::sync::Arc::new(AskedScripts::default());
    h.app.os_font_candidates = asked.clone();
    h.app.ui.search = BENGALI.into();
    Some((h, asked))
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn headless_host_does_not_register_os_fallback_fonts() {
    use craft::ui::fonts::on_demand_registered;
    let Some((mut h, asked)) = bengali_search(true) else { return };
    for _ in 0..6 {
        h.step();
    }
    assert!(h.painted_text().iter().any(|t| t.contains("নমস্কার")), "Bengali search text was painted");
    assert!(!asked.asked("Beng"), "headless hosts must not ask the OS for fallback fonts");
    assert!(on_demand_registered(&h.view.ctx).is_empty(), "headless hosts must not load OS fallback fonts");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn desktop_host_asks_the_os_fallback_for_bengali() {
    let Some((mut h, asked)) = bengali_search(false) else { return };
    for _ in 0..10 {
        h.step();
        if asked.asked("Beng") {
            break;
        }
    }
    assert!(h.painted_text().iter().any(|t| t.contains("নমস্কার")), "Bengali search text was painted");
    assert!(asked.asked("Beng"), "desktop host asked the OS fallback for a Bengali face");
}
