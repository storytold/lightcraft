use super::geometry::CanvasMap;
use super::{
    Color32, DevelopSettings, Gesture, LightcraftApp, MaskShape, Point, Pos2, Rect, Stroke, StrokeKind, Tokens, ToolOverlay, adjusting, json,
    overlay_shown, pos2, register, vec2,
};
use crate::panels::masking::controls::Hit;
use crate::state::RegionTarget;
use craft::theme::TypeRole;
use lightcraft_catalog::PhotoId;

/// What the user did to a face box this frame.
pub(super) enum RegionEdit {
    /// The × was clicked or the focused box was deleted.
    Remove(usize),
    /// A handle drag ended: the region's new box (normalized, upright frame).
    Resize(usize, lightcraft_geom::Rect),
    /// A name was typed or picked for the face.
    Name(usize, String),
    /// The name box's offer to set up face recognition was pressed.
    SetUp,
}

/// The side of a handle's square as drawn (its keyline outside it); the area that grabs it is wider.
const HANDLE_SQUARE: f32 = 7.0;

/// Handles of a box: (x, y) as fractions of its width and height, and the cursor they show.
const REGION_HANDLES: [(f32, f32, egui::CursorIcon); 8] = [
    (0.0, 0.0, egui::CursorIcon::ResizeNwSe),
    (0.5, 0.0, egui::CursorIcon::ResizeVertical),
    (1.0, 0.0, egui::CursorIcon::ResizeNeSw),
    (1.0, 0.5, egui::CursorIcon::ResizeHorizontal),
    (1.0, 1.0, egui::CursorIcon::ResizeNwSe),
    (0.5, 1.0, egui::CursorIcon::ResizeVertical),
    (0.0, 1.0, egui::CursorIcon::ResizeNeSw),
    (0.0, 0.5, egui::CursorIcon::ResizeHorizontal),
];

/// Face/pet regions read from XMP (MWG-RS), drawn as boxes over the photo ([`has_box`]). Hovering a box shows
/// a × in its corner and eight resize handles, and dragging its body moves it (not under a tool that
/// draws on the photo). A drag previews the new box live and is reported once,
/// on release (one undo step); the × reports the region to remove. Both are catalog-only edits:
/// LightCraft doesn't write regions to XMP. Regions are stored on the upright (EXIF-oriented) photo;
/// `orient` is the user's Rotate / Flip on top of it, which the loupe's normalized frame includes.
/// What the face/pet regions of a photo are drawn from.
pub(super) struct RegionContext<'a> {
    pub photo: &'a lightcraft_catalog::Photo,
    /// the user's Rotate / Flip on top of the upright photo
    pub orient: lightcraft_geom::Orientation,
    pub hints: Option<&'a crate::panels::faces::Hints>,
    /// the names to offer when a region is named
    pub people: &'a [String],
    pub setup: crate::panels::faces::Setup,
    /// Dragging a box's body moves it: not while a tool that works on the photo owns the drag.
    pub movable: bool,
}

fn moved_box(shown: lightcraft_geom::Rect, dx: f64, dy: f64) -> lightcraft_geom::Rect {
    let (w, h) = (shown.x1 - shown.x0, shown.y1 - shown.y0);
    let x0 = (shown.x0 + dx).clamp(0.0, (1.0 - w).max(0.0));
    let y0 = (shown.y0 + dy).clamp(0.0, (1.0 - h).max(0.0));
    let x1 = if x0 == shown.x0 { shown.x1 } else { x0 + w };
    let y1 = if y0 == shown.y0 { shown.y1 } else { y0 + h };
    lightcraft_geom::Rect { x0, y0, x1, y1 }
}

/// Edit in the frame the user sees, then map back to the stored frame just as a drag does.
/// Shift moves the bottom or right edge, keeping the opposite corner anchored.
fn box_arrow(shown: lightcraft_geom::Rect, delta: (f64, f64), resize: bool) -> Option<lightcraft_geom::Rect> {
    let (dx, dy) = delta;
    let changed = if resize {
        let x1 = (shown.x1 + dx).min(1.0);
        let y1 = (shown.y1 + dy).min(1.0);
        let too_small = |size: f64| size + 4.0 * f64::EPSILON < crate::canvas_keys::STEP;
        if (x1 < shown.x1 && too_small(x1 - shown.x0)) || (y1 < shown.y1 && too_small(y1 - shown.y0)) {
            return None;
        }
        lightcraft_geom::Rect { x1, y1, ..shown }
    } else {
        moved_box(shown, dx, dy)
    };
    (changed != shown).then_some(changed)
}

/// A face uses Shift to resize instead of moving faster. Apply the presses
/// in order, even when Shift changes before the frame is drawn.
fn face_arrows(ui: &egui::Ui, shown: lightcraft_geom::Rect) -> Option<lightcraft_geom::Rect> {
    use crate::canvas_keys::STEP;
    let mut next = shown;
    ui.input_mut(|input| {
        input.events.retain(|event| {
            let egui::Event::Key { key, pressed: true, modifiers, .. } = event else { return true };
            if !modifiers.is_none() && *modifiers != egui::Modifiers::SHIFT {
                return true;
            }
            let delta = match key {
                egui::Key::ArrowLeft => (-STEP, 0.0),
                egui::Key::ArrowRight => (STEP, 0.0),
                egui::Key::ArrowUp => (0.0, -STEP),
                egui::Key::ArrowDown => (0.0, STEP),
                _ => return true,
            };
            if let Some(changed) = box_arrow(next, delta, modifiers.shift) {
                next = changed;
            }
            false
        })
    });
    (next != shown).then_some(next)
}

/// Keep unedited edges bit for bit. Undoing a rotation can turn x into 1 - (1 - x),
/// which otherwise changes the other axis even on a purely horizontal or vertical move.
fn stored_box(
    orient: lightcraft_geom::Orientation,
    original: lightcraft_geom::Rect,
    shown: lightcraft_geom::Rect,
    edited: lightcraft_geom::Rect,
) -> lightcraft_geom::Rect {
    let before = orient.inverse().map_norm_rect(shown);
    let after = orient.inverse().map_norm_rect(edited);
    let edge = |old, a, b| if a == b { old } else { b };
    lightcraft_geom::Rect {
        x0: edge(original.x0, before.x0, after.x0),
        y0: edge(original.y0, before.y0, after.y0),
        x1: edge(original.x1, before.x1, after.x1),
        y1: edge(original.y1, before.y1, after.y1),
    }
}

/// A face box being dragged: the photo, the region's index and its box so far (normalized, upright frame). The photo
/// is kept with it, so a drag left over from another photo never moves a box of this one.
#[derive(Clone, Copy, Default)]
struct Drag {
    photo: u64,
    index: usize,
    rect: lightcraft_geom::Rect,
}

// Keep the target even when the pointer briefly returns to the start and
// there is no live rectangle. Only a new press can choose a new region.
fn owns_drag(ui: &egui::Ui, key: egui::Id, photo: &lightcraft_catalog::Photo, index: usize, started: bool) -> bool {
    let target = key.with("target");
    ui.data_mut(|d| {
        if started {
            d.insert_temp(target, RegionTarget::capture(photo, index));
        }
        let valid = d.get_temp::<Option<RegionTarget>>(target).flatten().is_some_and(|t| t.matches(photo, index));
        if !valid {
            d.remove_temp::<Option<RegionTarget>>(target);
        }
        valid
    })
}

/// Discard a drag whose original region no longer occupies this slot.
fn live_drag(ui: &egui::Ui, key: egui::Id, photo: &lightcraft_catalog::Photo) -> Option<(usize, lightcraft_geom::Rect)> {
    let drag = ui.data(|d| d.get_temp::<Drag>(key))?;
    if owns_drag(ui, key, photo, drag.index, false) && drag.photo == photo.id.0 {
        return Some((drag.index, drag.rect));
    }
    ui.data_mut(|d| d.remove_temp::<Drag>(key));
    None
}

/// Dragging the body of a box moves it. It is laid out before the handles and the × so they win an
/// overlapping press. The press point and the box at press time are remembered, so the box follows the
/// pointer from where it was grabbed. The move is reported on release, unless the box ends where it began.
fn region_body_drag(
    ui: &mut egui::Ui,
    map: &CanvasMap,
    rect: Rect,
    (index, norm): (usize, lightcraft_geom::Rect),
    regions: &RegionContext,
    drag_key: egui::Id,
) -> Option<RegionEdit> {
    let RegionContext { photo, orient, .. } = *regions;
    let body_key = egui::Id::unique(("region-body", index));
    // the box's body: the pointer drags it (no keyboard stop), the framework owns the press
    let body_resp = Hit::new(&format!("regionBody:{index}"), crate::i18n::tr("Move region")).drag(true).pointer_only(true).show_at(ui, rect);
    if !(body_resp.drag_started() || body_resp.dragged() || body_resp.drag_ended())
        || !owns_drag(ui, drag_key, photo, index, body_resp.drag_started())
    {
        return None;
    }
    if body_resp.drag_started() {
        let press = ui.input(|i| i.pointer.press_origin()).unwrap_or(body_resp.interact_pointer_pos().unwrap_or(rect.center()));
        let start = map.norm(press);
        ui.data_mut(|d| d.insert_temp(body_key, (start, norm)));
    }
    // (the release frame reports `dragged()` too, so the last position is taken before the stop)
    if body_resp.dragged() || body_resp.drag_ended() {
        let pp = body_resp.drag_pos();
        let shown = ui.data(|d| d.get_temp::<(Point, lightcraft_geom::Rect)>(body_key));
        if let (Some(pp), Some((start, shown))) = (pp, shown) {
            let now = map.norm(pp);
            let moved = moved_box(shown, now.x - start.x, now.y - start.y);
            if moved == shown {
                ui.data_mut(|d| d.remove_temp::<Drag>(drag_key));
            } else {
                ui.data_mut(|d| d.insert_temp(drag_key, Drag { photo: photo.id.0, index, rect: orient.inverse().map_norm_rect(moved) }));
            }
            ui.ctx().request_repaint();
        }
    }
    if !body_resp.drag_ended() {
        return None;
    }
    let edit = ui.data(|d| d.get_temp::<Drag>(drag_key)).map(|d| RegionEdit::Resize(d.index, d.rect));
    ui.data_mut(|d| d.remove_temp::<Drag>(drag_key));
    ui.data_mut(|d| d.remove_temp::<(Point, lightcraft_geom::Rect)>(body_key));
    edit
}

#[derive(Default)]
struct FaceKeys {
    focused: bool,
    activate: bool,
    edit: Option<RegionEdit>,
}

fn face_key(photo: u64, index: usize) -> String {
    format!("face:{photo}:{index}")
}

fn face_overlay_id(photo: u64) -> egui::Id {
    egui::Id::unique("face-overlay").with(photo)
}

// Keep the actual region, including any result of a command. A rejected
// resize must not make the unchanged box look like a different face.
pub(super) fn remember_face(ctx: &egui::Context, photo: &lightcraft_catalog::Photo, index: usize) {
    let target = RegionTarget::capture(photo, index);
    ctx.data_mut(|d| d.insert_temp(face_overlay_id(photo.id.0), target));
}

/// After removing a box its index may immediately name another face. Keep
/// focus on the overlay until the user moves it, even with no boxes left.
fn overlay_focus(ui: &mut egui::Ui, p: &egui::Painter, photo: u64, movable: bool) {
    let id = face_overlay_id(photo);
    if !ui.memory(|m| m.has_focus(id)) {
        return;
    }
    if !movable {
        ui.memory_mut(|m| m.surrender_focus(id));
        return;
    }
    let rect = p.clip_rect().intersect(ui.clip_rect());
    let response = ui.interact(rect, id, egui::Sense::focusable_noninteractive());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, crate::i18n::tr("Face boxes. Press Tab to move on.")));
    p.rect_stroke(rect, 0.0, Stroke::new(2.0, Tokens::get(p.ctx()).focus), StrokeKind::Inside);
    crate::canvas_keys::box_delete(ui, id);
}

/// Return from a name editor to its face. A click or Tab away already chose
/// another destination for the focus.
fn leave_face_name(ui: &egui::Ui, editor: &crate::state::NameEdit, movable: bool, same_face: bool) {
    if editor.return_to_box && movable && !ui.input(|i| i.pointer.any_pressed() || i.key_pressed(egui::Key::Tab)) {
        if same_face {
            crate::canvas_keys::focus_box(ui.ctx(), crate::canvas_keys::id(&face_key(editor.photo, editor.index)));
        } else {
            crate::canvas_keys::focus_box_overlay(ui.ctx(), face_overlay_id(editor.photo));
        }
    }
}

/// A face has one Tab stop for moving, resizing, removing and editing its name.
fn face_keys(
    ui: &mut egui::Ui,
    p: &egui::Painter,
    regions: &RegionContext,
    index: usize,
    norm: lightcraft_geom::Rect,
    rect: Rect,
    label: &str,
) -> FaceKeys {
    use crate::canvas_keys;
    let key = face_key(regions.photo.id.0, index);
    let id = canvas_keys::id(&key);
    let visible = rect.intersect(p.clip_rect());
    if !regions.movable {
        ui.memory_mut(|m| m.surrender_focus(id));
        let name = crate::i18n::tr_format!("{label}, face box. Moving is unavailable with this tool.", label = label);
        ui.interact(visible, id, egui::Sense::hover()).widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, false, name.clone()));
        return FaceKeys::default();
    }
    let name =
        crate::i18n::tr_format!("{label}, editable face box. Arrows move, Shift and arrows resize, Delete removes, Enter names.", label = label);
    let value = crate::i18n::tr_format!(
        "{position}, width {width}%, height {height}%",
        position = canvas_keys::position_text(norm.x0, norm.y0),
        width = ((norm.x1 - norm.x0) * 100.0).round(),
        height = ((norm.y1 - norm.y0) * 100.0).round()
    );
    canvas_keys::show(ui, &key, &name, value, visible.center());
    // Keep the flag through any discarded layout pass in the same frame.
    // Inserting or removing a region can shift unrelated faces between slots.
    let frame = ui.ctx().cumulative_frame_nr();
    let count = regions.photo.meta.regions.len();
    let changed = ui.data_mut(|d| {
        let (last, size, announced) =
            d.get_temp_mut_or_insert_with::<(lightcraft_geom::Rect, usize, Option<u64>)>(id.with("geometry"), || (norm, count, None));
        if *last != norm && *size == count {
            *announced = Some(frame);
        }
        *last = norm;
        *size = count;
        *announced == Some(frame)
    });
    if !ui.memory(|m| m.has_focus(id)) {
        if changed {
            ui.ctx().accesskit_node_builder(id, |node| node.set_live(egui::accesskit::Live::Polite));
        }
        return FaceKeys::default();
    }
    let activate = ui.input_mut(canvas_keys::activate);
    let changed = face_arrows(ui, norm);
    let edit = if canvas_keys::box_delete(ui, id) {
        canvas_keys::focus_box_overlay(ui.ctx(), face_overlay_id(regions.photo.id.0));
        Some(RegionEdit::Remove(index))
    } else {
        changed.and_then(|new| {
            ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
            let original = regions.photo.meta.regions.get(index)?.rect;
            Some(RegionEdit::Resize(index, stored_box(regions.orient, original, norm, new)))
        })
    };
    FaceKeys { focused: true, activate, edit }
}

/// Where a box's × goes: in its top-right corner, clear of the handles, when the box has room for it there, else
/// just outside its right edge (its left edge, when the right one is at the edge of the view), so a small box can
/// still be removed without first making it larger. When neither side has room, it goes inside the box, left of the
/// right-edge handles. Wherever that is, the × is then moved into view, so a box whose corner is scrolled out of view
/// can still be removed, and stepped off any handle that move put it on.
fn remove_button(rect: Rect, clip: Rect) -> Rect {
    let size = vec2(16.0, 16.0);
    let c = if rect.width() >= 66.0 && rect.height() >= 66.0 {
        pos2(rect.right() - 17.0, rect.top() + 17.0)
    } else if rect.right() + 24.0 <= clip.right() {
        pos2(rect.right() + 16.0, rect.top() + 8.0)
    } else if rect.left() - 24.0 >= clip.left() {
        pos2(rect.left() - 16.0, rect.top() + 8.0)
    } else {
        pos2(rect.right() - 17.0, rect.top() + 8.0)
    };
    // (2 px from the view's edge; a view too small for it keeps it at its top left)
    let inset = size / 2.0 + vec2(2.0, 2.0);
    let (lo, hi) = (clip.min + inset, (clip.max - inset).max(clip.min + inset));
    let c = c.clamp(lo, hi);
    // kept in view, it can land on a handle of a box running past the view's edge: it then steps just past that
    // handle, to the first side that keeps it in view and clear of every handle
    let handles: Vec<Rect> = handle_rects(rect).collect();
    let clear = |c: Pos2| !handles.iter().any(|h| h.intersects(Rect::from_center_size(c, size)));
    if clear(c) {
        return Rect::from_center_size(c, size);
    }
    let fits = |c: Pos2| c.x >= lo.x && c.x <= hi.x && c.y >= lo.y && c.y <= hi.y;
    let stepped = handles.iter().filter(|h| h.intersects(Rect::from_center_size(c, size))).find_map(|h| {
        [pos2(h.left() - inset.x, c.y), pos2(h.right() + inset.x, c.y), pos2(c.x, h.top() - inset.y), pos2(c.x, h.bottom() + inset.y)]
            .into_iter()
            .find(|&c| fits(c) && clear(c))
    });
    Rect::from_center_size(stepped.unwrap_or(c), size)
}

/// Where a box's resize handles are hit.
fn handle_rects(rect: Rect) -> impl Iterator<Item = Rect> {
    REGION_HANDLES
        .iter()
        .map(move |(fx, fy, _)| Rect::from_center_size(pos2(rect.left() + fx * rect.width(), rect.top() + fy * rect.height()), vec2(14.0, 14.0)))
}

/// Where a box's label of `size` goes: centred above the box, below it when there is no room above or another
/// label is there, and else under the labels in the way (or over them, when under would leave the view), so no name
/// covers another. When there is no free place in view, it goes in view over the others. With the label against the
/// box, its caret's (tip, base) y.
pub(super) fn place_label(rect: Rect, size: egui::Vec2, clip: Rect, placed: &[Rect], caret: f32) -> (Rect, Option<(f32, f32)>) {
    let left = (rect.center().x - size.x / 2.0).clamp(clip.left(), (clip.right() - size.x).max(clip.left()));
    let above = Rect::from_min_size(pos2(left, rect.top() - caret - size.y), size);
    let below = Rect::from_min_size(pos2(left, rect.bottom() + caret), size);
    // a box outside the view keeps its label above it, out of view too: it is not moved in, and takes no room
    if !rect.intersects(clip) {
        return (above, Some((rect.top() - 1.0, rect.top() - caret - 1.0)));
    }
    let free = |l: &Rect| !placed.iter().any(|o| o.intersects(*l));
    let fits_above = above.top() >= clip.top();
    if fits_above && free(&above) {
        return (above, Some((rect.top() - 1.0, rect.top() - caret - 1.0)));
    }
    if free(&below) && below.bottom() <= clip.bottom() {
        return (below, Some((rect.bottom() + 1.0, rect.bottom() + caret + 1.0)));
    }
    // (moved into view first, so the labels in its way are the ones where it will be)
    let into_view = |l: Rect| l.translate(vec2(0.0, l.top().clamp(clip.top(), (clip.bottom() - size.y).max(clip.top())) - l.top()));
    let start = into_view(if fits_above { above } else { below });
    // step past the labels in the way, down (or up) until it is clear of them
    let shift = |down: bool| {
        let mut label = start;
        for _ in 0..placed.len() {
            let hit = placed.iter().filter(|o| o.intersects(label));
            let by = if down {
                hit.map(|o| o.bottom()).reduce(f32::max).map(|b| b + 2.0 - label.top())
            } else {
                hit.map(|o| o.top()).reduce(f32::min).map(|t| t - 2.0 - label.bottom())
            };
            match by {
                Some(by) => label = label.translate(vec2(0.0, by)),
                None => break,
            }
        }
        label
    };
    let inside = |l: &Rect| l.top() >= clip.top() && l.bottom() <= clip.bottom();
    let down = shift(true);
    if inside(&down) && free(&down) {
        return (down, None);
    }
    let up = shift(false);
    if inside(&up) && free(&up) {
        return (up, None);
    }
    // no free place in view: in view anyway, over the others
    (into_view(down), None)
}

/// A box's label, laid out: what it says, where, and whether it is the invitation to name the face.
#[derive(Clone)]
struct Label {
    text: String,
    galley: std::sync::Arc<egui::Galley>,
    color: Color32,
    fill_alpha: u8,
    invitation: bool,
    rect: Rect,
    caret: Option<(f32, f32)>,
    /// A guess ("Ann?"): the name a ✓ at the label's end gives the face in one click.
    confirm: Option<String>,
}

/// The width a guess's ✓ adds to its label.
const CONFIRM_WIDTH: f32 = 22.0;

/// Where a guess's ✓ sits: at the right end of its label.
fn confirm_button(label: Rect, pad: egui::Vec2) -> Rect {
    Rect::from_center_size(pos2(label.right() - pad.x - CONFIRM_WIDTH / 2.0 + 6.0, label.center().y), vec2(18.0, 18.0))
}

/// The box whose controls show: the one being dragged, else the one the pointer is in (the smallest, when boxes
/// overlap), else the one it is near. The box whose controls show keeps them while the pointer is on one, even where
/// it is also near another. A box the pointer is in wins over one it is only near, so a small box beside or inside a
/// big one doesn't take the big one's controls from a pointer on the big one. The one exception is a handle where it
/// is drawn: a pointer on a handle's square (not the wider area that grabs it) gives that handle's box its controls,
/// whichever box it lies in, so the outer half of a small box's handle can be reached from the big box around it, and
/// a big box's corner that lies in a smaller box can be reached too (where squares overlap, the smaller box's wins).
/// While a button is down the box keeps its controls wherever the pointer goes: a handle not drawn for a pass loses
/// its press, and a quick pull leaves the box before the press has become a drag.
fn hot_box(
    ui: &egui::Ui,
    photo: u64,
    boxes: &[(lightcraft_geom::Rect, Rect)],
    dragged: Option<usize>,
    pointer: Option<Pos2>,
    clip: Rect,
) -> Option<usize> {
    let key = egui::Id::unique("region-hot");
    // (a box wholly out of view has no controls: its × would be pulled into view, where a click would remove a face
    // the user cannot see)
    let seen = |i: usize| boxes[i].1.intersects(clip);
    // (the × and the strip between it and the box, so a × beside the box can be reached across the gap)
    let on_controls = |i: usize, h: Pos2| {
        let rect = boxes[i].1;
        let button = remove_button(rect, clip).expand(2.0);
        let (left, right) = if button.center().x > rect.right() {
            (rect.right().min(button.left()), button.right())
        } else if button.center().x < rect.left() {
            (button.left(), rect.left().max(button.right()))
        } else {
            (button.left(), button.right())
        };
        Rect::from_min_max(pos2(left, button.top()), pos2(right, button.bottom())).contains(h) || handle_rects(rect).any(|r| r.contains(h))
    };
    // a handle's square as drawn, its keyline included
    let on_square = |i: usize, h: Pos2| {
        handle_rects(boxes[i].1).any(|r| Rect::from_center_size(r.center(), vec2(HANDLE_SQUARE + 2.0, HANDLE_SQUARE + 2.0)).contains(h))
    };
    let near = |i: usize, h: Pos2| boxes[i].1.expand(8.0).contains(h) || on_controls(i, h);
    let smallest =
        |of: &dyn Fn(usize) -> bool| (0..boxes.len()).filter(|&i| seen(i) && of(i)).min_by(|&a, &b| boxes[a].1.area().total_cmp(&boxes[b].1.area()));
    // the box that had the controls last frame keeps them while the pointer is on its controls, but only the same box
    // of the same photo: a list changed since, or another photo, may have another box at that index
    let shown: Option<(u64, usize, lightcraft_geom::Rect)> = ui.data(|d| d.get_temp(key));
    let shown = shown.filter(|&(p, i, norm)| p == photo && i < boxes.len() && boxes[i].0 == norm && seen(i)).map(|(_, i, _)| i);
    let pressed = ui.input(|i| i.pointer.any_down());
    let hot = dragged.or_else(|| shown.filter(|_| pressed)).or_else(|| {
        let h = pointer?;
        shown
            .filter(|&i| on_controls(i, h))
            .or_else(|| smallest(&|i| on_square(i, h)))
            .or_else(|| smallest(&|i| boxes[i].1.contains(h)))
            .or_else(|| smallest(&|i| near(i, h)))
    });
    ui.data_mut(|d| match hot {
        Some(i) => {
            d.insert_temp(key, (photo, i, boxes[i].0));
        }
        None => {
            d.remove_temp::<(u64, usize, lightcraft_geom::Rect)>(key);
        }
    });
    hot
}

/// Whether the "Add name" invitation `label` of the box `rect` shows with the pointer there: while it is on the box *or
/// on the label* (and the gap between), so the label can be reached.
fn invitation_shown(rect: Rect, label: Rect, pointer: Option<Pos2>) -> bool {
    pointer.is_some_and(|h| rect.union(label).expand(3.0).contains(h))
}

/// Above this many visible face/region boxes, skip global collision checks against `placed` so
/// opening a photo with tens of thousands of faces stays linear per frame (#7460).
const MAX_COLLISION_CHECKED_LABELS: usize = 256;

/// Each box's label: its name, a guess or (on hover) the invitation to name it, placed in the regions' order (so
/// they don't move with the pointer), each clear of those before it.
fn layout_labels(
    p: &egui::Painter,
    regions: &RegionContext,
    boxes: &[(lightcraft_geom::Rect, Rect)],
    (dragging, pointer): (bool, Option<Pos2>),
    clip: Rect,
    (pad, caret): (egui::Vec2, f32),
) -> Vec<Option<Label>> {
    // the labels, placed in the regions' order (so they don't move with the pointer), each clear of those before it
    // and of every box's × (so a click on a label or its ✓ never reaches another box's ×)
    let avoid_collisions = boxes.iter().filter(|(_, b)| b.intersects(clip)).count() <= MAX_COLLISION_CHECKED_LABELS;
    let mut placed: Vec<Rect> = if avoid_collisions {
        boxes.iter().filter(|(_, b)| b.intersects(clip)).map(|(_, b)| remove_button(*b, clip).expand(2.0)).collect()
    } else {
        Vec::new()
    };
    let t = Tokens::get(p.ctx());
    let mut labels: Vec<Option<Label>> = regions
        .photo
        .meta
        .regions
        .iter()
        .enumerate()
        .map(|(index, r)| {
            if !has_box(r) {
                return None;
            }
            // what the label says: the name, a guess to confirm ("Jane Doe?"), or on hover an invitation to name the face
            let is_face = r.kind == lightcraft_meta::RegionKind::Face;
            let hint = regions.hints.and_then(|h| h.by_index.get(&index));
            let (text, color, fill_alpha, invitation) = match (&r.name, hint.and_then(|h| h.suggestion.as_ref())) {
                (Some(n), _) => (n.clone(), t.photo_text, 235, false),
                (None, Some((n, _))) if is_face => (format!("{n}?"), t.photo_text_dim, 200, false),
                (None, None) if is_face && !dragging => (crate::i18n::tr("Add name").to_string(), t.photo_text_dim, 190, true),
                _ => return None,
            };
            // (no ✓ for a face wholly out of view: its label is kept in view, where
            // the ✓ would name a face the user cannot see)
            let seen = boxes[index].1.intersects(clip);
            let confirm = match (&r.name, hint.and_then(|h| h.suggestion.as_ref())) {
                (None, Some((n, _))) if is_face && !dragging && seen => Some(n.clone()),
                _ => None,
            };
            // a guess wider than the view is cut short with …, so its label and ✓ stay in view; the ✓ still gives the
            // whole name (a name or an invitation is laid out as it was)
            let extra = vec2(if confirm.is_some() { CONFIRM_WIDTH } else { 0.0 }, 0.0);
            let font = Tokens::role_ctx(p.ctx(), TypeRole::Body);
            let galley = if confirm.is_some() {
                crate::widgets::one_line(p, &text, font, color, clip.width() - pad.x * 2.0 - extra.x)
            } else {
                p.layout_no_wrap(text.clone(), font, color)
            };
            // an invitation comes and goes with the pointer: it is placed after the names, clear of them all, and
            // never moves one
            if invitation {
                return Some(Label { text, galley, color, fill_alpha, invitation, rect: Rect::NOTHING, caret: None, confirm });
            }
            let (rect, caret) = place_label(boxes[index].1, galley.size() + pad * 2.0 + extra, clip, &placed, caret);
            if avoid_collisions && seen {
                placed.push(rect);
            }
            Some(Label { text, galley, color, fill_alpha, invitation, rect, caret, confirm })
        })
        .collect();
    // An invitation shows only on hover, so a hidden one takes no room: each is clear of the names, and of the
    // invitations before it that show with it (the pointer on the box or on the label: [`invitation_shown`]).
    for (index, label) in labels.iter_mut().enumerate() {
        if let Some(l) = label.as_mut().filter(|l| l.invitation) {
            (l.rect, l.caret) = place_label(boxes[index].1, l.galley.size() + pad * 2.0, clip, &placed, caret);
            if avoid_collisions && boxes[index].1.intersects(clip) && invitation_shown(boxes[index].1, l.rect, pointer) {
                placed.push(l.rect);
            }
        }
    }
    labels
}

/// Register Tab stops in region order. Hover affects painting only.
fn register_face_keys(
    ui: &mut egui::Ui,
    p: &egui::Painter,
    regions: &RegionContext,
    boxes: &[(lightcraft_geom::Rect, Rect)],
    labels: &[Option<Label>],
) -> Option<(usize, FaceKeys)> {
    keep_confirm_focus(ui, regions, boxes, labels, p.clip_rect());
    let all = &regions.photo.meta.regions;
    let mut focused = None;
    for (index, r) in all.iter().enumerate() {
        let (norm, rect) = boxes[index];
        if r.kind != lightcraft_meta::RegionKind::Face || !rect.intersects(p.clip_rect()) {
            continue;
        }
        let Some(label) = &labels[index] else { continue };
        let keys = face_keys(ui, p, regions, index, norm, rect, &label.text);
        if !keys.focused {
            continue;
        }
        if matches!(keys.edit, Some(RegionEdit::Remove(_))) {
            return Some((index, keys));
        }
        remember_face(ui.ctx(), regions.photo, index);
        focused = Some((index, keys));
    }
    focused
}

/// A region can disappear or be replaced while its box or editor has focus.
/// Check the old target before drawing controls for the new set.
fn check_face_focus(
    ui: &egui::Ui,
    regions: &RegionContext,
    editing: &mut Option<crate::state::NameEdit>,
    boxes: &[(lightcraft_geom::Rect, Rect)],
    clip: Rect,
) {
    let RegionContext { photo, movable, .. } = *regions;
    let all = &photo.meta.regions;
    let overlay = face_overlay_id(photo.id.0);
    if let Some(last) = ui.data_mut(|d| d.remove_temp::<Option<RegionTarget>>(overlay).flatten())
        && editing.is_none()
        && ui.memory(|m| m.has_focus(crate::canvas_keys::id(&face_key(photo.id.0, last.index))))
        && (!last.matches(photo, last.index) || boxes.get(last.index).is_none_or(|(_, r)| !r.intersects(clip)))
    {
        crate::canvas_keys::focus_box_overlay(ui.ctx(), overlay);
    }
    if let Some(editor) = editing.as_ref()
        && all.get(editor.index).is_none_or(|r| r.kind != lightcraft_meta::RegionKind::Face)
    {
        leave_face_name(ui, editor, movable, false);
        *editing = None;
    }
}

/// The ✓ that gives this face the name `who`. It is another button once the photo, the region or the guess is another,
/// so a press or the keyboard focus on it never confirms a name or a face that came in its place.
pub(crate) fn confirm_id(photo: &lightcraft_catalog::Photo, index: usize, who: &str) -> Option<egui::Id> {
    let r = photo.meta.regions.get(index)?.rect;
    let at = [r.x0, r.y0, r.x1, r.y1].map(f64::to_bits);
    Some(egui::Id::unique("region-confirm").with((photo.id.0, index, at, who)))
}

/// The ✓ that had the keyboard focus in the last pass, and the face it is for.
#[derive(Clone)]
struct ConfirmFocus {
    id: egui::Id,
    face: (u64, usize, lightcraft_geom::Rect),
}

impl ConfirmFocus {
    fn key() -> egui::Id {
        egui::Id::unique("region-confirm-focus")
    }
}

/// A ✓ can go while it has the keyboard focus: its guess changed, or its face was replaced or left the view. The focus
/// then moves to the face's box, where Return opens the name box instead of giving a name the user hasn't read.
fn keep_confirm_focus(ui: &egui::Ui, regions: &RegionContext, boxes: &[(lightcraft_geom::Rect, Rect)], labels: &[Option<Label>], clip: Rect) {
    let Some(ConfirmFocus { id, face: (photo, index, face) }) = ui.data_mut(|d| d.remove_temp::<Option<ConfirmFocus>>(ConfirmFocus::key()).flatten())
    else {
        return;
    };
    let now = regions.photo;
    let offered = labels.get(index).and_then(|l| l.as_ref()?.confirm.as_deref()).and_then(|who| confirm_id(now, index, who));
    if !regions.movable || photo != now.id.0 || offered == Some(id) || !ui.memory(|m| m.has_focus(id)) {
        return;
    }
    let same = now.meta.regions.get(index).is_some_and(|r| r.rect == face);
    if same && boxes.get(index).is_some_and(|(_, b)| b.intersects(clip)) {
        crate::canvas_keys::focus_box(ui.ctx(), crate::canvas_keys::id(&face_key(photo, index)));
    } else {
        crate::canvas_keys::focus_box_overlay(ui.ctx(), face_overlay_id(photo));
    }
}

/// The ✓ (its place, and the guessed name it gives the face), if the label has one; the edit a click on it makes.
/// `label` is the face's label, which takes the keyboard focus from it.
fn confirm_check(
    ui: &mut egui::Ui,
    p: &egui::Painter,
    (photo, index): (&lightcraft_catalog::Photo, usize),
    check: Option<(Rect, String)>,
    color: Color32,
    label: Option<egui::Id>,
) -> Option<RegionEdit> {
    let (r, who) = check?;
    let says = crate::i18n::tr_format!("Name this face {name}", name = who);
    let resp = Hit::new(&format!("regionConfirm:{index}"), says.clone()).id(confirm_id(photo, index, &who)?).show_at(ui, r);
    let (hot, had_focus) = (resp.hovered(), resp.has_focus());
    let t = Tokens::get(ui.ctx());
    // on the label's dark plate (over the photo, the same in every theme), in
    // the label's colour; lit with the theme's accent under the pointer
    p.rect_filled(r, 3.0, if hot { t.accent } else { t.mark(28) });
    let mark = Stroke::new(1.8, if hot { t.on_accent } else { color });
    let (m, k) = (r.center(), 4.0);
    p.line_segment([m + vec2(-k, 0.0), m + vec2(-k * 0.3, k * 0.7)], mark);
    p.line_segment([m + vec2(-k * 0.3, k * 0.7), m + vec2(k, -k * 0.8)], mark);
    if had_focus {
        // over the plate, which covers the framework's ring, and not in the focus colour: in the light themes that is
        // the accent, which the plate has under the pointer
        p.rect_stroke(r, 3.0, Stroke::new(1.5, t.photo_mark), StrokeKind::Inside);
        let face = (photo.id.0, index, photo.meta.regions.get(index)?.rect);
        ui.data_mut(|d| d.insert_temp(ConfirmFocus::key(), Some(ConfirmFocus { id: resp.id, face })));
    }
    let clicked = resp.on_hover_text(says).clicked();
    // the ✓ goes with the guess it confirms: a keyboard user's focus moves to the
    // face's label, which now carries the name, instead of being lost
    if let (true, true, Some(stop)) = (clicked, had_focus, label) {
        craft::ui::runtime::focus::request(ui.ctx(), craft::ui::runtime::focus::FocusTarget::Id(stop));
    }
    clicked.then_some(RegionEdit::Name(index, who))
}

/// Whether a region is drawn as a box: not where the camera focused, which an iPhone writes over the face it focused
/// on. It isn't a face to name, move or remove, and its box would take the face's controls.
fn has_box(r: &lightcraft_meta::Region) -> bool {
    r.kind != lightcraft_meta::RegionKind::Focus
}

pub(super) fn region_overlay(
    ui: &mut egui::Ui,
    p: &egui::Painter,
    map: &CanvasMap,
    regions: &RegionContext,
    editing: &mut Option<crate::state::NameEdit>,
) -> Option<RegionEdit> {
    let RegionContext { photo, orient, hints, people, setup, movable } = *regions;
    let t = Tokens::get(ui.ctx());
    let all = &photo.meta.regions;
    let clip = p.clip_rect();
    let pointer = ui.input(|i| i.pointer.hover_pos());
    // the box being dragged: (region index, its box so far)
    let drag_key = egui::Id::unique("region-drag");
    let live = live_drag(ui, drag_key, photo);
    // each box as shown (normalized, and on screen)
    let boxes: Vec<(lightcraft_geom::Rect, Rect)> = all
        .iter()
        .enumerate()
        .map(|(index, r)| {
            let norm = orient.map_norm_rect(live.filter(|(i, _)| *i == index).map_or(r.rect, |(_, n)| n));
            // (kept in the list, so an index is the region's, but out of the view: nothing is drawn or hit there)
            if !has_box(r) {
                return (norm, Rect::NOTHING);
            }
            (norm, Rect::from_two_pos(map.screen(Point::new(norm.x0, norm.y0)), map.screen(Point::new(norm.x1, norm.y1))))
        })
        .collect();
    check_face_focus(ui, regions, editing, &boxes, clip);
    overlay_focus(ui, p, photo.id.0, movable);
    // the box the pointer is on, or the one being dragged: it is drawn and laid out last, so its handles, × and
    // label are on top of a box it overlaps
    let hot = hot_box(ui, photo.id.0, &boxes, live.map(|(i, _)| i), pointer, clip);
    let (pad, caret) = (vec2(14.0, 7.0), 5.0);
    let labels = layout_labels(p, regions, &boxes, (live.is_some(), pointer), clip, (pad, caret));
    let mut edit = None;
    let mut focus = None;
    if live.is_none()
        && editing.is_none()
        && let Some((index, keys)) = register_face_keys(ui, p, regions, &boxes, &labels)
    {
        if matches!(keys.edit, Some(RegionEdit::Remove(_))) {
            return keys.edit;
        }
        focus = Some((index, keys.activate));
        edit = keys.edit;
    }
    for index in (0..all.len()).filter(|i| Some(*i) != hot && has_box(&all[*i])).chain(hot) {
        let r = &all[index];
        let dragging = live.filter(|(i, _)| *i == index);
        let (norm, rect) = boxes[index];
        let on_top = hot == Some(index);
        // white with a black keyline just outside it, so the box shows on any background
        p.rect_stroke(rect.expand(1.0), 0.0, Stroke::new(1.0, t.shade(190)), StrokeKind::Outside);
        p.rect_stroke(rect, 0.0, Stroke::new(1.0, t.photo_mark), StrokeKind::Outside);
        if movable && let Some(moved) = region_body_drag(ui, map, rect, (index, norm), regions, drag_key) {
            edit = Some(moved);
        }
        if dragging.is_some() || (live.is_none() && on_top) {
            for (h, (fx, fy, cursor)) in REGION_HANDLES.iter().enumerate() {
                let c = pos2(rect.left() + fx * rect.width(), rect.top() + fy * rect.height());
                let resp = Hit::new(&format!("regionHandle:{index}:{h}"), crate::i18n::tr("Resize region"))
                    .drag(true)
                    .pointer_only(true)
                    .show_at(ui, Rect::from_center_size(c, vec2(14.0, 14.0)));
                if resp.hovered() || resp.dragged() {
                    ui.ctx().set_cursor_icon(*cursor);
                }
                let sq = Rect::from_center_size(c, vec2(HANDLE_SQUARE, HANDLE_SQUARE));
                p.rect_filled(sq, 0.0, if resp.hovered() || resp.dragged() { t.photo_accent } else { t.photo_mark });
                p.rect_stroke(sq, 0.0, Stroke::new(1.0, t.shade(220)), StrokeKind::Outside);
                if !(resp.drag_started() || resp.dragged() || resp.drag_ended()) || !owns_drag(ui, drag_key, photo, index, resp.drag_started()) {
                    continue;
                }
                if resp.dragged()
                    && let Some(pp) = resp.drag_pos()
                {
                    // move the dragged edge(s) to the pointer, never closer than 12 px to the opposite one
                    let mut n = rect;
                    if *fx == 0.0 {
                        n.min.x = pp.x.min(n.max.x - 12.0);
                    } else if *fx == 1.0 {
                        n.max.x = pp.x.max(n.min.x + 12.0);
                    }
                    if *fy == 0.0 {
                        n.min.y = pp.y.min(n.max.y - 12.0);
                    } else if *fy == 1.0 {
                        n.max.y = pp.y.max(n.min.y + 12.0);
                    }
                    let (a, b) = (map.norm(n.min), map.norm(n.max));
                    let shown = lightcraft_geom::Rect {
                        x0: a.x.min(b.x).clamp(0.0, 1.0),
                        y0: a.y.min(b.y).clamp(0.0, 1.0),
                        x1: a.x.max(b.x).clamp(0.0, 1.0),
                        y1: a.y.max(b.y).clamp(0.0, 1.0),
                    };
                    // back to the upright frame the region is stored in
                    let new = orient.inverse().map_norm_rect(shown);
                    ui.data_mut(|d| d.insert_temp(drag_key, Drag { photo: photo.id.0, index, rect: new }));
                    ui.ctx().request_repaint();
                }
                if resp.drag_ended() {
                    if let Some(d) = ui.data(|d| d.get_temp::<Drag>(drag_key)) {
                        edit = Some(RegionEdit::Resize(d.index, d.rect));
                    }
                    ui.data_mut(|d| d.remove_temp::<Drag>(drag_key));
                }
            }
        }
        if dragging.is_none() && live.is_none() && on_top {
            let xr = remove_button(rect, clip);
            // the framework owns this button's press, focus and activation; the cross is painted over it
            let resp = Hit::new(&format!("regionRemove:{index}"), crate::i18n::tr("Remove region")).show_at(ui, xr);
            let fill = t.shade(if resp.hovered() { 235 } else { 190 });
            p.rect_filled(xr, 2.0, fill);
            p.rect_stroke(xr, 2.0, Stroke::new(1.0, t.mark(120)), StrokeKind::Inside);
            let (c, m) = (xr.center(), 3.5);
            let cross = Stroke::new(1.4, if resp.hovered() { t.photo_mark } else { t.photo_text });
            p.line_segment([c - vec2(m, m), c + vec2(m, m)], cross);
            p.line_segment([c - vec2(m, -m), c + vec2(m, -m)], cross);
            if resp.on_hover_text(crate::i18n::tr("Remove this face box (undo with Edit → Undo)")).clicked() {
                edit = Some(RegionEdit::Remove(index));
            }
        }
        let Some(Label { galley, color, fill_alpha, invitation, rect: label, caret: tip, confirm, .. }) = labels[index].clone() else { continue };
        let is_face = r.kind == lightcraft_meta::RegionKind::Face;
        let hint = hints.and_then(|h| h.by_index.get(&index));
        let editing_this = editing.as_ref().is_some_and(|e| e.photo == photo.id.0 && e.index == index);
        let focused = focus.is_some_and(|(i, _)| i == index);
        let activate = focus == Some((index, true));
        if focused {
            p.rect_stroke(rect, 0.0, Stroke::new(2.0, Tokens::get(p.ctx()).focus), StrokeKind::Inside);
        }
        if invitation && !(focused || editing_this || invitation_shown(rect, label, pointer)) {
            continue;
        }
        let fill = t.photo_plate.gamma_multiply_u8(fill_alpha);
        p.rect_filled(label, 3.0, fill);
        p.rect_stroke(label, 3.0, Stroke::new(1.0, t.shade(160)), StrokeKind::Inside);
        if let Some((tip, base)) = tip {
            let cx = rect.center().x.clamp(label.left() + caret + 4.0, label.right() - caret - 4.0);
            p.add(egui::Shape::convex_polygon(vec![pos2(cx - caret, base), pos2(cx + caret, base), pos2(cx, tip)], fill, Stroke::NONE));
        }
        // (a screen reader hears what the label shows, the name or the guess, then what a click does)
        let spoken = crate::i18n::tr_format!("{label}, click to name this face", label = galley.text());
        p.galley(label.min + pad, galley, color);
        let check = confirm.map(|who| (confirm_button(label, pad), who));
        let mut label_stop = None;
        if is_face && live.is_none() && !editing_this {
            // a click on the label opens the name box, filled with the name or the guess (the ✓ is its own button)
            let text_part = check.as_ref().map_or(label, |(c, _)| Rect::from_min_max(label.min, pos2(c.left() - 2.0, label.bottom())));
            let resp = Hit::new(&format!("regionLabel:{index}"), spoken).show_at(ui, text_part);
            label_stop = Some(resp.id);
            if activate || resp.on_hover_text(crate::i18n::tr("Click to name this face")).clicked() {
                let start = r.name.clone().or_else(|| hint.and_then(|h| h.suggestion.as_ref().map(|(n, _)| n.clone()))).unwrap_or_default();
                *editing = Some(crate::state::NameEdit {
                    photo: photo.id.0,
                    index,
                    text: start,
                    fresh: true,
                    return_to_box: activate,
                    original: RegionTarget::capture(photo, index),
                });
            }
        }
        // a guess is confirmed in one click on its ✓
        edit = confirm_check(ui, p, (photo, index), check, color, label_stop).or(edit);
        if editing_this && let Some(e) = editing.as_mut() {
            let same_face = e.check_target(Some(photo));
            let candidates = hint.filter(|_| same_face).map(|h| h.candidates.as_slice()).unwrap_or(&[]);
            match crate::panels::faces::name_editor(
                ui.ctx(),
                pos2(label.left(), label.bottom().max(rect.bottom()) + 8.0),
                e,
                candidates,
                people,
                setup,
            ) {
                crate::panels::faces::Editor::Submit(name) if same_face => {
                    leave_face_name(ui, e, movable, rect.intersects(clip));
                    edit = Some(RegionEdit::Name(index, name));
                }
                crate::panels::faces::Editor::Setup => edit = Some(RegionEdit::SetUp),
                crate::panels::faces::Editor::Cancel | crate::panels::faces::Editor::Submit(_) => {
                    leave_face_name(ui, e, movable, same_face && rect.intersects(clip));
                    *editing = None;
                }
                crate::panels::faces::Editor::Open => {}
            }
        }
    }
    edit
}

// ------------------------------------------------------------------------ masks

/// Where a mask component's pin sits (normalized), for shapes that have a place on the photo: an
/// Object at its first click, a Describe mask on what its segmentation found (issue #3049).
pub(crate) fn component_pin(shape: &MaskShape) -> Option<Point> {
    match shape {
        MaskShape::Radial { center, .. } => Some(*center),
        MaskShape::Linear { start, end } => Some(Point::new((start.x + end.x) / 2.0, (start.y + end.y) / 2.0)),
        MaskShape::Brush { strokes } => strokes.iter().find(|s| !s.erase).and_then(|s| s.points.first()).copied(),
        MaskShape::Object { hint, seg, .. } => hint.first().copied().or_else(|| seg.as_ref().and_then(seg_center)),
        MaskShape::Prompt { seg, .. } => seg.as_ref().and_then(seg_center),
        _ => None,
    }
}

/// The middle of what a segmentation selects (the mean of its cells inside the mask), else of the
/// part of the image it covers; `None` when it is damaged.
fn seg_center(seg: &lightcraft_develop::SegMask) -> Option<Point> {
    let [x0, y0, x1, y1] = seg.bounds()?;
    let logits = seg.logits()?;
    let side = seg.side as usize;
    let (mut sx, mut sy, mut n) = (0.0, 0.0, 0usize);
    for (i, _) in logits.iter().enumerate().filter(|(_, l)| **l > 0.0) {
        sx += (i % side) as f64 + 0.5;
        sy += (i / side) as f64 + 0.5;
        n += 1;
    }
    let cells = n as f64 * side as f64;
    let (u, v) = if n == 0 { (0.5, 0.5) } else { (sx / cells, sy / cells) };
    Some(Point::new(x0 + u * (x1 - x0), y0 + v * (y1 - y0)))
}

/// The gradient a drag on the photo draws while the Linear or Radial Gradient tool is picked: its
/// kind, and the operation when it is a component of the selected mask (`tool` = `draw:linear`,
/// `draw:radial`, `draw:linear:subtract`, …).
pub(crate) fn gradient_tool(tool: &str) -> Option<(&str, Option<&str>)> {
    let tool = tool.strip_prefix("draw:")?;
    let (kind, op) = match tool.split_once(':') {
        Some((kind, op)) => (kind, Some(op)),
        None => (tool, None),
    };
    matches!(kind, "linear" | "radial").then_some((kind, op))
}

/// `shape` moved by `dn` (normalized); `handle` 1/2 = a linear gradient's start/end set to `at`.
fn moved_shape(shape: &MaskShape, handle: u8, dn: Point, at: Point, map: &CanvasMap, alt: bool, shift: bool) -> MaskShape {
    let mv = |p: Point| Point::new(p.x + dn.x, p.y + dn.y);
    match shape.clone() {
        MaskShape::Radial { center, rx, ry, angle, feather, invert } => match handle {
            1 | 3 => {
                let l = frame_long_norm(map);
                let dx = (at.x - center.x) / l.0;
                let dy = (at.y - center.y) / l.1;
                let (s, co) = angle.to_radians().sin_cos();
                let new_rx = (dx * co + dy * s).abs().max(0.01);
                let mut new_ry = ry;
                if alt {
                    new_ry = ry * (new_rx / rx.max(0.01));
                }
                if (new_rx - new_ry).abs() / new_rx.max(new_ry) < 0.05 {
                    new_ry = new_rx;
                }
                MaskShape::Radial { center, rx: new_rx, ry: new_ry, angle, feather, invert }
            }
            2 | 4 => {
                let l = frame_long_norm(map);
                let dx = (at.x - center.x) / l.0;
                let dy = (at.y - center.y) / l.1;
                let (s, co) = angle.to_radians().sin_cos();
                let new_ry = (dx * (-s) + dy * co).abs().max(0.01);
                let mut new_rx = rx;
                if alt {
                    new_rx = rx * (new_ry / ry.max(0.01));
                }
                if (new_rx - new_ry).abs() / new_rx.max(new_ry) < 0.05 {
                    new_rx = new_ry;
                }
                MaskShape::Radial { center, rx: new_rx, ry: new_ry, angle, feather, invert }
            }
            5 => {
                let l = frame_long_norm(map);
                let dx = (at.x - center.x) / l.0;
                let dy = (at.y - center.y) / l.1;
                let new_angle = dy.atan2(dx).to_degrees();
                MaskShape::Radial { center, rx, ry, angle: new_angle, feather, invert }
            }
            6 => {
                // being drawn, from where the drag began to the pointer
                let (center, rx, ry) = drawn_radial(Point::new(at.x - dn.x, at.y - dn.y), at, map, alt, shift);
                MaskShape::Radial { center, rx, ry, angle, feather, invert }
            }
            _ => MaskShape::Radial { center: mv(center), rx, ry, angle, feather, invert },
        },
        MaskShape::Linear { start, end } => match handle {
            1 => MaskShape::Linear { start: at, end },
            2 => MaskShape::Linear { start, end: at },
            7 => {
                // being drawn, from where the drag began to the pointer
                let (start, end) = drawn_linear(Point::new(at.x - dn.x, at.y - dn.y), at, map, alt, shift);
                MaskShape::Linear { start, end }
            }
            _ => MaskShape::Linear { start: mv(start), end: mv(end) },
        },
        MaskShape::Brush { mut strokes } => {
            for st in &mut strokes {
                st.points.iter_mut().for_each(|p| *p = mv(*p));
            }
            MaskShape::Brush { strokes }
        }
        s => s,
    }
}

/// Hit the geometric ellipse, independently of feather/inversion. Radii use long-edge units,
/// so undo the same scaling and rotation used to draw its outline before testing containment.
fn radial_body_contains(shape: &MaskShape, at: Point, map: &CanvasMap) -> bool {
    let MaskShape::Radial { center, rx, ry, angle, .. } = shape else { return false };
    if !rx.is_finite() || !ry.is_finite() || *rx <= 0.0 || *ry <= 0.0 {
        return false;
    }
    let l = frame_long_norm(map);
    let dx = (at.x - center.x) / l.0;
    let dy = (at.y - center.y) / l.1;
    let (s, co) = angle.to_radians().sin_cos();
    let x = (dx * co + dy * s) / rx;
    let y = (-dx * s + dy * co) / ry;
    x * x + y * y <= 1.0
}

/// A press the Colour Range eyedropper's pane took: the photo and selected mask it was made on, and its
/// place (normalized by the map of the pane it began in).
type AreaPress = (PhotoId, Option<u32>, Point);

/// Memory key: the [`AreaPress`] still held, kept for the frame of its release, where egui no longer
/// has it.
fn color_area_press() -> egui::Id {
    egui::Id::unique("lc-color-area-press")
}

/// Forget that press: the release that comes samples no rectangle.
pub(crate) fn forget_color_area_press(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<AreaPress>(color_area_press()));
}

/// Colour Range eyedropper: a click samples the colour under it for the selected mask's
/// colour range, and a drag samples the colours of the rectangle it draws, at normalized frame
/// coordinates (crop, rotation and zoom aware); ⇧ adds to the samples.
///
/// `clip` is the pane the photo shows in: a rectangle begins only there and stays inside it.
pub(super) fn color_range_pick(app: &mut LightcraftApp, ui: &egui::Ui, resp: &egui::Response, map: &CanvasMap, clip: Rect) {
    let Some(photo) = app.session.active() else { return };
    // a rectangle from another photo or mask, or one whose release never came here, samples nothing
    if let Some(Gesture::ColorArea { photo: of, mask, .. }) = app.gesture
        && (of != photo || mask != app.session.active_mask || !(ui.input(|i| i.pointer.primary_down()) || resp.drag_stopped()))
    {
        app.gesture = None;
        forget_color_area_press(ui.ctx());
    }
    // The framework gives a frame at most one press, as its last pointer event: a release in this frame
    // is an earlier press's, so it is paired before this frame's press is kept.
    let release = release_event(ui);
    let released = release.map(|(pos, _)| pos);
    let ended: Option<AreaPress> = released.and_then(|_| ui.data(|d| d.get_temp(color_area_press())));
    if released.is_some() {
        forget_color_area_press(ui.ctx());
    }
    // (a press on a popup or another control over the photo, or off the pane, forgets an older one)
    if ui.input(|i| i.pointer.primary_pressed()) {
        // egui's response drops the button on a frame that also holds a release, so ask its hit test
        // who has this point (the navigator shares the loupe's layer)
        let at = ui
            .input(|i| i.pointer.press_origin())
            .filter(|q| clip.contains(*q) && ui.ctx().widgets_at(ui.ctx().viewport_id(), *q).is_some_and(|(_, _, drag)| drag == Some(resp.id)));
        let mask = app.session.active_mask;
        ui.data_mut(|d| match at {
            Some(q) => {
                d.insert_temp(color_area_press(), (photo, mask, map.norm(q)));
            }
            None => d.remove::<AreaPress>(color_area_press()),
        });
    }
    // ⇧ as it was held at the release, which may be gone from the frame's state by its end
    let add = match release {
        Some((_, m)) => m.shift,
        None => ui.input(|i| i.modifiers.shift),
    };
    if resp.clicked() {
        // (where it was let go: the pointer may be on the next press by now)
        if let Some(q) = released.or_else(|| resp.interact_pointer_pos()) {
            let n = map.norm(q);
            let component = crate::panels::masking::color_range_component(app);
            if let Err(e) = app.run("mask.sampleColor", json!({"component": component, "x": n.x, "y": n.y, "add": add})) {
                app.toast(ui.ctx(), e);
            }
        }
        return;
    }
    if resp.drag_started_by(egui::PointerButton::Primary)
        && let Some((of, on, a)) = ui.data(|d| d.get_temp::<AreaPress>(color_area_press()))
        && of == photo
        && on == app.session.active_mask
    {
        // from where the button went down (a drag is recognized only after some movement), and only
        // on the mask it went down on
        app.gesture = Some(Gesture::ColorArea { photo, mask: on, a });
    }
    if let Some(Gesture::ColorArea { a, .. }) = app.gesture {
        if let Some(q) = released {
            app.gesture = None;
            sample_color_area(app, ui, map, map.screen(a), clip.clamp(q), add);
        } else if let Some(q) = resp.interact_pointer_pos() {
            let t = Tokens::get(ui.ctx());
            let p = ui.painter_at(clip);
            let area = Rect::from_two_pos(map.screen(a), clip.clamp(q));
            p.rect_stroke(area, 0.0, Stroke::new(3.0, t.shade(140)), StrokeKind::Middle);
            p.rect_stroke(area, 0.0, Stroke::new(1.5, t.photo_mark), StrokeKind::Middle);
        }
    } else if let Some(q) = released
        && let Some((of, on, a)) = ended
        && of == photo
        && on == app.session.active_mask
    {
        // a fast flick moves and lets go without egui ever reporting a drag (on the mask it began on)
        sample_color_area(app, ui, map, map.screen(a), clip.clamp(q), add);
    }
}

/// Sample the colours of the rectangle between screen points `a` and `b`. One that never opened
/// (a press held still) samples nothing.
fn sample_color_area(app: &mut LightcraftApp, ui: &egui::Ui, map: &CanvasMap, a: Pos2, b: Pos2, add: bool) {
    if a.distance(b) < 2.0 {
        return;
    }
    let (a, b) = (map.norm(a), map.norm(b));
    let component = crate::panels::masking::color_range_component(app);
    match app.run("mask.sampleColor", json!({"component": component, "x": a.x, "y": a.y, "x2": b.x, "y2": b.y, "add": add})) {
        Ok(v) if v["added"].as_u64() == Some(0) => {
            let text = if v["leftOut"].as_bool() == Some(true) {
                crate::i18n::tr("The new colours are too small here: click them or drag a tighter area")
            } else {
                crate::i18n::tr("These colours are already sampled")
            };
            app.toast(ui.ctx(), text);
        }
        Ok(v) if v["full"].as_bool() == Some(true) => {
            app.toast(ui.ctx(), crate::i18n::tr("The colour range is now full (64 samples): some colours were left out"));
        }
        Ok(_) => {}
        Err(e) => app.toast(ui.ctx(), e),
    }
}

/// The Masking tool on the photo: outlines and handles of the selected mask, a pin per mask
/// component (click selects its mask, drag moves the component), and brush painting. The mask
/// itself shows as a rendered overlay ([`view_overlay`]).
///
/// `clip` is the pane the photo shows in: side by side, only the After pane, so nothing is drawn
/// or grabbable on the Before pane.
pub(super) fn mask_overlay(app: &mut LightcraftApp, ui: &mut egui::Ui, resp: &egui::Response, map: &CanvasMap, d: &DevelopSettings, clip: Rect) {
    let active = app.session.active_mask;
    let mut painter = ui.painter_at(clip);
    // a slider at work: no lines, handles or pins over the effect
    if adjusting(app) {
        painter.set_invisible();
    }
    let p = &painter;
    // every handle and pin of the masks shown, on the pane or not
    let mut handles: Vec<MaskHandle> = Vec::new();
    // pins follow Show Pins and the Tool Overlay mode (Shift+H); Auto hides them while brushing
    let (mode, live) = (app.ui.tool_overlay, pins_live(app, resp, map));
    let mut pins = p.clone();
    if mode == ToolOverlay::Auto && matches!(app.gesture, Some(Gesture::Brush { .. })) {
        pins.set_invisible();
    }
    for m in &d.masks {
        let sel = Some(m.id) == active;
        // (its coordinates on the photo, or an old mask's on the corrected frame)
        let map = &map.for_mask(m.on_photo);
        // Ctrl+Shift+O (`mask_overlay_all`) shows every visible mask's region; outline each one
        // too, not just the selected mask. Handles and the rotation grip stay on the selected
        // mask so nothing else becomes draggable. The component check keeps this in step with the
        // painted region (`view_overlay` at detail.rs:1354 only covers masks with components).
        let show_outline = sel || (app.ui.mask_overlay_all && m.visible && !m.components.is_empty());
        for (ci, c) in m.components.iter().enumerate() {
            if show_outline {
                component_outline(ui, p, map, (m.id, ci), &c.shape, sel, &mut handles);
            }
            if app.ui.mask_pins
                && mode.shows(sel, live)
                && let Some(at) = component_pin(&c.shape)
            {
                let q = map.screen(at);
                pin(&pins, q, sel);
                // a pin outside the pane is invisible, so it must not stay grabbable either
                let on_pane = clip.contains(q).then_some(q);
                if let Some(q) = on_pane {
                    register(ui, format!("maskPin:{}:{ci}", m.id), Rect::from_center_size(q, vec2(14.0, 14.0)));
                }
                handles.push(MaskHandle { mask: m.id, comp: ci, handle: 0, at, on_pane });
            }
        }
    }
    // (mask, component, handle, screen position) of everything that can be grabbed: what is on the pane
    let grips: Vec<(u32, usize, u8, Pos2)> = handles.iter().filter_map(|h| Some((h.mask, h.comp, h.handle, h.on_pane?))).collect();
    // the pointer on a pin shows that mask's overlay (as Lightroom Classic); of pins on top of each other, the
    // selected mask's, then the nearest: the one a drag there would move ([`grip_gestures`])
    if let Some(h) = resp.hover_pos()
        && let Some((mid, ..)) = grips.iter().filter(|(_, _, handle, q)| *handle == 0 && q.distance(h) < 9.0).min_by(|a, b| {
            (Some(a.0) != active, a.3.distance(h)).partial_cmp(&(Some(b.0) != active, b.3.distance(h))).unwrap_or(std::cmp::Ordering::Equal)
        })
    {
        app.ui.mask_hover = app.session.active().map(|photo| (photo, *mid));
    }
    // Linear / Radial Gradient picked: the arrows don't move another mask's handle meanwhile (a focused one keeps
    // the focus, and with it the arrows, which would otherwise go on to the app)
    let armed = gradient_tool(&app.ui.tool).map(|(kind, op)| (kind.to_string(), op.map(str::to_string)));
    mask_keys(app, ui, map, d, &handles, clip, armed.is_some());
    object_marks(app, p, map, d, active);
    // …and a drag on the photo draws it
    if let Some((kind, op)) = armed {
        draw_gradient(app, ui, resp, map, clip, &kind, op.as_deref());
        return;
    }
    // Colour Range "Pick": the Masking panel owns the loupe's clicks (general_interaction
    // never runs while it is open), so the eyedropper is handled here too.
    if app.ui.tool == "colorRange" {
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        color_range_pick(app, ui, resp, map, clip);
        return;
    }
    if app.ui.tool == "object" {
        object_tool(app, ui, resp, map, d, &grips, clip);
        return;
    }
    if app.ui.tool == "brush" {
        brush_tool(app, ui, resp, map, p, clip, d);
        return;
    }
    grip_gestures(app, ui, resp, map, d, &grips, clip);
}

/// A mask's handle or pin: `handle` as in [`mask_handle_name`], `at` its place in the mask's
/// coordinates, and `on_pane` where it is drawn, `None` when it is not on the pane (outside it, or
/// where the warp can't place it): then it is neither drawn nor grabbable.
#[derive(Clone, Copy, Debug)]
struct MaskHandle {
    mask: u32,
    comp: usize,
    handle: u8,
    at: Point,
    on_pane: Option<Pos2>,
}

/// The outline of one mask component, and (on the selected mask) its handles: those on the pane
/// drawn and registered, and all of them collected into `handles`.
fn component_outline(
    ui: &egui::Ui,
    p: &egui::Painter,
    map: &CanvasMap,
    at: (u32, usize),
    shape: &MaskShape,
    sel: bool,
    handles: &mut Vec<MaskHandle>,
) {
    let (mask, ci) = at;
    let t = Tokens::get(ui.ctx());
    let stroke_a: u8 = if sel { 230 } else { 170 };
    match shape {
        MaskShape::Radial { center, rx, ry, angle, .. } => {
            for run in radial_outline(map, *center, *rx, *ry, *angle) {
                p.add(egui::Shape::line(run, Stroke::new(1.5, t.mark(stroke_a))));
            }

            if sel {
                // a grip the warp can't place, or that falls outside the pane, is not drawn or grabbable
                let on_pane = |n: Point| map.try_screen(n).filter(|q| p.clip_rect().contains(*q));
                for (i, a_deg) in [0.0_f64, 90.0_f64, 180.0_f64, 270.0_f64].into_iter().enumerate() {
                    let n = ellipse_point(map, *center, *rx, *ry, *angle, a_deg.to_radians());
                    let q = on_pane(n);
                    if let Some(q) = q {
                        p.circle_stroke(q, 5.0, Stroke::new(1.5, t.photo_mark));
                        register(ui, format!("maskHandle:{}:{ci}:{}", mask, i + 1), Rect::from_center_size(q, vec2(14.0, 14.0)));
                    }
                    handles.push(MaskHandle { mask, comp: ci, handle: i as u8 + 1, at: n, on_pane: q });
                }

                let l = frame_long_norm(map);
                let (s, co) = angle.to_radians().sin_cos();
                let rot_r = rx + 0.08;
                let rot_n = Point::new(center.x + (rot_r * co) * l.0, center.y + (rot_r * s) * l.1);
                let rot_q = on_pane(rot_n);
                let h1_q = on_pane(Point::new(center.x + (rx * co) * l.0, center.y + (rx * s) * l.1));
                if let Some(rot_q) = rot_q {
                    if let Some(h1_q) = h1_q {
                        p.line_segment([h1_q, rot_q], Stroke::new(1.0, t.mark(200)));
                    }
                    p.circle_stroke(rot_q, 4.0, Stroke::new(1.5, t.photo_mark));
                    register(ui, format!("maskHandle:{}:{ci}:5", mask), Rect::from_center_size(rot_q, vec2(14.0, 14.0)));
                }
                handles.push(MaskHandle { mask, comp: ci, handle: 5, at: rot_n, on_pane: rot_q });
            }
        }
        MaskShape::Linear { start, end } => {
            let (a, b) = (map.screen(*start), map.screen(*end));
            let (a1, a2): (u8, u8) = if sel { (230, 110) } else { (170, 80) };
            for (at, alpha) in [(*start, a1), (*end, a2)] {
                for run in linear_guide(map, *start, *end, at) {
                    p.add(egui::Shape::line(run, Stroke::new(1.0, t.mark(alpha))));
                }
            }
            if sel {
                for (i, (n, q)) in [(*start, a), (*end, b)].into_iter().enumerate() {
                    let q = p.clip_rect().contains(q).then_some(q);
                    if let Some(q) = q {
                        p.circle_stroke(q, 5.0, Stroke::new(1.5, t.photo_mark));
                        register(ui, format!("maskHandle:{}:{ci}:{i}", mask), Rect::from_center_size(q, vec2(14.0, 14.0)));
                    }
                    handles.push(MaskHandle { mask, comp: ci, handle: i as u8 + 1, at: n, on_pane: q });
                }
            }
        }
        _ => {}
    }
}

/// The point of a radial's ellipse at parameter `a` (radians), in normalized coordinates: the
/// radii are in long-edge units and the ellipse is turned by `angle` degrees.
fn ellipse_point(map: &CanvasMap, center: Point, rx: f64, ry: f64, angle: f64, a: f64) -> Point {
    let (s, co) = angle.to_radians().sin_cos();
    let (x, y) = (rx * a.cos(), ry * a.sin());
    let l = frame_long_norm(map);
    Point::new(center.x + (x * co - y * s) * l.0, center.y + (x * s + y * co) * l.1)
}

/// A radial gradient's ellipse as screen points. Under a lens or perspective warp the inverse can
/// fail (or fold) for samples far off the photo, so the loop is cut there, and at chords across a
/// fold, instead of joined by a stray line. An unbroken loop closes (last sample = first).
pub(super) fn radial_outline(map: &CanvasMap, center: Point, rx: f64, ry: f64, angle: f64) -> Vec<Vec<Pos2>> {
    loop_runs(96, |a| map.try_screen(ellipse_point(map, center, rx, ry, angle, a)))
}

/// A closed curve `at` (parameter 0..τ, `None` where it can't be placed) sampled in `steps` steps,
/// as the screen runs to draw. Each step is checked on its own ([`unbroken_step`]), so a step that
/// jumps across a fold is cut even in a run of two or three samples, where [`split_jumps`] has no
/// usual step to compare it with.
pub(super) fn loop_runs(steps: usize, at: impl Fn(f64) -> Option<Pos2>) -> Vec<Vec<Pos2>> {
    let param = |i: usize| i as f64 / steps.max(1) as f64 * std::f64::consts::TAU;
    let mut samples: Vec<Option<Pos2>> = Vec::with_capacity(steps + 2);
    let mut prev: Option<(f64, Pos2)> = None;
    for i in 0..=steps {
        let a = param(i);
        let q = at(a);
        if let (Some(from), Some(to)) = (prev, q)
            && !unbroken_step(&at, from, (a, to))
        {
            samples.push(None);
        }
        samples.push(q);
        prev = q.map(|q| (a, q));
    }
    split_jumps(runs(samples))
}

/// Whether the curve `at` runs unbroken on screen from `from` to `to` (parameter, screen point).
/// Halving the step and following its longer half again and again, an unbroken curve's piece
/// shrinks with the parameter, while a jump (the warp's inverse landing on another branch) stays
/// about as long as the whole step. A point in between that can't be placed breaks it too.
fn unbroken_step(at: impl Fn(f64) -> Option<Pos2>, from: (f64, Pos2), to: (f64, Pos2)) -> bool {
    let len = from.1.distance(to.1);
    // (a step this short can't show as a stray line)
    if !len.is_finite() || len <= 2.0 {
        return len.is_finite();
    }
    let (mut lo, mut hi) = (from, to);
    for _ in 0..10 {
        let m = (lo.0 + hi.0) / 2.0;
        let Some(q) = at(m) else { return false };
        if lo.1.distance(q) >= q.distance(hi.1) {
            hi = (m, q);
        } else {
            lo = (m, q);
        }
    }
    // an unbroken step's piece is now well under a tenth of it (a 1024th when evenly spaced)
    lo.1.distance(hi.1) < len / 4.0
}

/// A linear gradient's guide through `at` (its start or end): the line at right angles to it, as
/// screen points. In a mask's coordinates on the photo, a lens or perspective warp bends and
/// turns it on screen, so it is drawn through the warp in steps; else it is a straight line.
pub(super) fn linear_guide(map: &CanvasMap, start: Point, end: Point, at: Point) -> Vec<Vec<Pos2>> {
    let (a, b) = (map.screen(start), map.screen(end));
    if !map.warped() {
        let dir = (b - a).normalized();
        let perp = vec2(-dir.y, dir.x) * 3000.0;
        let q = map.screen(at);
        return vec![vec![q - perp, q + perp]];
    }
    // in long-edge units the perpendicular is a right angle; it spans the whole photo
    let l = frame_long_norm(map);
    let d = ((end.x - start.x) / l.0, (end.y - start.y) / l.1);
    let n = d.0.hypot(d.1);
    if !(n.is_finite() && n > 1e-12) {
        return Vec::new();
    }
    let perp = (-d.1 / n * l.0, d.0 / n * l.1);
    // from where the line enters the photo to where it leaves it (with a margin), measured from
    // `at`, so a guide whose end lies off the photo still reaches it
    let pp = perp.0 * perp.0 + perp.1 * perp.1;
    let ts = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)].map(|(x, y)| ((x - at.x) * perp.0 + (y - at.y) * perp.1) / pp);
    let (lo, hi) = ts.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), t| (lo.min(*t), hi.max(*t)));
    let pad = 0.1 * (hi - lo);
    let (lo, hi) = (lo - pad, hi + pad);
    if !(lo.is_finite() && hi.is_finite() && hi > lo) {
        return Vec::new();
    }
    // 48 steps across about a photo's width, at most 256
    let steps = ((hi - lo) * 16.0).ceil().clamp(48.0, 256.0) as usize;
    split_jumps(runs((0..=steps).map(|i| {
        let t = lo + (hi - lo) * i as f64 / steps as f64;
        map.try_screen(Point::new(at.x + perp.0 * t, at.y + perp.1 * t))
    })))
}

/// `runs` cut again where a step is far longer than the run's usual one: a strong warp can fold
/// the line, and a chord across the fold isn't part of it.
pub(super) fn split_jumps(runs: Vec<Vec<Pos2>>) -> Vec<Vec<Pos2>> {
    let mut out = Vec::new();
    for run in runs {
        let mut steps: Vec<f32> = run.windows(2).filter_map(|w| Some(w.first()?.distance(*w.get(1)?))).collect();
        steps.sort_by(f32::total_cmp);
        let usual = steps.get(steps.len() / 2).copied().unwrap_or(0.0);
        let limit = (8.0 * usual).max(2.0);
        let mut cur: Vec<Pos2> = Vec::new();
        for q in run {
            if cur.last().is_some_and(|p: &Pos2| p.distance(q) > limit) {
                if cur.len() >= 2 {
                    out.push(std::mem::take(&mut cur));
                }
                cur.clear();
            }
            cur.push(q);
        }
        if cur.len() >= 2 {
            out.push(cur);
        }
    }
    out
}

/// The unbroken runs (two points or more) of a sampled line whose missing samples (`None`) cut it.
pub(super) fn runs(samples: impl IntoIterator<Item = Option<Pos2>>) -> Vec<Vec<Pos2>> {
    let mut out: Vec<Vec<Pos2>> = Vec::new();
    let mut cur: Vec<Pos2> = Vec::new();
    for s in samples {
        match s {
            Some(q) => cur.push(q),
            None => {
                if cur.len() >= 2 {
                    out.push(std::mem::take(&mut cur));
                }
                cur.clear();
            }
        }
    }
    if cur.len() >= 2 {
        out.push(cur);
    }
    out
}

/// Object selections (SAM 3) of the selected mask: each click, green to include, red to exclude
/// (clicks still on their way to the model included).
fn object_marks(app: &LightcraftApp, p: &egui::Painter, map: &CanvasMap, d: &DevelopSettings, active: Option<u32>) {
    let pending = app.session.segmenter.pending_clicks().cloned();
    let t = Tokens::get(p.ctx());
    for m in d.masks.iter().filter(|m| Some(m.id) == active) {
        let map = &map.for_mask(m.on_photo);
        for (k, c) in m.components.iter().enumerate() {
            if let MaskShape::Object { hint, exclude, .. } = &c.shape {
                let (hint, exclude) = match pending.as_ref().filter(|q| (q.mask, q.comp) == (m.id, k)) {
                    Some(q) => (&q.hint, &q.exclude),
                    None => (hint, exclude),
                };
                for (pts, col) in [(hint, t.photo_include), (exclude, t.photo_exclude)] {
                    for q in pts {
                        let q = map.screen(*q);
                        p.circle_filled(q, 5.0, col);
                        p.circle_stroke(q, 5.0, Stroke::new(1.5, t.photo_mark));
                    }
                }
            }
        }
    }
}

/// The mask whose pin is under `q` (within the 10 px [`grip_gestures`] grabs at), not counting
/// the `active` mask's own pins.
fn other_pin_at(grips: &[(u32, usize, u8, Pos2)], active: Option<u32>, q: Pos2) -> Option<u32> {
    grips
        .iter()
        .filter(|g| Some(g.0) != active && g.2 == 0 && g.3.distance(q) < 10.0)
        .min_by(|a, b| a.3.distance(q).total_cmp(&b.3.distance(q)))
        .map(|g| g.0)
}

/// Whether `q` is on one of the `active` mask's own pins (within the same 10 px).
fn own_pin_at(grips: &[(u32, usize, u8, Pos2)], active: Option<u32>, q: Pos2) -> bool {
    active.is_some_and(|a| grips.iter().any(|g| g.0 == a && g.2 == 0 && g.3.distance(q) < 10.0))
}

/// Object tool: a click includes what's under it, ⌥-click leaves it out. A click on another
/// mask's pin selects that mask instead of adding a click to the selected one (issue #3049);
/// the tool then stays on only if the newly selected mask has an Object selection to refine. A
/// click on the selected mask's own pin does nothing: its first click is already there, and a
/// near-copy of it would use up one of the mask's limited Object clicks.
fn object_tool(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    resp: &egui::Response,
    map: &CanvasMap,
    d: &DevelopSettings,
    grips: &[(u32, usize, u8, Pos2)],
    clip: Rect,
) {
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }
    let press = click_press_origin(ui, resp.id);
    if resp.clicked()
        && let Some(q) = resp.interact_pointer_pos()
        && press_in_clip(clip, press)
    {
        if let Some(mid) = other_pin_at(grips, app.session.active_mask, q) {
            let _ = app.run("mask.select", json!({"id": mid}));
            let has_object =
                d.masks.iter().find(|m| m.id == mid).is_some_and(|m| m.components.iter().any(|c| matches!(c.shape, MaskShape::Object { .. })));
            if !has_object {
                app.ui.tool.clear();
            }
            return;
        }
        if own_pin_at(grips, app.session.active_mask, q) {
            return;
        }
        // (a click goes into the selected mask, or a new one: in its coordinates)
        let n = map.for_mask_id(d, app.session.active_mask).norm(q);
        let exclude = ui.input(|i| i.modifiers.alt);
        match app.run_typed("mask.objectPoint", json!({"x": n.x, "y": n.y, "exclude": exclude})) {
            Ok(_) => {
                if let Some(mid) = app.session.active_mask {
                    app.ui.detail_due = Some((app.tick_now() + 1.0, mid));
                }
            }
            Err(e) => app.ai_error(ui.ctx(), e, Some(("object", "new"))),
        }
    }
}

/// Brush tool: the cursor, the stroke being painted and its commit.
fn brush_tool(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    resp: &egui::Response,
    map: &CanvasMap,
    p: &egui::Painter,
    clip: Rect,
    d: &DevelopSettings,
) {
    // a live stroke cut short (no release seen): what went to the photo stays, in one step
    if matches!(app.gesture, Some(Gesture::Brush { live: Some(_), .. }))
        && !resp.drag_stopped()
        && !resp.clicked()
        && !ui.input(|i| i.pointer.any_down())
    {
        app.gesture = None;
        let _ = app.run("develop.endInteraction", json!({}));
    }
    let active = app.session.active_mask;
    // (`ui.set` takes any number: a stroke at density 0 would paint nothing)
    let density = app.ui.brush_density.clamp(1.0, 100.0);
    // the stroke goes into the selected mask (or a new one): in its coordinates
    let map = &map.for_mask_id(d, active);
    // sized as the render sizes the stroke: on the uncropped photo's long edge
    let r = app.ui.brush_size * map.per_long();
    if let Some(h) = resp.hover_pos() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::None);
        // (the whole canvas, not the After pane: the cursor must stay visible over the Before pane)
        let mut canvas = ui.painter_at(resp.rect);
        if adjusting(app) {
            canvas.set_invisible();
        }
        let p = &canvas;
        let t = Tokens::get(ui.ctx());
        p.circle_stroke(h, r, Stroke::new(1.0, t.photo_mark));
        p.circle_stroke(h, r * (1.0 - app.ui.brush_feather / 100.0).max(0.05), Stroke::new(1.0, t.mark(120)));
    }
    if let Some(q) = resp.interact_pointer_pos()
        && (resp.drag_started() || resp.dragged() || resp.clicked())
    {
        let n = map.norm(q);
        let force = if app.ui.brush_pressure { ui.input(pen_force) } else { None };
        match &mut app.gesture {
            // a held, unmoving pointer records nothing: coverage builds by passes, not time (#518)
            Some(Gesture::Brush { points, .. }) if points.last() == Some(&n) => {}
            Some(Gesture::Brush { points, pressure, .. }) => {
                record_pressure(pressure, points.len(), force);
                points.push(n);
            }
            // a stroke starts with a press, not part-way through a drag: one ended for picking another mask
            // or photo ([`LightcraftApp::cancel_brush_gesture`]) paints nothing more until the button is let go
            _ if !(resp.drag_started() || resp.clicked()) => {}
            _ => {
                let mut pressure = Vec::new();
                record_pressure(&mut pressure, 0, force);
                app.gesture = Some(Gesture::Brush { points: vec![n], pressure, live: None });
            }
        }
    }
    // the overlay rule: a mask with settings shows its effect while painted (the stroke goes to the photo live),
    // never tinted; the stroke is tinted only when the overlay will show it (O, or a mask without settings yet).
    // With the all-masks overlay it follows the mask's visibility, and a colour overlay at opacity 0 tints nothing,
    // so dodging and burning is judged on the photo (issue #2549). The tinted stroke has the committed stroke's dab
    // spacing, feather and flow (issue #517); the render shows it once it's committed.
    use lightcraft_pipeline::MaskView;
    let colored = matches!(MaskView::parse(&app.ui.mask_overlay_mode).unwrap_or_default(), MaskView::Color | MaskView::ColorOnBw);
    // the all-masks overlay ([`view_overlay`]) shows only visible masks, and gives way to the
    // selected mask's when none has anything in it (a stroke goes into the selected mask, or a new one)
    let mask = active.and_then(|id| d.masks.iter().find(|m| m.id == id));
    let visible = mask.is_none_or(|m| m.visible);
    let all = app.ui.mask_overlay_all && (visible || d.masks.iter().any(|m| m.visible && !m.components.is_empty()));
    let red = if all { visible } else { mask.is_none_or(|m| overlay_shown(app, m)) } && !(colored && app.ui.mask_overlay_opacity <= 0.0);
    if !red {
        live_stroke(app, ui);
    }
    if let Some(Gesture::Brush { points, pressure, live: None }) = &app.gesture
        && red
    {
        let screen: Vec<Pos2> = points.iter().map(|q| map.screen(*q)).collect();
        // opacity 0 only gets here in the image views, which ignore it: a fixed tint there
        let opacity = if app.ui.mask_overlay_opacity > 0.0 { app.ui.mask_overlay_opacity / 100.0 } else { 110.0 / 255.0 };
        let params = crate::brush_live::LiveParams {
            clip,
            scale: ui.ctx().pixels_per_point(),
            r,
            hard: r * (1.0 - (app.ui.brush_feather / 100.0).clamp(0.0, 1.0)),
            flow: (app.ui.brush_flow / 100.0).clamp(0.0, 1.0),
            density: density / 100.0,
            per_radius: lightcraft_pipeline::masks::flow_per_radius(d),
            // (an Auto Mask stroke keeps V15's accumulation, as the committed one does)
            by_stroke: lightcraft_pipeline::masks::stroke_feather(d) && !app.ui.brush_auto_mask,
            color: app.ui.mask_overlay_color,
            opacity: opacity.clamp(0.0, 1.0),
        };
        crate::brush_live::paint(&mut app.brush_live, ui.ctx(), p, params, &screen, pressure);
    } else {
        app.brush_live = None;
    }
    if (resp.drag_stopped() || resp.clicked())
        && let Some(Gesture::Brush { points, pressure, live }) = app.gesture.take()
    {
        app.brush_live = None;
        let pts: Vec<[f64; 2]> = points.iter().map(|q| [q.x, q.y]).collect();
        // holding ⌥ (Alt) paints with the other mode: Erase while adding, Add while erasing
        let (alt, shift) = resp.ctx.input(|i| (i.modifiers.alt, i.modifiers.shift));
        let erase = app.ui.brush_erase != alt;
        // a ⇧-click draws a straight line from where the last stroke ended, as in Lightroom
        let connect = shift && resp.clicked() && pts.len() == 1;
        let _ = app.run(
            "mask.brushStroke",
            json!({"points": pts, "size": app.ui.brush_size, "feather": app.ui.brush_feather, "flow": app.ui.brush_flow, "density": density,
                   "erase": erase, "autoMask": app.ui.brush_auto_mask, "pressure": pressure, "connect": connect && live.is_none(),
                   "continue": live.is_some()}),
        );
        if live.is_some() {
            let _ = app.run("develop.endInteraction", json!({}));
        }
    }
}

/// A stroke on a mask with settings goes to the photo every moment while painting, so its effect
/// shows live (one undo step for the whole stroke).
fn live_stroke(app: &mut LightcraftApp, ui: &egui::Ui) {
    let now = ui.input(|i| i.time);
    let Some(Gesture::Brush { points, pressure, live }) = &app.gesture else { return };
    if !live_due(*live, points.len(), now) {
        return;
    }
    let (pts, pressure, first) = (points.iter().map(|q| [q.x, q.y]).collect::<Vec<_>>(), pressure.clone(), live.is_none());
    if first {
        let _ = app.run("develop.beginInteraction", json!({"label": "Brush"}));
    }
    let erase = app.ui.brush_erase != ui.input(|i| i.modifiers.alt);
    let density = app.ui.brush_density.clamp(1.0, 100.0);
    let sent = app.run(
        "mask.brushStroke",
        json!({"points": pts, "size": app.ui.brush_size, "feather": app.ui.brush_feather, "flow": app.ui.brush_flow, "density": density,
               "erase": erase, "autoMask": app.ui.brush_auto_mask, "pressure": pressure, "continue": !first}),
    );
    // only a stroke that reached the photo is live: else the release would replace the mask's
    // previous stroke instead of adding this one
    if sent.is_ok() {
        if let Some(Gesture::Brush { live, .. }) = &mut app.gesture {
            *live = Some((now, pts.len()));
        }
    } else if first {
        let _ = app.run("develop.endInteraction", json!({}));
    }
    ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(LIVE_STROKE_EVERY));
}

/// How often (seconds) a stroke whose effect shows while painting goes to the photo.
const LIVE_STROKE_EVERY: f64 = 0.12;

/// Whether the stroke of `len` points should go to the photo now: the first time once it has two
/// points, then every [`LIVE_STROKE_EVERY`] when it grew.
fn live_due(live: Option<(f64, usize)>, len: usize, now: f64) -> bool {
    match live {
        None => len >= 2,
        Some((at, sent)) => len > sent && (now - at >= LIVE_STROKE_EVERY || now < at || now.is_nan()),
    }
}

/// Whether a press at `at` lands on the pane the photo shows in. Side by side the canvas response also covers the
/// Before pane, where nothing is drawn, so a press there must not select or grab anything.
fn press_in_clip(clip: Rect, at: Option<Pos2>) -> bool {
    at.is_some_and(|q| clip.contains(q))
}

/// Where the primary press that ended in a click began. egui clears `press_origin` on release, so it is stored on
/// the press frame; call this every frame. `None` when no press was seen: a click then does not count.
fn click_press_origin(ui: &egui::Ui, id: egui::Id) -> Option<Pos2> {
    let key = id.with("press-origin");
    if ui.input(|i| i.pointer.primary_pressed()) {
        // (a tap can press and release in one frame, when `press_origin` is already cleared: read the event)
        let at = ui
            .input(|i| {
                i.events.iter().rev().find_map(|e| match e {
                    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. } => Some(*pos),
                    _ => None,
                })
            })
            .or_else(|| ui.input(|i| i.pointer.press_origin()));
        ui.data_mut(|d| match at {
            Some(p) => {
                d.insert_temp(key, p);
            }
            None => d.remove::<Pos2>(key),
        });
    }
    ui.data(|d| d.get_temp::<Pos2>(key))
}

/// Grabbing mask grips and component bodies: select, drag, release. A press outside `clip` is ignored.
fn grip_gestures(
    app: &mut LightcraftApp,
    ui: &egui::Ui,
    resp: &egui::Response,
    map: &CanvasMap,
    d: &DevelopSettings,
    grips: &[(u32, usize, u8, Pos2)],
    clip: Rect,
) {
    let active = app.session.active_mask;
    // the grip under the pointer: the selected mask's first, then the nearest
    let hit = |q: Pos2| {
        grips
            .iter()
            .filter(|g| g.3.distance(q) < 10.0)
            .min_by(|a, b| {
                (Some(a.0) != active, a.3.distance(q)).partial_cmp(&(Some(b.0) != active, b.3.distance(q))).unwrap_or(std::cmp::Ordering::Equal)
            })
            .copied()
    };
    let press = click_press_origin(ui, resp.id);
    if resp.clicked()
        && let Some(q) = resp.interact_pointer_pos()
        && press_in_clip(clip, press)
        && let Some((mid, ..)) = hit(q)
        && Some(mid) != active
    {
        let _ = app.run("mask.select", json!({"id": mid}));
    }
    if resp.drag_started()
        && let Some(q) = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos())
        && press_in_clip(clip, Some(q))
    {
        let grip = hit(q).map(|(m, c, h, _)| (m, c, h)).or_else(|| {
            let m = d.masks.iter().find(|m| Some(m.id) == active)?;
            // Handles take precedence; otherwise grab the selected radial component under
            // the press, including components after the first in compound masks.
            let map = &map.for_mask(m.on_photo);
            let at = map.norm(q);
            if let Some(ci) = m.components.iter().position(|c| radial_body_contains(&c.shape, at, map)) {
                return Some((m.id, ci, 0));
            }
            // anywhere on the photo drags the selected linear gradient
            matches!(m.components.first()?.shape, MaskShape::Linear { .. }).then_some((m.id, 0, 0))
        });
        if let Some((mask, comp, handle)) = grip
            && d.masks.iter().find(|m| m.id == mask).and_then(|m| m.components.get(comp)).is_some()
        {
            if Some(mask) != active {
                let _ = app.run("mask.select", json!({"id": mask}));
            }
            let _ = app.run("develop.beginInteraction", json!({"label": crate::region::SHARP_DRAG}));
            // (read after it begins: an old mask is on the photo from then on, in its coordinates)
            if let Some(original_shape) = current_shape(app, mask, comp)
                .or_else(|| d.masks.iter().find(|m| m.id == mask).and_then(|m| m.components.get(comp)).map(|c| c.shape.clone()))
            {
                app.gesture = Some(Gesture::MaskHandle { mask, comp, handle, original_shape });
            }
        }
    }
    // (the frame of the release moves it too: the pointer can move on before it lets go, in that same frame)
    let stopped = resp.drag_stopped() && matches!(app.gesture, Some(Gesture::MaskHandle { .. }));
    if (resp.dragged() || stopped)
        && let (Some(Gesture::MaskHandle { mask, comp, handle, original_shape }), Some(q)) = (app.gesture.clone(), resp.interact_pointer_pos())
    {
        // (the live flag: the drag's first frame began the interaction, which put an old mask on the photo)
        let map = &current_on_photo(app, mask).map_or_else(|| map.for_mask_id(d, Some(mask)), |on| map.for_mask(on));
        let n = map.norm(q);
        // (egui forgets the press in the frame of its release: the one kept from the press frame)
        let press_origin = ui.input(|i| i.pointer.press_origin()).or(press).unwrap_or(q);
        let n0 = map.norm(press_origin);
        let dn = Point::new(n.x - n0.x, n.y - n0.y);
        let (alt, shift) = ui.input(|i| (i.modifiers.alt, i.modifiers.shift));
        let new_shape = moved_shape(&original_shape, handle, dn, n, map, alt, shift);
        let _ = app.run("mask.update", json!({"id": mask, "component": comp, "shape": new_shape}));
    }
    if stopped {
        app.gesture = None;
        let _ = app.run("develop.endInteraction", json!({}));
    }
}

/// Where a primary release among this frame's events let go.
fn released_at(ui: &egui::Ui) -> Option<egui::Pos2> {
    release_event(ui).map(|(pos, _)| pos)
}

/// Where a primary release among this frame's events let go, and the modifiers held at that moment
/// (the frame's own modifiers are those at its end, after a key lifted in the same frame).
fn release_event(ui: &egui::Ui) -> Option<(egui::Pos2, egui::Modifiers)> {
    ui.input(|i| {
        i.events.iter().find_map(|e| match e {
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers } => Some((*pos, *modifiers)),
            _ => None,
        })
    })
}

/// Memory key: a gradient tool was picked while a press was down, so that press draws nothing.
pub(crate) fn gradient_wait_release() -> egui::Id {
    egui::Id::unique("lc-gradient-wait-release")
}

/// Memory key: where the press the photo took began while a gradient tool is picked, kept for the frame of its
/// release, where egui no longer has it. Picking the tool forgets an older one.
pub(crate) fn gradient_press() -> egui::Id {
    egui::Id::unique("lc-gradient-press")
}

/// The press [`gradient_press`] keeps: a primary press on the photo itself is kept, and any other press (on a menu
/// or a popup over the photo, or off it) forgets it. Called every frame the tool is picked.
fn photo_press(ui: &egui::Ui, resp: &egui::Response) -> Option<egui::Pos2> {
    let key = gradient_press();
    if ui.input(|i| i.pointer.primary_pressed()) {
        let at = ui.input(|i| i.pointer.press_origin()).filter(|_| resp.is_pointer_button_down_on());
        ui.data_mut(|d| {
            if let Some(p) = at {
                d.insert_temp(key, p);
            } else {
                d.remove::<egui::Pos2>(key);
            }
        });
    }
    ui.data(|d| d.get_temp::<egui::Pos2>(key))
}

/// The Linear or Radial Gradient tool, picked and not drawn yet (#2311): over the photo the pointer
/// is a crosshair, and a drag makes the gradient once the pointer has moved, as [`drawn_linear`] and
/// [`drawn_radial`] place it, with ⇧ and ⌥ / Alt as in Lightroom Classic. The rest of the drag goes
/// on drawing it, all one undo step, and the tool is put down. `op` makes it a component of the
/// selected mask. A drag that begins outside `clip` (side by side, on the Before pane) draws nothing.
/// For the keyboard, a stand-in at the photo's centre: Return places the gradient where `mask.add`
/// puts one by default.
fn draw_gradient(app: &mut LightcraftApp, ui: &mut egui::Ui, resp: &egui::Response, map: &CanvasMap, clip: Rect, kind: &str, op: Option<&str>) {
    let name = if kind == "linear" { "New linear gradient (Return adds it)" } else { "New radial gradient (Return adds it)" };
    let keys = crate::canvas_keys::handle(
        ui,
        "mask:new",
        crate::i18n::tr(name),
        crate::canvas_keys::position_text(0.5, 0.5),
        map.screen(Point::new(0.5, 0.5)),
    );
    let mut params = serde_json::Map::new();
    params.insert("kind".into(), json!(kind));
    if let Some(op) = op {
        params.insert("op".into(), json!(op));
    }
    let command = if op.is_some() { "mask.addComponent" } else { "mask.add" };
    let press = photo_press(ui, resp);
    // (and the one the drag goes on from once it has drawn the gradient, for the frame of its release)
    let _ = click_press_origin(ui, resp.id);
    if keys.activated {
        app.ui.tool.clear();
        if let Err(e) = app.run(command, params.into()) {
            app.toast(ui.ctx(), e);
        }
        return;
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }
    // the tool was picked with a press already down: that press draws nothing, the next one does
    let wait = gradient_wait_release();
    if ui.ctx().data(|d| d.get_temp::<bool>(wait)).unwrap_or(false) {
        if ui.input(|i| i.pointer.any_down()) {
            return;
        }
        ui.ctx().data_mut(|d| d.remove::<bool>(wait));
        return;
    }
    // a click that never moved makes nothing either: say again how to draw one
    if resp.clicked() {
        app.toast(ui.ctx(), crate::i18n::tr("Drag on the photo to draw the gradient · Esc cancels"));
        return;
    }
    // a press held still makes nothing until the pointer moves. A drag that moves only in the frame of its release
    // (a fast flick: the framework never hands a press and its release to one frame) is drawn whole, from the
    // press to the release, and ends there
    let let_go = released_at(ui).and_then(|b| {
        ui.data_mut(|d| d.remove::<egui::Pos2>(gradient_press()));
        Some((press?, b))
    });
    let (a, b, stopped) = match let_go {
        Some((a, b)) => (a, b, true),
        None => {
            let (Some(a), Some(b)) = (ui.input(|i| i.pointer.press_origin()), resp.interact_pointer_pos()) else { return };
            if !resp.dragged() {
                return;
            }
            (a, b, false)
        }
    };
    if !press_in_clip(clip, Some(a)) {
        return;
    }
    if a.distance(b) < 2.0 {
        // let go where it began after a press held too long for a click: a tap all the same, so say it again
        if stopped {
            app.toast(ui.ctx(), crate::i18n::tr("Drag on the photo to draw the gradient · Esc cancels"));
        }
        return;
    }
    app.ui.tool.clear();
    let _ = app.run("develop.beginInteraction", json!({"label": if op.is_some() { "Edit Mask" } else { "Add Mask" }}));
    // in the mask's coordinates: a new mask's are on the photo, before lens and perspective
    // corrections (and a component's mask is on the photo once the interaction began)
    let on_photo = op.is_none() || app.session.active_mask.and_then(|m| current_on_photo(app, m)).unwrap_or(true);
    let map = &map.for_mask(on_photo);
    let (a, b) = (map.norm(a), map.norm(b));
    let (alt, shift) = ui.input(|i| (i.modifiers.alt, i.modifiers.shift));
    let handle = if kind == "linear" {
        let (start, end) = drawn_linear(a, b, map, alt, shift);
        params.insert("start".into(), json!([start.x, start.y]));
        params.insert("end".into(), json!([end.x, end.y]));
        7
    } else {
        let (center, rx, ry) = drawn_radial(a, b, map, alt, shift);
        params.insert("center".into(), json!([center.x, center.y]));
        params.insert("rx".into(), json!(rx));
        params.insert("ry".into(), json!(ry));
        6
    };
    if let Err(e) = app.run(command, params.into()) {
        let _ = app.run("develop.endInteraction", json!({}));
        app.toast(ui.ctx(), e);
        return;
    }
    // the rest of the drag moves what was just made: the selected mask's last component
    let made = app.session.active_mask.and_then(|mid| {
        let d = app.session.develop_of(app.session.active()?)?;
        let m = d.masks.iter().find(|m| m.id == mid)?;
        Some((mid, m.components.len().checked_sub(1)?, m.components.last()?.shape.clone()))
    });
    match made {
        Some((mask, comp, original_shape)) if !stopped => app.gesture = Some(Gesture::MaskHandle { mask, comp, handle, original_shape }),
        _ => {
            let _ = app.run("develop.endInteraction", json!({}));
        }
    }
}

/// The start and end of a linear gradient drawn from `a`, where the drag began, to the pointer `b`,
/// as Lightroom Classic draws one: from `a` (full effect) to `b`. ⇧ keeps it horizontal or vertical,
/// whichever the drag is nearer, and ⌥ / Alt draws it out from `a` both ways.
fn drawn_linear(a: Point, b: Point, map: &CanvasMap, alt: bool, shift: bool) -> (Point, Point) {
    let mut end = b;
    if shift {
        // compared in long-edge units, which are as long across the photo as down it
        let l = frame_long_norm(map);
        if ((b.x - a.x) / l.0).abs() >= ((b.y - a.y) / l.1).abs() {
            end.y = a.y;
        } else {
            end.x = a.x;
        }
    }
    let start = if alt { Point::new(2.0 * a.x - end.x, 2.0 * a.y - end.y) } else { a };
    (start, end)
}

/// The centre and radii (long-edge units, at least 0.01) of an upright ellipse drawn from `a`, where
/// the drag began, to the pointer `b`, as Lightroom Classic draws one: centred on `a` with a corner of
/// its bounding box at `b`. ⌥ / Alt puts `a` and `b` at opposite corners instead, and ⇧ makes it a
/// circle.
fn drawn_radial(a: Point, b: Point, map: &CanvasMap, alt: bool, shift: bool) -> (Point, f64, f64) {
    let l = frame_long_norm(map);
    let (mut dx, mut dy) = ((b.x - a.x) / l.0, (b.y - a.y) / l.1);
    if shift {
        let side = dx.abs().max(dy.abs());
        (dx, dy) = (side.copysign(dx), side.copysign(dy));
    }
    if alt {
        (Point::new(a.x + dx / 2.0 * l.0, a.y + dy / 2.0 * l.1), (dx / 2.0).abs().max(0.01), (dy / 2.0).abs().max(0.01))
    } else {
        (a, dx.abs().max(0.01), dy.abs().max(0.01))
    }
}

/// A mask handle's name for screen readers: `handle` 0 is the component's pin, 1..5 a radial
/// gradient's right / bottom / left / top edge and rotation, 1..2 a linear gradient's start and end.
fn mask_handle_name(mask: &str, shape: &MaskShape, handle: u8) -> String {
    let part = match (shape, handle) {
        (_, 0) => "pin",
        (MaskShape::Radial { .. }, 1) => "right edge",
        (MaskShape::Radial { .. }, 2) => "bottom edge",
        (MaskShape::Radial { .. }, 3) => "left edge",
        (MaskShape::Radial { .. }, 4) => "top edge",
        (MaskShape::Radial { .. }, _) => "rotation",
        (MaskShape::Linear { .. }, 1) => "start",
        (MaskShape::Linear { .. }, _) => "end",
        _ => "handle",
    };
    format!("{mask} {}", crate::i18n::tr(part))
}

/// Keyboard stand-ins for the mask handles and pins: an arrow press moves the focused one by a
/// step (one undo step), as dragging it would; Return on a pin selects its mask.
///
/// A handle off the pane (`clip`) has a stand-in only while it holds the focus, as when the arrows
/// moved it off: it stays the same control, focused, kept at the pane's edge, so the arrows can
/// bring it back. Tab doesn't reach it otherwise, and the stand-in never takes the pointer.
///
/// While a gradient is `armed` for drawing, the stand-ins stay (a focused one keeps the focus and the keys it takes)
/// but move and select nothing.
fn mask_keys(app: &mut LightcraftApp, ui: &mut egui::Ui, map: &CanvasMap, d: &DevelopSettings, handles: &[MaskHandle], clip: Rect, armed: bool) {
    for &MaskHandle { mask: mid, comp: ci, handle, at, on_pane } in handles {
        let Some(m) = d.masks.iter().find(|m| m.id == mid) else { continue };
        let Some(shape) = m.components.get(ci).map(|c| &c.shape) else { continue };
        let map = &map.for_mask(m.on_photo);
        let key = format!("mask:{mid}:{ci}:{handle}");
        let q = match on_pane {
            Some(q) => q,
            None if ui.ctx().memory(|mem| mem.has_focus(crate::canvas_keys::id(&key))) => clip.clamp(map.screen(at)),
            None => continue,
        };
        let mask_name = if m.name.trim().is_empty() { format!("{} {mid}", crate::i18n::tr("Mask")) } else { m.name.clone() };
        let name = mask_handle_name(&mask_name, shape, handle);
        let keys = crate::canvas_keys::handle(ui, &key, &name, crate::canvas_keys::position_text(at.x, at.y), q);
        if armed {
            continue;
        }
        if keys.activated && app.session.active_mask != Some(mid) {
            let _ = app.run("mask.select", json!({"id": mid}));
        }
        let Some((dx, dy)) = keys.delta else { continue };
        if app.session.active_mask != Some(mid) {
            let _ = app.run("mask.select", json!({"id": mid}));
        }
        let _ = app.run("develop.beginInteraction", json!({"label": crate::region::SHARP_DRAG}));
        // (read after it begins: an old mask is on the photo from then on, in its coordinates)
        let (shape, now) = match (current_shape(app, mid, ci), current_on_photo(app, mid)) {
            (Some(s), Some(on)) => (s, map.for_mask(on)),
            _ => (shape.clone(), map.clone()),
        };
        // the handle's place in the coordinates the mask has now
        let at = if now.warped() == map.warped() { at } else { now.norm(map.screen(at)) };
        let to = Point::new(at.x + dx, at.y + dy);
        let new_shape = moved_shape(&shape, handle, Point::new(dx, dy), to, &now, false, false);
        let _ = app.run("mask.update", json!({"id": mid, "component": ci, "shape": new_shape}));
        let _ = app.run("develop.endInteraction", json!({}));
    }
}

/// The shape of component `comp` of mask `mask` of the active photo as the session has it now.
fn current_shape(app: &LightcraftApp, mask: u32, comp: usize) -> Option<MaskShape> {
    let d = app.session.develop_of(app.session.active()?)?;
    d.masks.iter().find(|m| m.id == mask)?.components.get(comp).map(|c| c.shape.clone())
}

/// Whether mask `mask` of the active photo is on the photo now (`Mask::on_photo`).
fn current_on_photo(app: &LightcraftApp, mask: u32) -> Option<bool> {
    let d = app.session.develop_of(app.session.active()?)?;
    d.masks.iter().find(|m| m.id == mask).map(|m| m.on_photo)
}

/// Long-edge units → normalized units for x and y.
pub(super) fn frame_long_norm(map: &CanvasMap) -> (f64, f64) {
    // derive from the mapping: 1 normalized unit in x and y in screen points (of the frame's
    // proportions, which a lens or perspective warp doesn't change)
    let map = map.for_mask(false);
    let o = map.screen(Point::new(0.0, 0.0));
    let x = map.screen(Point::new(1.0, 0.0)).distance(o) as f64;
    let y = map.screen(Point::new(0.0, 1.0)).distance(o) as f64;
    let l = x.max(y);
    (l / x.max(1e-9), l / y.max(1e-9))
}

/// Auto's condition for the Tool Overlay (Shift+H): the pointer is over the photo, or a pin is
/// being dragged.
pub(super) fn pins_live(app: &LightcraftApp, resp: &egui::Response, map: &CanvasMap) -> bool {
    resp.hover_pos().is_some_and(|q| map.rect.contains(q))
        || matches!(app.gesture, Some(Gesture::SpotMove { .. } | Gesture::MaskHandle { .. }))
        // a handle moved with the keyboard stays shown while it has the focus
        || crate::canvas_keys::has_focus(&resp.ctx)
}

pub(super) fn pin(p: &egui::Painter, c: Pos2, sel: bool) {
    let t = Tokens::get(p.ctx());
    p.circle_filled(c, 6.0, if sel { t.photo_accent_fill } else { t.photo_text_dim });
    p.circle_stroke(c, 6.0, Stroke::new(1.5, t.photo_mark));
}

/// The pen pressure (0..1) reported this frame: the force of the latest touch or pen event that carries one (winit
/// reports a pen's pressure as a touch force, on the platforms that give it), `None` for a mouse.
pub(crate) fn pen_force(i: &egui::InputState) -> Option<f32> {
    i.events.iter().rev().find_map(|e| match e {
        egui::Event::Touch { force: Some(f), .. } if f.is_finite() => Some(f.clamp(0.0, 1.0)),
        _ => None,
    })
}

/// Record the pressure of the stroke's point `index`: `force` when the pen reported one this frame, else the last
/// known one. Points before the first reported force take it too; a stroke without any keeps no pressure list.
pub(crate) fn record_pressure(pressure: &mut Vec<f32>, index: usize, force: Option<f32>) {
    match (force, pressure.last().copied()) {
        (Some(f), _) if pressure.is_empty() => pressure.extend(std::iter::repeat_n(f, index + 1)),
        (Some(f), _) => pressure.push(f),
        (None, Some(last)) => pressure.push(last),
        (None, None) => {}
    }
}

#[cfg(test)]
mod press_clip_tests {
    use super::*;

    #[test]
    fn a_press_outside_the_pane_is_not_a_mask_gesture() {
        let after = Rect::from_min_size(pos2(200.0, 0.0), vec2(200.0, 400.0));
        assert!(press_in_clip(after, Some(pos2(300.0, 100.0))));
        assert!(!press_in_clip(after, Some(pos2(100.0, 100.0))), "the Before pane");
        assert!(!press_in_clip(after, None));
    }

    #[test]
    fn a_click_keeps_the_press_position_not_the_release_position() {
        let ctx = egui::Context::default();
        let after = Rect::from_min_size(pos2(200.0, 0.0), vec2(200.0, 400.0));
        let id = egui::Id::unique("canvas");
        let frame = |events: Vec<egui::Event>| {
            let mut seen = None;
            ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| seen = click_press_origin(ui, id)).drop_without_applying_deltas();
            seen
        };
        let button =
            |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        assert_eq!(frame(vec![]), None, "no press seen: the click does not count");
        let before = pos2(100.0, 100.0);
        frame(vec![egui::Event::PointerMoved(before), button(before, true)]);
        let release = pos2(210.0, 100.0);
        let seen = frame(vec![egui::Event::PointerMoved(release), button(release, false)]);
        assert!(!press_in_clip(after, seen), "pressed in Before, released in After");
        // press and release in one frame (a tap)
        let tap = frame(vec![egui::Event::PointerMoved(before), button(before, true), button(release, false)]);
        assert!(!press_in_clip(after, tap), "one-frame press in Before, release in After");
        let inside = pos2(300.0, 100.0);
        let tap = frame(vec![egui::Event::PointerMoved(inside), button(inside, true), button(inside, false)]);
        assert!(press_in_clip(after, tap), "one-frame tap inside After counts");
    }
}

#[cfg(test)]
mod pen_tests {
    use super::*;

    #[test]
    fn pen_pressure_is_recorded_per_point_and_absent_for_a_mouse() {
        let mut p = Vec::new();
        record_pressure(&mut p, 0, None);
        record_pressure(&mut p, 1, None);
        assert!(p.is_empty(), "a mouse: no pressure list");
        // the first force covers the points before it, a frame without one repeats the last
        record_pressure(&mut p, 2, Some(0.4));
        record_pressure(&mut p, 3, None);
        record_pressure(&mut p, 4, Some(0.9));
        assert_eq!(p, vec![0.4, 0.4, 0.4, 0.4, 0.9]);

        let mut i = egui::InputState::default();
        assert_eq!(pen_force(&i), None);
        let touch = |force| egui::Event::Touch {
            device_id: egui::TouchDeviceId(1),
            id: egui::TouchId(1),
            phase: egui::TouchPhase::Move,
            pos: egui::pos2(1.0, 1.0),
            force,
        };
        i.events = vec![touch(Some(0.3)), touch(Some(f32::NAN)), touch(None)];
        assert_eq!(pen_force(&i), Some(0.3), "the latest usable force");
        i.events = vec![touch(Some(4.0))];
        assert_eq!(pen_force(&i), Some(1.0));
    }
}

#[cfg(test)]
mod region_drag_tests {
    use super::*;

    /// A 400 × 400 px loupe showing a 100 × 100 photo with these face boxes (so 0.01 is 4 px): its context, and a
    /// frame runner.
    fn loupe(faces: Vec<lightcraft_geom::Rect>) -> (egui::Context, impl FnMut(&[egui::Event]) -> Option<RegionEdit>) {
        let face = |rect| lightcraft_meta::Region { rect, kind: lightcraft_meta::RegionKind::Face, name: Some("Jane".into()), description: None };
        loupe_of(faces.into_iter().map(face).collect())
    }

    /// [`loupe`] with any regions.
    fn loupe_of(regions: Vec<lightcraft_meta::Region>) -> (egui::Context, impl FnMut(&[egui::Event]) -> Option<RegionEdit>) {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx);
        crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default()).install_framework(&ctx);
        let canvas = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0));
        let frame = lightcraft_pipeline::geometry::Frame::new(100, 100, &DevelopSettings::default(), true);
        let map = CanvasMap::new(&frame, canvas);
        let mut photo = lightcraft_catalog::Photo::new(
            lightcraft_catalog::PhotoId(1),
            lightcraft_catalog::Source::Demo { scene: 0 },
            "a.jpg",
            "JPEG",
            100,
            100,
            "2026-10-01T00:00:00",
        );
        photo.meta.regions = regions;
        let mut editing = None;
        let runner = ctx.clone();
        let frame = move |events: &[egui::Event]| {
            let mut edit = None;
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(canvas), events: events.to_vec(), ..Default::default() }, |ui| {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                    let p = ui.painter_at(canvas);
                    let regions = RegionContext {
                        photo: &photo,
                        orient: lightcraft_geom::Orientation::Normal,
                        hints: None,
                        people: &[],
                        setup: crate::panels::faces::Setup::Running,
                        movable: true,
                    };
                    edit = region_overlay(ui, &p, &map, &regions, &mut editing);
                });
            });
            output.textures_delta.clear();
            edit
        };
        (runner, frame)
    }

    fn click(at: Pos2) -> [egui::Event; 2] {
        let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        [press(true), press(false)]
    }

    /// An iPhone writes where it focused as a region of its own, a little smaller than the face it focused on: that one
    /// has no box, so a drag over both moves the face.
    #[test]
    fn a_focus_region_leaves_the_face_under_it_its_controls() {
        use lightcraft_meta::{Region, RegionKind};
        let region = |kind, inset: f64| Region {
            rect: lightcraft_geom::Rect { x0: 0.2 + inset, y0: 0.2 + inset, x1: 0.6 - inset, y1: 0.6 - inset },
            kind,
            name: None,
            description: None,
        };
        let (_, mut frame) = loupe_of(vec![region(RegionKind::Face, 0.0), region(RegionKind::Focus, 0.02)]);
        let at = pos2(160.0, 160.0);
        frame(&[egui::Event::PointerMoved(at)]);
        let [down, up] = click(at);
        let mut edits = vec![frame(&[down])];
        for step in [10.0, 20.0, 30.0] {
            edits.push(frame(&[egui::Event::PointerMoved(at + vec2(step, step))]));
        }
        let egui::Event::PointerButton { button, pressed, modifiers, .. } = up else { return };
        edits.push(frame(&[egui::Event::PointerButton { pos: at + vec2(30.0, 30.0), button, pressed, modifiers }]));
        edits.push(frame(&[]));
        let moved: Vec<usize> = edits.iter().filter_map(|e| if let Some(RegionEdit::Resize(i, _)) = e { Some(*i) } else { None }).collect();
        assert_eq!(moved, [0], "the face moved, not the focus region");
    }

    /// A box's × stays clickable when a smaller box lies over it: reaching the × doesn't hand the controls to the
    /// smaller box.
    #[test]
    fn a_face_box_keeps_its_remove_button_under_a_smaller_box() {
        // a big box at 80..240 px (its × at about (223, 97)) and a small one over that corner at 208..240 x 80..104
        let big = lightcraft_geom::Rect { x0: 0.2, y0: 0.2, x1: 0.6, y1: 0.6 };
        let small = lightcraft_geom::Rect { x0: 0.52, y0: 0.2, x1: 0.6, y1: 0.26 };
        let (_, mut frame) = loupe(vec![big, small]);
        frame(&[egui::Event::PointerMoved(pos2(150.0, 180.0))]);
        frame(&[]);
        frame(&[egui::Event::PointerMoved(pos2(223.0, 97.0))]);
        frame(&[]);
        let [down, up] = click(pos2(223.0, 97.0));
        let edits = [frame(&[down]), frame(&[up]), frame(&[])];
        assert!(edits.iter().any(|e| matches!(e, Some(RegionEdit::Remove(0)))), "the big box's × removes it");
    }

    /// A box's × is in view wherever the box is: beside a small box with room on either side, inside the box when
    /// there is none, and for a large box whose corner is out of view (zoomed in), at the edge of the view. Inside a
    /// box it is clear of the handles.
    #[test]
    fn a_face_box_remove_button_stays_in_view() {
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 400.0));
        for b in [
            Rect::from_min_max(pos2(100.0, 100.0), pos2(120.0, 120.0)),
            Rect::from_min_max(pos2(370.0, 100.0), pos2(398.0, 120.0)),
            Rect::from_min_max(pos2(0.0, 100.0), pos2(390.0, 120.0)),
            Rect::from_min_max(pos2(100.0, 100.0), pos2(166.0, 166.0)),
            Rect::from_min_max(pos2(200.0, -100.0), pos2(700.0, 300.0)),
            Rect::from_min_max(pos2(-300.0, -300.0), pos2(700.0, 700.0)),
            // its top edge near the view's bottom and its middle near the view's right: kept in view, the corner's ×
            // would land on the top-middle handle
            Rect::from_min_max(pos2(-100.0, 390.0), pos2(890.0, 1000.0)),
            Rect::from_min_max(pos2(-100.0, -600.0), pos2(890.0, 8.0)),
        ] {
            let x = remove_button(b, clip);
            assert!(clip.contains_rect(x), "{b:?}");
            assert!(!handle_rects(b).any(|h| h.intersects(x)), "{b:?}: the × is clear of the handles");
        }
    }

    /// The pointer on a big box keeps the big box's controls, even right beside a small box inside it; on the small
    /// box, the small box has them.
    #[test]
    fn a_pointer_on_a_big_face_box_keeps_its_controls_beside_a_small_one() {
        let ctx = egui::Context::default();
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 400.0));
        let norm = lightcraft_geom::Rect { x0: 0.0, y0: 0.0, x1: 0.1, y1: 0.1 };
        let boxes =
            [(norm, Rect::from_min_max(pos2(80.0, 80.0), pos2(240.0, 240.0))), (norm, Rect::from_min_max(pos2(150.0, 150.0), pos2(166.0, 166.0)))];
        let mut hot = Vec::new();
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
            hot.push(hot_box(ui, 1, &boxes, None, Some(pos2(145.0, 158.0)), clip));
            hot.push(hot_box(ui, 1, &boxes, None, Some(pos2(158.0, 158.0)), clip));
        });
        output.textures_delta.clear();
        assert_eq!(hot, [Some(0), Some(1)]);
    }

    /// A box wholly out of view gets no controls, even with the pointer where its × would be pulled into view; a box
    /// partly in view keeps them there.
    #[test]
    fn a_face_box_out_of_view_has_no_controls() {
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 400.0));
        let norm = lightcraft_geom::Rect { x0: 0.0, y0: 0.0, x1: 0.1, y1: 0.1 };
        for (b, in_view) in [
            (Rect::from_min_max(pos2(450.0, 100.0), pos2(520.0, 170.0)), false),
            (Rect::from_min_max(pos2(100.0, -200.0), pos2(170.0, -130.0)), false),
            (Rect::from_min_max(pos2(380.0, 100.0), pos2(450.0, 170.0)), true),
        ] {
            let x = remove_button(b, clip).center();
            let ctx = egui::Context::default();
            let mut hot = None;
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                hot = hot_box(ui, 1, &[(norm, b)], None, Some(x), clip);
            });
            output.textures_delta.clear();
            assert_eq!(hot.is_some(), in_view, "{b:?}, pointer on its × at {x:?}");
        }
    }

    /// The box that had the controls keeps them while the pointer goes onto its handle inside a smaller box, but not
    /// once another photo, or another box at its index, is shown.
    #[test]
    fn a_face_box_keeps_its_controls_only_while_it_is_the_same_box() {
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 400.0));
        let big = Rect::from_min_max(pos2(80.0, 80.0), pos2(240.0, 240.0));
        // Inside the big box's top-middle handle hit area, just beyond its drawn square.
        let handle = pos2(165.0, 80.0);
        let small = Rect::from_min_max(pos2(145.0, 70.0), pos2(175.0, 90.0));
        let at = |x0: f64| lightcraft_geom::Rect { x0, y0: 0.0, x1: x0 + 0.1, y1: 0.1 };
        let first = [(at(0.2), big), (at(0.4), small)];
        for (photo, moved, keeps) in [(1, false, true), (2, false, false), (1, true, false)] {
            let next = if moved { [(at(0.3), big), (at(0.4), small)] } else { first };
            let ctx = egui::Context::default();
            let mut hot = Vec::new();
            for (photo, boxes, pointer) in [(1, first, pos2(100.0, 200.0)), (photo, next, handle)] {
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                    hot.push(hot_box(ui, photo, &boxes, None, Some(pointer), clip));
                });
                output.textures_delta.clear();
            }
            assert_eq!(hot, [Some(0), Some(if keeps { 0 } else { 1 })], "photo {photo}, moved {moved}");
        }
    }

    /// A small box inside a big one: coming from the big box, the pointer reaches the outer half of the small box's
    /// corner handle, where the square is drawn, and the small box has the controls there.
    #[test]
    fn a_pointer_from_a_big_face_box_reaches_a_small_boxs_handle() {
        let ctx = egui::Context::default();
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 400.0));
        let norm = lightcraft_geom::Rect { x0: 0.0, y0: 0.0, x1: 0.1, y1: 0.1 };
        let (big, small) = (Rect::from_min_max(pos2(80.0, 80.0), pos2(240.0, 240.0)), Rect::from_min_max(pos2(150.0, 150.0), pos2(166.0, 166.0)));
        let boxes = [(norm, big), (norm, small)];
        // on the big box, then just outside the small box's top-left corner, on that corner's square
        let outside_corner = small.min - vec2(HANDLE_SQUARE / 2.0 - 1.0, HANDLE_SQUARE / 2.0 - 1.0);
        assert!(big.contains(outside_corner) && !small.contains(outside_corner));
        let mut hot = Vec::new();
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
            hot.push(hot_box(ui, 1, &boxes, None, Some(pos2(120.0, 120.0)), clip));
            hot.push(hot_box(ui, 1, &boxes, None, Some(outside_corner), clip));
        });
        output.textures_delta.clear();
        assert_eq!(hot, [Some(0), Some(1)]);
    }

    /// A small box over a big box's corner: on the small box, the small box has the controls; on the big box's corner
    /// square there, the big box has them, and off it again the small box.
    #[test]
    fn a_big_face_boxs_corner_inside_a_small_box_can_be_reached() {
        let ctx = egui::Context::default();
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 400.0));
        let norm = lightcraft_geom::Rect { x0: 0.0, y0: 0.0, x1: 0.1, y1: 0.1 };
        let (big, small) = (Rect::from_min_max(pos2(80.0, 80.0), pos2(240.0, 240.0)), Rect::from_min_max(pos2(220.0, 220.0), pos2(280.0, 280.0)));
        let boxes = [(norm, big), (norm, small)];
        let corner = big.max - vec2(1.0, 1.0);
        assert!(small.contains(corner));
        let mut hot = Vec::new();
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
            for at in [pos2(260.0, 260.0), corner, pos2(260.0, 260.0)] {
                hot.push(hot_box(ui, 1, &boxes, None, Some(at), clip));
            }
        });
        output.textures_delta.clear();
        assert_eq!(hot, [Some(1), Some(0), Some(1)]);
    }

    /// A small box inside a bigger one keeps its controls while the pointer crosses the gap between it and its ×.
    #[test]
    fn a_small_face_box_keeps_its_controls_on_the_way_to_its_remove_button() {
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 400.0));
        let norm = lightcraft_geom::Rect { x0: 0.0, y0: 0.0, x1: 0.1, y1: 0.1 };
        for size in [40.0_f32, 48.0, 56.0, 64.0] {
            for step in [2.0_f32, 5.0] {
                for small_first in [false, true] {
                    let big = (norm, Rect::from_min_max(pos2(20.0, 20.0), pos2(380.0, 380.0)));
                    let small = (norm, Rect::from_min_size(pos2(100.0, 100.0), vec2(size, size)));
                    let (boxes, small_i) = if small_first { ([small, big], 0) } else { ([big, small], 1) };
                    let x = remove_button(small.1, clip).center();
                    let ctx = egui::Context::default();
                    let mut at = small.1.center();
                    let mut last = None;
                    loop {
                        let pointer = at;
                        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                            last = hot_box(ui, 1, &boxes, None, Some(pointer), clip);
                        });
                        output.textures_delta.clear();
                        assert_eq!(last, Some(small_i), "size {size}, step {step}, pointer {pointer:?}");
                        if at.distance(x) < 0.5 {
                            break;
                        }
                        let d = x - at;
                        at += if d.length() <= step { d } else { d.normalized() * step };
                    }
                }
            }
        }
    }

    /// The "Add name" invitation of a nameless face under the pointer sits against it, however many nameless faces
    /// are beside it.
    #[test]
    fn a_hovered_face_invites_a_name_against_it_among_many() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx);
        let canvas = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0));
        // ten 24 px boxes side by side, 4 px apart: each invitation is wider than a box and its gap
        let boxes: Vec<(lightcraft_geom::Rect, Rect)> = (0..10u8)
            .map(|i| {
                let s = Rect::from_min_size(pos2(20.0 + f32::from(i) * 28.0, 200.0), vec2(24.0, 24.0));
                let n = |v: f32| f64::from(v) / 400.0;
                (lightcraft_geom::Rect { x0: n(s.left()), y0: n(s.top()), x1: n(s.right()), y1: n(s.bottom()) }, s)
            })
            .collect();
        let mut photo = lightcraft_catalog::Photo::new(
            lightcraft_catalog::PhotoId(1),
            lightcraft_catalog::Source::Demo { scene: 0 },
            "a.jpg",
            "JPEG",
            100,
            100,
            "2026-10-01T00:00:00",
        );
        photo.meta.regions = boxes
            .iter()
            .map(|(rect, _)| lightcraft_meta::Region { rect: *rect, kind: lightcraft_meta::RegionKind::Face, name: None, description: None })
            .collect();
        let mut against = None;
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(canvas), ..Default::default() }, |ui| {
            let regions = RegionContext {
                photo: &photo,
                orient: lightcraft_geom::Orientation::Normal,
                hints: None,
                people: &[],
                setup: crate::panels::faces::Setup::Running,
                movable: true,
            };
            let labels = layout_labels(&ui.painter_at(canvas), &regions, &boxes, (false, Some(boxes[8].1.center())), canvas, (vec2(14.0, 7.0), 5.0));
            against = labels[8].as_ref().map(|l| l.invitation && l.caret.is_some());
        });
        output.textures_delta.clear();
        assert_eq!(against, Some(true), "the hovered face's invitation has its caret on the face");
    }

    /// Invitations that show together don't overlap, also when the pointer is on one's label inside another's box.
    #[test]
    fn invitations_shown_together_stay_apart() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx);
        let canvas = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0));
        // the labels of these screen boxes, with the pointer where it is (nameless faces on a 100 × 100 photo)
        let labels_of = |screen: &[Rect], pointer: Option<Pos2>| -> Vec<Rect> {
            let boxes: Vec<(lightcraft_geom::Rect, Rect)> = screen
                .iter()
                .map(|s| {
                    let n = |v: f32| f64::from(v) / 400.0;
                    (lightcraft_geom::Rect { x0: n(s.left()), y0: n(s.top()), x1: n(s.right()), y1: n(s.bottom()) }, *s)
                })
                .collect();
            let mut photo = lightcraft_catalog::Photo::new(
                lightcraft_catalog::PhotoId(1),
                lightcraft_catalog::Source::Demo { scene: 0 },
                "a.jpg",
                "JPEG",
                100,
                100,
                "2026-10-01T00:00:00",
            );
            photo.meta.regions = boxes
                .iter()
                .map(|(rect, _)| lightcraft_meta::Region { rect: *rect, kind: lightcraft_meta::RegionKind::Face, name: None, description: None })
                .collect();
            let mut rects = Vec::new();
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(canvas), ..Default::default() }, |ui| {
                let regions = RegionContext {
                    photo: &photo,
                    orient: lightcraft_geom::Orientation::Normal,
                    hints: None,
                    people: &[],
                    setup: crate::panels::faces::Setup::Running,
                    movable: true,
                };
                let labels = layout_labels(&ui.painter_at(canvas), &regions, &boxes, (false, pointer), canvas, (vec2(14.0, 7.0), 5.0));
                rects = labels.iter().filter_map(|l| l.as_ref().map(|l| l.rect)).collect();
            });
            output.textures_delta.clear();
            rects
        };
        // a small box A, and where its invitation goes
        let a = Rect::from_min_max(pos2(100.0, 200.0), pos2(124.0, 224.0));
        let label_a = labels_of(&[a], None)[0];
        // a large box B that starts just above A's label's bottom edge, so the pointer on the foot of A's label is in
        // B (and not near A), and whose own invitation, above it, would lie over A's label
        let b = Rect::from_min_max(pos2(a.center().x - 50.0, label_a.bottom() - 6.0), pos2(a.center().x + 50.0, label_a.bottom() + 64.0));
        let pointer = pos2(label_a.center().x, label_a.bottom() - 2.0);
        assert!(b.contains(pointer) && !a.expand(3.0).contains(pointer), "the pointer is on A's label, in B and not near A");
        let shown = labels_of(&[a, b], Some(pointer));
        assert_eq!(shown[0], label_a, "A's invitation is where it was");
        assert!(!shown[0].intersects(shown[1]), "{shown:?}");
    }

    /// The names of faces outside the view stay outside it, and take no room from the names in view, also when their
    /// boxes overlap each other.
    #[test]
    fn names_of_faces_outside_the_view_are_not_pulled_into_it() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx);
        let canvas = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0));
        let labels_of = |screen: &[Rect]| -> Vec<Rect> {
            let boxes: Vec<(lightcraft_geom::Rect, Rect)> = screen
                .iter()
                .map(|s| {
                    let n = |v: f32| f64::from(v) / 400.0;
                    (lightcraft_geom::Rect { x0: n(s.left()), y0: n(s.top()), x1: n(s.right()), y1: n(s.bottom()) }, *s)
                })
                .collect();
            let mut photo = lightcraft_catalog::Photo::new(
                lightcraft_catalog::PhotoId(1),
                lightcraft_catalog::Source::Demo { scene: 0 },
                "a.jpg",
                "JPEG",
                100,
                100,
                "2026-10-01T00:00:00",
            );
            photo.meta.regions = boxes
                .iter()
                .map(|(rect, _)| lightcraft_meta::Region {
                    rect: *rect,
                    kind: lightcraft_meta::RegionKind::Face,
                    name: Some("Jane Doe".into()),
                    description: None,
                })
                .collect();
            let mut rects = Vec::new();
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(canvas), ..Default::default() }, |ui| {
                let regions = RegionContext {
                    photo: &photo,
                    orient: lightcraft_geom::Orientation::Normal,
                    hints: None,
                    people: &[],
                    setup: crate::panels::faces::Setup::Running,
                    movable: true,
                };
                let labels = layout_labels(&ui.painter_at(canvas), &regions, &boxes, (false, None), canvas, (vec2(14.0, 7.0), 5.0));
                rects = labels.iter().map(|l| l.as_ref().map_or(Rect::NOTHING, |l| l.rect)).collect();
            });
            output.textures_delta.clear();
            rects
        };
        let seen = Rect::from_min_max(pos2(150.0, 300.0), pos2(190.0, 340.0));
        let alone = labels_of(&[seen])[0];
        let off = [
            // two overlapping boxes straight below the view
            Rect::from_min_max(pos2(150.0, 500.0), pos2(210.0, 560.0)),
            Rect::from_min_max(pos2(170.0, 510.0), pos2(230.0, 570.0)),
            // a row of them above and to the left, and another below and to the right
            Rect::from_min_max(pos2(-300.0, -200.0), pos2(-250.0, -150.0)),
            Rect::from_min_max(pos2(-280.0, -190.0), pos2(-230.0, -140.0)),
            Rect::from_min_max(pos2(600.0, 500.0), pos2(650.0, 550.0)),
            Rect::from_min_max(pos2(620.0, 510.0), pos2(670.0, 560.0)),
        ];
        let mut screen = off.to_vec();
        screen.push(seen);
        let labels = labels_of(&screen);
        for (label, b) in labels.iter().zip(&screen).take(off.len()) {
            assert!(!label.intersects(canvas), "the name of the face at {b:?} is out of view, at {label:?}");
        }
        assert_eq!(labels[off.len()], alone, "the names out of view take no room from the one in view");
    }

    /// With the pointer on one ✓ and the keyboard focus on another, it shows which one Return presses: the focused one
    /// has an outline over its plate, and the other has none.
    #[test]
    fn a_focused_confirm_button_is_told_from_a_hovered_one() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx);
        let mut photo = lightcraft_catalog::Photo::new(
            lightcraft_catalog::PhotoId(1),
            lightcraft_catalog::Source::Demo { scene: 0 },
            "a.jpg",
            "JPEG",
            100,
            100,
            "2026-10-01T00:00:00",
        );
        let face = |x0: f64| lightcraft_meta::Region {
            rect: lightcraft_geom::Rect { x0, y0: 0.1, x1: x0 + 0.1, y1: 0.2 },
            kind: lightcraft_meta::RegionKind::Face,
            name: None,
            description: None,
        };
        photo.meta.regions = vec![face(0.1), face(0.5)];
        let canvas = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0));
        let checks = [pos2(100.0, 100.0), pos2(200.0, 100.0)].map(|c| Rect::from_center_size(c, vec2(18.0, 18.0)));
        let frame = |events: Vec<egui::Event>| {
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(canvas), events, ..Default::default() }, |ui| {
                for (index, r) in checks.into_iter().enumerate() {
                    confirm_check(ui, &ui.painter_at(canvas), (&photo, index), Some((r, "Ann".into())), Color32::WHITE, None);
                }
            });
            output.textures_delta.clear();
            output.shapes
        };
        frame(Vec::new());
        ctx.memory_mut(|m| m.request_focus(confirm_id(&photo, 1, "Ann").unwrap()));
        frame(vec![egui::Event::PointerMoved(checks[0].center())]);
        let shapes = frame(Vec::new());
        // whether an outline is painted on this ✓ after (so over) its last plate
        let outlined = |r: Rect| {
            let on: Vec<&egui::epaint::RectShape> = shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Rect(s) if r.expand(1.0).contains_rect(s.rect) => Some(s),
                    _ => None,
                })
                .collect();
            let plate = on.iter().rposition(|s| s.fill != Color32::TRANSPARENT).expect("the plate is painted");
            on[plate + 1..].iter().any(|s| !s.stroke.is_empty())
        };
        assert!(!outlined(checks[0]), "the hovered ✓ has no outline");
        assert!(outlined(checks[1]), "the focused ✓ has one");
    }

    /// A drag left over from another photo doesn't move a box of the one shown now, whether or not that photo has a
    /// box at the drag's index.
    #[test]
    fn a_drag_from_another_photo_is_dropped() {
        for index in [0, 5] {
            let (ctx, mut frame) = loupe(vec![lightcraft_geom::Rect { x0: 0.2, y0: 0.2, x1: 0.4, y1: 0.4 }]);
            frame(&[]);
            // the overlay keeps its drag in the context's data; this one is from photo 2, and the loupe shows photo 1
            let stale = Drag { photo: 2, index, rect: lightcraft_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.2, y1: 0.2 } };
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique("region-drag"), stale));
            frame(&[egui::Event::PointerMoved(pos2(120.0, 120.0))]);
            frame(&[]);
            assert!(ctx.data(|d| d.get_temp::<Drag>(egui::Id::unique("region-drag"))).is_none(), "the stale drag at {index} is dropped");
        }
    }

    /// Issue #7460: above `MAX_COLLISION_CHECKED_LABELS` visible boxes, `layout_labels` skips
    /// global collision checks against `placed` so frames stay linear even when many named faces
    /// overlap on screen.
    #[test]
    fn many_overlapping_face_labels_skip_quadratic_collision_checks() {
        let ctx = egui::Context::default();
        let canvas = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 400.0));
        let count = MAX_COLLISION_CHECKED_LABELS + 10;
        let screen = Rect::from_min_max(pos2(150.0, 150.0), pos2(210.0, 210.0));
        let boxes: Vec<(lightcraft_geom::Rect, Rect)> =
            (0..count).map(|_| (lightcraft_geom::Rect { x0: 0.375, y0: 0.375, x1: 0.525, y1: 0.525 }, screen)).collect();
        let mut photo = lightcraft_catalog::Photo::new(
            lightcraft_catalog::PhotoId(1),
            lightcraft_catalog::Source::Demo { scene: 0 },
            "crowd.jpg",
            "JPEG",
            400,
            400,
            "2026-10-01T00:00:00",
        );
        photo.meta.regions = boxes
            .iter()
            .map(|(rect, _)| lightcraft_meta::Region {
                rect: *rect,
                kind: lightcraft_meta::RegionKind::Face,
                name: Some("Jane Doe".into()),
                description: None,
            })
            .collect();
        let mut rects = Vec::new();
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(canvas), ..Default::default() }, |ui| {
            let regions = RegionContext {
                photo: &photo,
                orient: lightcraft_geom::Orientation::Normal,
                hints: None,
                people: &[],
                setup: crate::panels::faces::Setup::Running,
                movable: true,
            };
            let labels = layout_labels(&ui.painter_at(canvas), &regions, &boxes, (false, None), canvas, (vec2(14.0, 7.0), 5.0));
            rects = labels.iter().map(|l| l.as_ref().map_or(Rect::NOTHING, |l| l.rect)).collect();
        });
        output.textures_delta.clear();
        assert_eq!(rects.len(), count);
        assert!(rects.iter().all(|r| *r == rects[0]), "labels place in O(1) directly against their boxes without shifting across `placed`");
        assert!(rects[0].bottom() < screen.top(), "label sits directly above the box");
    }

    /// egui drops its own drag when another button comes up (a stray secondary click) or the pointer is reported gone
    /// for a moment, with the primary button still held: a dragged corner and a dragged body both follow the pointer to
    /// where the drag is let go all the same. So does one nothing interrupts, whose first move already leaves the box.
    #[test]
    fn a_face_box_drag_goes_on_when_egui_drops_its_own() {
        let button = |pos, button, pressed| egui::Event::PointerButton { pos, button, pressed, modifiers: egui::Modifiers::NONE };
        let (primary, secondary) = (egui::PointerButton::Primary, egui::PointerButton::Secondary);
        let mut failed = Vec::new();
        // the box is at 80..160 px on screen: its bottom-right corner, then its body
        for start in [pos2(160.0, 160.0), pos2(120.0, 120.0)] {
            let at = |by: f32| start + vec2(by, by);
            let click = vec![button(at(20.0), secondary, true), button(at(20.0), secondary, false)];
            for (what, interruption) in [("nothing", vec![]), ("secondary click", click), ("pointer gone", vec![egui::Event::PointerGone])] {
                let (_, mut frame) = loupe(vec![lightcraft_geom::Rect { x0: 0.2, y0: 0.2, x1: 0.4, y1: 0.4 }]);
                frame(&[egui::Event::PointerMoved(start)]);
                frame(&[]);
                frame(&[button(start, primary, true)]);
                frame(&[egui::Event::PointerMoved(at(10.0))]);
                frame(&[egui::Event::PointerMoved(at(20.0))]);
                for event in interruption {
                    frame(&[event]);
                }
                frame(&[egui::Event::PointerMoved(at(50.0))]);
                frame(&[egui::Event::PointerMoved(at(80.0))]);
                let edits = [frame(&[button(at(80.0), primary, false)]), frame(&[]), frame(&[])];
                let moved = edits.into_iter().flatten().find_map(|e| if let RegionEdit::Resize(0, r) = e { Some(r) } else { None });
                // 80 px on the 400 px photo
                if !moved.is_some_and(|r| (r.x1 - 0.6).abs() < 0.02 && (r.y1 - 0.6).abs() < 0.02) {
                    failed.push((what, start, moved));
                }
            }
        }
        assert!(failed.is_empty(), "{failed:?}");
    }

    /// Dragging the body of a face box (not a handle) moves the whole box by the drag, keeps its
    /// size, and stays inside the photo; the move is reported once, on release.
    #[test]
    fn a_moved_face_box_keeps_its_size_and_stays_inside_the_photo() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx);
        // the face box's × is a framework control: its runtime is installed before the first pass
        crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default()).install_framework(&ctx);
        let canvas = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0));
        let frame = lightcraft_pipeline::geometry::Frame::new(100, 100, &DevelopSettings::default(), true);
        let map = CanvasMap::new(&frame, canvas);
        let mut photo = lightcraft_catalog::Photo::new(
            lightcraft_catalog::PhotoId(1),
            lightcraft_catalog::Source::Demo { scene: 0 },
            "a.jpg",
            "JPEG",
            100,
            100,
            "2026-10-01T00:00:00",
        );
        photo.meta.regions = vec![lightcraft_meta::Region {
            rect: lightcraft_geom::Rect { x0: 0.2, y0: 0.2, x1: 0.4, y1: 0.4 },
            kind: lightcraft_meta::RegionKind::Face,
            name: Some("Jane".to_string()),
            description: None,
        }];
        let mut editing = None;
        let mut run_frame = |events: &[egui::Event]| -> Option<RegionEdit> {
            let mut edit = None;
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(canvas), events: events.to_vec(), ..Default::default() }, |ui| {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                    let p = ui.painter_at(canvas);
                    let regions = RegionContext {
                        photo: &photo,
                        orient: lightcraft_geom::Orientation::Normal,
                        hints: None,
                        people: &[],
                        setup: crate::panels::faces::Setup::Running,
                        movable: true,
                    };
                    edit = region_overlay(ui, &p, &map, &regions, &mut editing);
                });
            });
            output.textures_delta.clear();
            edit
        };
        // the box is at 80..160 px on screen; drag its centre (120, 120) by 40 x 20 px
        let press =
            |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        run_frame(&[egui::Event::PointerMoved(pos2(120.0, 120.0))]);
        run_frame(&[press(pos2(120.0, 120.0), true)]);
        run_frame(&[egui::Event::PointerMoved(pos2(140.0, 130.0))]);
        run_frame(&[egui::Event::PointerMoved(pos2(160.0, 140.0))]);
        let edit = run_frame(&[press(pos2(160.0, 140.0), false)]);
        assert!(matches!(edit, Some(RegionEdit::Resize(0, _))), "dragging the face box body reports the moved box");
        let Some(RegionEdit::Resize(index, moved)) = edit else { return };
        assert_eq!(index, 0);
        assert!(((moved.x1 - moved.x0) - 0.2).abs() < 0.02, "width kept: {moved:?}");
        assert!(((moved.y1 - moved.y0) - 0.2).abs() < 0.02, "height kept: {moved:?}");
        assert!((moved.x0 - 0.3).abs() < 0.02 && (moved.y0 - 0.25).abs() < 0.02, "moved by the drag: {moved:?}");
        assert!(moved.x0 >= 0.0 && moved.y0 >= 0.0 && moved.x1 <= 1.0 && moved.y1 <= 1.0, "inside the photo: {moved:?}");
    }
}
