use super::geometry::CanvasMap;
use super::masks::{pin, pins_live};
use super::{DevelopSettings, Frame, Gesture, LightcraftApp, Point, Pos2, Rect, RightPanel, Stroke, ToolOverlay, json, register, vec2};
use crate::panels::spot_outline;
use crate::theme::Tokens;
use egui::{Event, PointerButton};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{Spot, SpotMode};

// ------------------------------------------------------------------------ remove

/// What of each Remove spot can be grabbed, as last drawn: `(spot, is source, screen points of
/// its stroke, radius)`, the selected spot and the screen points per unit of the uncropped photo's
/// long edge ([`CanvasMap::per_long`], for [`grab_radius`]).
/// `brush_wheel` finds the spot under the pointer in it.
#[derive(Clone, Debug)]
pub(super) struct SpotBodies {
    /// A captured adjustment refreshed the cache while navigation skipped the overlay.
    pub(super) captured: bool,
    pub(super) photo: Option<PhotoId>,
    pub(super) revision: std::sync::Weak<DevelopSettings>,
    pub(super) image: Rect,
    pub(super) bodies: Vec<(usize, bool, Vec<Pos2>, f32)>,
    pub(super) active: Option<usize>,
    pub(super) long: f64,
}

fn source_points(s: &Spot, map: &CanvasMap) -> Option<Vec<Pos2>> {
    let o = s.source_offset?;
    Some(s.points.iter().map(|q| map.screen(Point::new(q.x + o.x, q.y + o.y))).collect())
}

impl SpotBodies {
    /// Only the selected spot wins overlaps and exposes its source.
    pub(super) fn reselect(&mut self, app: &LightcraftApp, d: &DevelopSettings, frame: &Frame) {
        let active = app.session.active_spot.filter(|i| *i < d.spots.len());
        if self.active == active {
            return;
        }
        self.active = active;
        self.bodies.retain(|(_, source, ..)| !source);
        if let Some(i) = active
            && self.bodies.iter().any(|b| b.0 == i)
            && let Some(source) = source_points(&d.spots[i], &CanvasMap::new(frame, self.image))
        {
            self.bodies.push((i, true, source, grab_radius(&d.spots[i], self.long)));
        }
    }
}

/// How far from its stroke a spot is drawn (its outline) and can be grabbed, with `long` screen points per unit of the uncropped photo's long edge ([`CanvasMap::per_long`]).
pub(super) fn grab_radius(s: &lightcraft_develop::Spot, long: f64) -> f32 {
    feather_band(s.mode == SpotMode::Fill, (s.size * long) as f32, s.feather as f32).1 + OUTLINE_GAP
}
pub(super) const SPOT_BODIES: &str = "remove-spot-bodies";

/// The target or source among `bodies` under `q` (its pin or anywhere along its stroke) as `(spot, is
/// source, distance)`: the selected spot's first, then the nearest.
pub(super) fn spot_under(bodies: &[(usize, bool, Vec<Pos2>, f32)], active: Option<usize>, q: Pos2) -> Option<(usize, bool, f32)> {
    bodies
        .iter()
        .filter_map(|(spot, source, pts, r)| Some((*spot, *source, spot_outline::grab_distance(pts, q, r.max(8.0))?)))
        .min_by(|a, b| (Some(a.0) != active, a.2).partial_cmp(&(Some(b.0) != active, b.2)).unwrap_or(std::cmp::Ordering::Equal))
}

/// The `spot.add` mode the Remove panel's Mode paints with, or `None` while no brush is chosen
/// (Mode ▸ None, or another tool): then the photo takes no new spots, by pointer or by keyboard.
pub(crate) fn spot_brush(tool: &str) -> Option<&'static str> {
    match tool {
        "remove" => Some("remove"),
        "fill" => Some("fill"),
        "heal" => Some("heal"),
        "clone" => Some("clone"),
        _ => None,
    }
}

/// The spot a drag moves: the drag's undo step, the photo, how many spots it has, and the spot as the drag last left it,
/// but for its size and feather, which the wheel and the keys may change meanwhile. (A spot that took its place in the
/// list can differ from it in those alone; the list is shorter or longer then.)
#[derive(Clone, Debug, PartialEq)]
pub struct HeldSpot {
    interaction: u64,
    photo: PhotoId,
    spots: usize,
    spot: Spot,
}

impl HeldSpot {
    /// Spot `spot` of the active photo as it is now, held by the running interaction.
    fn of(app: &LightcraftApp, spot: usize) -> Option<Self> {
        let photo = app.session.active()?;
        let d = app.session.develop_of(photo)?;
        let spot = Spot { size: 0.0, feather: 0.0, ..d.spots.get(spot)?.clone() };
        Some(Self { interaction: app.session.interaction_serial()?, photo, spots: d.spots.len(), spot })
    }

    /// Whether the drag still has its undo step and its spot, at place `spot` of the active photo.
    pub(super) fn holds(&self, app: &LightcraftApp, spot: usize) -> bool {
        Self::of(app, spot).as_ref() == Some(self)
    }
}

/// A spot drag let go of where the photo didn't see it, such as in the full-screen preview, is over: kept, it would
/// take the next click, stroke and wheel turn. One still held when another tool is chosen (`right`) is over too, and
/// moves nothing if the Remove tool is back before the release.
pub(super) fn end_unseen_spot_drag(app: &mut LightcraftApp, ui: &egui::Ui, resp: &egui::Response, right: RightPanel) {
    let in_hand = resp.drag_stopped() || ui.input(|i| i.pointer.any_down());
    if in_hand && right == RightPanel::Remove {
        return;
    }
    let ended = match &mut app.gesture {
        Some(Gesture::SpotMove { held, .. }) => held.take(),
        _ => return,
    };
    if !in_hand {
        app.gesture = None;
    }
    if ended.is_some_and(|h| app.session.interaction_serial() == Some(h.interaction)) {
        let _ = app.run("develop.endInteraction", json!({}));
    }
}

impl LightcraftApp {
    fn spot_stroke_owner(&self) -> Option<(u64, PhotoId, &'static str)> {
        if self.ui.fullscreen || self.ui.view != crate::state::ViewMode::Detail || self.ui.right != RightPanel::Remove {
            return None;
        }
        Some((self.session.library_generation(), self.session.active()?, spot_brush(&self.ui.tool)?))
    }

    /// Give up an unfinished Remove stroke when its photo, panel or brush is left, even between UI passes.
    pub(crate) fn cancel_stale_spot_stroke(&mut self) {
        if let Some(Gesture::Spot { owner, .. }) = &self.gesture
            && self.spot_stroke_owner().as_ref() != Some(owner)
        {
            self.cancel_spot_stroke();
        }
    }

    pub(crate) fn cancel_spot_stroke(&mut self) {
        if !self.drawing_offscreen && matches!(self.gesture, Some(Gesture::Spot { .. })) {
            self.gesture = None;
        }
    }
}

/// The Remove tool on the photo: every spot's outline and pin (the selected one with its source),
/// release a click over a spot to select it, or elsewhere to place one with the brush. Drag a target
/// or source to move it, or drag elsewhere to paint (with Mode ▸ None no brush is chosen).
/// The Tool Overlay mode (Shift+H) says which spots show; a hidden spot can't be grabbed, so a
/// click there adds a new one.
pub(super) fn remove_overlay(app: &mut LightcraftApp, ui: &mut egui::Ui, resp: &egui::Response, map: &CanvasMap, d: &DevelopSettings) {
    app.cancel_stale_spot_stroke();
    // spot sizes are in units of the uncropped photo's long edge, as the render reads them
    let long = map.per_long() as f64;
    let active = app.session.active_spot.filter(|i| *i < d.spots.len());
    let (mode, live) = (app.ui.tool_overlay, pins_live(app, resp, map));
    let dragging = resp.dragged_by(PointerButton::Primary);
    // Auto also hides them while a new spot is being painted.
    let painting = mode == ToolOverlay::Auto
        && matches!(&app.gesture, Some(Gesture::Spot { points, .. }) if !points.is_empty() && (dragging || points.len() > 1));
    // while a spot's target or source is dragged, its target's outline is hidden, so the edge being matched shows
    let moving = match app.gesture {
        Some(Gesture::SpotMove { spot, held: Some(_), .. }) => Some(spot),
        _ => None,
    };
    let p = ui.painter_at(app.canvas_rect.unwrap_or(map.rect));
    let t = Tokens::get(ui.ctx());
    let mut pins = p.clone();
    if painting {
        pins.set_invisible();
    }
    // (spot, is source, screen centre, radius) of every pin: the keyboard handles
    let mut grips: Vec<(usize, bool, Pos2, f32)> = Vec::new();
    // (spot, is source, screen points of the stroke, radius) of everything that can be grabbed: the pin, and
    // anywhere within the radius of the stroke's points (the source's, shifted by its offset, for the selected spot)
    let mut bodies: Vec<(usize, bool, Vec<Pos2>, f32)> = Vec::new();
    let clip = p.clip_rect();
    for (i, s) in d.spots.iter().enumerate() {
        let band = feather_band(s.mode == SpotMode::Fill, (s.size * long) as f32, s.feather as f32);
        let r = grab_radius(s, long);
        let sel = Some(i) == active;
        if !mode.shows(sel, live) {
            continue;
        }
        let p = &pins;
        let target: Vec<Pos2> = s.points.iter().map(|q| map.screen(*q)).collect();
        let light = if sel { Stroke::new(1.25, t.mark(230)) } else { Stroke::new(1.0, t.mark(120)) };
        if touches(&target, r, clip) && moving != Some(i) {
            draw_spot(p, &t, &target, band, light, false, sel);
        }
        let Some(&tq) = target.first() else { continue };
        if sel && let Some(source) = source_points(s, map) {
            if touches(&source, r, clip) {
                draw_spot(p, &t, &source, band, Stroke::new(1.0, t.mark(150)), true, false);
            }
            let sq = source[0];
            let dir = (tq - sq).normalized();
            let (from, by) = (sq + dir * r, (tq - sq) - dir * (2.0 * r).min((tq - sq).length()));
            p.arrow(from, by, Stroke::new(2.5, t.shade(110)));
            p.arrow(from, by, Stroke::new(1.0, t.mark(200)));
            register(ui, format!("spotSource:{i}"), Rect::from_center_size(sq, vec2(14.0, 14.0)));
            grips.push((i, true, sq, r));
            bodies.push((i, true, source, r));
        }
        pin(p, tq, sel);
        register(ui, format!("spotPin:{i}"), Rect::from_center_size(tq, vec2(14.0, 14.0)));
        grips.push((i, false, tq, r));
        bodies.push((i, false, target, r));
    }
    // The keys can move a target or source after its outline was drawn.
    let photo = app.session.active();
    let revision = photo.and_then(|id| app.session.catalog.photo(id)).map(|p| std::sync::Arc::downgrade(&p.develop)).unwrap_or_default();
    if spot_keys(app, ui, map, d, &grips) {
        return;
    }
    let r = (app.ui.remove_size as f64 * long) as f32;
    let band = feather_band(app.ui.tool == "fill", r, app.ui.remove_feather);
    let hit = |q: Pos2| spot_under(&bodies, active, q);
    let hover = resp.hover_pos().and_then(hit);
    // the mouse wheel resizes the spot under the pointer instead of the brush (`brush_wheel`, next frame)
    let cached = SpotBodies { captured: false, photo, revision, image: map.rect, bodies: bodies.clone(), active, long };
    ui.data_mut(|m| m.insert_temp(egui::Id::unique(SPOT_BODIES), cached));
    let brush = spot_brush(&app.ui.tool);
    if let Some(h) = resp.hover_pos() {
        if hover.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        } else if brush.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::None);
            brush_circles(&p, h, spot_band(band));
        }
    }
    let press = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos());
    if !app.drawing_offscreen
        && !matches!(&app.gesture, Some(Gesture::Spot { points, .. }) if !points.is_empty())
        && resp.drag_started()
        && let Some(p0) = press
        && let Some((spot, source, ..)) = hit(p0)
    {
        if Some(spot) != active {
            let _ = app.run("spot.select", json!({"index": spot}));
        }
        let _ = app.run("develop.beginInteraction", json!({"label": "Edit Spot"}));
        app.gesture = Some(Gesture::SpotMove { spot, source, last: map.norm(p0), held: HeldSpot::of(app, spot) });
    }
    if let Some(Gesture::SpotMove { spot, source, last, mut held }) = app.gesture.clone() {
        // The spot is known by its place in the list. An undo, or a script, may have put another one there (issue
        // #7122), or ended the drag's undo step: then the drag is over, though the button is still down.
        if let Some(h) = held.take_if(|h| !h.holds(app, spot)) {
            if app.session.interaction_serial() == Some(h.interaction) {
                let _ = app.run("develop.endInteraction", json!({}));
            }
            app.gesture = Some(Gesture::SpotMove { spot, source, last, held: None });
        }
        if held.is_some()
            && (resp.dragged() || resp.drag_stopped())
            && let Some(q) = resp.interact_pointer_pos()
        {
            let n = map.norm(q);
            let dn = [n.x - last.x, n.y - last.y];
            if dn != [0.0, 0.0] {
                let _ = app.run("spot.update", json!({"index": spot, if source { "moveSource" } else { "move" }: dn}));
                app.gesture = Some(Gesture::SpotMove { spot, source, last: n, held: HeldSpot::of(app, spot) });
            }
        }
        if resp.drag_stopped() {
            app.gesture = None;
            if held.is_some() {
                let _ = app.run("develop.endInteraction", json!({}));
            }
        }
        return;
    }
    let finished = capture_spot_stroke(app, ui, resp, map, r, hit);
    let visible = finished.as_ref().or(match &app.gesture {
        Some(Gesture::Spot { points, .. }) if !points.is_empty() && (dragging || points.len() > 1) => Some(points),
        _ => None,
    });
    if let Some(points) = visible {
        let screen: Vec<Pos2> = points.iter().map(|q| map.screen(*q)).collect();
        draw_spot(&p, &t, &screen, band, Stroke::new(1.25, t.mark(230)), false, true);
    }
    if let (Some(points), Some(mode)) = (finished, brush) {
        let pts: Vec<[f64; 2]> = points.iter().map(|q| [q.x, q.y]).collect();
        let _ = app.run(
            "spot.add",
            json!({"mode": mode, "points": pts, "size": app.ui.remove_size, "feather": app.ui.remove_feather, "opacity": app.ui.remove_opacity}),
        );
    }
}

/// Keep the loupe's primary press before egui has decided whether it is a click or a drag. A flick can move and
/// release in the same pass, in which case neither response flag is set. Each event before the release contributes
/// its own segment, so turns within the pass and the release position are preserved.
fn capture_spot_stroke(
    app: &mut LightcraftApp,
    ui: &egui::Ui,
    resp: &egui::Response,
    map: &CanvasMap,
    r: f32,
    hit: impl Fn(Pos2) -> Option<(usize, bool, f32)>,
) -> Option<Vec<Point>> {
    if app.drawing_offscreen {
        return None;
    }
    let (focus_lost, down, released, pressed, any_released) = ui.input(|i| {
        // Control-server gestures can arrive while the window is already unfocused.
        let focus_lost = i.events.iter().any(|e| matches!(e, Event::WindowFocused(false)));
        (focus_lost, i.pointer.primary_down(), i.pointer.primary_released(), i.pointer.primary_pressed(), i.pointer.any_released())
    });
    if focus_lost || resp.long_touched() {
        app.cancel_spot_stroke();
        return None;
    }
    // A pass can carry the previous release followed by a new press. The release clears egui's response flag,
    // but egui still takes the new press at the last pointer event's own hit test.
    let pressed_here = pressed
        && resp.enabled()
        && (resp.is_pointer_button_down_on()
            || (any_released
                && ui.ctx().egui_is_using_pointer()
                && ui.ctx().viewport(|v| v.hits.click.is_some_and(|w| w.id == resp.id) && v.hits.drag.is_some_and(|w| w.id == resp.id))));
    if !(released || down && (resp.is_pointer_button_down_on() || pressed_here)) {
        app.cancel_spot_stroke();
    }
    let clicked = resp.clicked_by(PointerButton::Primary);
    let click_dist = ui.ctx().options(|o| o.input_options.max_click_dist);
    let owner = app.spot_stroke_owner();
    let mut finished = None;
    let mut select = None;
    let extend = |points: &mut Vec<Point>, q, end| {
        if let Some(last) = points.last().map(|&p| map.screen(p))
            && spot_outline::adds_point(last, q, r, end)
        {
            points.extend(spot_outline::stroke_to(last, q, r).map(|p| map.norm(p)));
        }
    };
    ui.input(|i| {
        for event in &i.events {
            match *event {
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers } => {
                    app.cancel_spot_stroke();
                    if pressed_here
                        && !(modifiers.ctrl && modifiers.alt)
                        && let Some(owner) = owner
                        && pos.is_finite()
                    {
                        // A press on a spot can still click outside it. Keep ownership while leaving its drag to SpotMove.
                        let points = if hit(pos).is_some() { Vec::new() } else { vec![map.norm(pos)] };
                        app.gesture = Some(Gesture::Spot { points, press: pos, owner });
                    }
                }
                Event::PointerMoved(q) => {
                    if let Some(Gesture::Spot { points, .. }) = &mut app.gesture {
                        extend(points, q, false);
                    }
                }
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, .. } => {
                    let stroke = app.gesture.take_if(|g| matches!(g, Gesture::Spot { .. }));
                    if let Some(Gesture::Spot { mut points, press, .. }) = stroke
                        && pos.is_finite()
                    {
                        // A click can wobble slightly, but still places one disc at the release.
                        if clicked && press.distance(pos) <= click_dist {
                            select = hit(pos).map(|(spot, ..)| spot);
                            points = vec![map.norm(pos)];
                        } else {
                            extend(&mut points, pos, true);
                        }
                        if select.is_none() && !points.is_empty() {
                            finished = Some(points);
                        }
                    } else if clicked {
                        select = hit(pos).map(|(spot, ..)| spot);
                    }
                }
                _ => {}
            }
        }
    });
    if let Some(spot) = select {
        let _ = app.run("spot.select", json!({"index": spot}));
    }
    finished
}

/// Whether the discs of radius `r` at `pts` can show in `clip`.
fn touches(pts: &[Pos2], r: f32, clip: Rect) -> bool {
    pts.iter().any(|q| clip.expand(r).contains(*q))
}

/// Where a spot of radius `r` starts and stops blending into the photo, as `pipeline::spots` does it: Heal and
/// Clone feather inside the radius (over its outer 80 % at full feather), Fill replaces all of it and feathers
/// outside, up to 0.3 radii further.
pub(super) fn feather_band(outside: bool, r: f32, feather: f32) -> (f32, f32) {
    let f = (feather / 100.0).clamp(0.0, 1.0);
    if outside { (r, r * (1.0 + 0.3 * f)) } else { (r * (1.0 - 0.8 * f), r) }
}

/// How far outside the blend a spot's outline runs (screen points), so the line never covers the edge being matched.
const OUTLINE_GAP: f32 = 3.0;

/// A spot over `pts` blending across `band`: its outline just outside the blend and, with `feather`, a faint
/// dashed line where the blend is full, so the feather between the two shows.
fn draw_spot(p: &egui::Painter, t: &Tokens, pts: &[Pos2], band: (f32, f32), light: Stroke, dashed: bool, feather: bool) {
    draw_outline(p, t, &spot_outline::union_outline(pts, band.1 + OUTLINE_GAP), light, dashed);
    if feather && band.1 - band.0 >= 3.0 && band.0 >= 2.0 {
        for l in spot_outline::union_outline(pts, band.0) {
            p.extend(egui::Shape::dashed_line(&l, Stroke::new(1.0, t.mark(110)), 3.0, 3.0));
        }
    }
}

/// A Remove brush's `band` as its cursor shows it: the outer circle where a spot's outline will run.
pub(super) fn spot_band(band: (f32, f32)) -> (f32, f32) {
    (band.0, band.1 + OUTLINE_GAP)
}

/// The brush cursor: a solid circle at the outer edge of `band`, a faint one at its inner edge (where the blend is full).
pub(super) fn brush_circles(p: &egui::Painter, at: Pos2, band: (f32, f32)) {
    let t = Tokens::get(p.ctx());
    for (rr, col) in [(band.1, t.photo_mark), (band.0.max(1.0), t.mark(140))] {
        p.circle_stroke(at, rr, Stroke::new(2.0, t.shade(90)));
        p.circle_stroke(at, rr, Stroke::new(1.0, col));
    }
}

/// A spot's outline in `light`, over a dark under-stroke so a thin line stays visible on light and dark areas alike.
fn draw_outline(p: &egui::Painter, t: &Tokens, lines: &[Vec<Pos2>], light: Stroke, dashed: bool) {
    let dark = Stroke::new(light.width + 1.0, t.shade(90));
    for stroke in [dark, light] {
        for l in lines {
            if dashed {
                p.extend(egui::Shape::dashed_line(l, stroke, 6.0, 4.0));
            } else {
                p.add(egui::Shape::line(l.clone(), stroke));
            }
        }
    }
}

/// Keyboard stand-ins for the Remove tool: each spot's target and source (an arrow press moves
/// it a step, one undo step; Return selects the spot), and a placement point that the arrows move
/// and Return turns into a new spot of the brush's size there (only while a brush is chosen, as
/// with the pointer: with none the placement point is not offered). True when a spot was added.
fn spot_keys(app: &mut LightcraftApp, ui: &mut egui::Ui, map: &CanvasMap, d: &DevelopSettings, grips: &[(usize, bool, Pos2, f32)]) -> bool {
    for &(spot, source, q, _) in grips {
        let at = map.norm(q);
        let name =
            format!("{} {}{}", crate::i18n::tr("Spot"), spot + 1, if source { format!(" {}", crate::i18n::tr("source")) } else { String::new() });
        let size = d.spots.get(spot).map(|s| s.size).unwrap_or_default();
        let value = format!("{}, {} {:.0}%", crate::canvas_keys::position_text(at.x, at.y), crate::i18n::tr("size"), size * 100.0);
        let keys = crate::canvas_keys::handle(ui, &format!("spot:{spot}:{}", if source { "source" } else { "target" }), &name, value, q);
        if (keys.activated || keys.delta.is_some()) && app.session.active_spot != Some(spot) {
            let _ = app.run("spot.select", json!({"index": spot}));
        }
        if let Some((dx, dy)) = keys.delta {
            let _ = app.run("develop.beginInteraction", json!({"label": "Edit Spot"}));
            let _ = app.run("spot.update", json!({"index": spot, if source { "moveSource" } else { "move" }: [dx, dy]}));
            let _ = app.run("develop.endInteraction", json!({}));
        }
    }
    let Some(mode) = spot_brush(&app.ui.tool) else { return false };
    // where a new spot goes: the photo's centre at first, then wherever the arrows took it
    let key = egui::Id::unique("lc-spot-placement");
    let place: (f64, f64) = ui.data(|m| m.get_temp(key)).unwrap_or((0.5, 0.5));
    let q = map.screen(Point::new(place.0, place.1));
    let keys = crate::canvas_keys::handle(
        ui,
        "spot:new",
        crate::i18n::tr("New spot (Return adds it here)"),
        crate::canvas_keys::position_text(place.0, place.1),
        q,
    );
    if let Some((dx, dy)) = keys.delta {
        let moved = ((place.0 + dx).clamp(0.0, 1.0), (place.1 + dy).clamp(0.0, 1.0));
        ui.data_mut(|m| m.insert_temp(key, moved));
    }
    if crate::canvas_keys::has_focus(ui.ctx()) && ui.memory(|m| m.has_focus(crate::canvas_keys::id("spot:new"))) {
        let r = app.ui.remove_size * map.per_long();
        // clipped to the canvas like the other Remove overlays: near an edge it can reach past it
        let t = Tokens::get(ui.ctx());
        ui.painter_at(app.canvas_rect.unwrap_or(map.rect)).circle_stroke(q, r, Stroke::new(1.0, t.photo_mark));
    }
    if keys.activated {
        let _ = app.run(
            "spot.add",
            json!({"mode": mode, "points": [[place.0, place.1]], "size": app.ui.remove_size, "feather": app.ui.remove_feather, "opacity": app.ui.remove_opacity}),
        );
        return true;
    }
    false
}

// ------------------------------------------------------------------------ red eye

/// Red Eye tool: drag an ellipse over an eye (a new correction), click one to select it.
pub(super) fn eye_overlay(app: &mut LightcraftApp, ui: &mut egui::Ui, resp: &egui::Response, map: &CanvasMap, d: &DevelopSettings) {
    // screen points per long-edge unit
    let o = map.screen(Point::new(0.0, 0.0));
    let (sx, sy) = (map.screen(Point::new(1.0, 0.0)).distance(o), map.screen(Point::new(0.0, 1.0)).distance(o));
    let per_long = sx.max(sy);
    let t = Tokens::get(ui.ctx());
    let p = ui.painter();
    for (i, e) in d.red_eye.iter().enumerate() {
        let c = map.screen(e.center);
        let r = vec2(e.rx as f32 * per_long, e.ry as f32 * per_long);
        let sel = i == app.ui.eye;
        let col = if sel { t.photo_mark } else { t.mark(150) };
        p.add(egui::Shape::ellipse_stroke(c, r, Stroke::new(if sel { 1.5 } else { 1.0 }, col)));
        p.line_segment([c - vec2(4.0, 0.0), c + vec2(4.0, 0.0)], Stroke::new(1.0, col));
        p.line_segment([c - vec2(0.0, 4.0), c + vec2(0.0, 4.0)], Stroke::new(1.0, col));
    }
    if resp.hover_pos().is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }
    if resp.drag_started()
        && let Some(q) = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos())
    {
        // from where the button went down (a drag is recognized only after some movement)
        app.gesture = Some(Gesture::Eye { a: map.norm(q) });
    }
    if let Some(Gesture::Eye { a }) = app.gesture
        && let Some(q) = resp.interact_pointer_pos()
    {
        let (a, b) = (map.screen(a), q);
        p.add(egui::Shape::ellipse_stroke(a.lerp(b, 0.5), ((b - a) / 2.0).abs(), Stroke::new(1.0, t.photo_mark)));
    }
    if resp.drag_stopped()
        && let Some(Gesture::Eye { a }) = app.gesture.take()
        && let Some(q) = resp.interact_pointer_pos()
    {
        let (sa, sb) = (map.screen(a), q);
        let half = ((sb - sa) / 2.0).abs() / per_long;
        if half.x > 0.002 && half.y > 0.002 {
            let c = map.norm(sa.lerp(sb, 0.5));
            let r = app.run("redeye.add", json!({"center": [c.x, c.y], "rx": half.x, "ry": half.y, "pet": app.ui.eye_pet}));
            if let Ok(v) = r {
                app.ui.eye = v["index"].as_u64().unwrap_or(0) as usize;
            }
        }
    } else if resp.clicked()
        && let Some(q) = resp.interact_pointer_pos()
        && let Some(i) = d.red_eye.iter().position(|e| {
            let c = map.screen(e.center);
            let (dx, dy) = ((q.x - c.x) / (e.rx as f32 * per_long).max(4.0), (q.y - c.y) / (e.ry as f32 * per_long).max(4.0));
            dx * dx + dy * dy <= 1.0
        })
    {
        app.ui.eye = i;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dragging_a_spot_pin_includes_movement_before_drag_started() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx);
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        app.install_framework(&ctx);
        app.ui.tool = "heal".into();
        app.ui.tool_overlay = ToolOverlay::Always;
        app.run("spot.add", json!({"mode": "heal", "points": [[0.5, 0.5]], "size": 0.03})).unwrap();
        let canvas = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(400.0, 400.0));
        let frame = lightcraft_pipeline::geometry::Frame::new(100, 100, &DevelopSettings::default(), true);
        let map = CanvasMap::new(&frame, canvas);
        let id = app.session.active().unwrap();
        let mut run = |events: &[egui::Event]| {
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(canvas), events: events.to_vec(), ..Default::default() }, |ui| {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                    let resp = ui.interact(canvas, egui::Id::unique("test-spot-canvas"), egui::Sense::click_and_drag());
                    let d = (*app.session.develop_of(id).unwrap()).clone();
                    remove_overlay(&mut app, ui, &resp, &map, &d);
                });
            });
            output.textures_delta.clear();
        };

        let p0 = map.screen(Point::new(0.5, 0.5));
        let p_mid = egui::pos2(p0.x + 4.0, p0.y + 2.0);
        let p1 = egui::pos2(p0.x + 20.0, p0.y + 12.0);
        let p2 = egui::pos2(p0.x + 30.0, p0.y + 20.0);
        let btn = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };

        run(&[egui::Event::PointerMoved(p0)]);
        run(&[btn(p0, true)]);
        run(&[egui::Event::PointerMoved(p_mid)]);
        run(&[egui::Event::PointerMoved(p1)]);
        run(&[egui::Event::PointerMoved(p2)]);
        run(&[btn(p2, false)]);

        let after = app.session.develop_of(id).unwrap().spots[0].points[0];
        let expected = map.norm(p2);
        assert!(
            (after.x - expected.x).abs() < 1e-6 && (after.y - expected.y).abs() < 1e-6,
            "spot pin should track press origin through drag: got {after:?}, expected {expected:?}"
        );
        assert!(app.gesture.is_none());
    }
}
