//! Headless tests of the filmstrip: file-name labels (#266) — a name with multi-byte (CJK)
//! characters is drawn without panicking — and its stack badges, which expand / collapse a stack.

use std::time::Duration;

use lightcraft_catalog::{Op, Stack, StackId};
use serde_json::json;

use crate::headless::{Headless, RenderGate};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

#[test]
fn filmstrip_shows_a_cjk_file_name() {
    let mut session = lightcraft_engine::Session::with_demo();
    let first = session.visible_cloned()[0];
    let source = session.catalog.photo(first).expect("demo photo").source.clone();
    // the name from #266: cutting it at byte 13 lands inside '限'
    session.catalog.apply(Op::SetFile { id: first, file_name: "202407層三限定訂閱圖(4).jpg".into(), source }).unwrap();
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.settings.film_names = true; // labels at rest, not only on hover
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let film = format!("film:{}", first.0);
    assert!(h.app.widgets.iter().any(|(w, _)| *w == film), "{film} drawn in the filmstrip");
}

/// The name and format of a cell show only while the pointer is over it or it has the keyboard focus
/// (or always when "Show file names" is on), and showing them moves nothing: the picture keeps its rect.
#[test]
fn filmstrip_labels_show_on_hover_and_keyboard_focus_without_moving_the_picture() {
    use egui::epaint::Shape;
    let library = crate::tests_fixtures::SyntheticLibrary::with_photos("filmstrip-labels", 3);
    let mut app = library.app();
    let vis = app.session.visible_cloned();
    let (active, hovered, focused) = (vis[0], vis[1], vis[2]);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    // an unselected photo for the hovered and focused cells: selection must not be what shows the labels
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [active.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    // the pointer starts away from the strip (the window's top-left corner)
    let r = h.request("ui.move", json!({"x": 1.0, "y": 1.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.settle(SETTLE), "the filmstrip settles");
    // the cell's name and format texts, and its picture's rect, from the last frame
    let cell_paint = |h: &Headless, id: lightcraft_catalog::PhotoId| -> (Vec<String>, Option<egui::Rect>) {
        let cell = h.app.widgets.iter().find(|(w, _)| *w == format!("film:{}", id.0)).map(|(_, r)| *r).expect("cell drawn");
        let tex = h.app.renderer.thumb(id).map(|t| t.id());
        let (mut texts, mut picture) = (Vec::new(), None);
        for s in h.view.painted_shapes() {
            match s {
                Shape::Text(t) if cell.contains(t.pos) => texts.push(t.galley.job.text.clone()),
                Shape::Mesh(m) if Some(m.texture_id) == tex && cell.contains_rect(m.calc_bounds()) => picture = Some(m.calc_bounds()),
                _ => {}
            }
        }
        (texts, picture)
    };
    // the fixture's names are short, so `film_label` leaves the stem as it is
    let labels = |h: &Headless, id: lightcraft_catalog::PhotoId| -> bool {
        let photo = h.app.session.catalog.photo(id).expect("photo");
        let stem = photo.file_name.rsplit_once('.').map_or(photo.file_name.as_str(), |(n, _)| n).to_string();
        let (texts, _) = cell_paint(h, id);
        let (name, format) = (texts.contains(&stem), texts.contains(&photo.format));
        assert_eq!(name, format, "name and format go together: {texts:?}");
        name
    };
    let picture = |h: &Headless, id| cell_paint(h, id).1.expect("the cell's picture is painted");

    assert!(!labels(&h, hovered) && !labels(&h, focused), "no labels at rest, with the settings as they come");
    let (rest_h, rest_f) = (picture(&h, hovered), picture(&h, focused));

    let r = h.request("ui.hoverWidget", json!({"id": format!("film:{}", hovered.0)}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(labels(&h, hovered), "labels under the pointer");
    assert!(!labels(&h, focused) && !labels(&h, active), "and only there");
    assert_eq!(picture(&h, hovered), rest_h, "the picture does not move when the labels appear");

    // the pointer leaves, then the keyboard focus alone shows the labels
    let r = h.request("ui.move", json!({"x": 1.0, "y": 1.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(!labels(&h, hovered), "labels go when the pointer leaves");
    h.view.ctx.memory_mut(|m| m.request_focus(egui::Id::unique(("film", focused.0))));
    h.step();
    h.step();
    assert!(labels(&h, focused), "labels on the cell with the keyboard focus");
    assert!(!labels(&h, hovered), "and not on the others");
    assert_eq!(picture(&h, focused), rest_f, "the picture does not move for the focus either");

    // a saved `"filmNames": true` keeps them on every cell at rest
    h.view.ctx.memory_mut(|m| m.surrender_focus(egui::Id::unique(("film", focused.0))));
    let saved: crate::state::AppSettings = serde_json::from_value(json!({"filmNames": true})).unwrap();
    h.app.ui.settings.film_names = saved.film_names;
    h.step();
    h.step();
    assert!(labels(&h, hovered) && labels(&h, focused) && labels(&h, active), "always on when the setting is on");
}

#[test]
fn filmstrip_stack_badge_expands_and_collapses_the_stack() {
    // Badge routing needs three real photos, not full 24 MP demo renders.
    let library = crate::tests_fixtures::SyntheticLibrary::with_photos("filmstrip-stack-badge", 3);
    let mut app = library.app();
    let vis = app.session.visible_cloned();
    let (loose, top, member) = (vis[0], vis[1], vis[2]);
    let stack = Stack { id: StackId(1), photos: vec![top, member], collapsed: true };
    app.session.catalog.apply(Op::AddStack { stack }).unwrap();
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    // the loose photo is the one in the loupe: the stack isn't selected
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [loose.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.settle(SETTLE), "the filmstrip settles before clicking its stack badge");
    assert!(!h.app.session.visible_cloned().contains(&member), "collapsed: only the top shows");
    let badge = format!("film:stack:{}", top.0);
    let r = h.request("ui.clickWidget", json!({"id": badge}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.settle(SETTLE), "the expanded stack settles");
    assert!(!h.app.session.catalog.stack(StackId(1)).unwrap().collapsed, "a click on the badge expands the stack");
    assert!(h.app.session.visible_cloned().contains(&member));
    assert_eq!(h.app.session.selection.active, Some(loose), "the loupe keeps its photo");
    // a click of its own: one soon after the first is a double-click's second, which the badge ignores
    for _ in 0..60 {
        h.step();
    }
    let r = h.request("ui.clickWidget", json!({"id": badge}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.settle(SETTLE), "the collapsed stack settles");
    assert!(h.app.session.catalog.stack(StackId(1)).unwrap().collapsed, "a second click collapses it");
    assert!(!h.app.session.visible_cloned().contains(&member));
}

/// The filmstrip rings each selected photo in the theme's colours, set off from the picture by a
/// gap and inside its cell: the active photo's ring is heavier than the other selected photo's, and
/// a light theme gets no fixed white or grey ring.
#[test]
fn the_filmstrip_marks_the_active_photo_heavier_than_the_other_selected_one() {
    use egui::epaint::Shape;
    let mut session = lightcraft_engine::Session::with_demo();
    let ids = session.visible_cloned();
    let (a, b, c) = (ids[0], ids[1], ids[2]);
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.settings.appearance_mode = crate::state::AppearanceMode::Light;
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [a.0, b.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let t = crate::theme::Tokens::get(&h.view.ctx);
    assert!(crate::theme::current(&h.view.ctx).is_some_and(|k| !k.is_dark()));
    let active = h.app.session.selection.active.expect("active");
    let other = if active == a { b } else { a };
    let shapes = h.view.painted_shapes();
    // the rings in a photo's cell, after checking each is set off from the picture and stays in the cell
    let rings = |id: lightcraft_catalog::PhotoId| -> Vec<egui::Stroke> {
        let cell = h.app.widgets.iter().find(|(w, _)| *w == format!("film:{}", id.0)).map(|(_, r)| *r).expect("cell drawn");
        let tex = h.app.renderer.thumb(id).expect("thumbnail loaded").id();
        let picture = shapes
            .iter()
            .find_map(|s| match s {
                Shape::Mesh(m) if m.texture_id == tex && cell.contains_rect(m.calc_bounds()) => Some(m.calc_bounds()),
                _ => None,
            })
            .expect("the cell's picture is painted");
        shapes
            .iter()
            .filter_map(|s| match s {
                Shape::Rect(rs) if rs.stroke.width > 0.0 && rs.stroke_kind == egui::StrokeKind::Outside && cell.contains_rect(rs.rect) => {
                    let (ring, outer) = (rs.rect, rs.rect.expand(rs.stroke.width));
                    assert!(
                        ring.left() < picture.left()
                            && ring.right() > picture.right()
                            && ring.top() < picture.top()
                            && ring.bottom() > picture.bottom(),
                        "a gap parts the ring {ring:?} from the picture {picture:?}"
                    );
                    let near = |a: f32, b: f32| (a - b).abs() < 0.01;
                    assert!(
                        near(picture.left() - ring.left(), 2.0)
                            && near(ring.right() - picture.right(), 2.0)
                            && near(picture.top() - ring.top(), 2.0)
                            && near(ring.bottom() - picture.bottom(), 2.0),
                        "a 2 pt gap parts the ring {ring:?} from the picture {picture:?}"
                    );
                    assert!(cell.contains_rect(outer), "the ring {outer:?} stays in the cell {cell:?}");
                    Some(rs.stroke)
                }
                _ => None,
            })
            .collect()
    };
    let (on_active, on_other, on_unselected) = (rings(active), rings(other), rings(c));
    assert_eq!((on_active.len(), on_other.len()), (1, 1), "one ring each: {on_active:?} {on_other:?}");
    assert_eq!((on_active[0].color, on_other[0].color), (t.ring_active, t.ring_selected));
    assert!(on_active[0].width > on_other[0].width, "{on_active:?} {on_other:?}");
    assert!(
        (on_active[0].width - 2.0).abs() < 0.01 && (on_other[0].width - 1.0).abs() < 0.01,
        "the active ring is 2 pt and the other 1 pt: {on_active:?} {on_other:?}"
    );
    assert!(on_unselected.is_empty(), "{on_unselected:?}");
}

/// Until its thumbnail arrives, a selected filmstrip cell still carries the same theme-token rings
/// as a loaded one (LR-VIEW-FILMSTRIP / issue that #2768 covered).
#[test]
fn filmstrip_rings_selected_cells_whose_thumbnail_is_not_loaded() {
    use egui::epaint::Shape;
    let mut session = lightcraft_engine::Session::with_demo();
    let ids = session.visible_cloned();
    let (a, b, c) = (ids[0], ids[1], ids[2]);
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    // renders are held: the thumbnails stay unloaded however fast the machine is
    h.app.renderer.set_offload(Box::new(RenderGate::new(std::rc::Rc::new(std::cell::Cell::new(false)))));
    h.app.ui.settings.appearance_mode = crate::state::AppearanceMode::Light;
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [a.0, b.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    let active = h.app.session.selection.active.expect("active");
    let other = if active == a { b } else { a };
    assert!(h.app.renderer.thumb(active).is_none() && h.app.renderer.thumb(other).is_none(), "thumbnails are still loading");
    let t = crate::theme::Tokens::get(&h.view.ctx);
    let shapes = h.view.painted_shapes();
    let strokes = |id: lightcraft_catalog::PhotoId| -> Vec<(f32, egui::Color32)> {
        let cell = h.app.widgets.iter().find(|(w, _)| *w == format!("film:{}", id.0)).map(|(_, r)| *r).expect("cell drawn");
        shapes
            .iter()
            .filter_map(|s| match s {
                Shape::Rect(rs) if rs.stroke.width > 0.0 && rs.stroke_kind == egui::StrokeKind::Outside && cell.contains_rect(rs.rect) => {
                    Some((rs.stroke.width, rs.stroke.color))
                }
                _ => None,
            })
            .collect()
    };
    let (on_active, on_other, on_unselected) = (strokes(active), strokes(other), strokes(c));
    assert_eq!(on_active, vec![(3.0, t.ring_active), (1.0, t.ring_inner)]);
    assert_eq!(on_other, vec![(1.5, t.ring_selected)]);
    assert!(on_unselected.is_empty(), "{on_unselected:?}");
}
