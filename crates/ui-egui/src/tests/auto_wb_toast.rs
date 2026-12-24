//! A command that keeps an Auto white balance because a photo's pixels did not load says so in a toast
//! (a live region), not only in the log.

use std::sync::Arc;

use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use lightcraft_develop::WbMode;
use lightcraft_engine::Session;
use serde_json::json;

use crate::headless::Headless;
use crate::{LightcraftApp, Services};

/// What the toast layer shows now: the toast and the kept warning, on separate lines.
fn shown(h: &Headless) -> String {
    crate::panels::shown_toast(&h.app.ui, h.app.tick_now()).map(|t| t.0).unwrap_or_default()
}

/// A session with photo 1 on Auto whose file is missing, and a user preset that converts a negative.
fn unreadable_with_preset() -> Session {
    let mut s = Session::new();
    let p = Photo::new(
        PhotoId(1),
        Source::File { path: "/lightcraft-no-such-dir/IMG_001.jpg".into() },
        "IMG_001.jpg",
        "JPEG",
        600,
        400,
        "2026-01-01T00:00:00",
    );
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let mut d = (*s.develop_of(PhotoId(1)).unwrap()).clone();
    d.wb.mode = WbMode::Auto;
    s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(d), label: "x".into(), edited: None }).unwrap();
    s.execute("library.select", &json!({"ids": [1]})).unwrap();
    let mut preset = s.presets[0].clone();
    (preset.id, preset.name, preset.group, preset.builtin) = ("user.convert".into(), "Convert".into(), "B&W".into(), false);
    preset.settings = json!({"negative": {"enabled": true}});
    s.presets.push(preset);
    s
}

#[test]
fn a_kept_auto_white_balance_is_toasted() {
    let s = unreadable_with_preset();
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.step();
    h.app.ui.toast = None;
    let r = h.app.run("develop.set", json!({"control": "light.exposure", "value": 0.5})).unwrap();
    assert!(r.get("autoWbKept").is_none(), "{r}");
    assert!(h.app.ui.toast.is_none(), "nothing kept, nothing said");
    let r = h.app.run("develop.merge", json!({"settings": {"negative": {"enabled": true}}})).unwrap();
    assert_eq!(r["autoWbKept"], json!([1]), "{r}");
    let toast = shown(&h);
    assert!(toast.contains("Auto white balance kept on 1 photo:"), "{toast}");
}

/// The success toast of a preset row click doesn't replace the warning its command left.
#[test]
fn a_preset_click_keeps_the_kept_warning_in_the_toast() {
    let mut h = Headless::new(LightcraftApp::new(unreadable_with_preset(), Services { png: None, ..Default::default() }), [1400.0, 900.0], 1.0);
    let t = std::time::Duration::from_secs(10);
    h.request("ui.set", json!({"view": "detail"}), t);
    h.request("engine.execute", json!({"command": "panel.presets"}), t);
    h.step();
    h.app.ui.toast = None;
    let r = h.request("ui.clickWidget", json!({"id": "preset:user.convert"}), t);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.session.develop_of(PhotoId(1)).unwrap().negative.enabled, "the preset was applied");
    let toast = shown(&h);
    assert!(toast.contains("Preset: Convert") && toast.contains("Auto white balance kept on 1 photo"), "{toast}");
    assert!(toast.contains('\n'), "on separate lines: {toast}");
}

/// A drag ended by leaving a tool (Done) says what the commit kept, as a slider release does; a cancelled drag is silent.
#[test]
fn a_drag_ended_by_done_toasts_what_it_kept() {
    let mut h = Headless::new(LightcraftApp::new(unreadable_with_preset(), Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.step();
    let drag = |h: &mut Headless| {
        h.app.run("develop.beginInteraction", json!({"label": "Convert"})).unwrap();
        h.app.run("develop.merge", json!({"settings": {"negative": {"enabled": true}}})).unwrap();
    };
    h.app.ui.right = crate::state::RightPanel::Masking;
    drag(&mut h);
    h.app.ui.toast = None;
    h.app.run("develop.cancelInteraction", json!({})).unwrap();
    assert!(h.app.ui.toast.is_none(), "a cancelled drag keeps nothing");
    drag(&mut h);
    h.app.run("tool.done", json!({})).unwrap();
    let toast = shown(&h);
    assert!(toast.contains("Auto white balance kept on 1 photo"), "{toast}");
}

/// A drag ended by converting a negative says what the commit kept.
#[test]
fn a_drag_ended_by_convert_negative_toasts_what_it_kept() {
    let mut h = Headless::new(LightcraftApp::new(unreadable_with_preset(), Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.step();
    h.app.run("develop.beginInteraction", json!({"label": "Convert"})).unwrap();
    h.app.run("develop.merge", json!({"settings": {"negative": {"enabled": true}}})).unwrap();
    h.app.ui.toast = None;
    h.app.ui.kept_wb_toast = None;
    let _ = h.app.run("photo.convertNegative", json!({}));
    let toast = shown(&h);
    assert!(toast.contains("Auto white balance kept on 1 photo"), "{toast}");
}

/// A later toast is shown with the warning while it shows, without moving the warning's expiry: once it has
/// expired, other toasts don't bring it back.
#[test]
fn a_later_toast_does_not_extend_the_kept_warning() {
    let mut h = Headless::new(LightcraftApp::new(unreadable_with_preset(), Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.step();
    h.app.set_simulated_clock(Some(100.0));
    h.app.run("develop.merge", json!({"settings": {"negative": {"enabled": true}}})).unwrap();
    let (_, expiry) = h.app.ui.kept_wb_toast.clone().expect("the warning is kept");
    let ctx = egui::Context::default();
    h.app.set_simulated_clock(Some(100.0 + 1.0));
    h.app.toast(&ctx, "Keyword added");
    let toast = shown(&h);
    assert!(toast.starts_with("Keyword added\n") && toast.contains("Auto white balance kept"), "{toast}");
    assert_eq!(h.app.ui.kept_wb_toast.as_ref().map(|k| k.1), Some(expiry), "its expiry is unchanged");
    h.app.set_simulated_clock(Some(expiry + 0.5));
    h.app.toast(&ctx, "Keyword removed");
    assert_eq!(shown(&h), "Keyword removed");
}

/// A toast written straight to the state (not through `toast`) leaves the warning showing.
#[test]
fn a_toast_written_directly_leaves_the_kept_warning() {
    let mut h = Headless::new(LightcraftApp::new(unreadable_with_preset(), Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.step();
    h.app.set_simulated_clock(Some(100.0));
    h.app.run("develop.merge", json!({"settings": {"negative": {"enabled": true}}})).unwrap();
    h.app.ui.toast = Some(("Layout restored".into(), 102.0, None));
    let toast = shown(&h);
    assert!(toast.contains("Layout restored") && toast.contains("Auto white balance kept"), "{toast}");
}

/// A toast set earlier in the command that then keeps a white balance is not replaced by the warning.
#[test]
fn a_toast_set_before_the_warning_in_one_command_stays() {
    let mut h = Headless::new(LightcraftApp::new(unreadable_with_preset(), Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.step();
    h.app.set_simulated_clock(Some(100.0));
    h.app.toast(&egui::Context::default(), "Masking On");
    h.app.run("develop.merge", json!({"settings": {"negative": {"enabled": true}}})).unwrap();
    let toast = shown(&h);
    assert!(toast.contains("Masking On") && toast.contains("Auto white balance kept"), "{toast}");
}

/// A toast set just before the warning expires keeps its own time.
#[test]
fn a_toast_set_as_the_warning_expires_keeps_its_own_time() {
    let mut h = Headless::new(LightcraftApp::new(unreadable_with_preset(), Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.step();
    h.app.set_simulated_clock(Some(100.0));
    h.app.run("develop.merge", json!({"settings": {"negative": {"enabled": true}}})).unwrap();
    let (_, expiry) = h.app.ui.kept_wb_toast.clone().expect("the warning is kept");
    h.app.set_simulated_clock(Some(expiry - 0.1));
    h.app.toast(&egui::Context::default(), "Keyword added");
    h.app.set_simulated_clock(Some(expiry + 1.0));
    assert_eq!(shown(&h), "Keyword added");
}

/// `ui.set` rebuilds the UI state and keeps the warning with the toast that shows it.
#[test]
fn ui_set_keeps_the_kept_warning() {
    let mut h = Headless::new(LightcraftApp::new(unreadable_with_preset(), Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.step();
    h.app.run("develop.merge", json!({"settings": {"negative": {"enabled": true}}})).unwrap();
    let kept = h.app.ui.kept_wb_toast.clone();
    assert!(kept.is_some());
    let r = h.request("ui.set", json!({"view": "detail"}), std::time::Duration::from_secs(10));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.kept_wb_toast, kept);
}

/// One command whose result has both notices (`keptOwnProfile` and `autoWbKept`): the toast layer shows both. Before, the
/// Auto white balance notice replaced the kept-profile one.
#[test]
fn a_kept_profile_and_a_kept_auto_white_balance_are_both_toasted() {
    let mut s = unreadable_with_preset();
    let mut p = (**s.catalog.photo(PhotoId(1)).unwrap()).clone();
    p.meta.camera = "Testmaker Synthetic X2".into();
    s.catalog.apply(Op::SetMeta { id: PhotoId(1), meta: Box::new(p.meta) }).unwrap();
    s.lut_profiles.push(lightcraft_engine::cmd::lut_profiles::LutProfile {
        digest: None,
        id: "lut:toast-both-s1".into(),
        name: "Toast Both S1".into(),
        group: "Toast Both".into(),
        file: String::new(),
        look: Some(lightcraft_engine::cmd::lut_profiles::LookInfo { camera_model: "Synthetic S1".into(), ..Default::default() }),
        imported_as: None,
    });
    let mut preset = s.presets.iter().find(|p| p.id == "user.convert").unwrap().clone();
    (preset.id, preset.name) = ("user.convert-s1".into(), "Convert S1".into());
    preset.settings = json!({"negative": {"enabled": true}, "profile": {"id": "lut:toast-both-s1", "amount": 80}});
    s.presets.push(preset);
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.step();
    h.app.ui.toast = None;
    let r = h.app.run("preset.apply", json!({"id": "user.convert-s1", "ids": [1]})).unwrap();
    assert_eq!((r["keptOwnProfile"].clone(), r["autoWbKept"].clone()), (json!(1), json!([1])), "{r}");
    let toast = shown(&h);
    assert!(toast.contains("kept its own profile") && toast.contains("Auto white balance kept on 1 photo"), "both notices: {toast}");
}

/// A command that says some photos kept their own profile, run while an earlier command's Auto white balance warning
/// still shows, leaves that warning showing, as every other toast does. Before, the kept-profile toast replaced it.
#[test]
fn a_kept_profile_toast_keeps_a_live_auto_white_balance_warning() {
    let mut s = unreadable_with_preset();
    let mut p2 = Photo::new(
        PhotoId(2),
        Source::File { path: "/lightcraft-no-such-dir/IMG_002.jpg".into() },
        "IMG_002.jpg",
        "JPEG",
        600,
        400,
        "2026-01-01T00:00:00",
    );
    p2.meta.camera = "Testmaker Synthetic X2".into();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p2) }).unwrap();
    s.lut_profiles.push(lightcraft_engine::cmd::lut_profiles::LutProfile {
        digest: None,
        id: "lut:toast-later-s1".into(),
        name: "Toast Later S1".into(),
        group: "Toast Later".into(),
        file: String::new(),
        look: Some(lightcraft_engine::cmd::lut_profiles::LookInfo { camera_model: "Synthetic S1".into(), ..Default::default() }),
        imported_as: None,
    });
    let mut preset = s.presets.iter().find(|p| p.id == "user.convert").unwrap().clone();
    (preset.id, preset.name) = ("user.later-s1".into(), "Later S1".into());
    preset.settings = json!({"profile": {"id": "lut:toast-later-s1", "amount": 80}, "light": {"exposure": 0.2}});
    s.presets.push(preset);
    let mut h = Headless::new(LightcraftApp::new(s, Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.step();
    h.app.set_simulated_clock(Some(100.0));
    h.app.run("develop.merge", json!({"settings": {"negative": {"enabled": true}}})).unwrap();
    assert!(h.app.ui.kept_wb_toast.is_some(), "the warning shows");
    h.app.set_simulated_clock(Some(101.0));
    let r = h.app.run("preset.apply", json!({"id": "user.later-s1", "ids": [2]})).unwrap();
    assert_eq!(r["keptOwnProfile"], 1, "{r}");
    assert!(r.get("autoWbKept").is_none(), "this command keeps no Auto white balance: {r}");
    let toast = shown(&h);
    assert!(toast.contains("kept its own profile") && toast.contains("Auto white balance kept on 1 photo"), "both notices: {toast}");
}
