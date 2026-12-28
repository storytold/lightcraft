use super::geometry::CanvasMap;
use super::{
    Color32, DevelopSettings, Gesture, LightcraftApp, MaskShape, Point, Pos2, Rect, Stroke, StrokeKind, Tokens, ToolOverlay, adjusting, json,
    overlay_shown, pos2, register, vec2,
};
use crate::panels::masking::controls::Hit;

mod face_labels;
pub(super) use face_labels::place_label;
use face_labels::{Side, Spot};

/// What the user did to a face box this frame.
pub(super) enum RegionEdit {
    /// The × was clicked.
    Remove(usize),
    /// A handle drag ended: the region's new box (normalized, upright frame).
    Resize(usize, lightcraft_geom::Rect),
    /// A name was typed or picked for the face.
    Name(usize, String),
    /// The name box's offer to set up face recognition was pressed.
    SetUp,
}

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

/// Face/pet/focus regions read from XMP (MWG-RS), drawn as boxes over the photo. Hovering a box shows
/// a × in its corner and eight resize handles, and dragging its body moves it (not under a tool that
/// draws on the photo). A drag previews the new box live and is reported once,
/// on release (one undo step); the × reports the region to remove. Both are catalog-only edits:
/// LightCraft doesn't write regions to XMP. Regions are stored on the upright (EXIF-oriented) photo;
/// `orient` is the user's Rotate / Flip on top of it, which the loupe's normalized frame includes.
/// What the face/pet/focus regions of a photo are drawn from.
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

/// A face box being dragged: the photo, the region's index and its box so far (normalized, upright frame). The photo
/// is kept with it, so a drag left over from another photo never moves a box of this one.
#[derive(Clone, Copy, Default)]
struct Drag {
    photo: u64,
    index: usize,
    rect: lightcraft_geom::Rect,
}

/// Dragging the body of a box moves it. It is laid out before the handles and the × so they win an
/// overlapping press. The press point and the box at press time are remembered, so the box follows the
/// pointer from where it was grabbed. The move is reported on release, unless the box ends where it began.
fn region_body_drag(
    ui: &mut egui::Ui,
    map: &CanvasMap,
    rect: Rect,
    (photo, index, norm): (u64, usize, lightcraft_geom::Rect),
    orient: lightcraft_geom::Orientation,
    drag_key: egui::Id,
) -> Option<RegionEdit> {
    let body_key = egui::Id::unique(("region-body", index));
    // the box's body: the pointer drags it (no keyboard stop), the framework owns the press
    let body_resp = Hit::new(&format!("regionBody:{index}"), crate::i18n::tr("Move region")).drag(true).pointer_only(true).show_at(ui, rect);
    if body_resp.drag_started() {
        let press = ui.input(|i| i.pointer.press_origin()).unwrap_or(body_resp.interact_pointer_pos().unwrap_or(rect.center()));
        let start = map.norm(press);
        ui.data_mut(|d| d.insert_temp(body_key, (start, norm)));
    }
    // (the release frame reports `dragged()` too, so the last position is taken before the stop)
    if body_resp.dragged() || body_resp.drag_ended() {
        let pp = body_resp.interact_pointer_pos();
        let shown = ui.data(|d| d.get_temp::<(Point, lightcraft_geom::Rect)>(body_key));
        if let (Some(pp), Some((start, shown))) = (pp, shown) {
            let now = map.norm(pp);
            let (w, h) = (shown.x1 - shown.x0, shown.y1 - shown.y0);
            let (x0, y0) = ((shown.x0 + now.x - start.x).clamp(0.0, (1.0 - w).max(0.0)), (shown.y0 + now.y - start.y).clamp(0.0, (1.0 - h).max(0.0)));
            let moved = lightcraft_geom::Rect { x0, y0, x1: x0 + w, y1: y0 + h };
            if moved == shown {
                ui.data_mut(|d| d.remove_temp::<Drag>(drag_key));
            } else {
                ui.data_mut(|d| d.insert_temp(drag_key, Drag { photo, index, rect: orient.inverse().map_norm_rect(moved) }));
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

/// A box's label, laid out: what it says, where, and whether it is the invitation to name the face.
#[derive(Clone)]
struct Label {
    galley: std::sync::Arc<egui::Galley>,
    color: Color32,
    fill_alpha: u8,
    invitation: bool,
    rect: Rect,
    side: Option<Side>,
    /// A guess ("Ann?"): the name a ✓ at the label's end gives the face in one click.
    confirm: Option<String>,
    /// Whether it shows with the pointer where it is (an invitation shows only on hover).
    shown: bool,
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
/// big one doesn't take the big one's controls from a pointer on the big one.
fn hot_box(ui: &egui::Ui, boxes: &[(lightcraft_geom::Rect, Rect)], dragged: Option<usize>, pointer: Option<Pos2>, clip: Rect) -> Option<usize> {
    let key = egui::Id::unique("region-hot");
    let on_controls = |i: usize, h: Pos2| remove_button(boxes[i].1, clip).expand(2.0).contains(h) || handle_rects(boxes[i].1).any(|r| r.contains(h));
    let near = |i: usize, h: Pos2| boxes[i].1.expand(8.0).contains(h) || on_controls(i, h);
    let smallest = |of: &dyn Fn(usize) -> bool| (0..boxes.len()).filter(|&i| of(i)).min_by(|&a, &b| boxes[a].1.area().total_cmp(&boxes[b].1.area()));
    let shown: Option<usize> = ui.data(|d| d.get_temp(key));
    let hot = dragged.or_else(|| {
        let h = pointer?;
        shown
            .filter(|&i| i < boxes.len() && on_controls(i, h))
            .or_else(|| smallest(&|i| boxes[i].1.contains(h)))
            .or_else(|| smallest(&|i| near(i, h)))
    });
    ui.data_mut(|d| match hot {
        Some(i) => {
            d.insert_temp(key, i);
        }
        None => {
            d.remove_temp::<usize>(key);
        }
    });
    hot
}

/// An "Add name" invitation that showed in the last pass: the photo, the region's index, its box and its label.
#[derive(Clone, Copy)]
struct Invitation {
    photo: u64,
    index: usize,
    face: Rect,
    label: Rect,
    side: Option<Side>,
}

impl Invitation {
    fn key() -> egui::Id {
        egui::Id::unique("region-invitations")
    }

    /// Those that showed in the last pass and whose boxes are still where they were.
    fn showing(ctx: &egui::Context, photo: u64, boxes: &[(lightcraft_geom::Rect, Rect)]) -> Vec<Self> {
        let mut showing: Vec<Self> = ctx.data(|d| d.get_temp(Self::key())).unwrap_or_default();
        showing.retain(|i| i.photo == photo && boxes.get(i.index).is_some_and(|(_, b)| *b == i.face));
        showing
    }

    /// The gap between the box and a label against it, which the pointer crosses on its way to the label.
    fn gap(&self) -> Option<Rect> {
        Spot { rect: self.label, side: self.side }.gap(self.face)
    }

    /// The box whose showing invitation the pointer is on, or on its way to. The label can lie over another box, which
    /// must not take the pointer from it.
    fn pointed(showing: &[Self], pointer: Option<Pos2>) -> Option<usize> {
        let h = pointer?;
        let on_label = showing.iter().find(|i| i.label.contains(h));
        on_label.or_else(|| showing.iter().find(|i| i.gap().is_some_and(|g| g.contains(h)))).map(|i| i.index)
    }
}

/// Each box's label: its name, a guess or (on hover) the invitation to name it. The names are arranged together
/// ([`face_labels`]), so they don't move with the pointer; an invitation goes where it is clear of them.
fn layout_labels(
    p: &egui::Painter,
    regions: &RegionContext,
    boxes: &[(lightcraft_geom::Rect, Rect)],
    (dragging, pointer): (bool, Option<Pos2>),
    clip: Rect,
    (pad, caret): (egui::Vec2, f32),
) -> Vec<Option<Label>> {
    let t = Tokens::get(p.ctx());
    // the labels are clear of every box's × (so a click on a label or its ✓
    // never reaches another box's ×); a box wholly out of view has none
    let mut placed: Vec<Rect> = boxes.iter().filter(|(_, b)| b.intersects(clip)).map(|(_, b)| remove_button(*b, clip).expand(2.0)).collect();
    let mut labels: Vec<Option<Label>> = regions
        .photo
        .meta
        .regions
        .iter()
        .enumerate()
        .map(|(index, r)| {
            // what the label says: the name, a guess to confirm ("Jane Doe?"), or on hover an invitation to name the face
            let is_face = r.kind == lightcraft_meta::RegionKind::Face;
            let hint = regions.hints.and_then(|h| h.by_index.get(&index));
            let (text, color, fill_alpha, invitation) = match (&r.name, hint.and_then(|h| h.suggestion.as_ref())) {
                (Some(n), _) => (n.clone(), Color32::from_gray(225), 235, false),
                (None, Some((n, _))) if is_face => (format!("{n}?"), Color32::from_gray(185), 200, false),
                (None, None) if is_face && !dragging => (crate::i18n::tr("Add name").to_string(), Color32::from_gray(150), 190, true),
                _ => return None,
            };
            let confirm = match (&r.name, hint.and_then(|h| h.suggestion.as_ref())) {
                (None, Some((n, _))) if is_face && !dragging => Some(n.clone()),
                _ => None,
            };
            // a guess wider than the view is cut short with …, so its label and ✓ stay in view; the ✓ still gives the
            // whole name (a name or an invitation is laid out as it was)
            let extra = vec2(if confirm.is_some() { CONFIRM_WIDTH } else { 0.0 }, 0.0);
            let galley = if confirm.is_some() {
                crate::widgets::one_line(p, &text, t.font(13.0), color, clip.width() - pad.x * 2.0 - extra.x)
            } else {
                p.layout_no_wrap(text, t.font(13.0), color)
            };
            // (placed below: the names together, then an invitation, which comes and goes with the pointer, clear of
            // them all, never moving one)
            Some(Label { galley, color, fill_alpha, invitation, rect: Rect::NOTHING, side: None, confirm, shown: !invitation })
        })
        .collect();
    arrange_names(p.ctx(), boxes, &mut labels, &mut placed, clip, (pad, caret));
    // An invitation shows only on hover, so a hidden one takes no room: each is clear of the names, and of the
    // invitations that show with it. One that shows stays where it is while the pointer is on its box or on the label,
    // so the label can be reached. A hidden one comes up only for a pointer on its box (a label that isn't there can't
    // be pointed at), and not for one on another box's invitation.
    let photo = regions.photo.id.0;
    let before = Invitation::showing(p.ctx(), photo, boxes);
    let pointed = Invitation::pointed(&before, pointer);
    let mut showing: Vec<Invitation> = Vec::new();
    for i in before {
        if let Some(l) = labels[i.index].as_mut().filter(|l| l.invitation)
            && pointer.is_some_and(|h| i.face.union(i.label).expand(3.0).contains(h))
            && !placed.iter().any(|o| o.intersects(i.label))
        {
            (l.rect, l.side, l.shown) = (i.label, i.side, true);
            placed.push(i.label);
            showing.push(i);
        }
    }
    for (index, label) in labels.iter_mut().enumerate() {
        if let Some(l) = label.as_mut().filter(|l| l.invitation && !l.shown) {
            let face = boxes[index].1;
            Spot { rect: l.rect, side: l.side } = place_label(face, l.galley.size() + pad * 2.0, clip, &placed, caret);
            if face.intersects(clip) && pointed.is_none_or(|i| i == index) && pointer.is_some_and(|h| face.expand(3.0).contains(h)) {
                l.shown = true;
                placed.push(l.rect);
                showing.push(Invitation { photo, index, face, label: l.rect, side: l.side });
            }
        }
    }
    p.ctx().data_mut(|d| d.insert_temp(Invitation::key(), showing));
    labels
}

/// Puts the names (the labels that aren't invitations) where [`face_labels`] arranges them, clear of `placed`, and adds
/// them to it.
fn arrange_names(
    ctx: &egui::Context,
    boxes: &[(lightcraft_geom::Rect, Rect)],
    labels: &mut [Option<Label>],
    placed: &mut Vec<Rect>,
    clip: Rect,
    (pad, caret): (egui::Vec2, f32),
) {
    let faces: Vec<Rect> = boxes.iter().map(|(_, b)| *b).collect();
    let size = |l: &Label| l.galley.size() + pad * 2.0 + vec2(if l.confirm.is_some() { CONFIRM_WIDTH } else { 0.0 }, 0.0);
    // A face wholly out of view keeps its name above it, not shown: it is not
    // pulled into view beside someone else's face, and takes no room there.
    for (index, l) in labels.iter_mut().enumerate() {
        if let Some(l) = l.as_mut().filter(|l| !l.invitation && !faces[index].intersects(clip)) {
            let (face, s) = (faces[index], size(l));
            l.rect = Rect::from_min_size(pos2(face.center().x - s.x / 2.0, face.top() - caret - s.y), s);
            (l.side, l.shown) = (Some(Side::Above), false);
        }
    }
    let names: Vec<(usize, egui::Vec2)> =
        labels.iter().enumerate().filter_map(|(index, l)| l.as_ref().filter(|l| !l.invitation && l.shown).map(|l| (index, size(l)))).collect();
    let spots = face_labels::arranged(ctx, &faces, &names, clip, placed, caret);
    for ((index, _), spot) in names.iter().zip(spots) {
        if let Some(l) = labels[*index].as_mut() {
            (l.rect, l.side) = (spot.rect, spot.side);
            placed.push(spot.rect);
        }
    }
}

/// The lines from the labels away from their faces to the faces: light with a dark keyline, so they show on any photo.
/// They are painted before any label, so none lies over another face's name. The label of the face being `edited` shows
/// also when it is an invitation away from the pointer.
fn paint_leaders(p: &egui::Painter, boxes: &[(lightcraft_geom::Rect, Rect)], labels: &[Option<Label>], clip: Rect, edited: Option<usize>) {
    for (index, (label, (_, face))) in labels.iter().zip(boxes).enumerate() {
        if let Some(l) = label.as_ref().filter(|l| (l.shown || edited == Some(index)) && face.intersects(clip))
            && let Some(line) = (Spot { rect: l.rect, side: l.side }).leader(*face)
        {
            p.line_segment(line, Stroke::new(3.0, Color32::from_black_alpha(170)));
            p.line_segment(line, Stroke::new(1.2, Color32::from_gray(215)));
        }
    }
}

/// A label's plate at `spot`, with its caret to the face when it is against it.
fn paint_plate(p: &egui::Painter, spot: Spot, face: Rect, fill: Color32, caret: f32) {
    p.rect_filled(spot.rect, 3.0, fill);
    p.rect_stroke(spot.rect, 3.0, Stroke::new(1.0, Color32::from_black_alpha(160)), StrokeKind::Inside);
    if let Some(tri) = spot.caret(face, caret) {
        p.add(egui::Shape::convex_polygon(tri.to_vec(), fill, Stroke::NONE));
    }
}

pub(super) fn region_overlay(
    ui: &mut egui::Ui,
    p: &egui::Painter,
    map: &CanvasMap,
    regions: &RegionContext,
    editing: &mut Option<crate::state::NameEdit>,
) -> Option<RegionEdit> {
    let RegionContext { photo, orient, hints, people, setup, movable } = *regions;
    let clip = p.clip_rect();
    let pointer = ui.input(|i| i.pointer.hover_pos());
    // the box being dragged: (region index, its box so far)
    let drag_key = egui::Id::unique("region-drag");
    let all = &photo.meta.regions;
    // (a drag left over from another photo is dropped)
    let live: Option<Drag> = ui.data(|d| d.get_temp(drag_key));
    let live = live.filter(|d| d.photo == photo.id.0 && d.index < all.len()).map(|d| (d.index, d.rect));
    if live.is_none() {
        ui.data_mut(|d| d.remove_temp::<Drag>(drag_key));
    }
    // each box as shown (normalized, and on screen)
    let boxes: Vec<(lightcraft_geom::Rect, Rect)> = all
        .iter()
        .enumerate()
        .map(|(index, r)| {
            let norm = orient.map_norm_rect(live.filter(|(i, _)| *i == index).map_or(r.rect, |(_, n)| n));
            (norm, Rect::from_two_pos(map.screen(Point::new(norm.x0, norm.y0)), map.screen(Point::new(norm.x1, norm.y1))))
        })
        .collect();
    // the box the pointer is on, or the one being dragged: it is drawn and laid out last, so its handles, × and
    // label are on top of a box it overlaps (a pointer on a box's invitation is that box's, also where the label lies over another box; a press that began on
    // another box's controls stays with that box)
    let pointed = Invitation::pointed(&Invitation::showing(ui.ctx(), photo.id.0, &boxes), pointer)
        .filter(|i| !ui.input(|s| s.pointer.any_down()) || ui.data(|d| d.get_temp(egui::Id::unique("region-hot"))) == Some(*i));
    let hot = hot_box(ui, &boxes, live.map(|(i, _)| i).or(pointed), pointer, clip);
    let (pad, caret) = (vec2(14.0, 7.0), 5.0);
    let labels = layout_labels(p, regions, &boxes, (live.is_some(), pointer), clip, (pad, caret));
    let mut edit = None;
    paint_leaders(p, &boxes, &labels, clip, editing.as_ref().filter(|e| e.photo == photo.id.0).map(|e| e.index));
    for index in (0..all.len()).filter(|i| Some(*i) != hot).chain(hot) {
        let r = &all[index];
        let dragging = live.filter(|(i, _)| *i == index);
        let (norm, rect) = boxes[index];
        let on_top = hot == Some(index);
        // white with a black keyline just outside it, so the box shows on any background
        p.rect_stroke(rect.expand(1.0), 0.0, Stroke::new(1.0, Color32::from_black_alpha(190)), StrokeKind::Outside);
        p.rect_stroke(rect, 0.0, Stroke::new(1.0, Color32::WHITE), StrokeKind::Outside);
        if movable && let Some(moved) = region_body_drag(ui, map, rect, (photo.id.0, index, norm), orient, drag_key) {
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
                let sq = Rect::from_center_size(c, vec2(7.0, 7.0));
                p.rect_filled(sq, 0.0, if resp.hovered() || resp.dragged() { Color32::from_rgb(120, 190, 255) } else { Color32::WHITE });
                p.rect_stroke(sq, 0.0, Stroke::new(1.0, Color32::from_black_alpha(220)), StrokeKind::Outside);
                if resp.dragged()
                    && let Some(pp) = resp.interact_pointer_pos()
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
            let fill = Color32::from_black_alpha(if resp.hovered() { 235 } else { 190 });
            p.rect_filled(xr, 2.0, fill);
            p.rect_stroke(xr, 2.0, Stroke::new(1.0, Color32::from_white_alpha(120)), StrokeKind::Inside);
            let (c, m) = (xr.center(), 3.5);
            let cross = Stroke::new(1.4, if resp.hovered() { Color32::WHITE } else { Color32::from_gray(210) });
            p.line_segment([c - vec2(m, m), c + vec2(m, m)], cross);
            p.line_segment([c - vec2(m, -m), c + vec2(m, -m)], cross);
            if resp.on_hover_text(crate::i18n::tr("Remove this face box (undo with Edit → Undo)")).clicked() {
                edit = Some(RegionEdit::Remove(index));
            }
        }
        let Some(Label { galley, color, fill_alpha, rect: label, side, confirm, shown, .. }) = labels[index].clone() else { continue };
        let is_face = r.kind == lightcraft_meta::RegionKind::Face;
        let hint = hints.and_then(|h| h.by_index.get(&index));
        let editing_this = editing.as_ref().is_some_and(|e| e.photo == photo.id.0 && e.index == index);
        if !(editing_this || shown) {
            continue;
        }
        // a face panned wholly out of view while its name is edited keeps its name box, but not its label or ✓: a long
        // name would reach into view, over someone else's
        let in_view = rect.intersects(clip);
        if in_view {
            let fill = Color32::from_rgba_unmultiplied(56, 56, 56, fill_alpha);
            paint_plate(p, Spot { rect: label, side }, rect, fill, caret);
            p.galley(label.min + pad, galley, color);
        }
        let check = confirm.as_ref().filter(|_| in_view).map(|_| confirm_button(label, pad));
        let mut label_stop = None;
        if is_face && in_view && live.is_none() {
            // a click on the label opens the name box, filled with the name or the guess (the ✓ is its own button)
            let text_part = check.map_or(label, |c| Rect::from_min_max(label.min, pos2(c.left() - 2.0, label.bottom())));
            let resp = Hit::new(&format!("regionLabel:{index}"), crate::i18n::tr("Click to name this face")).show_at(ui, text_part);
            label_stop = Some(resp.id);
            if resp.on_hover_text(crate::i18n::tr("Click to name this face")).clicked() {
                let start = r.name.clone().or_else(|| hint.and_then(|h| h.suggestion.as_ref().map(|(n, _)| n.clone()))).unwrap_or_default();
                *editing = Some(crate::state::NameEdit { photo: photo.id.0, index, text: start, fresh: true });
            }
        }
        // a guess is confirmed in one click on its ✓
        if let (Some(c), Some(who)) = (check, confirm) {
            let says = crate::i18n::tr_format!("Name this face {name}", name = who.as_str());
            let resp = Hit::new(&format!("regionConfirm:{index}"), says.clone()).show_at(ui, c);
            let hot = resp.hovered() || resp.has_focus();
            // on the label's dark plate (over the photo, the same in every theme), in the label's colour; lit with
            // the theme's accent
            p.rect_filled(c, 3.0, if hot { Tokens::get(ui.ctx()).accent } else { Color32::from_white_alpha(28) });
            let mark = Stroke::new(1.8, if hot { Color32::WHITE } else { color });
            let (m, k) = (c.center(), 4.0);
            p.line_segment([m + vec2(-k, 0.0), m + vec2(-k * 0.3, k * 0.7)], mark);
            p.line_segment([m + vec2(-k * 0.3, k * 0.7), m + vec2(k, -k * 0.8)], mark);
            let had_focus = resp.has_focus();
            if resp.on_hover_text(says).clicked() {
                // the ✓ goes with the guess it confirms: a keyboard user's focus moves to the face's label, which now
                // carries the name, instead of being lost
                if let (true, Some(stop)) = (had_focus, label_stop) {
                    craft::ui::runtime::focus::request(ui.ctx(), craft::ui::runtime::focus::FocusTarget::Id(stop));
                }
                edit = Some(RegionEdit::Name(index, who));
            }
        }
        if editing_this && let Some(e) = editing.as_mut() {
            let candidates = hint.map(|h| h.candidates.as_slice()).unwrap_or(&[]);
            match crate::panels::faces::name_editor(
                ui.ctx(),
                pos2(label.left(), label.bottom().max(rect.bottom()) + 8.0),
                e,
                candidates,
                people,
                setup,
            ) {
                crate::panels::faces::Editor::Submit(name) => edit = Some(RegionEdit::Name(index, name)),
                crate::panels::faces::Editor::Setup => edit = Some(RegionEdit::SetUp),
                crate::panels::faces::Editor::Cancel => *editing = None,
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

/// `shape` moved by `dn` (normalized); `handle` 1/2 = a linear gradient's start/end set to `at`.
fn moved_shape(shape: &MaskShape, handle: u8, dn: Point, at: Point, map: &CanvasMap, alt: bool) -> MaskShape {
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
            _ => MaskShape::Radial { center: mv(center), rx, ry, angle, feather, invert },
        },
        MaskShape::Linear { start, end } => match handle {
            1 => MaskShape::Linear { start: at, end },
            2 => MaskShape::Linear { start, end: at },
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

/// Colour Range eyedropper: a click samples the colour under it for the selected mask's
/// colour range, at normalized frame coordinates (crop, rotation and zoom aware);
/// ⇧-click adds a sample (up to 5).
pub(super) fn color_range_pick(app: &mut LightcraftApp, ui: &egui::Ui, resp: &egui::Response, map: &CanvasMap) {
    if resp.clicked()
        && let Some(q) = resp.interact_pointer_pos()
    {
        let n = map.norm(q);
        let add = ui.input(|i| i.modifiers.shift);
        if let Err(e) = app.run("mask.sampleColor", json!({"x": n.x, "y": n.y, "add": add})) {
            app.toast(ui.ctx(), e);
        }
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
    mask_keys(app, ui, map, d, &handles, clip);
    object_marks(app, p, map, d, active);
    // Colour Range "Pick": the Masking panel owns the loupe's clicks (general_interaction
    // never runs while it is open), so the eyedropper is handled here too.
    if app.ui.tool == "colorRange" {
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        color_range_pick(app, ui, resp, map);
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
    let stroke_a: u8 = if sel { 230 } else { 170 };
    match shape {
        MaskShape::Radial { center, rx, ry, angle, .. } => {
            for run in radial_outline(map, *center, *rx, *ry, *angle) {
                p.add(egui::Shape::line(run, Stroke::new(1.5, Color32::from_white_alpha(stroke_a))));
            }

            if sel {
                // a grip the warp can't place, or that falls outside the pane, is not drawn or grabbable
                let on_pane = |n: Point| map.try_screen(n).filter(|q| p.clip_rect().contains(*q));
                for (i, a_deg) in [0.0_f64, 90.0_f64, 180.0_f64, 270.0_f64].into_iter().enumerate() {
                    let n = ellipse_point(map, *center, *rx, *ry, *angle, a_deg.to_radians());
                    let q = on_pane(n);
                    if let Some(q) = q {
                        p.circle_stroke(q, 5.0, Stroke::new(1.5, Color32::WHITE));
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
                        p.line_segment([h1_q, rot_q], Stroke::new(1.0, Color32::from_white_alpha(200)));
                    }
                    p.circle_stroke(rot_q, 4.0, Stroke::new(1.5, Color32::WHITE));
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
                    p.add(egui::Shape::line(run, Stroke::new(1.0, Color32::from_white_alpha(alpha))));
                }
            }
            if sel {
                for (i, (n, q)) in [(*start, a), (*end, b)].into_iter().enumerate() {
                    let q = p.clip_rect().contains(q).then_some(q);
                    if let Some(q) = q {
                        p.circle_stroke(q, 5.0, Stroke::new(1.5, Color32::WHITE));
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
    for m in d.masks.iter().filter(|m| Some(m.id) == active) {
        let map = &map.for_mask(m.on_photo);
        for (k, c) in m.components.iter().enumerate() {
            if let MaskShape::Object { hint, exclude, .. } = &c.shape {
                let (hint, exclude) = match pending.as_ref().filter(|q| (q.mask, q.comp) == (m.id, k)) {
                    Some(q) => (&q.hint, &q.exclude),
                    None => (hint, exclude),
                };
                for (pts, col) in [(hint, Color32::from_rgb(40, 200, 90)), (exclude, Color32::from_rgb(230, 60, 60))] {
                    for q in pts {
                        let q = map.screen(*q);
                        p.circle_filled(q, 5.0, col);
                        p.circle_stroke(q, 5.0, Stroke::new(1.5, Color32::WHITE));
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
    let long = (map.rect.width().max(map.rect.height())) as f64;
    let r = (app.ui.brush_size as f64 * long) as f32;
    if let Some(h) = resp.hover_pos() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::None);
        // (the whole canvas, not the After pane: the cursor must stay visible over the Before pane)
        let mut canvas = ui.painter_at(resp.rect);
        if adjusting(app) {
            canvas.set_invisible();
        }
        let p = &canvas;
        p.circle_stroke(h, r, Stroke::new(1.0, Color32::WHITE));
        p.circle_stroke(h, r * (1.0 - app.ui.brush_feather / 100.0).max(0.05), Stroke::new(1.0, Color32::from_white_alpha(120)));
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
            let _ = app.run("develop.beginInteraction", json!({"label": "Edit Mask"}));
            // (read after it begins: an old mask is on the photo from then on, in its coordinates)
            if let Some(original_shape) = current_shape(app, mask, comp)
                .or_else(|| d.masks.iter().find(|m| m.id == mask).and_then(|m| m.components.get(comp)).map(|c| c.shape.clone()))
            {
                app.gesture = Some(Gesture::MaskHandle { mask, comp, handle, original_shape });
            }
        }
    }
    if resp.dragged()
        && let (Some(Gesture::MaskHandle { mask, comp, handle, original_shape }), Some(q)) = (app.gesture.clone(), resp.interact_pointer_pos())
    {
        // (the live flag: the drag's first frame began the interaction, which put an old mask on the photo)
        let map = &current_on_photo(app, mask).map_or_else(|| map.for_mask_id(d, Some(mask)), |on| map.for_mask(on));
        let n = map.norm(q);
        let press_origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(q);
        let n0 = map.norm(press_origin);
        let dn = Point::new(n.x - n0.x, n.y - n0.y);
        let alt = ui.input(|i| i.modifiers.alt);
        let new_shape = moved_shape(&original_shape, handle, dn, n, map, alt);
        let _ = app.run("mask.update", json!({"id": mask, "component": comp, "shape": new_shape}));
    }
    if resp.drag_stopped() && matches!(app.gesture, Some(Gesture::MaskHandle { .. })) {
        app.gesture = None;
        let _ = app.run("develop.endInteraction", json!({}));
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
fn mask_keys(app: &mut LightcraftApp, ui: &mut egui::Ui, map: &CanvasMap, d: &DevelopSettings, handles: &[MaskHandle], clip: Rect) {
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
        if keys.activated && app.session.active_mask != Some(mid) {
            let _ = app.run("mask.select", json!({"id": mid}));
        }
        let Some((dx, dy)) = keys.delta else { continue };
        if app.session.active_mask != Some(mid) {
            let _ = app.run("mask.select", json!({"id": mid}));
        }
        let _ = app.run("develop.beginInteraction", json!({"label": "Edit Mask"}));
        // (read after it begins: an old mask is on the photo from then on, in its coordinates)
        let (shape, now) = match (current_shape(app, mid, ci), current_on_photo(app, mid)) {
            (Some(s), Some(on)) => (s, map.for_mask(on)),
            _ => (shape.clone(), map.clone()),
        };
        // the handle's place in the coordinates the mask has now
        let at = if now.warped() == map.warped() { at } else { now.norm(map.screen(at)) };
        let to = Point::new(at.x + dx, at.y + dy);
        let new_shape = moved_shape(&shape, handle, Point::new(dx, dy), to, &now, false);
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
    p.circle_filled(c, 6.0, if sel { Color32::from_rgb(1, 101, 221) } else { Color32::from_gray(200) });
    p.circle_stroke(c, 6.0, Stroke::new(1.5, Color32::WHITE));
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
    fn loupe(regions: Vec<lightcraft_geom::Rect>) -> (egui::Context, impl FnMut(&[egui::Event]) -> Option<RegionEdit>) {
        let (ctx, mut frame) = loupe_of(regions, Some("Jane"));
        (ctx, move |events: &[egui::Event]| frame(events).0)
    }

    /// [`loupe`] with every face named `name`; a frame also gives the index of the face whose name box is open,
    /// and what is painted, in order.
    fn loupe_of(
        regions: Vec<lightcraft_geom::Rect>,
        name: Option<&str>,
    ) -> (egui::Context, impl FnMut(&[egui::Event]) -> (Option<RegionEdit>, Option<usize>, Vec<egui::Shape>)) {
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
        photo.meta.regions = regions
            .into_iter()
            .map(|rect| lightcraft_meta::Region { rect, kind: lightcraft_meta::RegionKind::Face, name: name.map(Into::into), description: None })
            .collect();
        let mut editing: Option<crate::state::NameEdit> = None;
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
            (edit, editing.as_ref().map(|e| e.index), output.shapes.into_iter().map(|s| s.shape).collect())
        };
        (runner, frame)
    }

    fn click(at: Pos2) -> [egui::Event; 2] {
        let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        [press(true), press(false)]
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
            hot.push(hot_box(ui, &boxes, None, Some(pos2(145.0, 158.0)), clip));
            hot.push(hot_box(ui, &boxes, None, Some(pos2(158.0, 158.0)), clip));
        });
        output.textures_delta.clear();
        assert_eq!(hot, [Some(0), Some(1)]);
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
            against = labels[8].as_ref().map(|l| l.invitation && l.side.is_some());
        });
        output.textures_delta.clear();
        assert_eq!(against, Some(true), "the hovered face's invitation has its caret on the face");
    }

    /// Two nameless faces, one under the other, with no room above the upper one: the invitations of both go between the
    /// boxes, or over the other's box. Moving from a face to its invitation and clicking names that face, either way.
    #[test]
    fn a_nameless_face_keeps_its_invitation_beside_a_neighbour() {
        let mut wrong = Vec::new();
        // the upper box is at y 0..80 px. With 30 px between the boxes both invitations want that strip; with 8 px each
        // lies over the other box, and on narrow boxes the upper one's invitation slides sideways past the lower one's ×
        for (half_width, gap, index, from, to) in [
            (0.25, 30.0, 0, 30.0_f32, 100.0_f32),
            (0.25, 30.0, 1, 160.0, 90.0),
            (0.25, 8.0, 0, 30.0, 100.0),
            (0.25, 8.0, 1, 140.0, 68.0),
            (0.1, 8.0, 0, 30.0, 100.0),
            (0.1, 8.0, 1, 140.0, 68.0),
        ] {
            let face = |top: f64| lightcraft_geom::Rect { x0: 0.5 - half_width, y0: top / 400.0, x1: 0.5 + half_width, y1: (top + 80.0) / 400.0 };
            let (_, mut frame) = loupe_of(vec![face(0.0), face(80.0 + gap)], None);
            for step in 0..=20u8 {
                frame(&[egui::Event::PointerMoved(pos2(200.0, egui::lerp(from..=to, f32::from(step) / 20.0)))]);
            }
            frame(&[]);
            let [down, up] = click(pos2(200.0, to));
            let opened = [frame(&[down]).1, frame(&[up]).1, frame(&[]).1];
            if opened[2] != Some(index) {
                wrong.push((half_width, gap, index, opened[2]));
            }
        }
        assert!(wrong.is_empty(), "(half width, gap, face, face named): {wrong:?}");
    }

    /// The name of a face panned wholly out of view is not pulled into it
    /// beside someone else, can't be clicked there, and takes no room from
    /// the names in view.
    #[test]
    fn a_name_out_of_view_stays_out_and_takes_no_room() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx);
        let canvas = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0));
        // (rect, shown) of each face's label among these screen boxes, all with this name, with the pointer where it is
        let labels_of = |screen: &[Rect], name: Option<&str>, pointer: Option<Pos2>| -> Vec<(Rect, bool)> {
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
                    name: name.map(Into::into),
                    description: None,
                })
                .collect();
            let mut out = Vec::new();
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
                out = labels.iter().map(|l| l.as_ref().map_or((Rect::NOTHING, false), |l| (l.rect, l.shown))).collect();
            });
            output.textures_delta.clear();
            out
        };
        // a face in view near the right edge, and its name alone
        let seen = Rect::from_min_max(pos2(320.0, 150.0), pos2(370.0, 200.0));
        let alone = labels_of(&[seen], Some("Jane Doe"), None)[0];
        // one just past the right edge, one just below the view (whose name
        // above it would be in view), and one far away
        let off = [
            Rect::from_min_max(pos2(405.0, 140.0), pos2(455.0, 190.0)),
            Rect::from_min_max(pos2(150.0, 410.0), pos2(200.0, 460.0)),
            Rect::from_min_max(pos2(-300.0, -200.0), pos2(-250.0, -150.0)),
        ];
        let mut screen = vec![seen];
        screen.extend(off);
        let labels = labels_of(&screen, Some("Jane Doe"), None);
        assert_eq!(labels[0], alone, "the names out of view take no room from the one in view");
        for ((rect, shown), b) in labels.iter().zip(&screen).skip(1) {
            assert!(!(*shown && rect.intersects(canvas)), "the name of the face at {b:?} shows in view, at {rect:?}");
        }
        // nameless: with the pointer in view, near a face on each side of the view's edge, only the one in view invites
        // a name, where it would alone
        let (seen, off) = (Rect::from_min_max(pos2(350.0, 150.0), pos2(399.0, 200.0)), Rect::from_min_max(pos2(401.0, 150.0), pos2(450.0, 200.0)));
        let pointer = Some(pos2(399.5, 175.0));
        let alone = labels_of(&[seen], None, pointer)[0];
        assert!(alone.1, "the face in view invites a name");
        let labels = labels_of(&[off, seen], None, pointer);
        assert!(!labels[0].1, "the face out of view invites none");
        assert_eq!(labels[1], alone, "and takes no room from the one in view");
    }

    /// The line from a name away from its face is painted under every name, so it can't cross one out.
    #[test]
    fn a_line_to_a_face_lies_under_the_names() {
        // two faces as wide as the view, one right under the other: the upper one, last in the list, has no room
        // against it for its name
        let row = |y0: f64, y1: f64| lightcraft_geom::Rect { x0: 0.0, y0, x1: 1.0, y1 };
        let (_, mut frame) = loupe_of(vec![row(0.26, 0.4), row(0.02, 0.25)], Some("Jane"));
        frame(&[]);
        let shapes = frame(&[]).2;
        let lines = shapes.iter().rposition(|s| matches!(s, egui::Shape::LineSegment { .. })).expect("a line joins a name to its face");
        let names = shapes.iter().position(|s| matches!(s, egui::Shape::Text(_))).expect("the names are painted");
        assert!(lines < names, "the last line is shape {lines}, the first name shape {names}");
    }

    /// A face panned wholly out of view while its name is edited keeps its name box, with what is in it, but not its
    /// label or ✓, which a long name would bring into view. They are back when the face is.
    #[test]
    fn an_edited_name_out_of_view_keeps_only_its_name_box() {
        let long = "Anna Maria Margareta von Hohenzollern";
        let canvas = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0));
        let upright = lightcraft_pipeline::geometry::Frame::new(100, 100, &DevelopSettings::default(), true);
        let mut photo = lightcraft_catalog::Photo::new(
            lightcraft_catalog::PhotoId(1),
            lightcraft_catalog::Source::Demo { scene: 0 },
            "a.jpg",
            "JPEG",
            100,
            100,
            "2026-10-01T00:00:00",
        );
        // (at 180..220 px across until panned)
        let rect = lightcraft_geom::Rect { x0: 0.45, y0: 0.45, x1: 0.55, y1: 0.55 };
        photo.meta.regions = vec![lightcraft_meta::Region { rect, kind: lightcraft_meta::RegionKind::Face, name: None, description: None }];
        let guess = crate::panels::faces::Hint { suggestion: Some((long.into(), 0.9)), candidates: Vec::new() };
        let hints = crate::panels::faces::Hints { by_index: [(0, guess)].into_iter().collect() };
        let (label, check) = (egui::Id::unique("regionLabel:0"), egui::Id::unique("regionConfirm:0"));
        // panned just past the right edge, and just past the left one (where the ✓, at the label's right end, is in view)
        for pan in [225.0, -225.0] {
            let ctx = egui::Context::default();
            crate::theme::install_fonts(&ctx);
            crate::theme::apply(&ctx);
            crate::LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default()).install_framework(&ctx);
            let mut editing: Option<crate::state::NameEdit> = None;
            let mut frame = |pan: f32, events: &[egui::Event]| {
                let map = CanvasMap::new(&upright, canvas.translate(vec2(pan, 0.0)));
                let mut edit = None;
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(canvas), events: events.to_vec(), ..Default::default() }, |ui| {
                    egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                        let p = ui.painter_at(canvas);
                        let regions = RegionContext {
                            photo: &photo,
                            orient: lightcraft_geom::Orientation::Normal,
                            hints: Some(&hints),
                            people: &[],
                            setup: crate::panels::faces::Setup::Running,
                            movable: true,
                        };
                        edit = region_overlay(ui, &p, &map, &regions, &mut editing);
                    });
                });
                output.textures_delta.clear();
                (edit, editing.as_ref().map(|e| e.text.clone()))
            };
            let there = |id: egui::Id| ctx.read_response(id).is_some();
            frame(0.0, &[]);
            frame(0.0, &[]);
            // a click on the label opens the name box with the guess in it
            let at = ctx.read_response(label).expect("the label is there").rect.center();
            frame(0.0, &[egui::Event::PointerMoved(at)]);
            let [down, up] = click(at);
            frame(0.0, &[down]);
            frame(0.0, &[up]);
            assert_eq!(frame(0.0, &[]).1.as_deref(), Some(long), "the name box is open");
            // out of view: only the name box is left
            frame(pan, &[]);
            assert_eq!(frame(pan, &[]).1.as_deref(), Some(long), "panned by {pan}: the name box stays, with its text");
            assert!(!there(label), "panned by {pan}: no label");
            assert!(!there(check), "panned by {pan}: no ✓");
            // back in view, the ✓ is too; out again, the name box still takes Return
            frame(0.0, &[]);
            assert!(there(check), "back from {pan}: the ✓ is there again");
            frame(pan, &[]);
            let enter =
                egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
            let edits = [frame(pan, &[enter]).0, frame(pan, &[]).0];
            assert!(
                edits.iter().any(|e| matches!(e, Some(RegionEdit::Name(0, name)) if name == long)),
                "panned by {pan}: Return in the name box names the face"
            );
        }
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
        // A's invitation comes up with the pointer on A, then the pointer moves onto it
        labels_of(&[a, b], Some(a.center()));
        assert!(b.contains(pointer) && !a.expand(3.0).contains(pointer), "the pointer is on A's label, in B and not near A");
        let shown = labels_of(&[a, b], Some(pointer));
        assert_eq!(shown[0], label_a, "A's invitation is where it was");
        assert!(!shown[0].intersects(shown[1]), "{shown:?}");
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
