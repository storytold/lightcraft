//! Headless tests of input and zoom animation in the two-view Before / After layouts.

use std::time::Duration;

use serde_json::json;

use crate::headless::{Headless, RenderGate};
use crate::render::Slot;
use crate::state::{BeforeAfter, ViewMode, Zoom};
use crate::tests_render_fixtures::{HEIGHT, RenderFixture, WIDTH};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// Click at a screen position with real egui pointer events (as `ui.pointer` sends them).
fn click_at(h: &mut Headless, pos: egui::Pos2) {
    h.app.synthetic.push(egui::Event::PointerMoved(pos));
    h.app.synthetic.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.app.synthetic.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.settle(SETTLE);
}

/// The white-balance selector picks the same point of the photo whichever view of a side-by-side
/// or top/bottom Before / After layout is clicked, at Fit and zoomed in. Clicks on the Before
/// view used to be mapped through the After view's rectangle, so they sampled the photo's edge.
#[test]
fn wb_selector_picks_the_same_point_in_the_before_view() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let id = h.app.session.visible_cloned()[2];
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0], "active": id.0}}), T);
    h.app.ui.view = ViewMode::Detail;
    let wb = |h: &Headless| h.app.session.catalog.photo(id).map(|p| (p.develop.wb.temp, p.develop.wb.tint));
    // lay the view out and arm the selector; returns the After view's image rect and the canvas
    let arm = |h: &mut Headless, mode: BeforeAfter, zoom: Zoom| {
        h.request("engine.execute", json!({"command": "develop.reset"}), T);
        h.app.ui.before_after = mode;
        h.app.ui.zoom = zoom;
        h.app.ui.pan = Default::default();
        h.settle(SETTLE);
        let r = h.request("engine.execute", json!({"command": "tool.wbPicker"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        (h.app.image_rect.expect("After view on screen"), h.app.canvas_rect.expect("canvas"))
    };
    for mode in [BeforeAfter::SideBySide, BeforeAfter::TopBottom] {
        // the Before view is the After view moved by one pane: measured at Fit, where both are
        // centred in their panes and so mirror each other about the canvas centre
        let (img, canvas) = arm(&mut h, mode, Zoom::Fit);
        let shift = match mode {
            BeforeAfter::SideBySide => egui::vec2(img.left() + img.right() - 2.0 * canvas.center().x, 0.0),
            _ => egui::vec2(0.0, img.top() + img.bottom() - 2.0 * canvas.center().y),
        };
        assert!(shift.length() > 100.0, "{mode:?}: two views, {shift:?} apart");
        h.request("engine.execute", json!({"command": "tool.wbPicker"}), T);
        for zoom in [Zoom::Fit, Zoom::Percent(100.0)] {
            let mut picked = Vec::new();
            for before_view in [false, true] {
                let (img, canvas) = arm(&mut h, mode, zoom);
                // the middle of the After pane (on the photo at Fit and zoomed in), or the same
                // point of the photo in the Before view
                let after = canvas.center() + shift / 2.0;
                assert!(img.contains(after), "{mode:?} {zoom:?}: {after:?} on the photo {img:?}");
                click_at(&mut h, if before_view { after - shift } else { after });
                assert_eq!(h.app.ui.tool, "", "{mode:?} {zoom:?}: the selector is done after one click");
                picked.push(wb(&h));
            }
            assert_ne!(picked[0], Some((6500.0, 0.0)), "{mode:?} {zoom:?}: the click picked a white balance");
            assert_eq!(picked[1], picked[0], "{mode:?} {zoom:?}: the Before view picks the After view's point");
        }
    }
}

/// A targeted drag adjusts the colour under the point it was pressed at, whichever view of a side-by-side Before / After
/// layout that is, also when the pointer is in the other view by the time the drag is recognized.
#[test]
fn a_targeted_drag_stays_with_the_view_it_was_pressed_in() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let id = h.app.session.visible_cloned()[2];
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0], "active": id.0}}), T);
    h.app.ui.view = ViewMode::Detail;
    h.app.ui.before_after = BeforeAfter::SideBySide;
    h.settle(SETTLE);
    let (img, canvas) = (h.app.image_rect.expect("After view on screen"), h.app.canvas_rect.expect("canvas"));
    let after = img.center();
    let before = egui::pos2(2.0 * canvas.center().x - after.x, after.y);
    assert!(before.x < canvas.center().x && after.x > canvas.center().x, "a view on each side: {before:?} {after:?}");
    let unedited = h.app.session.develop_of(id);
    let up = egui::vec2(0.0, -60.0);
    let mut drag = |from: egui::Pos2, to: egui::Pos2| {
        h.app.ui.tool = "tat:lum".into();
        h.step();
        let r = h.request("ui.drag", json!({"x": from.x, "y": from.y, "toX": to.x, "toY": to.y, "steps": 1}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        let edited = h.app.session.develop_of(id);
        h.request("engine.execute", json!({"command": "edit.undo"}), T);
        edited
    };
    let within = drag(after, after + up);
    assert_ne!(within, unedited, "the drag adjusts the photo");
    assert_eq!(drag(before, before + up), within, "in the Before view");
    assert_eq!(drag(before, after + up), within, "from the Before view into the After view");
    assert_eq!(drag(after, before + up), within, "and back");
}

/// A click at Fit zooms in on the point clicked whichever view of a side-by-side or top/bottom
/// Before / After layout it lands in: both views then show the same part of the photo. A click
/// on the Before view used to be measured against the After view's rectangle, so it zoomed in on
/// the photo's edge (#1742).
#[test]
fn a_click_in_the_before_view_zooms_in_on_the_point_clicked() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "none", "filmstrip": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    let fit = |h: &mut Headless, mode: BeforeAfter| {
        h.app.ui.before_after = mode;
        h.app.ui.zoom = Zoom::Fit;
        h.app.ui.pan = Default::default();
        h.settle(SETTLE);
        (h.app.image_rect.expect("After view on screen"), h.app.canvas_rect.expect("canvas"))
    };
    for mode in [BeforeAfter::SideBySide, BeforeAfter::TopBottom] {
        let (img, canvas) = fit(&mut h, mode);
        let shift = match mode {
            BeforeAfter::SideBySide => egui::vec2(img.left() + img.right() - 2.0 * canvas.center().x, 0.0),
            _ => egui::vec2(0.0, img.top() + img.bottom() - 2.0 * canvas.center().y),
        };
        assert!(shift.length() > 100.0, "{mode:?}: two views, {shift:?} apart");
        // off the middle of the photo, so that a zoom on another point shows
        let after = img.center() + egui::vec2(img.width() * 0.3, img.height() * -0.25);
        let mut pans = Vec::new();
        for before_view in [false, true] {
            fit(&mut h, mode);
            click_at(&mut h, if before_view { after - shift } else { after });
            assert!(matches!(h.app.ui.zoom, Zoom::Percent(_)), "{mode:?}: the click zoomed in ({:?})", h.app.ui.zoom);
            pans.push(h.app.ui.pan);
        }
        let (a, b) = (pans[0], pans[1]);
        assert!((a.0 - 0.8).abs() < 0.02 && (a.1 - 0.25).abs() < 0.02, "{mode:?}: the After view zooms in on the point clicked ({a:?})");
        assert!((b.0 - a.0).abs() < 1e-3 && (b.1 - a.1).abs() < 1e-3, "{mode:?}: the Before view zooms in on the same point ({b:?}, not {a:?})");
    }
}

/// A texture mesh in its pane, excluding the Navigator's copy of the Main texture.
fn pane_mesh(h: &Headless, slot: Slot, pane: egui::Rect) -> egui::Rect {
    let tex = &h.app.renderer.textures[&slot];
    let meshes: Vec<_> = h
        .view
        .shapes
        .iter()
        .filter_map(|c| match &c.shape {
            egui::epaint::Shape::Mesh(m) if m.texture_id == tex.tex.id() && c.clip_rect == pane => Some(m.calc_bounds()),
            _ => None,
        })
        .collect();
    assert_eq!(meshes.len(), 1, "{slot:?}: one image clipped to {pane:?}, got {meshes:?}");
    meshes[0]
}

fn assert_rect(actual: egui::Rect, expected: egui::Rect) {
    assert!(
        (actual.min - expected.min).abs().max_elem() < 1.0 && (actual.max - expected.max).abs().max_elem() < 1.0,
        "image bounds {actual:?}, expected {expected:?}"
    );
}

type AnimationView = (RenderFixture, Headless, [egui::Rect; 2], std::rc::Rc<std::cell::Cell<bool>>);

/// Start with both textures ready, then hold replacement renders so worker timing cannot hide
/// a frame of the transition or replace a cached tile under the assertions. One real 6000×4000
/// file-backed photo keeps the render work the animation needs, without the demo's neighbours.
fn animation_view(mode: BeforeAfter, zoom: Zoom) -> AnimationView {
    let fixture = RenderFixture::new("before-after-animation", 1);
    let app = LightcraftApp::new(fixture.session(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    assert_eq!(h.app.session.catalog.len(), 1, "one real 24 MP photo");
    let r = h.request("ui.set", json!({"view": "detail", "right": "none", "filmstrip": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    let id = h.app.session.active().expect("a photo is open");
    let photo = h.app.session.catalog.photo(id).expect("it is in the catalog");
    assert_eq!((photo.width, photo.height), (WIDTH, HEIGHT), "the render fixture is a real 24 MP photo");
    // settle the single photo's source and Main render before the second pane exists: both pane
    // jobs then reuse the decoded 24 MP source instead of decoding it twice
    h.app.ui.before_after = BeforeAfter::Off;
    h.app.ui.zoom = zoom;
    h.app.ui.pan = (0.5, 0.5);
    h.app.ui.click_zoom = 300;
    assert!(h.settle(SETTLE), "the single photo's source and Main render settle");
    h.app.ui.before_after = mode;
    assert!(h.settle(SETTLE), "both pane renders settled");
    let before_id = h.app.renderer.textures[&Slot::Before].tex.id();
    let before = h
        .view
        .shapes
        .iter()
        .find_map(|c| match &c.shape {
            egui::epaint::Shape::Mesh(m) if m.texture_id == before_id => Some(c.clip_rect),
            _ => None,
        })
        .expect("Before image on screen");
    let canvas = h.app.canvas_rect.expect("canvas");
    let shift = 2.0 * (canvas.center() - before.center());
    let after = before.translate(shift);
    assert!(canvas.contains_rect(before) && canvas.contains_rect(after), "both clips stay in the canvas");
    assert!(!before.intersects(after), "pane clips do not overlap");
    let open = std::rc::Rc::new(std::cell::Cell::new(false));
    h.app.renderer.set_offload(Box::new(RenderGate::new(open.clone())));
    (fixture, h, [before, after], open)
}

fn queue_click(h: &mut Headless, pos: egui::Pos2) {
    h.app.synthetic.extend([
        egui::Event::PointerMoved(pos),
        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() },
        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() },
    ]);
    while !h.app.synthetic.is_empty() {
        h.step();
    }
    assert!(h.app.ui.zoom_anim, "the click started an animation");
}

fn check_click_animation(mode: BeforeAfter) {
    let (_fx, mut h, [before, after], open) = animation_view(mode, Zoom::Fit);
    let shift = before.center() - after.center();
    let fit = h.app.image_rect.expect("Fit image");
    let id = h.app.session.active().expect("photo");
    let photo = h.app.session.catalog.photo(id).expect("photo");
    let native = [photo.width as usize, photo.height as usize];
    let aspect = native[0] as f32 / native[1] as f32;
    // Exercise clicks in both panes, including their return to Fit, without settling the motion.
    for before_click in [false, true] {
        for zoom_in in [true, false] {
            let pos = if zoom_in { fit.center() + egui::vec2(fit.width() * 0.3, fit.height() * -0.25) } else { after.center() };
            queue_click(&mut h, if before_click { pos + shift } else { pos });
            assert_eq!(h.app.ui.zoom, if zoom_in { Zoom::Percent(300.0) } else { Zoom::Fit });
            if zoom_in {
                let pan = h.app.ui.pan;
                assert!((pan.0 - 0.8).abs() < 0.02 && (pan.1 - 0.25).abs() < 0.02, "{mode:?}: clicked point {pan:?}");
            }
            let target = crate::panels::detail::fit_rect(after, aspect, h.app.ui.zoom, native, 1.0, h.app.ui.pan);
            let mut intermediate = 0;
            let mut keys = std::collections::HashSet::new();
            for _ in 0..40 {
                h.step();
                keys.insert((h.app.renderer.wanted(Slot::Before), h.app.renderer.wanted(Slot::Main)));
                let img = h.app.image_rect.expect("animated image");
                let between = img.width() > fit.width() + 1.0 && img.width() < native[0] as f32 * 3.0 - 1.0;
                if between {
                    intermediate += 1;
                }
                if between || !h.app.ui.zoom_anim {
                    let a = pane_mesh(&h, Slot::Main, after);
                    let b = pane_mesh(&h, Slot::Before, before);
                    assert_rect(b, a.translate(shift));
                }
            }
            assert!(intermediate > 0, "{mode:?}: inspected intermediate animation frames");
            assert!(!h.app.ui.zoom_anim, "animation finished");
            assert_rect(h.app.image_rect.expect("settled image"), target);
            assert_rect(pane_mesh(&h, Slot::Main, after), crate::panels::detail::fit_texture_rect(target, h.app.renderer.textures[&Slot::Main].size));
            assert_eq!(keys.len(), 1, "both panes request stable final-size renders throughout the animation: {keys:?}");
        }
    }
    open.set(true);
    assert!(h.settle(SETTLE));
}

#[test]
fn both_before_after_panes_use_the_animated_rect_side_by_side() {
    check_click_animation(BeforeAfter::SideBySide);
}

#[test]
fn both_before_after_panes_use_the_animated_rect_top_bottom() {
    check_click_animation(BeforeAfter::TopBottom);
}

fn check_region_animation(mode: BeforeAfter) {
    let (_fx, mut h, [before, after], open) = animation_view(mode, Zoom::Percent(200.0));
    let shift = before.center() - after.center();
    let start = h.app.image_rect.expect("200 percent image");
    let tiles = [(Slot::RegionBefore, before, true), (Slot::Region, after, false)].map(|(slot, pane, is_before)| {
        let tex = &h.app.renderer.textures[&slot];
        let tile = h.app.region_tiles[&(is_before, tex.key)];
        pane_mesh(&h, slot, pane);
        (slot, pane, tile, tex.key)
    });
    h.app.ui.zoom = Zoom::Percent(400.0);
    h.app.ui.zoom_anim = true;
    let mut intermediate = 0;
    let mut keys = std::collections::HashSet::new();
    for _ in 0..40 {
        h.step();
        keys.insert((h.app.renderer.wanted(Slot::RegionBefore), h.app.renderer.wanted(Slot::Region)));
        let img = h.app.image_rect.expect("animated image");
        if img.width() > start.width() + 1.0 && img.width() < start.width() * 2.0 - 1.0 {
            intermediate += 1;
        }
        if img.width() <= start.width() + 1.0 {
            continue;
        }
        for (slot, pane, tile, key) in tiles {
            assert_eq!(h.app.renderer.textures[&slot].key, key, "the cached tile stays on screen while renders wait");
            let full = if tile.before { img.translate(shift) } else { img };
            let (fw, fh) = (tile.full.0 as f32, tile.full.1 as f32);
            let w = tile.window;
            let expected = egui::Rect::from_min_size(
                full.min + egui::vec2(w.x as f32 / fw * full.width(), w.y as f32 / fh * full.height()),
                egui::vec2(w.w as f32 / fw * full.width(), w.h as f32 / fh * full.height()),
            );
            assert_rect(pane_mesh(&h, slot, pane), expected);
        }
    }
    assert!(intermediate > 0, "{mode:?}: inspected intermediate region frames");
    assert!(!h.app.ui.zoom_anim);
    assert!((h.app.image_rect.expect("settled image").width() - start.width() * 2.0).abs() < 1.0);
    assert_eq!(keys.len(), 1, "region requests use the final target throughout the animation: {keys:?}");
    open.set(true);
    assert!(h.settle(SETTLE));
}

#[test]
fn before_after_region_tiles_use_the_animated_rect_side_by_side() {
    check_region_animation(BeforeAfter::SideBySide);
}

#[test]
fn before_after_region_tiles_use_the_animated_rect_top_bottom() {
    check_region_animation(BeforeAfter::TopBottom);
}

/// Mean (r, g, b) of the 41 × 41 screen pixels around `at`.
fn mean_around(shot: &egui::ColorImage, at: egui::Pos2) -> [f32; 3] {
    let mut sum = [0.0f32; 3];
    let mut n = 0.0;
    for y in (at.y as usize - 20)..=(at.y as usize + 20) {
        for x in (at.x as usize - 20)..=(at.x as usize + 20) {
            let c = shot[(x, y)];
            sum[0] += f32::from(c.r());
            sum[1] += f32::from(c.g());
            sum[2] += f32::from(c.b());
            n += 1.0;
        }
    }
    sum.map(|s| s / n)
}

/// Zoomed in to compare a detail, every Before / After view still shows the edited photo on its
/// After side. A wipe drew its line through the middle of the photo, which zoomed in is mostly off
/// screen: the whole view was the Before, the original photo (#1351).
#[test]
fn zoomed_in_the_after_side_shows_the_edits() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "none", "filmstrip": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "light.exposure", "value": 1.5}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let shot = |h: &mut Headless, mode: BeforeAfter, zoom: Zoom| {
        h.app.ui.before_after = mode;
        h.app.ui.zoom = zoom;
        // (far enough from the middle of the photo that, zoomed in, it is off screen)
        h.app.ui.pan = (0.25, 0.75);
        h.settle(SETTLE);
        h.paint()
    };
    for zoom in [Zoom::Fit, Zoom::Percent(100.0), Zoom::Percent(400.0)] {
        let (edited, original) = (shot(&mut h, BeforeAfter::Off, zoom), shot(&mut h, BeforeAfter::Original, zoom));
        let c = h.app.canvas_rect.expect("canvas").center();
        let luma = |m: [f32; 3]| m.iter().sum::<f32>();
        for mode in [BeforeAfter::SideBySide, BeforeAfter::TopBottom, BeforeAfter::Split, BeforeAfter::SplitTopBottom] {
            let s = shot(&mut h, mode, zoom);
            let canvas = h.app.canvas_rect.expect("canvas");
            // the middle of the After pane, or of the After side of the line
            let (after, before) = match mode {
                BeforeAfter::SideBySide | BeforeAfter::Split => {
                    (c + egui::vec2(canvas.width() / 4.0, 0.0), c - egui::vec2(canvas.width() / 4.0, 0.0))
                }
                _ => (c + egui::vec2(0.0, canvas.height() / 4.0), c - egui::vec2(0.0, canvas.height() / 4.0)),
            };
            let (a, b) = (mean_around(&s, after), mean_around(&s, before));
            if matches!(mode, BeforeAfter::Split | BeforeAfter::SplitTopBottom) {
                // a wipe shows the loupe's own pixels on each side of the line
                let (e, o) = (mean_around(&edited, after), mean_around(&original, before));
                assert!((luma(a) - luma(e)).abs() < 6.0, "{mode:?} {zoom:?}: the After side {a:?} is the edited photo {e:?}");
                assert!((luma(b) - luma(o)).abs() < 6.0, "{mode:?} {zoom:?}: the Before side {b:?} is the original {o:?}");
            } else {
                // two views of the same point of the photo: the After one is the brighter
                assert!(luma(a) > luma(b) + 30.0, "{mode:?} {zoom:?}: the After {a:?} is the edited photo, brighter than the Before {b:?}");
            }
        }
    }
}

/// Show Original (`\`) is not one of the Before / After layouts, so the bottom bar's
/// Before/After (Y) button stays dark for it; clicking the button then lays out Before and After
/// side by side, as it does from the plain view. It used to light up for `\` too, so the same
/// lit button stood for two different views (#1497).
#[test]
fn show_original_does_not_light_the_before_after_button() {
    assert!(!BeforeAfter::Off.is_layout());
    assert!(!BeforeAfter::Original.is_layout());
    for mode in [BeforeAfter::SideBySide, BeforeAfter::Split, BeforeAfter::TopBottom, BeforeAfter::SplitTopBottom] {
        assert!(mode.is_layout(), "{mode:?}");
    }
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let id = h.app.session.visible_cloned()[2];
    h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0], "active": id.0}}), T);
    h.app.ui.view = ViewMode::Detail;
    h.settle(SETTLE);
    assert_eq!(h.request("engine.execute", json!({"command": "view.showOriginal"}), T)["ok"], true);
    assert_eq!(h.app.ui.before_after, BeforeAfter::Original);
    assert!(!h.app.ui.before_after.is_layout(), "the button is dark while the original is shown");
    h.settle(SETTLE);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "icon:beforeAfter"}), T)["ok"], true);
    assert_eq!(h.app.ui.before_after, BeforeAfter::SideBySide, "a click on the dark button opens the layout");
    assert_eq!(h.request("ui.clickWidget", json!({"id": "icon:beforeAfter"}), T)["ok"], true);
    assert_eq!(h.app.ui.before_after, BeforeAfter::Off, "a second click closes it");
}

/// #2248 and review of #3993: until the Before render of a photo arrives, only pixels known to be a render of its
/// before settings stand in for it. A thumbnail rendered from the photo as it is stands in while its settings are its
/// before settings. An edited photo gets no stand-in, so switching photos with Before on no longer flashes the edits
/// first, and neither does a thumbnail kept from an older state of the photo once its settings match the before
/// settings again (Before set to the edited state, or the edit taken back). The After view keeps its stand-ins. Each
/// case runs twice: edited in the grid, which asks for the new thumbnail at once, and in the loupe with the filmstrip
/// hidden, where nothing asks for it again and only the photo the thumbnail was rendered from tells its pixels are older.
#[test]
fn the_before_view_stands_in_only_pixels_of_its_settings() {
    let set = |h: &mut Headless, command: &str, params: serde_json::Value| {
        assert_eq!(h.request("engine.execute", json!({"command": command, "params": params}), T)["ok"], true, "{command}");
    };
    let exposure = json!({"control": "light.exposure", "value": 1.5});
    let cases = ["unedited", "edited", "Before set to the edited state", "edit taken back"];
    for (case, in_loupe) in cases.into_iter().flat_map(|c| [(c, false), (c, true)]) {
        let at = if in_loupe { format!("{case}, in the loupe") } else { case.to_string() };
        let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
        let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
        let id = h.app.session.visible_cloned()[2];
        set(&mut h, "library.select", json!({"ids": [id.0], "active": id.0}));
        let unedited = h.app.session.catalog.photo(id).unwrap().develop.light.exposure;
        if case == "edit taken back" {
            set(&mut h, "develop.set", exposure.clone());
        }
        // the grid renders the thumbnail of the photo as it is now
        h.app.ui.view = ViewMode::PhotoGrid;
        assert!(
            h.step_until(SETTLE, |h| h.app.session.catalog.photo(id).is_some_and(|p| h.app.renderer.thumb_of_current(p).is_some())),
            "{at}: the thumbnail of the photo as it is"
        );
        // every render is held back from here on: the thumbnail stays as it was
        h.app.renderer.set_offload(Box::new(RenderGate::new(std::rc::Rc::new(std::cell::Cell::new(false)))));
        if in_loupe {
            // nothing on screen asks for the thumbnail again: its remembered job stays the one of its pixels
            h.app.ui.filmstrip = false;
            h.app.ui.view = ViewMode::Detail;
            h.step();
        }
        match case {
            "edited" => set(&mut h, "develop.set", exposure.clone()),
            "Before set to the edited state" => {
                set(&mut h, "develop.set", exposure.clone());
                set(&mut h, "beforeAfter.setBefore", json!({"source": "current"}));
            }
            "edit taken back" => set(&mut h, "develop.set", json!({"control": "light.exposure", "value": unedited})),
            _ => {}
        }
        let ph = h.app.session.catalog.photo(id).unwrap().clone();
        let matches_before = *ph.develop == h.app.session.before_settings(&ph);
        assert_eq!(matches_before, case != "edited", "{at}: the photo's settings against its before settings");
        assert!(h.app.renderer.thumb(id).is_some(), "{at}: a thumbnail is there that could stand in");
        h.app.ui.view = ViewMode::Detail;
        h.app.ui.before_after = BeforeAfter::Original;
        for _ in 0..5 {
            h.step();
        }
        assert!(h.app.renderer.textures.get(&Slot::Before).is_none_or(|t| t.photo != id), "{at}: no Before render of the photo yet");
        let shown = h.app.loupe_shown.filter(|s| s.0 == id).map(|s| s.1);
        if case == "unedited" {
            assert!(shown.is_some_and(|s| s != "none"), "{at}: a stand-in shows for Before, got {shown:?}");
        } else {
            assert_eq!(shown, Some("none"), "{at}: no stand-in for Before");
        }
        h.app.ui.before_after = BeforeAfter::Off;
        h.step();
        assert_ne!(h.app.loupe_shown.filter(|s| s.0 == id).map(|s| s.1), Some("none"), "{at}: the After view keeps a stand-in");
    }
}

/// Review of #3993: the bug shows when moving between photos with Before on. With two photos that both have a
/// thumbnail and every render held back, the edited one gets no stand-in for Before and the unedited one does, each
/// time the loupe moves to it: the rule is read for the photo shown.
#[test]
fn moving_between_photos_stands_in_for_before_only_on_the_unedited_one() {
    let set = |h: &mut Headless, command: &str, params: serde_json::Value| {
        assert_eq!(h.request("engine.execute", json!({"command": command, "params": params}), T)["ok"], true, "{command}");
    };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let ids = h.app.session.visible_cloned();
    let (edited, unedited) = (ids[2], ids[3]);
    set(&mut h, "library.select", json!({"ids": [edited.0], "active": edited.0}));
    set(&mut h, "develop.set", json!({"control": "light.exposure", "value": 1.5}));
    // the grid renders both thumbnails, the edited photo's with its edit
    h.app.ui.view = ViewMode::PhotoGrid;
    let has_thumb =
        |h: &Headless, id: lightcraft_catalog::PhotoId| h.app.session.catalog.photo(id).is_some_and(|p| h.app.renderer.thumb_of_current(p).is_some());
    assert!(h.step_until(SETTLE, |h| has_thumb(h, edited) && has_thumb(h, unedited)), "both thumbnails of the photos as they are");
    // every render is held back from here on: only the thumbnails can stand in
    h.app.renderer.set_offload(Box::new(RenderGate::new(std::rc::Rc::new(std::cell::Cell::new(false)))));
    h.app.ui.view = ViewMode::Detail;
    h.app.ui.before_after = BeforeAfter::Original;
    for (id, name, stands_in) in [(edited, "edited", false), (unedited, "unedited", true), (edited, "edited again", false)] {
        set(&mut h, "library.select", json!({"ids": [id.0], "active": id.0}));
        for _ in 0..5 {
            h.step();
        }
        assert!(h.app.renderer.textures.get(&Slot::Before).is_none_or(|t| t.photo != id), "{name}: no Before render of the photo yet");
        let shown = h.app.loupe_shown.filter(|s| s.0 == id).map(|s| s.1);
        if stands_in {
            assert!(shown.is_some_and(|s| s != "none"), "{name}: a stand-in shows for Before, got {shown:?}");
        } else {
            assert_eq!(shown, Some("none"), "{name}: no stand-in for Before");
        }
    }
}

/// With no stand-in for an edited photo's Before view (#2248), the view says why it is empty while
/// its render is on its way, as the After view does, instead of a blank frame.
#[test]
fn an_empty_before_view_says_it_is_rendering() {
    use std::{cell::Cell, rc::Rc};
    let says = |h: &Headless| {
        h.view.shapes.iter().any(|c| matches!(&c.shape, egui::epaint::Shape::Text(t) if t.galley.text() == crate::i18n::tr("Rendering…")))
    };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.app.ui.settings.loupe_messages = true;
    let id = h.app.session.visible_cloned()[2];
    assert_eq!(h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0], "active": id.0}}), T)["ok"], true);
    assert_eq!(h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "light.exposure", "value": 1.5}}), T)["ok"], true);
    h.settle(SETTLE);
    // the Before render is held back: nothing of its own to draw, and no stand-in for an edited photo
    let open = Rc::new(Cell::new(false));
    h.app.renderer.set_offload(Box::new(RenderGate::new(open.clone())));
    h.app.ui.view = ViewMode::Detail;
    h.app.ui.before_after = BeforeAfter::Original;
    for _ in 0..5 {
        h.step();
    }
    assert!(h.app.renderer.textures.get(&Slot::Before).is_none_or(|t| t.photo != id), "no Before render of the photo yet");
    assert!(says(&h), "the empty Before view says it is rendering");
    open.set(true);
    assert!(h.step_until(SETTLE, |h| !says(h)), "gone once the render lands");
}

/// Review of #3993: in Side by Side and Top/Bottom, a Before render that fails while the After one succeeds shows
/// its error in the Before pane, and no edited stand-in takes its place; in the Split and Top/Bottom wipes, on the
/// Before side of the line, which the After view no longer covers. There and in the Before view alone, the photo
/// opens fine, so the error comes without the "can't be opened" heading, with how to try again under it.
#[test]
fn a_failed_before_render_says_so_in_its_pane() {
    use crate::render::RenderOffload;
    use lightcraft_engine::RenderJob;
    use lightcraft_engine::media::RenderResult;
    /// Runs every job, except that a Before render fails.
    struct BeforeFails(Vec<(Slot, RenderResult, f64)>);
    impl RenderOffload for BeforeFails {
        fn try_start(&mut self, slot: Slot, job: RenderJob) -> Option<RenderJob> {
            let mut r = job.run();
            if slot == Slot::Before {
                r.rendered = Err("the test's Before render fails".into());
            }
            self.0.push((slot, r, 0.0));
            None
        }
        fn finished(&mut self) -> Vec<(Slot, RenderResult, f64)> {
            std::mem::take(&mut self.0)
        }
    }
    let text = |h: &Headless, want: &str| h.view.shapes.iter().any(|c| matches!(&c.shape, egui::epaint::Shape::Text(t) if t.galley.text() == want));
    let modes = [BeforeAfter::SideBySide, BeforeAfter::TopBottom, BeforeAfter::Split, BeforeAfter::SplitTopBottom, BeforeAfter::Original];
    for mode in modes {
        let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
        let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
        h.view.ctx.enable_accesskit();
        let id = h.app.session.visible_cloned()[2];
        assert_eq!(h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0], "active": id.0}}), T)["ok"], true);
        assert_eq!(
            h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "light.exposure", "value": 1.5}}), T)["ok"],
            true
        );
        h.app.renderer.set_offload(Box::new(BeforeFails(Vec::new())));
        h.app.ui.view = ViewMode::Detail;
        h.app.ui.before_after = mode;
        assert!(
            h.step_until(SETTLE, |h| h.app.renderer.failure_of(Slot::Before, id).is_some()
                && h.app.renderer.textures.get(&Slot::Main).is_some_and(|t| t.photo == id)),
            "{mode:?}: the Before render failed and the After one landed"
        );
        h.step();
        // (the pane paints its message only when it drew nothing: no edited stand-in took its place)
        assert!(text(&h, "the test's Before render fails"), "{mode:?}: the Before pane shows its error");
        // …and where to go from there, which a screen reader reads with the error (review of #3993)
        let hint = crate::thumb::failure_hint(false);
        assert!(text(&h, hint), "{mode:?}: the Before pane says how to try again");
        let tree = h.view.accesskit.as_ref().expect("an accessibility tree");
        assert!(
            // (egui gives a label's text as the node's value)
            tree.nodes.iter().any(|(_, n)| n.value().is_some_and(|l| l.contains("the test's Before render fails") && l.contains(hint))),
            "{mode:?}: the error and the hint are in the accessibility tree"
        );
        assert!(!text(&h, crate::i18n::tr("This photo can't be opened")), "{mode:?}: no \"can't be opened\" for a photo that opens");
    }
}

/// Review of #3993: in a wipe, a photo that can't be opened says so on the After side of the line. Its error was one
/// unwrapped line clipped only to the canvas, so a long one ran over the line onto the Before side and past the
/// canvas edge. It is now wrapped and clipped to its side, as the Before side's message is.
#[test]
fn a_long_error_stays_on_the_after_side_of_a_wipe() {
    use crate::render::RenderOffload;
    use lightcraft_engine::RenderJob;
    use lightcraft_engine::media::RenderResult;
    const ERROR: &str = "can't read D:/Photos/2026/Trips/A long folder name/Another long folder name/One more folder/IMG_20260101_123456.CR3";
    /// Runs every job and fails it, thumbnails too, so nothing stands in for the photo. The Before side's render
    /// fails with a short error of its own, so only the After side shows the long one.
    struct AllFail(Vec<(Slot, RenderResult, f64)>);
    impl RenderOffload for AllFail {
        fn try_start(&mut self, slot: Slot, job: RenderJob) -> Option<RenderJob> {
            let mut r = job.run();
            r.rendered = Err(if matches!(slot, Slot::Before | Slot::RegionBefore) { "Before fails" } else { ERROR }.into());
            self.0.push((slot, r, 0.0));
            None
        }
        fn finished(&mut self) -> Vec<(Slot, RenderResult, f64)> {
            std::mem::take(&mut self.0)
        }
    }
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.renderer.set_offload(Box::new(AllFail(Vec::new())));
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let id = h.app.session.visible_cloned()[2];
    assert_eq!(h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0], "active": id.0}}), T)["ok"], true);
    h.app.ui.view = ViewMode::Detail;
    h.app.ui.before_after = BeforeAfter::Split;
    let error_shape = |h: &Headless| {
        h.view.shapes.iter().find_map(|c| match &c.shape {
            egui::epaint::Shape::Text(t) if t.galley.text().replace('\n', " ").contains("IMG_20260101_123456") => Some(t.visual_bounding_rect()),
            _ => None,
        })
    };
    assert!(
        h.step_until(SETTLE, |h| h.app.renderer.failure_of(Slot::Main, id).is_some() && error_shape(h).is_some()),
        "the After side says the photo can't be opened"
    );
    // (checked on the frame that paints it)
    let (img, canvas) = (h.app.image_rect.expect("image"), h.app.canvas_rect.expect("canvas"));
    let after_side = crate::region::window_clip(BeforeAfter::Split, false, canvas, canvas, img);
    let text = error_shape(&h).expect("the error is painted");
    assert!(after_side.expand(0.5).contains_rect(text), "the error {text:?} stays on the After side {after_side:?}");
}

/// Review of #3993: a wipe (Split, Top/Bottom wipe) drew the edited After view across the whole canvas and covered
/// its Before side only once the Before render was there, so the edits showed on the Before side until then. The
/// After view now stays on its side of the line, and the Before side follows the Before view's rule: with the Before
/// render of an edited photo on its way, it shows no pixels and says it is rendering, until the render lands there.
#[test]
fn a_wipe_shows_no_edits_on_its_before_side() {
    use std::{cell::Cell, rc::Rc};
    for mode in [BeforeAfter::Split, BeforeAfter::SplitTopBottom] {
        let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
        let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
        h.app.ui.settings.loupe_messages = true;
        let id = h.app.session.visible_cloned()[2];
        assert_eq!(h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0], "active": id.0}}), T)["ok"], true);
        assert_eq!(
            h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "light.exposure", "value": 1.5}}), T)["ok"],
            true
        );
        h.app.ui.view = ViewMode::Detail;
        assert!(h.settle(SETTLE), "{mode:?}: the edited photo's render settles");
        assert!(h.app.renderer.textures.get(&Slot::Main).is_some_and(|t| t.photo == id), "{mode:?}: the After view has its render");
        // the Before render is held back
        let open = Rc::new(Cell::new(false));
        h.app.renderer.set_offload(Box::new(RenderGate::new(open.clone())));
        h.app.ui.before_after = mode;
        for _ in 0..5 {
            h.step();
        }
        assert!(h.app.renderer.textures.get(&Slot::Before).is_none_or(|t| t.photo != id), "{mode:?}: no Before render of the photo yet");
        let (img, canvas) = (h.app.image_rect.expect("image"), h.app.canvas_rect.expect("canvas"));
        let side = crate::region::window_clip(mode, true, canvas, canvas, img);
        assert!(side.is_positive() && side.width() * side.height() < canvas.width() * canvas.height(), "{mode:?}: the Before side {side:?}");
        // where each texture of the renderer shows on the Before side
        let on_side = |h: &Headless, slots: &dyn Fn(&Slot) -> bool| -> Vec<egui::Rect> {
            let ids: Vec<egui::TextureId> = h.app.renderer.textures.iter().filter(|(s, _)| slots(s)).map(|(_, t)| t.id()).collect();
            h.view
                .shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::epaint::Shape::Mesh(m) if ids.contains(&m.texture_id) => Some(m.calc_bounds().intersect(c.clip_rect).intersect(side)),
                    _ => None,
                })
                .filter(|r| r.width() > 0.5 && r.height() > 0.5)
                .collect()
        };
        let not_before = |s: &Slot| !matches!(s, Slot::Before | Slot::RegionBefore);
        assert_eq!(on_side(&h, &not_before), Vec::<egui::Rect>::new(), "{mode:?}: no edited pixels on the Before side");
        let says = |h: &Headless| {
            h.view.shapes.iter().any(|c| {
                matches!(&c.shape, egui::epaint::Shape::Text(t)
                    if t.galley.text() == crate::i18n::tr("Rendering…") && side.contains(t.visual_bounding_rect().center()))
            })
        };
        assert!(says(&h), "{mode:?}: the Before side says it is rendering");
        open.set(true);
        assert!(
            h.step_until(SETTLE, |h| h.app.renderer.textures.get(&Slot::Before).is_some_and(|t| t.photo == id)),
            "{mode:?}: the Before render lands"
        );
        h.step();
        assert!(!on_side(&h, &|s| *s == Slot::Before).is_empty(), "{mode:?}: the Before render shows on its side");
        assert!(!says(&h), "{mode:?}: and the Before side no longer says it is rendering");
    }
}

/// Review of #3993: hovering a look in the Profile browser drew it (the edits with that look) across the whole
/// canvas of a wipe, and the Before side said nothing while its render was on its way, so the edits showed there.
/// The hovered look now stays on the After side, as the After view does, and the Before side says it is rendering.
#[test]
fn a_wipe_keeps_a_hovered_look_off_its_before_side() {
    use std::{cell::Cell, rc::Rc};
    for mode in [BeforeAfter::Split, BeforeAfter::SplitTopBottom] {
        let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
        let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
        h.app.ui.settings.loupe_messages = true;
        let id = h.app.session.visible_cloned()[2];
        assert_eq!(h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0], "active": id.0}}), T)["ok"], true);
        assert_eq!(
            h.request("engine.execute", json!({"command": "develop.set", "params": {"control": "light.exposure", "value": 1.5}}), T)["ok"],
            true
        );
        h.app.ui.view = ViewMode::Detail;
        assert_eq!(h.request("engine.execute", json!({"command": "panel.profiles"}), T)["ok"], true);
        assert!(h.settle(SETTLE), "{mode:?}: the edited photo's render settles");
        // only the Before render is held back: the hovered look renders
        let open = Rc::new(Cell::new(false));
        h.app.renderer.set_offload(Box::new(RenderGate::holding(open.clone(), |s| s == Slot::Before)));
        h.app.ui.before_after = mode;
        assert_eq!(h.request("ui.hoverWidget", json!({"id": "profileCell:lc.vivid"}), T)["ok"], true);
        assert!(
            h.step_until(SETTLE, |h| h.app.loupe_shown.is_some_and(|(p, shown)| p == id && shown == "hover")),
            "{mode:?}: the hovered look is on screen"
        );
        h.step();
        assert!(h.app.renderer.textures.get(&Slot::Before).is_none_or(|t| t.photo != id), "{mode:?}: no Before render of the photo yet");
        let (img, canvas) = (h.app.image_rect.expect("image"), h.app.canvas_rect.expect("canvas"));
        let side = crate::region::window_clip(mode, true, canvas, canvas, img);
        let hover = h.app.renderer.textures[&Slot::Hover].tex.id();
        let on_side: Vec<egui::Rect> = h
            .view
            .shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::epaint::Shape::Mesh(m) if m.texture_id == hover => Some(m.calc_bounds().intersect(c.clip_rect).intersect(side)),
                _ => None,
            })
            .filter(|r| r.width() > 0.5 && r.height() > 0.5)
            .collect();
        assert_eq!(on_side, Vec::<egui::Rect>::new(), "{mode:?}: the hovered look stays off the Before side");
        let says = h.view.shapes.iter().any(|c| {
            matches!(&c.shape, egui::epaint::Shape::Text(t)
                if t.galley.text() == crate::i18n::tr("Rendering…") && side.contains(t.visual_bounding_rect().center()))
        });
        assert!(says, "{mode:?}: the Before side says it is rendering");
    }
}
