//! Headless tests of the filmstrip: file-name labels (#266) — a name with multi-byte (CJK)
//! characters is drawn without panicking — and its stack badges, which expand / collapse a stack.

use std::time::Duration;

use lightcraft_catalog::{Op, Stack, StackId};
use serde_json::json;

use crate::headless::Headless;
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

/// Detail view with the Presets panel beside the filmstrip and the first photo selected, and the strip's rect.
fn presets_beside_the_filmstrip() -> (Headless, egui::Rect) {
    let mut session = lightcraft_engine::Session::with_demo();
    let first = session.visible_cloned()[0];
    let app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    h.app.ui.presets = true;
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [first.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.settle(SETTLE), "the filmstrip settles");
    let strip = h.app.widgets.iter().find(|(w, _)| w == "filmstrip").map(|(_, r)| *r).expect("filmstrip drawn");
    (h, strip)
}

/// A right-click counts where its button went up, also when the pointer moves on before the pass runs: the photo menu
/// opens only for a release on the part of a cell that shows, and not when the pointer moved into the hidden part,
/// where what lies over it opens its own menu (#6897).
#[test]
fn a_move_after_the_right_click_release_does_not_change_which_photo_menu_opens() {
    for case in ["preset, then hidden cell", "preset, then shown cell", "shown cell, then its hidden part"] {
        let (mut h, strip) = presets_beside_the_filmstrip();
        let cells: Vec<egui::Rect> =
            h.app.widgets.iter().filter(|(w, _)| w.starts_with("film:") && !w.starts_with("film:stack:")).map(|(_, r)| *r).collect();
        // the cell the strip's right edge cuts through
        let cut = *cells.iter().find(|c| c.left() + 2.0 < strip.right() && c.right() > strip.right() + 2.0).expect("a cell cut by the edge");
        let shown = egui::pos2((cut.left() + strip.right()) / 2.0, cut.center().y);
        let hidden = egui::pos2((strip.right() + cut.right()) / 2.0, cut.center().y);
        let preset = h
            .app
            .widget_hits
            .iter()
            .filter(|(w, _)| w.starts_with("preset:"))
            .map(|(_, row)| row.interact_rect)
            .find(|row| row.is_positive() && cells.iter().all(|c| !c.intersects(*row)))
            .expect("a preset row clear of every cell")
            .center();
        let (release, last, opens) = match case {
            "preset, then hidden cell" => (preset, hidden, false),
            "preset, then shown cell" => (preset, shown, false),
            // the hidden part lies under the preset panel: the pointer is on what covers it, and that opens its own menu
            _ => (shown, hidden, false),
        };
        let selection = |h: &Headless| (h.app.session.selection.active, h.app.session.selection.ids.clone());
        let before = selection(&h);

        let (button, modifiers) = (egui::PointerButton::Secondary, egui::Modifiers::NONE);
        h.events.push(egui::Event::PointerMoved(release));
        h.step();
        h.events.push(egui::Event::PointerButton { pos: release, button, pressed: true, modifiers });
        h.step();
        h.events.push(egui::Event::PointerButton { pos: release, button, pressed: false, modifiers });
        h.events.push(egui::Event::PointerMoved(last));
        h.step();
        assert!(h.settle(SETTLE), "{case}: the menu settles");

        assert_eq!(h.app.widgets.iter().any(|(w, _)| w == "button:contextSetRating"), opens, "{case}: photo menu");
        if !opens {
            assert_eq!(selection(&h), before, "{case}: the selection stays");
        }
    }
}

/// A right-click released on one shown photo opens that photo's menu, also when the pointer moves onto the next shown
/// photo in the same pass: the other photo's menu does not open and the click is not lost (#6897).
#[test]
fn a_move_onto_another_photo_after_the_right_click_release_opens_the_released_photo_menu() {
    let (mut h, strip) = presets_beside_the_filmstrip();
    let cells: Vec<(String, egui::Rect)> = h
        .app
        .widgets
        .iter()
        .filter(|(w, r)| w.starts_with("film:") && !w.starts_with("film:stack:") && strip.contains_rect(*r))
        .map(|(w, r)| (w.clone(), *r))
        .collect();
    assert!(cells.len() >= 3, "three cells show whole: {cells:?}");
    let released = &cells[1];
    let release = released.1.center();
    let last = cells[2].1.center();
    let target = h.app.session.visible_cloned().into_iter().find(|id| format!("film:{}", id.0) == released.0).expect("the released photo");
    assert_ne!(h.app.session.selection.active, Some(target), "the released photo starts unselected");

    let (button, modifiers) = (egui::PointerButton::Secondary, egui::Modifiers::NONE);
    h.events.push(egui::Event::PointerMoved(release));
    h.step();
    h.events.push(egui::Event::PointerButton { pos: release, button, pressed: true, modifiers });
    h.step();
    h.events.push(egui::Event::PointerButton { pos: release, button, pressed: false, modifiers });
    h.events.push(egui::Event::PointerMoved(last));
    h.step();
    assert!(h.settle(SETTLE), "the menu settles");

    assert!(h.app.widgets.iter().any(|(w, _)| w == "button:contextSetRating"), "the released photo's menu opens");
    assert_eq!(h.app.session.selection.active, Some(target), "the menu selects the released photo");
}

/// The strip builds a cell beyond each visible edge, hidden under the dock column beside it. A right-click on a
/// preset there is the preset's alone: no photo menu opens and the selection stays (#6897).
#[test]
fn a_right_click_on_a_preset_over_a_hidden_filmstrip_cell_opens_only_the_preset_menu() {
    let (mut h, strip) = presets_beside_the_filmstrip();
    // a point on a preset row, as clipped, that is also in a cell's full rect but outside the strip
    let pos = h
        .app
        .widget_hits
        .iter()
        .filter(|(w, _)| w.starts_with("preset:"))
        .flat_map(|(_, row)| {
            let cells = h.app.widgets.iter().filter(|(w, _)| w.starts_with("film:") && !w.starts_with("film:stack:"));
            cells.map(move |(_, cell)| row.interact_rect.intersect(*cell))
        })
        .find_map(|mut overlap| {
            overlap.min.x = overlap.min.x.max(strip.right() + 1.0);
            overlap.is_positive().then(|| overlap.center())
        })
        .expect("a preset row lies over a filmstrip cell hidden past the strip's right edge");
    let selection = |h: &Headless| (h.app.session.selection.active, h.app.session.selection.ids.clone());
    let before = selection(&h);

    let (button, modifiers) = (egui::PointerButton::Secondary, egui::Modifiers::NONE);
    h.app.synthetic.push(egui::Event::PointerMoved(pos));
    h.step();
    h.app.synthetic.push(egui::Event::PointerButton { pos, button, pressed: true, modifiers });
    h.step();
    h.app.synthetic.push(egui::Event::PointerButton { pos, button, pressed: false, modifiers });
    assert!(h.settle(SETTLE), "the menu settles");

    assert!(!h.app.widgets.iter().any(|(w, _)| w == "button:contextSetRating"), "no photo menu");
    let text = h.view.painted_text();
    assert!(text.iter().any(|t| t == "Add to Favorites"), "the preset's menu is open: {text:?}");
    assert_eq!(selection(&h), before, "the selection stays");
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
