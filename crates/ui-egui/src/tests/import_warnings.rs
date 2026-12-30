//! The import-finish toast stays usable however many photos warn (#3050): warnings that say the
//! same thing about different photos are one counted line, the list is capped with "+N more",
//! a single warning keeps its photo's path, a profile or Upright mode shared by several photos
//! is named once with its count. A press on the toast dismisses it without reaching what is under
//! it, its ✕ does the same from the keyboard, and a warning toast's surface is a named button an
//! assistive technology opens the report with.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::{Dialog, ViewMode};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);
/// How long a fixture import may take.
const IMPORT_TIMEOUT: Duration = Duration::from_secs(60);
/// The fixture photos' size in pixels; the red channel steps across and the green per photo, so
/// no two fixtures are the same bytes (an import skips a packet its content hash already has).
const TILE: (usize, usize) = (40, 30);
const RED_STRIDE: usize = 6;
const SHADE_STEP: u8 = 20;
/// The window the headless harness opens: the import review fits in it.
const WINDOW: [f32; 2] = [1300.0, 1400.0];
/// The adjustment every fixture sidecar carries, so each packet states a real edit.
const EXPOSURE: &str = "+0.50";

fn toast(h: &Headless) -> String {
    h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default()
}

/// A toast's life long enough that no test outlasts it.
const HELD_SECONDS: f64 = 600.0;
/// Tab presses enough to go round every stop in the window.
const MAX_TABS: usize = 400;

/// The demo library in Detail view, where the loupe lies under the toast.
fn detail() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

/// Post a long-lived toast and let it take its place (egui hit-tests the previous pass).
fn post(h: &mut Headless) {
    let ctx = h.view.ctx.clone();
    h.app.toast_for(&ctx, "Saved", HELD_SECONDS);
    h.step();
    h.step();
}

fn key(h: &mut Headless, key: &str) {
    let r = h.request("ui.key", json!({"key": key}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

fn close_has_focus(h: &Headless) -> bool {
    craft::ui::runtime::focus::focused_rec(&h.view.ctx).is_some_and(|r| r.stop.id == crate::panels::toast_close_id())
}

/// The warning toast's surface has the focus: it is a focus stop only while it carries a report it
/// can open (#4429).
fn surface_has_focus(h: &Headless) -> bool {
    craft::ui::runtime::focus::focused_rec(&h.view.ctx).is_some_and(|r| r.stop.id == crate::panels::toast_surface_id())
}

/// A folder of distinct PNGs; photo `i` gets its own sidecar with the `crs:` attributes
/// `attrs[i]`, a `{i}` placeholder in each keeping the packets' bytes different (one packet
/// content per import is read, not two), plus the adjustment `crs:Exposure2012`.
fn folder_with<S: AsRef<str>>(tag: &str, attrs: &[S]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lc-ui-import-warnings-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (i, attrs) in attrs.iter().enumerate() {
        let data: Vec<[u8; 4]> = (0..TILE.0 * TILE.1).map(|k| [(k % TILE.0 * RED_STRIDE) as u8, (i as u8) * SHADE_STEP, 7, 255]).collect();
        let img = lightcraft_raster::Rgba8 { width: TILE.0, height: TILE.1, data };
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(dir.join(format!("img{i}.png")), png).unwrap();
        let attrs = attrs.as_ref().replace("{i}", &i.to_string());
        let xmp = format!(
            "<?xpacket begin=\"\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?><x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF \
             xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" \
             xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\" {attrs} \
             crs:Exposure2012=\"{EXPOSURE}\"/></rdf:RDF></x:xmpmeta><?xpacket end=\"w\"?>"
        );
        std::fs::write(dir.join(format!("img{i}.xmp")), xmp).unwrap();
    }
    dir
}

/// The app with an empty library and the import review open on `dir`.
fn review(dir: &Path) -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::new().with_fs(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, WINDOW, 1.0);
    h.app.ui.view = ViewMode::PhotoGrid;
    let r = h.request("engine.execute", json!({"command": "file.addPhotos", "params": {"paths": [dir.to_string_lossy()]}}), T);
    assert_eq!(r["result"]["scanning"], true, "{r}");
    assert!(h.step_until(SETTLE, |h| matches!(h.app.ui.dialog, Some(Dialog::Import { .. }))), "the review opens");
    h.settle(SETTLE);
    h
}

/// Confirm the review, wait for the import to end, and return its finish toast.
fn import_with<S: AsRef<str>>(tag: &str, attrs: &[S]) -> (Headless, PathBuf, String) {
    let dir = folder_with(tag, attrs);
    let mut h = review(&dir);
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    let t0 = std::time::Instant::now();
    while h.app.import.is_some() && t0.elapsed() < IMPORT_TIMEOUT {
        h.step();
    }
    assert!(h.app.import.is_none(), "the import finished");
    h.settle(SETTLE);
    let text = toast(&h);
    (h, dir, text)
}

/// [`import_with`] where photo `i` gets one `crs:` field per name in `fields`, its value
/// carrying `{i}`.
fn import(tag: &str, fields: &[&str]) -> (Headless, PathBuf, String) {
    let attrs: Vec<String> = fields.iter().map(|f| format!("crs:{f}=\"{{i}}\"")).collect();
    import_with(tag, &attrs)
}

/// The same warning about several photos is one counted line, without paths: a batch of N warned
/// files must not cover the viewer with N repeated lines (#3050).
#[test]
fn identical_warnings_are_one_counted_line() {
    let (h, dir, text) = import("same", &["Look", "Look"]);
    assert_eq!(h.app.session.catalog.len(), 2, "both photos imported");
    assert!(text.contains("Import warnings (2):"), "{text}");
    assert!(text.contains("for 2 photos"), "{text}");
    assert!(!text.contains("img0.png") && !text.contains("img1.png"), "the counted line carries no paths: {text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// One photo with a warning keeps the full per-photo message with its path.
#[test]
fn a_single_warning_keeps_the_photo_path() {
    let (h, dir, text) = import("one", &["Look"]);
    assert_eq!(h.app.session.catalog.len(), 1, "the photo imported");
    assert!(text.contains("Import warnings (1):"), "{text}");
    assert!(text.contains("img0.png"), "the path is the actionability of a single warning: {text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Different adjustments stay separate lines — only warnings that say the same thing merge.
#[test]
fn different_adjustments_stay_separate_lines() {
    let (h, dir, text) = import("split", &["AutoToneDigest", "ColorVariance"]);
    assert_eq!(h.app.session.catalog.len(), 2, "both photos imported");
    assert!(text.contains("Import warnings (2):"), "{text}");
    assert!(text.contains("AutoToneDigest") && text.contains("ColorVariance"), "{text}");
    assert!(!text.contains("for 2 photos"), "the two lines say different things: {text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The list is capped with "+N more" however many distinct warnings there are (#3050).
#[test]
fn the_toast_is_capped() {
    let (h, dir, text) = import("cap", &["F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8"]);
    assert!(text.contains("Import warnings (8):"), "{text}");
    assert!(text.contains("+2 more"), "8 groups in 6 lines and a count: {text}");
    assert!(!text.contains("F7") && !text.contains("F8"), "the overflow is not listed: {text}");
    let _ = std::fs::remove_dir_all(&dir);
    check_summary(&h, "+2 more");
}

fn check_summary(h: &Headless, summary: &str) {
    let canvas = h.app.canvas_rect.expect("photo canvas");
    let toast = crate::control::widget_rect(&h.app, "toast").expect("warning toast");
    let last = h.view.painted_shapes().into_iter().find_map(|shape| {
        let egui::epaint::Shape::Text(t) = shape else { return None };
        let row = t.galley.rows.iter().find(|row| row.text().contains(summary))?;
        Some(row.rect().translate(t.pos.to_vec2()))
    });
    assert!(canvas.contains_rect(last.expect("the overflow count is painted")), "the last line stays on the canvas");
    assert!(canvas.contains_rect(toast), "the dismiss target stays on the canvas");
    assert!(toast.contains_rect(crate::control::widget_rect(&h.app, "toast:close").expect("Close")));
}

#[test]
fn a_warning_taller_than_the_canvas_keeps_its_summary_and_announces_the_full_text() {
    let mut h = detail();
    h.view.ctx.enable_accesskit();
    let text = format!("Import warnings\n{}\n+1 more", "Unmapped adjustments ".repeat(600));
    h.app.toast_for(&h.view.ctx, &text, HELD_SECONDS);
    h.step();
    h.step();
    check_summary(&h, "+1 more");
    let tree = h.view.accesskit.as_ref().expect("accessibility tree");
    assert!(tree.nodes.iter().any(|(_, n)| n.value() == Some(text.as_str()) && n.live() == Some(egui::accesskit::Live::Polite)));
}

/// Render-affecting warnings stay inside the cap even when bookkeeping came first (#4338
/// review): six early metadata groups must not crowd a late lost adjustment into the
/// "+N more" line.
#[test]
fn adjustments_outrank_bookkeeping_when_the_cap_bites() {
    let (_, dir, text) = import_with(
        "late",
        &[
            "crs:AutoToneDigest=\"a\"",
            "crs:AutoToneDigestNoSat=\"b\"",
            "crs:InputDigestVersion=\"1\"",
            "crs:LocalInputDigestVersion=\"1\"",
            "crs:AutoToneDigest=\"a\" crs:AutoToneDigestNoSat=\"b\"",
            "crs:AutoToneDigestNoSat=\"b\" crs:InputDigestVersion=\"1\"",
            "crs:Highlight2012=\"1\"",
        ],
    );
    assert!(text.contains("Import warnings (7):"), "{text}");
    assert!(text.contains("were not imported"), "the late lost adjustment is inside the six shown lines: {text}");
    assert!(text.contains("was skipped"), "bookkeeping keeps its own lines: {text}");
    assert!(text.contains("+1 more"), "one group is behind the cap: {text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same camera profile on several photos is one counted line naming the profile (#3050).
#[test]
fn one_profile_groups_into_one_counted_line() {
    let (h, dir, text) = import_with(
        "profile",
        &["crs:CameraProfile=\"Camera Faithful\" crs:AutoToneDigest=\"{i}A\"", "crs:CameraProfile=\"Camera Faithful\" crs:AutoToneDigest=\"{i}B\""],
    );
    assert_eq!(h.app.session.catalog.len(), 2, "both photos imported");
    // two warnings per photo: the profile, and the digest that keeps the packets' bytes apart
    assert!(text.contains("Import warnings (4):"), "{text}");
    assert!(text.contains("\"Camera Faithful\"") && text.contains("for 2 photos"), "{text}");
    assert!(!text.contains("img0.png") && !text.contains("img1.png"), "the counted line carries no paths: {text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same Upright mode on several photos is one counted line saying it will be recalculated
/// (#3050).
#[test]
fn one_upright_mode_groups_into_one_counted_line() {
    let (h, dir, text) = import_with(
        "upright",
        &["crs:PerspectiveUpright=\"1\" crs:UprightTransform_1=\"a{i}\"", "crs:PerspectiveUpright=\"1\" crs:UprightTransform_1=\"b{i}\""],
    );
    assert_eq!(h.app.session.catalog.len(), 2, "both photos imported");
    assert!(text.contains("Import warnings (2):"), "{text}");
    assert!(text.contains("for 2 photos") && text.contains("recalculated"), "{text}");
    assert!(text.contains("Auto"), "the mode says what will happen instead: {text}");
    assert!(!text.contains("img0.png") && !text.contains("img1.png"), "the counted line carries no paths: {text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A press over a warning toast opens its full report instead of only clearing it, and closing
/// the report clears the toast with it (#3050).
#[test]
fn a_press_on_a_warning_toast_opens_its_report() {
    let (mut h, dir, text) = import("press", &["AutoToneDigest", "AutoToneDigest"]);
    assert!(text.contains("Import warnings (2):"), "{text}");
    assert!(h.app.ui.dialog.is_none(), "the review closed when the import ran");
    let widgets = h.request("ui.widgets", json!({}), T);
    let all = widgets["result"].as_array().expect("widgets");
    let w = all.iter().find(|w| w["id"] == "toast").expect("the toast is registered by its rectangle");
    let rect: Vec<f64> = [0usize, 1, 2, 3].map(|i| w["rect"][i].as_f64().expect("rect")).to_vec();
    let r = h.request("ui.click", json!({"x": rect[0] + rect[2] / 2.0, "y": rect[1] + rect[3] / 2.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(matches!(h.app.ui.dialog, Some(Dialog::ImportWarnings { .. })), "the press opens the report");
    assert!(!toast(&h).is_empty(), "the toast waits for the report to close");
    let painted = h.painted_text().join("\n");
    assert!(painted.contains("for 2 photos"), "the grouped line heads the report: {painted}");
    assert!(painted.contains("img0.png"), "every photo's line is in the report: {painted}");
    let r = h.request("ui.dialog.cancel", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.ui.dialog.is_none(), "the report closed");
    assert_eq!(toast(&h), "", "closing the report clears the toast");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A single photo's warning is capped like the counted lines: many fields still fit the
/// toast (#3050).
#[test]
fn a_single_photo_warning_is_capped_too() {
    let attrs = (1..=10).map(|i| format!("crs:G{i:02}=\"{i}\"")).collect::<Vec<_>>().join(" ");
    let (h, dir, text) = import_with("cap-one", std::slice::from_ref(&attrs));
    assert_eq!(h.app.session.catalog.len(), 1, "the photo imported");
    assert!(text.contains("Import warnings (1):"), "{text}");
    assert!(text.contains("G08") && text.contains("+2 more"), "eight fields and a count: {text}");
    assert!(!text.contains("G09") && !text.contains("G10"), "the overflow is not listed: {text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Geometry warnings that read the same are one counted line, whichever unsupported mode each had.
#[test]
fn upright_lines_that_say_the_same_are_one_counted_line() {
    let (h, dir, text) = import_with(
        "upright-same",
        &["crs:PerspectiveUpright=\"9\" crs:UprightTransform_1=\"a{i}\"", "crs:PerspectiveUpright=\"5\" crs:UprightTransform_1=\"b{i}\""],
    );
    assert_eq!(h.app.session.catalog.len(), 2, "both photos imported");
    assert!(text.contains("Import warnings (2):"), "{text}");
    assert!(text.contains("for 2 photos"), "{text}");
    assert!(!text.contains("img0.png") && !text.contains("img1.png"), "the counted line carries no paths: {text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The press that dismisses the toast goes no further: the loupe under it does not zoom (#3050).
#[test]
fn a_press_on_the_toast_does_not_reach_the_photo_under_it() {
    let mut h = detail();
    post(&mut h);
    let widgets = h.request("ui.widgets", json!({}), T);
    let all = widgets["result"].as_array().expect("widgets");
    let w = all.iter().find(|w| w["id"] == "toast").expect("the toast is registered");
    let rect: Vec<f64> = [0usize, 1, 2, 3].map(|i| w["rect"][i].as_f64().expect("rect")).to_vec();
    // left of the ✕, so it is the toast itself that is pressed
    let at = json!({"x": rect[0] + rect[2] * 0.25, "y": rect[1] + rect[3] / 2.0});
    let zoom = h.app.ui.zoom;
    let r = h.request("ui.click", at.clone(), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(toast(&h), "", "the press dismissed the toast");
    assert!(h.app.ui.zoom == zoom, "the photo under the toast did not take the click");
    // the same point reaches the loupe once the toast is gone
    let r = h.request("ui.click", at, T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.ui.zoom != zoom, "the point is over the loupe");
}

/// Move the pointer to `at` and turn the wheel there.
fn wheel(h: &mut Headless, at: egui::Pos2) {
    h.events.push(egui::Event::PointerMoved(at));
    h.step();
    for _ in 0..3 {
        h.events.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, 1.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
    }
    h.settle(SETTLE);
}

/// A point on the toast itself, left of its ✕.
fn on_the_toast(h: &mut Headless) -> egui::Pos2 {
    let widgets = h.request("ui.widgets", json!({}), T);
    let all = widgets["result"].as_array().expect("widgets");
    let w = all.iter().find(|w| w["id"] == "toast").expect("the toast is registered");
    let rect: Vec<f64> = [0usize, 1, 2, 3].map(|i| w["rect"][i].as_f64().expect("rect")).to_vec();
    egui::pos2((rect[0] + rect[2] * 0.25) as f32, (rect[1] + rect[3] / 2.0) as f32)
}

/// The toast takes presses, but the wheel over it still zooms the photo under it (#3050).
#[test]
fn the_wheel_over_the_toast_zooms_the_photo_under_it() {
    let mut h = detail();
    post(&mut h);
    let at = on_the_toast(&mut h);
    let zoom = h.app.ui.zoom;
    wheel(&mut h, at);
    assert!(!toast(&h).is_empty(), "the wheel did not dismiss the toast");
    assert!(h.app.ui.zoom != zoom, "the wheel over the toast zoomed the photo under it");
}

/// The Map view keeps the last canvas, so the toast covers the map too: the wheel over it zooms the map (#3050).
#[test]
fn the_wheel_over_the_toast_zooms_the_map_under_it() {
    let mut h = detail();
    let r = h.request("ui.set", json!({"view": "map"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    post(&mut h);
    let at = on_the_toast(&mut h);
    let zoom = h.app.ui.map.zoom;
    wheel(&mut h, at);
    assert!(!toast(&h).is_empty(), "the wheel did not dismiss the toast");
    assert!(h.app.ui.map.zoom != zoom, "the wheel over the toast zoomed the map under it");
}

/// The ✕ is a named button the keyboard reaches and works (#3050).
#[test]
fn the_toast_closes_from_the_keyboard_and_is_named() {
    let mut h = detail();
    h.view.ctx.enable_accesskit();
    post(&mut h);
    for _ in 0..MAX_TABS {
        if close_has_focus(&h) {
            break;
        }
        key(&mut h, "tab");
    }
    assert!(close_has_focus(&h), "Tab reaches the close button");
    let id = crate::control::widget_hit(&h.app, "toast:close").expect("registered").id.accesskit_id();
    let tree = h.view.accesskit.as_ref().expect("accessibility tree");
    let (_, node) = tree.nodes.iter().find(|(node_id, _)| *node_id == id).expect("the close button's node");
    assert_eq!(node.role(), egui::accesskit::Role::Button);
    assert!(node.label().is_some_and(|l| l.starts_with(crate::i18n::tr("Close"))), "{:?}", node.label());
    key(&mut h, "enter");
    assert_eq!(toast(&h), "", "Return on the ✕ dismissed the toast");
}

/// The warning toast's surface is a named button: an assistive technology can tell what it does
/// and its Click opens the report through the handler a press uses (#4429 review).
#[test]
fn the_warning_toast_surface_is_a_named_button_an_assistive_technology_opens() {
    let (mut h, dir, _text) = import("surface-name", &["AutoToneDigest"]);
    assert!(h.app.ui.dialog.is_none(), "the review closed when the import ran");
    h.view.ctx.enable_accesskit();
    h.step();
    h.step();
    let hit = crate::control::widget_hit(&h.app, "toast").expect("the surface is registered");
    let id = hit.id.accesskit_id();
    let tree = h.view.accesskit.as_ref().expect("accessibility tree");
    let (_, node) = tree.nodes.iter().find(|(node_id, _)| *node_id == id).expect("the surface's node");
    assert_eq!(node.role(), egui::accesskit::Role::Button, "the report action reads as a button");
    assert!(node.label().is_some_and(|l| l.starts_with(crate::i18n::tr("Import warnings"))), "{:?}", node.label());
    assert!(node.supports_action(egui::accesskit::Action::Click), "it offers Click");
    h.events.push(egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
        action: egui::accesskit::Action::Click,
        target_tree: egui::accesskit::TreeId::ROOT,
        target_node: id,
        data: None,
    }));
    h.settle(SETTLE);
    assert!(matches!(h.app.ui.dialog, Some(Dialog::ImportWarnings { .. })), "the Click opens the report");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A warning that arrives while the report is open keeps its details when the report closes:
/// closing clears only the toast the report emptied, never one that still holds warnings (#4434).
#[test]
fn closing_the_report_keeps_a_warning_that_arrived_while_it_was_open() {
    let (mut h, dir, _text) = import("second", &["AutoToneDigest", "AutoToneDigest"]);
    assert!(h.app.ui.dialog.is_none(), "the review closed when the import ran");
    let widgets = h.request("ui.widgets", json!({}), T);
    let all = widgets["result"].as_array().expect("widgets");
    let w = all.iter().find(|w| w["id"] == "toast").expect("the toast is registered by its rectangle");
    let rect: Vec<f64> = [0usize, 1, 2, 3].map(|i| w["rect"][i].as_f64().expect("rect")).to_vec();
    let r = h.request("ui.click", json!({"x": rect[0] + rect[2] / 2.0, "y": rect[1] + rect[3] / 2.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(matches!(h.app.ui.dialog, Some(Dialog::ImportWarnings { .. })), "the press opens the report");
    // a second import finishes while the report is open: its warning toast carries its own details
    h.app.ui.toast = Some((
        "Import warnings (1):".into(),
        h.app.tick_now() + 60.0,
        None,
        Some(vec![lightcraft_engine::import::ImportWarning {
            path: "second.png".into(),
            code: lightcraft_engine::import::ImportWarningCode::UnmappedXmp,
            profile: None,
            mode: None,
            fields: vec!["ColorVariance".into()],
        }]),
    ));
    h.settle(SETTLE);
    let r = h.request("ui.dialog.cancel", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.ui.dialog.is_none(), "the report closed");
    assert_eq!(toast(&h), "Import warnings (1):", "closing the report keeps the warning that arrived while it was open");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A plain toast without details still disappears on a press (#3050).
#[test]
fn a_press_on_a_plain_toast_dismisses_it() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, WINDOW, 1.0);
    h.step();
    h.app.ui.toast = Some(("plain toast".into(), h.app.tick_now() + 60.0, None, None));
    h.settle(SETTLE);
    let widgets = h.request("ui.widgets", json!({}), T);
    let all = widgets["result"].as_array().expect("widgets");
    let w = all.iter().find(|w| w["id"] == "toast").expect("the toast is registered by its rectangle");
    let rect: Vec<f64> = [0usize, 1, 2, 3].map(|i| w["rect"][i].as_f64().expect("rect")).to_vec();
    let r = h.request("ui.click", json!({"x": rect[0] + rect[2] / 2.0, "y": rect[1] + rect[3] / 2.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(toast(&h), "", "the press dismissed the plain toast");
    assert!(h.app.ui.dialog.is_none(), "a plain toast opens no dialog");
}

/// Bookkeeping that cannot change the render keeps its own message with its path and never
/// claims an adjustment was dropped (#3050).
#[test]
fn a_metadata_only_warning_says_it_cannot_differ() {
    let (h, dir, text) = import("meta", &["AutoToneDigest"]);
    assert_eq!(h.app.session.catalog.len(), 1, "the photo imported");
    assert!(text.contains("Import warnings (1):"), "{text}");
    assert!(text.contains("Non-rendering XMP metadata was skipped") && text.contains("img0.png"), "{text}");
    assert!(!text.contains("XMP adjustments were not imported"), "bookkeeping is not sold as a lost adjustment: {text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An adjustment and skipped bookkeeping on the same photos are two counted lines, each kind
/// with its own wording (#3050).
#[test]
fn adjustments_and_metadata_get_separate_lines() {
    let (h, dir, text) =
        import_with("split-kinds", &["crs:Look=\"{i}L\" crs:AutoToneDigest=\"{i}\"", "crs:Look=\"{i}L\" crs:AutoToneDigest=\"{i}\""]);
    assert_eq!(h.app.session.catalog.len(), 2, "both photos imported");
    assert!(text.contains("Import warnings (4):"), "{text}");
    assert!(text.contains("XMP adjustments were not imported for 2 photos: Look."), "{text}");
    assert!(text.contains("Non-rendering XMP metadata was skipped for 2 photos: AutoToneDigest."), "{text}");
    assert!(!text.contains("img0.png") && !text.contains("img1.png"), "counted lines carry no paths: {text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The expanded report lists every field the toast's cap holds back (#3050).
#[test]
fn the_report_lists_every_field_the_cap_holds_back() {
    let attrs = (1..=10).map(|i| format!("crs:G{i:02}=\"{i}\"")).collect::<Vec<_>>().join(" ");
    let (mut h, dir, text) = import_with("report-full", std::slice::from_ref(&attrs));
    assert!(text.contains("+2 more"), "the toast stays capped: {text}");
    let widgets = h.request("ui.widgets", json!({}), T);
    let all = widgets["result"].as_array().expect("widgets");
    let w = all.iter().find(|w| w["id"] == "toast").expect("the toast is registered by its rectangle");
    let rect: Vec<f64> = [0usize, 1, 2, 3].map(|i| w["rect"][i].as_f64().expect("rect")).to_vec();
    let r = h.request("ui.click", json!({"x": rect[0] + rect[2] / 2.0, "y": rect[1] + rect[3] / 2.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(matches!(h.app.ui.dialog, Some(Dialog::ImportWarnings { .. })), "the report opened");
    let painted = h.painted_text().join("\n");
    assert!(painted.contains("G09") && painted.contains("G10"), "every field is listed: {painted}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The surface of a warning toast is the report's own action - by keyboard (#4429 review): it is
/// a focus stop of its own while it carries warnings, and Enter on it opens the report.
#[test]
fn the_warning_toasts_surface_opens_its_report_by_key() {
    let mut h = detail();
    let warnings = vec![lightcraft_engine::import::ImportWarning {
        path: "img0.png".into(),
        code: lightcraft_engine::import::ImportWarningCode::UnmappedXmp,
        profile: None,
        mode: None,
        fields: vec!["AutoToneDigest".into()],
    }];
    let ctx = h.view.ctx.clone();
    // held long enough that the Tab walk cannot outlast it (#4429)
    h.app.toast_with_details(&ctx, "Import warnings (1): img0.png", HELD_SECONDS, warnings);
    h.step();
    h.step();

    for _ in 0..MAX_TABS {
        if surface_has_focus(&h) {
            break;
        }
        key(&mut h, "tab");
    }
    assert!(surface_has_focus(&h), "Tab reaches the warning toast's surface");
    key(&mut h, "enter");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::ImportWarnings { .. })), "Enter on the surface opens the report");
    // the report's own toast goes with its close: the cleanup every close path shares (#4429)
    let r = h.request("ui.dialog.cancel", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.ui.dialog.is_none(), "the report closed");
    assert_eq!(toast(&h), "", "closing the report clears its own toast");
}

/// Close is a direct dismissal even on a toast that carries warnings: Enter on the focused ✕
/// dismisses it and never opens the report - the report's action is the surface's (#4429 review).
#[test]
fn enter_on_close_dismisses_a_warning_toast_and_never_opens_its_report() {
    let mut h = detail();
    let warnings = vec![lightcraft_engine::import::ImportWarning {
        path: "img0.png".into(),
        code: lightcraft_engine::import::ImportWarningCode::UnmappedXmp,
        profile: None,
        mode: None,
        fields: vec!["AutoToneDigest".into()],
    }];
    let ctx = h.view.ctx.clone();
    h.app.toast_with_details(&ctx, "Import warnings (1): img0.png", HELD_SECONDS, warnings);
    h.step();
    h.step();

    for _ in 0..MAX_TABS {
        if close_has_focus(&h) {
            break;
        }
        key(&mut h, "tab");
    }
    assert!(close_has_focus(&h), "Tab reaches Close");
    key(&mut h, "enter");
    assert_eq!(toast(&h), "", "Enter on Close dismissed the warning toast");
    assert!(h.app.ui.dialog.is_none(), "Close never opens the report");
}
