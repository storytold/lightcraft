//! Headless tests of the White Balance Selector's button.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::ViewMode;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The White Balance Selector button in the Edit panel does what W does: from Compare it opens
/// the active photo in Detail with the selector armed (it used to arm a tool Compare ignores).
/// Clicking it again disarms it.
#[test]
fn wb_selector_button_in_compare_opens_detail_like_w() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let vis: Vec<u64> = h.app.session.visible_cloned().iter().map(|p| p.0).collect();
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [vis[0], vis[1]], "active": vis[0]}}), T);
    let r = h.request("engine.execute", json!({"command": "view.compare"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.right = crate::state::RightPanel::Edit;
    h.settled(SETTLE, "after setting ui.right");
    // open the Color section, where the selector sits
    if !h.app.widgets.iter().any(|(w, _)| w == "icon:wbPicker") {
        h.request("ui.clickWidget", json!({"id": "section:color"}), T);
        h.settled(SETTLE, "after clicking section:color");
    }
    assert_eq!(h.app.ui.view, ViewMode::Compare);
    let active = h.app.session.selection.active;
    let r = h.request("ui.clickWidget", json!({"id": "icon:wbPicker"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settled(SETTLE, "after clicking icon:wbPicker");
    assert_eq!(h.app.ui.view, ViewMode::Detail, "the button leaves Compare like W");
    assert_eq!(h.app.ui.tool, "wbPicker");
    assert_eq!(h.app.session.selection.active, active, "on the photo that was active in Compare");
    let r = h.request("ui.clickWidget", json!({"id": "icon:wbPicker"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settled(SETTLE, "after clicking icon:wbPicker");
    assert_eq!(h.app.ui.tool, "", "a second click disarms it");
}

/// The selector samples the pixel shown under the pointer on a photo that perspective correction
/// moves: the click goes back through the warp to the photo's own pixel. It used to sample the
/// photo at the corrected frame's coordinates, another pixel wherever the warp moves pixels (found
/// in review of #3579, whose Channel Mixer eyedropper shared the mapping). A neutral patch is
/// shown under the pointer, and a coloured one sits where the corrected frame's coordinates land.
#[test]
fn wb_selector_samples_the_pixel_under_the_pointer_on_a_warped_photo() {
    use crate::panels::detail::CanvasMap;
    use crate::tests::fixtures::SyntheticLibrary;
    use lightcraft_geom::Point;
    use lightcraft_pipeline::geometry::Frame;

    let warped = |d: &mut lightcraft_develop::DevelopSettings| {
        d.geometry.vertical = 100.0;
        d.geometry.horizontal = -100.0;
        d.geometry.rotate = 10.0;
    };
    let mut d = lightcraft_develop::DevelopSettings::default();
    warped(&mut d);
    // the point of the photo the warp moves furthest, still on the canvas: `photo` is the pixel
    // shown there, `framed` its coordinates on the corrected frame
    let frame = Frame::new(64, 48, &d, true);
    let warp = frame.warp.clone().expect("perspective correction warps the photo");
    let (mut best, mut moved) = (None, 0.0);
    for i in 1..20 {
        for j in 1..20 {
            let photo = Point::new(i as f64 / 20.0, j as f64 / 20.0);
            let Some(t) = warp.from_source(Point::new(photo.x * frame.ow, photo.y * frame.oh)) else { continue };
            let framed = Point::new(t.x / frame.ow, t.y / frame.oh);
            let far = ((photo.x - framed.x) * 64.0).hypot((photo.y - framed.y) * 48.0);
            if (0.15..0.85).contains(&framed.x) && (0.15..0.85).contains(&framed.y) && far > moved {
                (best, moved) = (Some((photo, framed)), far);
            }
        }
    }
    let (photo, framed) = best.expect("a point of the photo on the canvas");
    assert!(moved > 10.0, "the warp moves a pixel far enough to tell the two patches apart: {moved} px");
    // a neutral patch where the pointer will be, a coloured one at the corrected frame's coordinates
    let near = |x: usize, y: usize, p: Point| (x as f64 + 0.5 - p.x * 64.0).hypot(y as f64 + 0.5 - p.y * 48.0) < 4.5;
    let lib = SyntheticLibrary::with_image("wb-warp", |x, y| {
        if near(x, y, photo) {
            [128, 128, 128, 255]
        } else if near(x, y, framed) {
            [210, 120, 50, 255]
        } else {
            [80, 140, 200, 255]
        }
    });
    let mut h = Headless::new(lib.app(), [1400.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for (control, value) in [("geometry.vertical", 100.0), ("geometry.horizontal", -100.0), ("geometry.rotate", 10.0)] {
        let r = h.request("engine.execute", json!({"command": "develop.set", "params": {"control": control, "value": value}}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.settled(SETTLE, "after develop.set");
    let id = h.app.session.active().expect("an active photo");
    let shown = Frame::new(64, 48, &h.app.session.develop_of(id).unwrap_or_default(), true);
    let rect = h.app.widgets.iter().find(|(w, _)| w == "canvas:image").map(|(_, r)| *r).expect("the photo on screen");
    let map = CanvasMap::new(&shown, rect);
    let q = map.for_mask(true).screen(photo);
    assert!(rect.contains(q), "the neutral patch is on screen: {q:?} in {rect:?}");
    let plain = map.norm(q);
    assert!((plain.x - framed.x).abs() < 0.01 && (plain.y - framed.y).abs() < 0.01, "the corrected frame's coordinates there: {plain:?}");
    // what each patch gives
    let mut pick = |p: Point| {
        let r = h.app.session.execute("develop.wbPick", &json!({"x": p.x, "y": p.y})).expect("a pick");
        h.app.session.execute("edit.undo", &json!({})).expect("undo");
        (r["temp"].as_f64().unwrap(), r["tint"].as_f64().unwrap())
    };
    let (neutral, coloured) = (pick(photo), pick(framed));
    assert!((neutral.0 - coloured.0).abs() > 1.0 || (neutral.1 - coloured.1).abs() > 1.0, "the patches differ: {neutral:?} {coloured:?}");
    // the click on the neutral patch picks the neutral patch
    let r = h.request("engine.execute", json!({"command": "tool.wbPicker"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(h.app.ui.tool, "wbPicker");
    let (fx, fy) = ((q.x - rect.left()) / rect.width(), (q.y - rect.top()) / rect.height());
    let r = h.request("ui.clickWidget", json!({"id": "canvas:image", "fx": fx, "fy": fy}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settled(SETTLE, "after clicking canvas:image");
    assert_eq!(h.app.ui.tool, "", "the pick ends the tool");
    let wb = h.app.session.develop_of(id).unwrap_or_default().wb;
    assert!(
        (wb.temp - neutral.0).abs() < 1e-6 && (wb.tint - neutral.1).abs() < 1e-6,
        "the neutral patch's white balance {neutral:?}, not the coloured one's {coloured:?}: got {:?}",
        (wb.temp, wb.tint)
    );
}
