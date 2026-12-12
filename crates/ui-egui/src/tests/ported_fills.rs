//! Skylar's four visual classes, checked on LightCraft's ported windows: a region that should carry a
//! panel's fill must be painted with it, not left showing the window through, and no bar may be drawn
//! without its own background. (DesignCraft found these by eye on the Mac build; these are the guards.)

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::tests_fixtures::SyntheticLibrary;
use crate::theme::Tokens;

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The colour painted at `at` by the last frame, the last shape covering the point winning.
fn colour_at(h: &mut Headless, at: egui::Pos2) -> Option<egui::Color32> {
    let mut found = None;
    for shape in h.view.painted_shapes() {
        if let egui::epaint::Shape::Rect(rect) = &shape
            && rect.rect.contains(at)
            && rect.fill.a() > 0
        {
            found = Some(rect.fill);
        }
    }
    found
}

fn painted_fixture(library: &SyntheticLibrary) -> Headless {
    let mut h = Headless::new(library.app(), [1400.0, 900.0], 1.0);
    assert!(h.settle(SETTLE));
    h
}

/// The left sidebar's own fill, the filmstrip bar's, and the tab/detail strip's: each of these is a
/// panel in main, drawn with the chrome colour, so a window showing through is the bug Skylar saw.
#[test]
fn every_ported_bar_paints_its_own_fill() {
    let library = SyntheticLibrary::new("fills-bars");
    let mut h = painted_fixture(&library);
    let t = Tokens::get(&h.view.ctx);
    // the sidebar sits at the window's left edge, the filmstrip along the bottom
    let size = h.view.ctx.content_rect();
    let sidebar = egui::pos2(size.left() + 60.0, size.center().y);
    let filmstrip_bar = egui::pos2(size.center().x, size.bottom() - 8.0);
    for (what, at) in [("the sidebar", sidebar), ("the filmstrip bar", filmstrip_bar)] {
        let seen = colour_at(&mut h, at);
        assert!(seen.is_some(), "{what} is left unpainted at {at:?}, so the window shows through");
        let seen = seen.unwrap();
        assert!(seen != egui::Color32::TRANSPARENT, "{what} painted nothing at {at:?}");
        // (its fill is one of the theme's chrome colours, not an arbitrary photo pixel)
        let chrome = [t.chrome, t.canvas, t.grid_bg];
        assert!(
            chrome.iter().any(|c| c.to_array()[..3].iter().zip(seen.to_array()[..3].iter()).all(|(a, b)| (*a as i32 - *b as i32).abs() <= 6)),
            "{what} at {at:?} is {seen:?}, which is not a chrome colour ({chrome:?})"
        );
    }
}

/// Opening a photo must not leave a strip unpainted either: the detail view's bars are the ones the
/// port replaced with framework panel parts.
#[test]
fn the_detail_view_bars_paint_their_fill() {
    let library = SyntheticLibrary::new("fills-detail");
    let mut h = painted_fixture(&library);
    let first = h.app.session.visible_cloned()[0].0;
    let r = h.request("ui.set", json!({"view": "detail", "photo": first}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settled(SETTLE, "after ui.set");
    let size = h.view.ctx.content_rect();
    let bottom_bar = egui::pos2(size.center().x, size.bottom() - 6.0);
    assert!(colour_at(&mut h, bottom_bar).is_some_and(|c| c.a() > 0), "the detail view's bottom bar is unpainted");
}

/// A sweep of the whole window: every point must be covered by some painted shape. A point nothing
/// covers is a region left unpainted, which is what the window's background showing through looks
/// like (DesignCraft's black tools rail and its tab bar were exactly this).
#[test]
fn the_whole_window_is_covered_by_painted_shapes() {
    let library = SyntheticLibrary::new("fills-window");
    let h = painted_fixture(&library);
    let size = h.view.ctx.content_rect();
    let covered = |at: egui::Pos2| {
        h.view.painted_shapes().iter().any(|shape| match shape {
            egui::epaint::Shape::Rect(r) => r.rect.contains(at) && r.fill.a() > 0,
            egui::epaint::Shape::Mesh(m) => m.vertices.iter().any(|v| (v.pos - at).length() < 40.0),
            egui::epaint::Shape::Text(t) => t.galley.rect.translate(t.pos.to_vec2()).contains(at),
            egui::epaint::Shape::LineSegment { points, .. } => egui::Rect::from_two_pos(points[0], points[1]).expand(6.0).contains(at),
            egui::epaint::Shape::Circle(c) => c.center.distance(at) < c.radius + 8.0,
            egui::epaint::Shape::Path(p) => p.points.iter().any(|q| q.distance(at) < 24.0),
            _ => false,
        })
    };
    let mut bare = Vec::new();
    let mut y = size.top() + 2.0;
    while y < size.bottom() - 2.0 {
        let mut x = size.left() + 2.0;
        while x < size.right() - 2.0 {
            let at = egui::pos2(x, y);
            if !covered(at) {
                bare.push(at);
            }
            x += 24.0;
        }
        y += 24.0;
    }
    assert!(bare.is_empty(), "{} point(s) of the window are painted by nothing, e.g. {:?}", bare.len(), &bare[..bare.len().min(8)]);
}
