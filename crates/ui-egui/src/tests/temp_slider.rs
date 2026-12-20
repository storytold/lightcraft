//! Headless tests of the Temp slider's scale: the Kelvin temperature of a raw follows Lightroom's track by
//! default (2000–7000 K on the left half, logarithmic up to 50000 K on the right), or the logarithmic or mired
//! track Settings picks; the relative temperature of a rendered photo and every other slider stay linear.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// (The window is tall enough that the Temp slider is not scrolled out of view under the Auto Fix row.)
/// The demo library in Detail with the Edit panel's Light and Color sections open, on a raw photo (Kelvin
/// white balance) when `raw`, else on a demo JPEG (relative white balance).
fn edit_panel(raw: bool) -> Headless {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    let id = if raw {
        // a DNG raw photo (its file need not exist: the sliders only read its settings)
        let id = PhotoId(h.app.session.catalog.photos().map(|p| p.id.0).max().unwrap_or(0) + 1);
        let path = std::env::temp_dir().join("lc-temp-slider").join("IMG_1.dng");
        let mut photo =
            Photo::new(id, Source::File { path: path.to_string_lossy().into_owned() }, "IMG_1.dng", "DNG", 6000, 4000, "2026-10-01T00:00:00");
        photo.kind = MediaKind::Raw;
        h.app.session.commit("setup", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        id.0
    } else {
        h.app.session.visible_cloned()[0].0
    };
    assert_eq!(h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id]}}), T)["ok"], true);
    assert_eq!(h.request("ui.set", json!({"view": "detail", "right": "edit"}), T)["ok"], true);
    h.app.ui.open_sections = vec!["light".to_string(), "color".to_string()];
    h.settle(SETTLE);
    h
}

fn widget(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no widget {id}"))
}

/// Where the slider's thumb is, from 0 to 1 along the track: the framework slider's real thumb (`sliderThumb:`),
/// whose centre runs along the span `slider:` names.
fn thumb(h: &Headless, control: &str) -> f32 {
    let track = widget(h, &format!("slider:{control}"));
    let thumbs: Vec<egui::Rect> = h.app.widgets.iter().filter(|(w, _)| *w == format!("sliderThumb:{control}")).map(|(_, r)| *r).collect();
    assert_eq!(thumbs.len(), 1, "one thumb on {control}: {thumbs:?}");
    (thumbs[0].center().x - track.left()) / track.width()
}

fn develop(h: &Headless) -> lightcraft_develop::DevelopSettings {
    let id = h.app.session.selection.active.unwrap();
    (*h.app.session.develop_of(id).unwrap_or_default()).clone()
}

fn set(h: &mut Headless, control: &str, value: f64) {
    let r = h.request("engine.execute", json!({"command": "develop.set", "params": {"control": control, "value": value}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

/// The thumb sits where Lightroom puts it (within 1 % of the model fitted to Lightroom's positions), clicking or
/// dragging to the middle of the track gives 7000 K, and the far end is still 50000 K.
#[test]
fn the_kelvin_temp_slider_has_lightrooms_scale() {
    let mut h = edit_panel(true);
    for (kelvin, model) in [(3650.0, 0.165), (5400.0, 0.34), (7000.0, 0.5), (15000.0, 0.79), (20000.0, 0.849)] {
        set(&mut h, "wb.temp", kelvin);
        assert_eq!(develop(&h).wb.temp, kelvin);
        let at = thumb(&h, "wb.temp");
        assert!((at - model).abs() < 0.01, "{kelvin} K drawn at {at}, the model says {model}");
    }
    set(&mut h, "wb.temp", 4850.0);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "slider:wb.temp", "fx": 0.5}), T)["ok"], true);
    h.settle(SETTLE);
    assert_eq!(develop(&h).wb.temp, 7000.0, "a click in the middle of the track");
    // drag from As Shot on a Z 6II NEF (about 4850 K, 28 % along the track) to the middle
    set(&mut h, "wb.temp", 4850.0);
    let track = widget(&h, "slider:wb.temp");
    let from = track.left() + thumb(&h, "wb.temp") * track.width();
    let r = h.request("ui.drag", json!({"x": from, "y": track.center().y, "toX": track.center().x, "toY": track.center().y, "steps": 12}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let k = develop(&h).wb.temp;
    assert!((k - 7000.0).abs() <= 50.0, "dragged to the middle: {k} K");
    assert_eq!(h.request("ui.clickWidget", json!({"id": "slider:wb.temp", "fx": 1.0}), T)["ok"], true);
    h.settle(SETTLE);
    assert_eq!(develop(&h).wb.temp, 50000.0);
}

/// Exposure (like every slider but the Kelvin temperature) keeps its linear track.
#[test]
fn other_sliders_stay_linear() {
    let mut h = edit_panel(true);
    // The framework slider exposes its actual thumb geometry (`sliderThumb:`), as the Temp
    // tests read it too.
    for value in [-4.0, -2.5, 0.0, 1.0, 3.75] {
        set(&mut h, "light.exposure", value);
        let track = widget(&h, "slider:light.exposure");
        let knob = widget(&h, "sliderThumb:light.exposure");
        let at = (knob.center().x - track.left()) / track.width();
        let expected = (value + 5.0) / 10.0;
        assert!((f64::from(at) - expected).abs() < 0.005, "{value} drawn at {at}, linear position is {expected}");
    }
    for fraction in [0.1, 0.25, 0.6, 0.75, 0.9] {
        assert_eq!(h.request("ui.clickWidget", json!({"id": "slider:light.exposure", "fx": fraction}), T)["ok"], true);
        h.settle(SETTLE);
        let expected = -5.0 + 10.0 * fraction;
        assert!((develop(&h).light.exposure - expected).abs() < 0.011, "click {fraction}: {} vs linear {expected}", develop(&h).light.exposure);
    }
}

/// The relative temperature of a rendered photo (−100…+100, 0 = as shot, in the middle) is unchanged.
#[test]
fn the_relative_temp_slider_stays_linear() {
    let mut h = edit_panel(false);
    assert!(h.app.widgets.iter().all(|(w, _)| w != "slider:wb.temp"), "a JPEG has the relative scale");
    assert!((thumb(&h, "wb.tempRel") - 0.5).abs() < 0.005, "as shot in the middle");
    assert_eq!(h.request("ui.clickWidget", json!({"id": "slider:wb.tempRel", "fx": 0.75}), T)["ok"], true);
    h.settle(SETTLE);
    assert!((thumb(&h, "wb.tempRel") - 0.75).abs() < 0.005, "the thumb where it was clicked");
    // +50 on the relative scale: 40 mired warmer than 6500 K
    let k = develop(&h).wb.temp;
    let rel = (1e6 / 6500.0 - 1e6 / k) / 0.8;
    assert!((rel - 50.0).abs() < 0.6, "{k} K is {rel} on the relative scale");
}

/// Settings ▸ Interface ▸ Temp slider scale: logarithmic puts √(2000 · 50000) = 10000 K in the middle of the
/// track, even in mireds puts 260 mired (≈ 3846 K) there; a click in the middle sets that temperature, and the
/// ends are still 2000 and 50000 K. The relative slider of a rendered photo ignores the setting.
#[test]
fn the_temp_slider_scale_setting() {
    use lightcraft_develop::KelvinScale;
    let mut h = edit_panel(true);
    for (scale, middle, at_6500) in
        [(KelvinScale::Logarithmic, 10000.0, (3.25f64).ln() / 25f64.ln()), (KelvinScale::Mired, 1e6 / 260.0, (500.0 - 1e6 / 6500.0) / 480.0)]
    {
        h.app.ui.settings.temp_scale = scale;
        set(&mut h, "wb.temp", 6500.0);
        let at = thumb(&h, "wb.temp");
        assert!((f64::from(at) - at_6500).abs() < 0.005, "{scale:?}: 6500 K drawn at {at}, expected {at_6500}");
        assert_eq!(h.request("ui.clickWidget", json!({"id": "slider:wb.temp", "fx": 0.5}), T)["ok"], true);
        h.settle(SETTLE);
        let k = develop(&h).wb.temp;
        assert!((k - middle).abs() <= 50.0, "{scale:?}: the middle of the track is {k} K, expected {middle}");
        for (fx, end) in [(0.0, 2000.0), (1.0, 50000.0)] {
            assert_eq!(h.request("ui.clickWidget", json!({"id": "slider:wb.temp", "fx": fx}), T)["ok"], true);
            h.settle(SETTLE);
            assert_eq!(develop(&h).wb.temp, end, "{scale:?}");
        }
    }
    let mut h = edit_panel(false);
    h.app.ui.settings.temp_scale = KelvinScale::Logarithmic;
    h.settle(SETTLE);
    assert!((thumb(&h, "wb.tempRel") - 0.5).abs() < 0.005, "the relative slider stays linear");
}
