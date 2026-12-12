use super::geometry::CanvasMap;
use super::{
    Affine, Color32, DevelopSettings, Frame, Gesture, LightcraftApp, PhotoId, Point, Pos2, Rect, Stroke, Tokens, json, pos2, register, vec2,
};

// A single reflection reverses the clockwise direction between photo and screen.
pub(super) fn display_angle(angle: f64, flip_h: bool, flip_v: bool) -> f64 {
    if flip_h ^ flip_v { -angle } else { angle }
}

// ------------------------------------------------------------------------ crop

pub(super) fn crop_overlay(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    resp: &egui::Response,
    map: &CanvasMap,
    frame: &Frame,
    d: &DevelopSettings,
    id: PhotoId,
) {
    drop_foreign_crop_gesture(app, id);
    end_stale_crop_gesture(app, ui, resp);
    // the selected guide belongs to this photo and to the Guided Upright tool, and to a guide
    // that still exists (a Delete after the last one leaves the selection behind)
    if app.ui.tool != "guidedUpright" || app.ui.selected_guide.is_some_and(|(photo, i)| photo != id.0 || i >= d.geometry.guides.len()) {
        app.ui.selected_guide = None;
    }
    if app.ui.tool == "guidedUpright" {
        guided_overlay(app, ui, resp, map, frame, d, id);
        return;
    }
    // an untouched photo shows the remembered ratio's box, which the first drag (or Return) applies
    let preview;
    let d = match app.crop_tool_preview() {
        Some(geometry) => {
            preview = DevelopSettings { crop: lightcraft_develop::Crop { geometry, ..d.crop }, ..d.clone() };
            &preview
        }
        None => d,
    };
    let lr = app.ui.settings.crop_lightroom();
    let pan = app.ui.crop_pan;
    let angle = d.crop.geometry.angle;
    let r = d.crop.geometry.rect;
    // Lightroom style: the display is the straightened frame, so the box is axis-aligned (the
    // image, drawn rotated, may reach past it into the margin); Photoshop rotates the box instead
    let pts: Vec<Pos2> = if lr {
        r.corners().iter().map(|corner| map.screen(*corner) + pan).collect()
    } else {
        frame_crop_quad(d, frame).iter().map(|q| map.screen(*q)).collect()
    };
    // hold ⌘ and drag: draw a straighten line without leaving the crop tool
    let cmd_drag = resp.drag_started() && ui.input(|i| i.modifiers.command);
    // denser guides while straightening — a rotate drag or a level line drawn by hand: judge the
    // level against a 4×4 grid inside the selection (the overlay guides are not on by default)
    let straighten_active =
        app.ui.tool == "straighten" || cmd_drag || matches!(app.gesture, Some(Gesture::StraightenLine { .. } | Gesture::CropRotate { .. }));
    if straighten_active && pts.len() == 4 {
        let p = loupe_painter(app, ui);
        let at = |(u, v): (f32, f32)| pts[0] + (pts[1] - pts[0]) * u + (pts[3] - pts[0]) * v;
        let g = Stroke::new(1.0, Color32::from_white_alpha(200));
        for t in [0.25, 0.5, 0.75] {
            p.add(egui::Shape::line(vec![at((t, 0.0)), at((t, 1.0))], g));
            p.add(egui::Shape::line(vec![at((0.0, t)), at((1.0, t))], g));
        }
        register(ui, "cropStraightenGrid", Rect::from_two_pos(pts[0], pts[2]));
    }
    if app.ui.tool == "straighten" {
        straighten_overlay(app, ui, resp, false, if lr { angle } else { 0.0 }, frame);
        return;
    }
    if cmd_drag || matches!(app.gesture, Some(Gesture::StraightenLine { .. })) {
        straighten_overlay(app, ui, resp, true, if lr { angle } else { 0.0 }, frame);
        return;
    }
    if resp.hovered() && ui.input(|i| i.modifiers.command) {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }
    let p = loupe_painter(app, ui);
    // darken outside the crop: around the rotated box in Photoshop; in Lightroom around the
    // axis-aligned one, over the turned photo only (not the empty canvas past its edges)
    let quad = flipped_corners(&pts, frame.flip_h, frame.flip_v);
    if pts.len() == 4 {
        let color = Color32::from_black_alpha(150);
        if lr {
            let c = map.rect.center();
            let xf = Affine::rotate_about(display_angle(angle, frame.flip_h, frame.flip_v).to_radians(), Point::new(f64::from(c.x), f64::from(c.y)));
            let photo = [map.rect.left_top(), map.rect.right_top(), map.rect.right_bottom(), map.rect.left_bottom()].map(|q| {
                let m = xf.apply(Point::new(f64::from(q.x), f64::from(q.y)));
                pos2(m.x as f32, m.y as f32) + pan
            });
            p.add(dim_outside_box(photo, Rect::from_points(&pts), color));
        } else {
            p.add(outside_crop_mesh(map.rect, &quad, color));
        }
    }
    p.add(egui::Shape::closed_line(pts.clone(), Stroke::new(1.0, Color32::WHITE)));
    // overlay guides
    let lerp = |a: Pos2, b: Pos2, t: f32| a + (b - a) * t;
    let guide = Stroke::new(0.8, Color32::from_white_alpha(150));
    // (u, v) across / down the (rotated) crop frame
    let at = |(u, v): (f32, f32)| pts[0] + (pts[1] - pts[0]) * u + (pts[3] - pts[0]) * v;
    let (cw, ch) = (pts[0].distance(pts[1]), pts[0].distance(pts[3]));
    for line in crate::panels::crop_overlay::paths(app.ui.crop_overlay, app.ui.crop_overlay_orient, cw, ch) {
        p.add(egui::Shape::line(line.into_iter().map(at).collect(), guide));
    }
    // handles: 0..3 corners, 4..7 edges (top, right, bottom, left)
    let handles: Vec<Pos2> = (0..8).map(|i| if i < 4 { pts[i] } else { lerp(pts[i - 4], pts[(i - 3) % 4], 0.5) }).collect();
    for (i, h) in handles.iter().enumerate() {
        register(ui, format!("cropHandle:{i}"), Rect::from_center_size(*h, vec2(14.0, 14.0)));
        let s = if i < 4 { 12.0 } else { 9.0 };
        p.rect_filled(Rect::from_center_size(*h, vec2(s, 3.0)), 0.0, Color32::WHITE);
        p.rect_filled(Rect::from_center_size(*h, vec2(3.0, s)), 0.0, Color32::WHITE);
    }
    // the keyboard: each handle (and the box itself) a stand-in Tab reaches and the arrows move
    if crop_keys(app, ui, map, &handles, &pts, d, frame) {
        return;
    }
    CropView { app, ui, resp, map, frame, d, id, pts, handles, lr, pan, angle, box_updated: false }.interact();
}

/// The crop tool's pointer pass for one frame: the box on screen, how a point maps back into the
/// crop's own space, and the gesture a press, drag or double-click turns into.
struct CropView<'a> {
    app: &'a mut LightcraftApp,
    ui: &'a mut egui::Ui,
    resp: &'a egui::Response,
    map: &'a CanvasMap,
    frame: &'a Frame,
    d: &'a DevelopSettings,
    id: PhotoId,
    /// The four corners of the box on screen (a rotated quad in the Photoshop style).
    pts: Vec<Pos2>,
    /// 0..3 corners, 4..7 edges (top, right, bottom, left), 8 the whole box.
    handles: Vec<Pos2>,
    /// Lightroom style: the box is axis-aligned and the image turns under it.
    lr: bool,
    /// The display offset of the image under the box (Lightroom style).
    pan: egui::Vec2,
    /// The crop's angle, in degrees.
    angle: f64,
    /// This frame's new-box drag was applied (`crop.box` refuses a box that fits nowhere at the
    /// press point and leaves the crop as it was, whose size the readout must not show).
    box_updated: bool,
}

impl CropView<'_> {
    /// Pointer to the crop's straightened frame: Lightroom draws the image turned and slid under a
    /// fixed axis-aligned box, so the pointer only slides by the pan (rotating again would skew it);
    /// Photoshop turns the box itself, so the pointer is unturned the way the quad is turned.
    fn to_crop_space(&self, q: Pos2, angle: f64) -> Point {
        if self.lr { self.map.norm(q - self.pan) } else { to_straight(self.map.norm(q), angle, self.frame) }
    }

    /// Whether `q` falls on the photo itself. In the Lightroom style the photo is drawn turned by
    /// the angle and slid by the pan, so the flat `map.rect` (the unturned, unpanned display
    /// rect) is not the right test: its corners are cut away by the rotation and the rotation's
    /// corners stick out past it. Transform the pointer back through the display to test against
    /// `map.rect`.
    fn on_photo(&self, q: Pos2) -> bool {
        if !self.lr {
            return self.map.rect.contains(q);
        }
        let c = self.map.rect.center();
        let v = q - self.pan - c;
        let a = -display_angle(self.angle, self.frame.flip_h, self.frame.flip_v).to_radians();
        let (s, co) = (a.sin(), a.cos());
        let u = pos2(c.x + v.x * co as f32 - v.y * s as f32, c.y + v.x * s as f32 + v.y * co as f32);
        self.map.rect.contains(u)
    }

    fn inside(&self, q: Pos2) -> bool {
        let s = self.to_crop_space(q, self.d.crop.geometry.angle);
        self.d.crop.geometry.rect.contains(Point::new(s.x.clamp(-1.0, 2.0), s.y))
    }

    fn near_handle(&self, q: Pos2) -> bool {
        self.handles.iter().any(|h| h.distance(q) < 12.0)
    }

    fn rotating(&self) -> bool {
        matches!(self.app.gesture, Some(Gesture::CropRotate { .. }))
    }

    /// The pointer that drives the tool: the hovered one, or, while rotating, wherever it went (it
    /// may leave the canvas and still shows rotation and the angle).
    fn pointer(&self) -> Option<Pos2> {
        self.resp.hover_pos().or_else(|| if self.rotating() { self.ui.input(|i| i.pointer.latest_pos()) } else { None })
    }

    /// Resize on a handle, move inside the box, crosshair for a new box, otherwise rotate.
    fn set_cursor(&mut self, q: Pos2) {
        let held = match self.app.gesture {
            Some(Gesture::CropHandle { handle, .. }) => Some(usize::from(handle)),
            Some(Gesture::CropPan { .. }) => Some(8),
            _ => None,
        };
        let rotating = self.rotating();
        let near = held.or_else(|| self.handles.iter().position(|h| h.distance(q) < 12.0)).filter(|_| !rotating);
        let inside = self.inside(q);
        let cursor = if matches!(self.app.gesture, Some(Gesture::CropNewBox { .. })) {
            egui::CursorIcon::Crosshair
        } else if let Some(handle) = near {
            handle_cursor(handle)
        } else if inside && !rotating {
            egui::CursorIcon::Move
        } else if self.lr && !rotating && self.on_photo(q) && dist_to_quad(&self.pts, q) >= ROTATE_BAND {
            // Beyond the straighten strip a drag on the dimmed photo draws a new box.
            egui::CursorIcon::Crosshair
        } else {
            rotate_cursor(self.ui, q, rotate_cursor_turn(&self.pts, q, inside), self.app.headless_host)
        };
        self.ui.ctx().set_cursor_icon(cursor);
    }

    /// Whether a double-click at the pointer applies the crop (same as Return / Done): inside the
    /// box, but not on a handle.
    fn double_click_applies(&self) -> bool {
        self.resp.double_clicked() && self.resp.interact_pointer_pos().is_some_and(|q| self.inside(q) && !self.near_handle(q))
    }

    /// Where the button went down, if it did: egui reports a drag only once the pointer has moved a
    /// few px, so the zone is where it went down, where the cursor showed it, not where it is now.
    fn press_origin(&self) -> Option<Pos2> {
        if !self.resp.drag_started() {
            return None;
        }
        self.ui.input(|i| i.pointer.press_origin()).or_else(|| self.resp.interact_pointer_pos())
    }

    /// Start the crop interaction and pick the gesture the press point means. False when the
    /// interaction could not start (the status says why).
    fn begin(&mut self, q: Pos2) -> bool {
        if let Err(e) =
            self.app.run("develop.beginInteraction", json!({"label": "Crop"})).and_then(|_| self.app.begin_crop().map(|_| serde_json::Value::Null))
        {
            self.app.ui.status = e;
            let _ = self.app.session.cancel_interaction();
            return false;
        }
        let d = self.app.session.develop_of(self.id).unwrap_or_default();
        let rotate = || {
            // Lightroom turns the photo, about its own centre; Photoshop turns the box, and the
            // pointer's angle is measured about the box's centre, not the photo's (an off-centre
            // box would otherwise turn by however much is left over)
            let c = if self.lr { self.map.screen(Point::new(0.5, 0.5)) + self.pan } else { crop_overlay_centre(&self.pts) };
            Gesture::CropRotate { start_angle: d.crop.geometry.angle, last: (q - c).angle(), turn: 0.0, pivot: c, start_rect: d.crop.geometry.rect }
        };
        let gesture = match self.handles.iter().position(|h| h.distance(q) < 12.0) {
            Some(handle) => Gesture::CropHandle { handle: handle as u8, start: d.crop.geometry.rect, angle: d.crop.geometry.angle },
            None if self.inside(q) => {
                if self.lr {
                    Gesture::CropPan { start_rect: d.crop.geometry.rect, pan0: self.app.ui.crop_pan_norm }
                } else {
                    Gesture::CropHandle { handle: 8, start: d.crop.geometry.rect, angle: d.crop.geometry.angle }
                }
            }
            // Lightroom style: a press in the strip around the box rotates — the straighten zone
            // sits next to the selection, not only in the margin beyond the photo
            None if self.lr && dist_to_quad(&self.pts, q) < ROTATE_BAND => rotate(),
            // Lightroom style, over the dimmed image: draw a new box from the press point. The press
            // must fall on the photo itself, which is drawn turned by the angle and slid by the pan:
            // the flat `map.rect` would start a box in the corners the rotation cut away, or miss the
            // corners the rotation brings out.
            None if self.lr && self.on_photo(q) => {
                let origin = self.ui.input(|i| i.pointer.press_origin()).unwrap_or(q);
                Gesture::CropNewBox { a0: self.to_crop_space(origin, d.crop.geometry.angle), applied: false }
            }
            None => rotate(),
        };
        self.app.gesture = Some(gesture);
        self.app.crop_owner = crop_owner(self.app, self.id);
        true
    }

    /// Drops the gesture when the interaction it began is no longer the engine's (another client
    /// began its own over it, or the photo changed): its start rect would write into the other
    /// one. True when it was dropped; the engine's interaction is then not this gesture's to end.
    fn lost(&mut self) -> bool {
        drop_foreign_crop_gesture(self.app, self.id)
    }

    /// Apply the drag at `q`; the angle to show while rotating, if it rotates.
    fn drag(&mut self, q: Pos2) -> Option<f64> {
        let angle = self.angle;
        match self.app.gesture.clone() {
            Some(Gesture::CropHandle { handle, start, angle }) => {
                // The crop model decides what the drag does (anchor, aspect lock, image bounds): see
                // `lightcraft_geom::drag_crop`; the UI only reports where the pointer started and is.
                let n = self.to_crop_space(q, angle);
                let orig = self.ui.input(|i| i.pointer.press_origin()).map(|q0| self.to_crop_space(q0, angle)).unwrap_or(n);
                // Shift keeps the current proportions for this drag only; the Lock toggle is untouched.
                let keep_ratio = self.ui.input(|i| i.modifiers.shift);
                let _ = self.app.run(
                    "crop.drag",
                    json!({"handle": handle, "from": [orig.x, orig.y], "to": [n.x, n.y], "start": [start.x0, start.y0, start.x1, start.y1], "keepRatio": keep_ratio}),
                );
                None
            }
            Some(Gesture::CropPan { start_rect, .. }) => {
                // The frame is fixed: the applied rect moves opposite the pointer (the same `move`
                // drag with the delta inverted), and the display slides by the applied delta, so the
                // photo follows the pointer under the frame.
                let n = self.to_crop_space(q, angle);
                let orig = self.ui.input(|i| i.pointer.press_origin()).map(|q0| self.to_crop_space(q0, angle)).unwrap_or(n);
                let inv = Point::new(2.0 * orig.x - n.x, 2.0 * orig.y - n.y);
                let _ = self.app.run(
                    "crop.drag",
                    json!({"handle": "move", "from": [orig.x, orig.y], "to": [inv.x, inv.y], "start": [start_rect.x0, start_rect.y0, start_rect.x1, start_rect.y1], "keepRatio": false}),
                );
                // recorded with the rect it came from: a replaced interaction before the next draw
                // would otherwise show the rect without the offset that goes with it
                record_pan(self.app, self.id);
                None
            }
            Some(Gesture::CropNewBox { a0, applied }) => {
                let n = self.to_crop_space(q, angle);
                // Shift holds the drawn proportions for this gesture (the Lock toggle is untouched)
                let keep_ratio = self.ui.input(|i| i.modifiers.shift);
                self.box_updated = self.app.run("crop.box", json!({"from": [a0.x, a0.y], "to": [n.x, n.y], "keepRatio": keep_ratio})).is_ok();
                if self.box_updated && !applied {
                    self.app.gesture = Some(Gesture::CropNewBox { a0, applied: true });
                }
                None
            }
            Some(Gesture::CropRotate { start_angle, last, turn, pivot, start_rect }) => {
                let a = (q - pivot).angle();
                // `a` is atan2 in (-π, π]: dragging down the left of the box crosses ±π, so a
                // difference from the press angle jumps by ~2π and the ±45° clamp snaps the crop to
                // the stop. Each frame's step is the shortest arc from the last frame's angle
                // (always under a half turn between frames), and the steps are summed, so neither
                // the cut on the left nor a sweep past the point opposite the press flips the sign.
                let turn = turn + shortest_arc(a - last);
                self.app.gesture = Some(Gesture::CropRotate { start_angle, last: a, turn, pivot, start_rect });
                // a single-axis flip mirrors the turn on screen
                let delta = display_angle(turn.to_degrees() as f64, self.frame.flip_h, self.frame.flip_v);
                // Lightroom turns the photo under the frame, so it follows the pointer; Photoshop
                // turns the box over the photo, and the straighten angle is the correction, so it
                // runs against the pointer's turn (issue #1794)
                let ang = (if self.lr { start_angle + delta } else { start_angle - delta }).clamp(-45.0, 45.0);
                let shown = (ang * 100.0).round() / 100.0;
                // `start_rect` is the drawn crop, not the last step's shrunken one: without it a
                // centred crop comes back as the whole photo (issue #1794).
                // a turn the crop cannot make (it would shrink below the smallest crop) is refused:
                // the crop stays at the last angle it could turn to, and the status says why
                if let Err(e) = self.app.run(
                    "crop.straighten",
                    json!({"angle": shown, "from": {"rect": [start_rect.x0, start_rect.y0, start_rect.x1, start_rect.y1], "angle": start_angle}}),
                ) {
                    self.app.ui.status = e;
                }
                Some(shown)
            }
            _ => None,
        }
    }

    /// The drag's pointer, when there is one.
    fn drag_pos(&self) -> Option<Pos2> {
        if !self.resp.dragged() {
            return None;
        }
        self.resp.interact_pointer_pos()
    }

    fn stop(&mut self) {
        // (with no crop gesture left, the interaction the engine holds is not this drag's to end)
        if self.resp.drag_stopped() && is_crop_gesture(&self.app.gesture) {
            // the release frame's rect is the pan's new reference: `crop_display` runs before the
            // drag applies, so it would read the last step as an outside change and drop the pan
            record_pan(self.app, self.id);
            let gesture = self.app.gesture.take();
            self.app.crop_owner = None;
            finish_crop_gesture(self.app, &gesture);
        }
    }

    /// The pointer pass: the cursor, the press that starts a gesture, its drag, and the release.
    fn interact(&mut self) {
        let rotating = self.rotating();
        // with ⌘ held a drag draws a level line (the straighten crosshair, set above), not a rotation
        let straightening = !rotating && self.ui.input(|i| i.modifiers.command);
        if let Some(q) = self.pointer().filter(|_| !straightening) {
            self.set_cursor(q);
        }
        // the angle next to the pointer, drawn once this frame's rotation is applied
        let readout_at = self.pointer().filter(|_| rotating);
        let mut shown_angle = self.angle;
        // double-click inside the crop box applies the crop (same as Return / Done)
        if self.double_click_applies() {
            let _ = self.app.run("tool.done", json!({}));
            return;
        }
        if let Some(q) = self.press_origin()
            && !self.begin(q)
        {
            return;
        }
        if self.lost() {
            return;
        }
        if let Some(q) = self.drag_pos()
            && let Some(angle) = self.drag(q)
        {
            shown_angle = angle;
        }
        if self.lost() {
            return;
        }
        self.stop();
        let sized = match self.app.gesture {
            Some(Gesture::CropHandle { handle: 0..=7, .. }) => true,
            Some(Gesture::CropNewBox { .. }) => self.box_updated,
            _ => false,
        };
        if sized
            && let Some(at) = self.resp.interact_pointer_pos().or_else(|| self.ui.input(|i| i.pointer.latest_pos()))
            && let Some(text) = crop_size_text(self.app, self.id)
        {
            size_readout(self.ui, at, &text, self.resp.rect);
        }
        if let Some(at) = readout_at {
            // the canvas (the loupe's own rect), not the photo: rotating happens in the margin around it
            angle_readout(self.ui, at, shown_angle, self.resp.rect);
        }
    }
}

/// A crop drag cut short (the tool switched before the release, Guided Upright included) leaves its
/// gesture behind: with no button held it is over. It ends like a release, so the drag becomes its
/// own undo step instead of staying an open preview.
fn end_stale_crop_gesture(app: &mut LightcraftApp, ui: &egui::Ui, resp: &egui::Response) {
    // the offscreen frame of a headless screenshot has no pointer of its own: it would take the
    // window's held button for a release
    if app.drawing_offscreen {
        return;
    }
    if is_crop_gesture(&app.gesture) && !resp.drag_stopped() && !ui.input(|i| i.pointer.any_down()) {
        let gesture = app.gesture.take();
        // the interaction is ended only when it is still the one this gesture began
        if app.crop_owner.take().is_some() {
            finish_crop_gesture(app, &gesture);
        }
    }
}

/// A crop gesture still held when the loupe is gone (the view switched to the grid mid-drag):
/// `crop_overlay` no longer runs to end it, so it ends here, once per UI pass. Like a release, but
/// only on the interaction it began; another client's is left open.
pub(crate) fn end_crop_gesture_off_loupe(app: &mut LightcraftApp) {
    if app.drawing_offscreen || !is_crop_gesture(&app.gesture) || app.ui.fullscreen || app.ui.view == crate::state::ViewMode::Detail {
        return;
    }
    let gesture = app.gesture.take();
    let owner = app.crop_owner.take();
    let ours = owner.is_some() && owner == app.session.active().and_then(|id| crop_owner(app, id));
    if ours {
        finish_crop_gesture(app, &gesture);
    }
}

/// Ends the interaction a crop gesture began. A new box that never landed (every `crop.box` was
/// refused) is rolled back, so the ratio `begin_crop` applied is not committed with it; anything
/// else is one undo step.
fn finish_crop_gesture(app: &mut LightcraftApp, gesture: &Option<Gesture>) {
    if matches!(gesture, Some(Gesture::CropNewBox { applied: false, .. })) {
        if let Err(e) = app.session.cancel_interaction() {
            app.ui.status = e.to_string();
        }
    } else {
        let _ = app.run("develop.endInteraction", json!({}));
    }
}

/// Records the pan's offset together with the rect it describes (from the engine's current one).
fn record_pan(app: &mut LightcraftApp, id: PhotoId) {
    let Some(rect) = app.session.develop_of(id).map(|d| d.crop.geometry.rect) else { return };
    if let Some(Gesture::CropPan { start_rect, pan0 }) = &app.gesture {
        let (c0, c1) = (start_rect.center(), rect.center());
        app.ui.crop_pan_norm = [pan0[0] + (c0.x - c1.x), pan0[1] + (c0.y - c1.y)];
    }
    app.ui.crop_pan_rect = Some(rect);
}

fn is_crop_gesture(gesture: &Option<Gesture>) -> bool {
    matches!(gesture, Some(Gesture::CropRotate { .. } | Gesture::CropHandle { .. } | Gesture::CropPan { .. } | Gesture::CropNewBox { .. }))
}

/// Who a crop gesture began its interaction for: the photo (library generation and id) and the
/// engine's number for that interaction.
pub(crate) type CropOwner = ((u64, u64), u64);

fn crop_owner(app: &LightcraftApp, id: PhotoId) -> Option<CropOwner> {
    Some(((app.session.library_generation(), id.0), app.session.interaction_serial()?))
}

/// Drops a crop gesture that is not on `id`'s own running interaction: begun on another photo, or
/// its interaction replaced (another client's `develop.beginInteraction`) or gone. Its start rect
/// would otherwise be written into whatever interaction the engine holds now, and released into a
/// commit. The interaction, if any, is not ended here: it is not the gesture's. True when dropped.
pub(super) fn drop_foreign_crop_gesture(app: &mut LightcraftApp, id: PhotoId) -> bool {
    let ours = app.crop_owner.is_some() && app.crop_owner == crop_owner(app, id);
    if !is_crop_gesture(&app.gesture) || ours {
        return false;
    }
    app.gesture = None;
    app.crop_owner = None;
    true
}

/// The signed shortest arc (radians, in (-pi, pi]) that turns direction `a0` into `a`: the pointer
/// crossing the back of the dial is a small step, not a near full turn.
pub(super) fn shortest_arc(d: f32) -> f32 {
    let tau = std::f32::consts::TAU;
    let r = d.rem_euclid(tau);
    if r > std::f32::consts::PI { r - tau } else { r }
}

/// The cursor for a handle: 0..3 corners, 4..7 edges, 8 the whole box.
fn handle_cursor(handle: usize) -> egui::CursorIcon {
    match handle {
        0 | 2 => egui::CursorIcon::ResizeNwSe,
        1 | 3 => egui::CursorIcon::ResizeNeSw,
        4 | 6 => egui::CursorIcon::ResizeVertical,
        5 | 7 => egui::CursorIcon::ResizeHorizontal,
        _ => egui::CursorIcon::Move,
    }
}

/// The crop handles' names for screen readers, in `crop.drag`'s numbering: 0..3 corners, 4..7
/// edges (top, right, bottom, left), 8 the whole box.
const CROP_HANDLE_NAMES: [&str; 9] = [
    "Crop top-left corner",
    "Crop top-right corner",
    "Crop bottom-right corner",
    "Crop bottom-left corner",
    "Crop top edge",
    "Crop right edge",
    "Crop bottom edge",
    "Crop left edge",
    "Crop box",
];

/// Keyboard stand-ins for the crop handles: an arrow press drags the focused one by a step (one
/// undo step each), as a pointer drag from its place would. Return applies the crop. True when the
/// frame is over (the crop was applied).
fn crop_keys(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    map: &CanvasMap,
    handles: &[Pos2],
    pts: &[Pos2],
    d: &DevelopSettings,
    frame: &Frame,
) -> bool {
    let pan = app.ui.crop_pan;
    let lr = app.ui.settings.crop_lightroom();
    let r = d.crop.geometry.rect;
    let centre = if pts.len() == 4 { pts.iter().fold(Pos2::ZERO, |acc, q| acc + q.to_vec2() / 4.0) } else { return false };
    let pct = |v: f64| if v.is_finite() { (v * 100.0).round() as i64 } else { 0 };
    let value = format!("left {}%, top {}%, right {}%, bottom {}%", pct(r.x0), pct(r.y0), pct(r.x1), pct(r.y1));
    for (i, name) in CROP_HANDLE_NAMES.iter().enumerate() {
        let Some(at) = handles.get(i).copied().or_else(|| (i == 8).then_some(centre)) else { continue };
        let keys = crate::canvas_keys::handle(ui, &format!("crop:{i}"), crate::i18n::tr(name), value.clone(), at);
        if keys.activated {
            let _ = app.run("tool.done", json!({}));
            return true;
        }
        let Some((dx, dy)) = keys.delta else { continue };
        // the drag runs in the crop's straightened frame, as a pointer drag from the handle
        // would: Lightroom's box is axis-aligned on screen (the image is the turned thing), so
        // the handle is already in the crop frame; Photoshop turns the box itself, so unturn it
        let angle = d.crop.geometry.angle;
        let to_q = at + vec2(dx as f32 * map.rect.width(), dy as f32 * map.rect.height());
        let (from, to) = if lr {
            (map.norm(at - pan), map.norm(to_q - pan))
        } else {
            (to_straight(map.norm(at), angle, frame), to_straight(map.norm(to_q), angle, frame))
        };
        let started = app.run("develop.beginInteraction", json!({"label": "Crop"})).and_then(|_| app.begin_crop().map(|_| serde_json::Value::Null));
        if let Err(e) = started {
            app.ui.status = e;
            let _ = app.session.cancel_interaction();
            return false;
        }
        let _ = app.run(
            "crop.drag",
            json!({"handle": i, "from": [from.x, from.y], "to": [to.x, to.y], "start": [r.x0, r.y0, r.x1, r.y1], "keepRatio": false}),
        );
        let _ = app.run("develop.endInteraction", json!({}));
    }
    false
}

/// The crop angle as the rotation readout shows it: like the Straighten value, in degrees.
pub(crate) fn crop_angle_label(angle: f64) -> String {
    let shown =
        lightcraft_develop::controls::find("crop.angle").map_or_else(|| format!("{angle:.2}"), |spec| crate::widgets::shown_value(spec, angle));
    // the slider's format turns a rounded −0.00 into "0": every zero reads "0.00", the angle's
    // usual two decimals
    let shown = if shown == "0" { "0.00".to_string() } else { shown };
    format!("{shown}°")
}

/// Where the angle readout of `size` goes for a pointer `at`: below right of it, flipped to the
/// left / above where that would leave `bounds`, then kept inside them.
pub(crate) fn readout_rect(at: Pos2, size: egui::Vec2, bounds: Rect) -> Rect {
    // without a real pointer or bounds (NaN, an empty rect) there is nothing to keep it in; and
    // f32::clamp panics on NaN, so only finite numbers get there
    if !at.is_finite() || !bounds.is_finite() || !bounds.is_positive() {
        let at = if at.is_finite() { at } else { bounds.min.max(Pos2::ZERO) };
        let at = if at.is_finite() { at } else { Pos2::ZERO };
        return Rect::from_min_size(at + vec2(18.0, 14.0), size);
    }
    let x = if at.x + 18.0 + size.x > bounds.right() { at.x - 18.0 - size.x } else { at.x + 18.0 };
    let y = if at.y + 14.0 + size.y > bounds.bottom() { at.y - 14.0 - size.y } else { at.y + 14.0 };
    let x = x.clamp(bounds.left(), (bounds.right() - size.x).max(bounds.left()));
    let y = y.clamp(bounds.top(), (bounds.bottom() - size.y).max(bounds.top()));
    Rect::from_min_size(pos2(x, y), size)
}

/// On top of everything (the tooltip layer), so neither the photo nor a panel covers it.
/// A painter clipped to the loupe: zoomed in, the crop box reaches past it, and the filmstrip
/// below shares this `ui` (#3966: the box and its handles were painted over the filmstrip).
fn loupe_painter(app: &LightcraftApp, ui: &egui::Ui) -> egui::Painter {
    let clip = app.canvas_rect.map_or(ui.clip_rect(), |c| c.intersect(ui.clip_rect()));
    ui.painter().with_clip_rect(clip)
}

fn top_painter(ui: &egui::Ui, name: &'static str) -> egui::Painter {
    ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique(name)))
}

/// Let the window move the pointer between photo redraws (#1643). Headless captures have
/// no window cursor, so keep drawing the arrow into those frames.
fn rotate_cursor(ui: &egui::Ui, at: Pos2, turn: f32, headless: bool) -> egui::CursorIcon {
    use craft::behavior::{Cursor, CursorPriority, PaintedCursor};

    let r = Rect::from_center_size(at, vec2(22.0, 22.0));
    register(ui, "cropRotateCursor", r);
    if headless {
        let p = top_painter(ui, "crop-rotate-cursor");
        p.circle_filled(at, 12.0, Color32::from_black_alpha(150));
        crate::icons::paint_turned(&p, r.shrink(2.0), crate::icons::Icon::RotateDrag, Color32::WHITE, turn);
        return egui::CursorIcon::None;
    }

    // Quantise only the artwork so tiny changes along an edge reuse the cached cursor.
    // The arc bends toward the box (down at turn zero).
    const STEP: f32 = std::f32::consts::TAU / 64.0;
    let (sin, cos) = ((turn / STEP).round() * STEP).sin_cos();
    let arrow = PaintedCursor::turn(vec2(-sin, cos));
    craft::ui::runtime::cursor::request(ui.ctx(), Cursor::Painted(arrow), CursorPriority::Tool);
    egui::CursorIcon::Crosshair
}

/// Screen-space centre of the crop overlay (mean of its four corners).
pub(super) fn crop_overlay_centre(pts: &[Pos2]) -> Pos2 {
    let n = pts.len().max(1) as f32;
    pos2(pts.iter().map(|p| p.x).sum::<f32>() / n, pts.iter().map(|p| p.y).sum::<f32>() / n)
}

/// How far to turn the rotation pointer (radians, clockwise) so its arc, drawn bulging up, bulges
/// away from the crop box `pts` (its four corners on screen, maybe rotated): up above the top edge,
/// right beside the right edge, down below it, diagonally off a corner. Measured from the nearest
/// point of the box's outline; `inside` (a rotate drag that has come back over the box) faces it
/// the other way, still away from that edge.
pub(super) fn rotate_cursor_turn(pts: &[Pos2], q: Pos2, inside: bool) -> f32 {
    let nearest = (0..pts.len())
        .map(|i| {
            let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
            let ab = b - a;
            let t = if ab.length_sq() > 0.0 { ((q - a).dot(ab) / ab.length_sq()).clamp(0.0, 1.0) } else { 0.0 };
            a + ab * t
        })
        .min_by(|a, b| a.distance_sq(q).total_cmp(&b.distance_sq(q)));
    let Some(nearest) = nearest else { return 0.0 };
    let away = if inside { nearest - q } else { q - nearest };
    if away.length() < 0.5 {
        return 0.0;
    }
    away.y.atan2(away.x) + std::f32::consts::FRAC_PI_2
}

/// While rotating: the angle, next to the pointer, kept inside `bounds` (the canvas): on the
/// pointer's other side when it would run past an edge.
fn angle_readout(ui: &egui::Ui, at: Pos2, angle: f64, bounds: Rect) {
    let t = Tokens::get(ui.ctx());
    let p = top_painter(ui, "crop-angle-readout");
    let galley = p.layout_no_wrap(crop_angle_label(angle), t.font(12.5), Color32::WHITE);
    let rect = readout_rect(at, galley.size() + vec2(12.0, 6.0), bounds);
    p.rect_filled(rect, 4.0, Color32::from_black_alpha(170));
    p.galley(rect.min + vec2(6.0, 3.0), galley, Color32::WHITE);
    register(ui, "cropAngleReadout", rect);
}

/// The size photo `id` comes out at with its crop, at its full resolution (what an export at full size
/// gives), as "W × H px". While the crop tool shows the remembered ratio's box on an untouched photo,
/// that box's size. `None` without the photo.
pub(crate) fn crop_size_text(app: &LightcraftApp, id: PhotoId) -> Option<String> {
    let p = app.session.catalog.photo(id)?;
    let mut d = DevelopSettings::clone(&*app.session.develop_of(id)?);
    if let Some(geometry) = app.crop_tool_preview().filter(|_| app.session.active() == Some(id)) {
        d.crop.geometry = geometry;
    }
    let (w, h) = lightcraft_pipeline::native_output_size(p.width.max(1) as usize, p.height.max(1) as usize, &d);
    // rounded as an export rounds them
    Some(format!("{} × {} px", w.round().max(1.0) as u64, h.round().max(1.0) as u64))
}

/// While resizing the crop: its size in pixels next to the pointer, kept inside `bounds` like the
/// angle readout.
fn size_readout(ui: &egui::Ui, at: Pos2, text: &str, bounds: Rect) {
    let t = Tokens::get(ui.ctx());
    let p = top_painter(ui, "crop-size-readout");
    let galley = p.layout_no_wrap(text.to_string(), t.font(12.5), Color32::WHITE);
    let rect = readout_rect(at, galley.size() + vec2(12.0, 6.0), bounds);
    p.rect_filled(rect, 4.0, Color32::from_black_alpha(170));
    p.galley(rect.min + vec2(6.0, 3.0), galley, Color32::WHITE);
    register(ui, "cropSizeReadout", rect);
}

/// Guided Upright: draw up to four guides along lines that should be vertical or horizontal. Guides are
/// stored in lens-corrected (pre-perspective) coordinates, so they stay attached to the image as it warps.
fn guided_overlay(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    resp: &egui::Response,
    map: &CanvasMap,
    frame: &Frame,
    d: &DevelopSettings,
    id: PhotoId,
) {
    let p = ui.painter_at(map.rect.expand(8.0));
    let col = Color32::from_rgb(255, 196, 40);
    // the selected guide: brighter, so the Delete key has a visible target
    let selected = app.ui.selected_guide.filter(|(photo, _)| *photo == id.0).map(|(_, i)| i);
    let draw = |a: Pos2, b: Pos2, sel: bool| {
        let (edge, core, at) = if sel { (3.5, 2.5, 5.0) } else { (3.0, 1.5, 4.0) };
        p.line_segment([a, b], Stroke::new(edge, Color32::from_black_alpha(120)));
        p.line_segment([a, b], Stroke::new(core, if sel { Color32::WHITE } else { col }));
        for q in [a, b] {
            p.circle_filled(q, at, if sel { Color32::WHITE } else { col });
            p.circle_stroke(q, at, Stroke::new(1.0, Color32::BLACK));
        }
    };
    let on_screen = |guide: &(Point, Point)| {
        let (sa, sb) = (map.screen(frame.corrected_to_transformed(guide.0)), map.screen(frame.corrected_to_transformed(guide.1)));
        (sa, sb)
    };
    for (i, guide) in d.geometry.guides.iter().enumerate() {
        let (sa, sb) = on_screen(guide);
        register(ui, format!("uprightGuide:{i}"), Rect::from_two_pos(sa, sb));
        draw(sa, sb, selected == Some(i));
    }
    ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    // A press starts what it means, right away (the pointer's press point, not where a drag
    // threshold would have been crossed): on an endpoint it drags that endpoint (the guide is
    // selected when it lands), on a line it selects the guide (a press on the selected one
    // deselects), anywhere else it starts a new guide from the press point. The primary button
    // only, never on the navigator — it pans the photo, it draws no guide — and only where the
    // loupe itself takes the press: `contains_pointer` is layer-aware over the current pointer
    // (the raw pointer is not), and `layer_id_at` asks the same question at the press point —
    // a menu can receive the press and the pointer can leave it within the same frame, so the
    // press itself must belong to the loupe's layer. Anything floating above the photo — a
    // context menu, a dropdown, a dialog — owns its own press; the guide under it stays put.
    // A slow frame can also swallow the whole press-move-release into one batch, and egui
    // clears `press_origin` on the release: then the press position is read back from the
    // frame's own events, so the gesture still starts where the pointer went down.
    let nav = app.widgets.iter().rev().find(|(w, _)| w == "canvas:navigator").map(|(_, r)| *r);
    if ui.input(|i| i.pointer.primary_pressed())
        && let Some(q) = ui
            .input(|i| {
                i.pointer.press_origin().or_else(|| {
                    i.events.iter().rev().find_map(|e| match e {
                        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. } => Some(*pos),
                        _ => None,
                    })
                })
            })
            .or(resp.interact_pointer_pos())
        && resp.contains_pointer()
        && ui.ctx().layer_id_at(q) == Some(resp.layer_id)
        && resp.rect.contains(q)
        && !nav.is_some_and(|n| n.expand(5.0).contains(q))
    {
        let endpoint = d.geometry.guides.iter().enumerate().find_map(|(i, guide)| {
            let (a, b) = on_screen(guide);
            if a.distance(q) <= 7.0 {
                Some((i, 0))
            } else if b.distance(q) <= 7.0 {
                Some((i, 1))
            } else {
                None
            }
        });
        let line = d.geometry.guides.iter().position(|guide| {
            let (a, b) = on_screen(guide);
            point_segment_dist(q, a, b) <= 6.0
        });
        match (endpoint, line) {
            (Some((i, end)), _) => app.gesture = Some(Gesture::GuideEndpoint { i, end, from: q }),
            (None, Some(i)) => app.ui.selected_guide = if selected == Some(i) { None } else { Some((id.0, i)) },
            // drawing a new guide leaves nothing selected
            (None, None) => {
                app.ui.selected_guide = None;
                app.gesture = Some(Gesture::Guide { a: map.norm(q) });
            }
        }
    }
    let q = resp.interact_pointer_pos().or_else(|| ui.input(|i| i.pointer.latest_pos()));
    if let (Some(Gesture::Guide { a }), Some(q)) = (&app.gesture, q) {
        draw(map.screen(*a), q, false);
    }
    // the endpoint being dragged: the guide follows the pointer, bright
    if let (Some(Gesture::GuideEndpoint { i, end, .. }), Some(q)) = (&app.gesture, q)
        && let Some(guide) = d.geometry.guides.get(*i)
    {
        let fixed = if *end == 0 { guide.1 } else { guide.0 };
        draw(map.screen(frame.corrected_to_transformed(fixed)), q, true);
    }
    if ui.input(|i| i.pointer.any_released()) {
        match app.gesture.take() {
            // the endpoint lands: the guide stays (one undo step) and is selected. A press
            // without a real drag only selects — no no-op undo entry for a click.
            Some(Gesture::GuideEndpoint { i, end, from }) => {
                app.ui.selected_guide = Some((id.0, i));
                if let (Some(q), Some(guide)) = (q, d.geometry.guides.get(i)) {
                    let fixed_t = if end == 0 { guide.1 } else { guide.0 };
                    let new_t = frame.transformed_to_corrected(map.norm(q));
                    let (a, b) = if end == 0 { (new_t, fixed_t) } else { (fixed_t, new_t) };
                    let (na, nb) = (frame.corrected_to_transformed(a), frame.corrected_to_transformed(b));
                    // a press that only selected (it landed within the endpoint's grab radius
                    // and never moved) writes no guide: compare against where it went down
                    let moved = from.distance(q) > 2.0;
                    if moved && na.dist(nb) > 0.02 {
                        let all: Vec<[f64; 4]> = d
                            .geometry
                            .guides
                            .iter()
                            .enumerate()
                            .map(|(j, g)| {
                                let (x, y) = if j == i { (a, b) } else { *g };
                                [x.x, x.y, y.x, y.y]
                            })
                            .collect();
                        let _ = app.run("geometry.guides", json!({"guides": all}));
                    }
                }
            }
            Some(Gesture::Guide { a }) => {
                if let Some(q) = q
                    && map.norm(q).dist(a) > 0.02
                {
                    let b = map.norm(q);
                    let (ca, cb) = (frame.transformed_to_corrected(a), frame.transformed_to_corrected(b));
                    let _ = app.run("geometry.guides", json!({"guides": [[ca.x, ca.y, cb.x, cb.y]], "add": true}));
                }
            }
            other => app.gesture = other,
        }
    }
}

/// Normalized oriented coords → the straightened (rotated) frame the crop rect lives in.
fn to_straight(n: Point, angle: f64, frame: &Frame) -> Point {
    let (w, h) = (frame.ow, frame.oh);
    let px = Point::new(n.x * w, n.y * h);
    let r = Affine::rotate_about(angle.to_radians(), Point::new(w / 2.0, h / 2.0)).apply(px);
    Point::new(r.x / w, r.y / h)
}

/// How far from the crop box's outline (screen px) a press still belongs to the straighten zone:
/// the strip just outside the selection rotates, as the rotate glyph shows.
const ROTATE_BAND: f32 = 40.0;

/// Distance from `q` to the closed crop outline `pts` (screen px): where a press rotates.
fn dist_to_quad(pts: &[Pos2], q: Pos2) -> f32 {
    if pts.len() < 4 {
        return f32::INFINITY;
    }
    (0..4).map(|i| point_segment_dist(q, pts[i], pts[(i + 1) % 4])).fold(f32::INFINITY, f32::min)
}

/// The dimming in the Lightroom-style crop: the turned photo (a convex quad on screen) minus the
/// axis-aligned box `bx`, as one mesh. The plane outside the box splits into four disjoint regions
/// (left and right of it at full height, above and below it between its sides); each is the photo
/// clipped to that region and fanned into triangles. A non-finite corner dims nothing.
pub(super) fn dim_outside_box(photo: [Pos2; 4], bx: Rect, color: Color32) -> egui::epaint::Mesh {
    let mut mesh = egui::epaint::Mesh::default();
    if !photo.iter().all(|q| q.x.is_finite() && q.y.is_finite()) || !bx.is_finite() {
        return mesh;
    }
    // Sutherland–Hodgman: the part of a convex polygon on the kept side of one axis-aligned line
    // (`x` or `y` at `at`; `above` keeps the larger coordinates)
    let clip = |poly: &[Pos2], x: bool, at: f32, above: bool| -> Vec<Pos2> {
        let keep = |q: Pos2| {
            let v = if x { q.x } else { q.y };
            if above { v - at } else { at - v }
        };
        let mut out = Vec::with_capacity(poly.len() + 2);
        for (k, &a) in poly.iter().enumerate() {
            let b = poly[(k + 1) % poly.len()];
            let (da, db) = (keep(a), keep(b));
            if da >= 0.0 {
                out.push(a);
            }
            if (da < 0.0) != (db < 0.0) && (da - db).abs() > f32::EPSILON {
                out.push(a + (b - a) * (da / (da - db)));
            }
        }
        out
    };
    let inf = f32::INFINITY;
    // the four regions outside the box, as (x range, y range): disjoint, so nothing dims twice
    let regions = [
        ((-inf, bx.min.x), (-inf, inf)),
        ((bx.max.x, inf), (-inf, inf)),
        ((bx.min.x, bx.max.x), (-inf, bx.min.y)),
        ((bx.min.x, bx.max.x), (bx.max.y, inf)),
    ];
    for ((x0, x1), (y0, y1)) in regions {
        let mut poly = photo.to_vec();
        for (x, at, above) in [(true, x0, true), (true, x1, false), (false, y0, true), (false, y1, false)] {
            if poly.len() < 3 {
                break;
            }
            if at.is_finite() {
                poly = clip(&poly, x, at, above);
            }
        }
        if poly.len() < 3 {
            continue;
        }
        let base = mesh.vertices.len() as u32;
        mesh.vertices.extend(poly.iter().map(|&pos| egui::epaint::Vertex { pos, uv: Pos2::ZERO, color }));
        for k in 1..(poly.len() as u32).saturating_sub(1) {
            mesh.indices.extend([base, base + k, base + k + 1]);
        }
    }
    mesh
}

/// The photo's texture turned by `angle` about its centre (the Lightroom-style crop: the image
/// turns, the frame around it stays put). The corners may reach past `r`; the caller clips.
pub(super) fn draw_rotated_image(p: &egui::Painter, tex: egui::TextureId, r: Rect, angle: f64) {
    let c = r.center();
    let xf = Affine::rotate_about(angle.to_radians(), Point::new(c.x as f64, c.y as f64));
    let corners = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()];
    let uvs = [pos2(0.0, 0.0), pos2(1.0, 0.0), pos2(1.0, 1.0), pos2(0.0, 1.0)];
    let mut mesh = egui::Mesh::with_texture(tex);
    for (q, uv) in corners.into_iter().zip(uvs) {
        let m = xf.apply(Point::new(f64::from(q.x), f64::from(q.y)));
        mesh.vertices.push(egui::epaint::Vertex { pos: pos2(m.x as f32, m.y as f32), uv, color: Color32::WHITE });
    }
    mesh.indices.extend([0, 1, 2, 0, 2, 3]);
    p.add(egui::Shape::mesh(mesh));
}

/// How far `q` is from the segment `a`–`b` (screen pixels): the click that selects a guide.
fn point_segment_dist(q: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let t = if ab.length_sq() > 0.0 { ((q - a).dot(ab) / ab.length_sq()).clamp(0.0, 1.0) } else { 0.0 };
    (a + ab * t).distance(q)
}

/// A crop box's corners (top-left, top-right, bottom-right, bottom-left of the unflipped photo)
/// in the order they appear on screen when the photo is shown flipped.
pub(super) fn flipped_corners(pts: &[Pos2], flip_h: bool, flip_v: bool) -> [Pos2; 4] {
    let at = |i: usize| pts.get(i).copied().unwrap_or(Pos2::ZERO);
    let order = match (flip_h, flip_v) {
        (false, false) => [0, 1, 2, 3],
        (true, false) => [1, 0, 3, 2],
        (false, true) => [3, 2, 1, 0],
        (true, true) => [2, 3, 0, 1],
    };
    order.map(at)
}

/// The dimming outside the crop box: the photo's rectangle minus the crop quad, as one mesh of
/// non-overlapping convex pieces. The quad is a rotated rectangle, so its opposite sides are
/// parallel and the plane outside it splits into four disjoint half-strips: outside edge `i`
/// and inside edge `i + 1`. Each is clipped to the photo and fanned into triangles.
///
/// Issue #731: joining photo corner `i` to crop corner `i` with a quad per side only works while
/// the two rectangles are aligned. Rotated, those quads cross themselves and each other, which
/// showed as dimmed wedges inside the crop and doubly dark ones outside, growing with the angle.
/// A degenerate quad (a point, a line, a non-finite corner) dims nothing.
pub(super) fn outside_crop_mesh(img: Rect, quad: &[Pos2; 4], color: Color32) -> egui::epaint::Mesh {
    let mut mesh = egui::epaint::Mesh::default();
    if !quad.iter().all(|q| q.x.is_finite() && q.y.is_finite()) || !img.is_finite() {
        return mesh;
    }
    let centre = pos2((quad[0].x + quad[1].x + quad[2].x + quad[3].x) / 4.0, (quad[0].y + quad[1].y + quad[2].y + quad[3].y) / 4.0);
    // signed distance from edge i's line, positive towards the crop's centre
    let side = |i: usize, q: Pos2| -> Option<f32> {
        let (a, b) = (quad[i % 4], quad[(i + 1) % 4]);
        let n = vec2(a.y - b.y, b.x - a.x);
        let orient = n.dot(centre - a);
        // an edge the centre lies on: the box is flat
        (orient.abs() > 1e-6 * n.length().max(1.0)).then(|| n.dot(q - a) * orient.signum())
    };
    // Sutherland–Hodgman: the part of a convex polygon where `keep` is at or above zero
    let clip = |poly: &[Pos2], keep: &dyn Fn(Pos2) -> Option<f32>| -> Option<Vec<Pos2>> {
        let mut out = Vec::with_capacity(poly.len() + 2);
        for (k, &a) in poly.iter().enumerate() {
            let b = *poly.get((k + 1) % poly.len())?;
            let (da, db) = (keep(a)?, keep(b)?);
            if da >= 0.0 {
                out.push(a);
            }
            if (da < 0.0) != (db < 0.0) && (da - db).abs() > f32::EPSILON {
                let t = da / (da - db);
                out.push(a + (b - a) * t);
            }
        }
        Some(out)
    };
    let photo = [img.left_top(), img.right_top(), img.right_bottom(), img.left_bottom()];
    for i in 0..4 {
        let outside = |q: Pos2| side(i, q).map(|d| -d);
        let inside_next = |q: Pos2| side(i + 1, q);
        let Some(strip) = clip(&photo, &outside).and_then(|poly| clip(&poly, &inside_next)) else { return egui::epaint::Mesh::default() };
        if strip.len() < 3 {
            continue;
        }
        let base = mesh.vertices.len() as u32;
        mesh.vertices.extend(strip.iter().map(|&pos| egui::epaint::Vertex { pos, uv: Pos2::ZERO, color }));
        for k in 1..(strip.len() as u32).saturating_sub(1) {
            mesh.indices.extend([base, base + k, base + k + 1]);
        }
    }
    mesh
}

fn frame_crop_quad(d: &DevelopSettings, frame: &Frame) -> [Point; 4] {
    let f = Frame { crop: d.crop.geometry, ..frame.clone() };
    f.crop_quad_norm()
}

/// Straighten tool: drag along a horizon (or a vertical) to set the crop angle; double-click = Auto.
/// In the Photoshop style the image is shown unrotated, so the line's on-screen angle is its image
/// angle. In the Lightroom style the image is already turned by the current angle, so the line's
/// image angle is its screen angle minus that base, and the new angle is the base minus the line's
/// screen angle (so a level line on the turned canvas leaves the angle where it is). `base` is the
/// display's current rotation: 0 in the Photoshop style, the crop angle in the Lightroom style.
/// `held`: drawn with ⌘ held in the crop tool, which stays active afterwards.
fn straighten_overlay(app: &mut LightcraftApp, ui: &mut egui::Ui, resp: &egui::Response, held: bool, base: f64, frame: &Frame) {
    ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    if !held && resp.double_clicked() {
        app.auto_straighten(ui.ctx());
        app.ui.tool.clear();
        app.gesture = None;
        return;
    }
    if resp.drag_started()
        && let Some(q) = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos())
    {
        app.gesture = Some(Gesture::StraightenLine { a: q });
    }
    let Some(Gesture::StraightenLine { a }) = app.gesture.clone() else { return };
    let Some(b) = resp.interact_pointer_pos().or(resp.hover_pos()) else { return };
    let p = loupe_painter(app, ui);
    p.line_segment([a, b], Stroke::new(3.0, Color32::from_black_alpha(140)));
    p.line_segment([a, b], Stroke::new(1.5, Color32::WHITE));
    if resp.drag_stopped() {
        app.gesture = None;
        let v = b - a;
        if v.length() > 8.0 {
            let deg = v.y.atan2(v.x).to_degrees() as f64;
            let angle = straighten_angle(base, deg, frame.flip_h, frame.flip_v);
            let _ = app.run("crop.straighten", json!({"angle": (angle * 100.0).round() / 100.0}));
        }
        if !held {
            app.ui.tool.clear();
        }
    }
}

/// The crop angle a level line drawn at `deg` (its on-screen slope) asks for, with the display
/// turned by `base` (the stored crop angle; 0 where the image is drawn straight). The line is
/// taken back to the unturned photo first, and only there folded to the nearest axis (a line
/// closer to vertical straightens plumb lines): folded on screen, a horizon the display's own turn
/// tips past 45° would be read as a vertical.
fn straighten_angle(base: f64, deg: f64, flip_h: bool, flip_v: bool) -> f64 {
    let mut photo_deg = deg - display_angle(base, flip_h, flip_v);
    if !photo_deg.is_finite() {
        return 0.0;
    }
    // (a huge stored angle would take the folding loops forever: bring it near first)
    if photo_deg.abs() > 1e6 {
        photo_deg = photo_deg.rem_euclid(90.0);
    }
    while photo_deg > 45.0 {
        photo_deg -= 90.0;
    }
    while photo_deg < -45.0 {
        photo_deg += 90.0;
    }
    -display_angle(photo_deg, flip_h, flip_v)
}

#[cfg(test)]
mod tests {
    use super::{shortest_arc, straighten_angle};

    /// A horizon 10° off the photo's own level reads as a horizon however far the display is
    /// turned (the old fold on screen took 50° for a vertical and asked for 80°); with the display
    /// straight nothing changes.
    #[test]
    fn straightening_folds_the_line_on_the_unturned_photo() {
        let turned = straighten_angle(40.0, 50.0, false, false);
        assert!((turned - -10.0).abs() < 1e-9, "{turned}");
        // as the line, seen on the photo, is: a 10° tilt leaves an angle of its own size, either way
        assert!(turned.abs() < 45.0);
        // straight display: a line near vertical is plumb, near level is a horizon
        assert!((straighten_angle(0.0, 80.0, false, false) - 10.0).abs() < 1e-9);
        assert!((straighten_angle(0.0, 6.0, false, false) - -6.0).abs() < 1e-9);
        // mirrored once, the turn on screen reverses with the line, so the same horizon asks for
        // the same correction
        let flipped = straighten_angle(40.0, -50.0, true, false);
        assert!((flipped - turned).abs() < 1e-9, "{flipped} vs {turned}");
    }

    /// A stored angle far out of range still folds to a level angle, and the fold ends.
    #[test]
    fn straightening_folds_a_huge_angle() {
        let a = straighten_angle(1e20, 10.0, false, false);
        assert!(a.is_finite() && (-45.0..=45.0).contains(&a), "{a}");
        assert!(straighten_angle(f64::NAN, 10.0, false, false).is_finite());
    }

    use std::f32::consts::PI;

    /// The pointer crossing the back of the dial is a small step of the right sign.
    #[test]
    fn crossing_the_back_of_the_dial_is_a_small_step() {
        let from = PI - 0.05;
        let to = -PI + 0.05;
        let d = shortest_arc(to - from);
        assert!(d > 0.0 && d < 0.2, "{d}");
        let d = shortest_arc(from - to);
        assert!(d < 0.0 && d > -0.2, "{d}");
        assert!(shortest_arc(0.1).abs() < 0.2);
    }
}
