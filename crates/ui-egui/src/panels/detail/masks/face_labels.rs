//! Where the labels of face boxes go on the photo. A label goes against its face where it can, on any side of it, with
//! a caret pointing at the face; clear of the other labels and of the boxes' ×; off the other faces; and nearer its own
//! face than any other, so it is plain whose name it is. A label that can't go against its face is joined to it by a
//! line. The names are arranged together: the one with the fewest good places first, then each moves to a better place
//! the others leave free, or that others make room for by moving a little themselves.

use std::cell::Cell;

use egui::{Pos2, Rect, Vec2, pos2, vec2};

/// The side of its face a label is against.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::panels::detail) enum Side {
    Above,
    Below,
    Left,
    Right,
}

/// Where a label goes: its place, and the side of its face it is against (`None`: away from the face, joined to it by
/// a line).
#[derive(Clone, Copy, PartialEq, Debug)]
pub(in crate::panels::detail) struct Spot {
    pub rect: Rect,
    pub side: Option<Side>,
}

impl Spot {
    /// Where the caret along a label against its face points: at the face's middle, kept off the label's rounded ends.
    fn caret_at(&self, face: Rect, caret: f32) -> Option<Pos2> {
        let l = self.rect;
        let x = face.center().x.clamp(l.left() + caret + 4.0, (l.right() - caret - 4.0).max(l.left() + caret + 4.0));
        let y = face.center().y.clamp(l.top() + caret + 3.0, (l.bottom() - caret - 3.0).max(l.top() + caret + 3.0));
        Some(match self.side? {
            Side::Above | Side::Below => pos2(x, face.center().y),
            Side::Left | Side::Right => pos2(face.center().x, y),
        })
    }

    /// Whether a label against its face has its caret on the face.
    fn meets(&self, face: Rect, caret: f32) -> bool {
        let (l, at) = (self.rect, self.caret_at(face, caret));
        match (self.side, at) {
            (Some(Side::Above | Side::Below), Some(at)) => l.width() >= 2.0 * caret + 8.0 && face.x_range().contains(at.x),
            (Some(Side::Left | Side::Right), Some(at)) => l.height() >= 2.0 * caret + 6.0 && face.y_range().contains(at.y),
            _ => true,
        }
    }

    /// The caret from a label against its face to the face: its tip, then its base on the label.
    pub fn caret(&self, face: Rect, caret: f32) -> Option<[Pos2; 3]> {
        let (l, at) = (self.rect, self.caret_at(face, caret)?);
        Some(match self.side? {
            Side::Above => [pos2(at.x, face.top() - 1.0), pos2(at.x - caret, l.bottom() - 1.0), pos2(at.x + caret, l.bottom() - 1.0)],
            Side::Below => [pos2(at.x, face.bottom() + 1.0), pos2(at.x - caret, l.top() + 1.0), pos2(at.x + caret, l.top() + 1.0)],
            Side::Left => [pos2(face.left() - 1.0, at.y), pos2(l.right() - 1.0, at.y - caret), pos2(l.right() - 1.0, at.y + caret)],
            Side::Right => [pos2(face.right() + 1.0, at.y), pos2(l.left() + 1.0, at.y - caret), pos2(l.left() + 1.0, at.y + caret)],
        })
    }

    /// The line joining a label away from its face to the face: from the label's edge to the face's.
    pub fn leader(&self, face: Rect) -> Option<[Pos2; 2]> {
        if self.side.is_some() {
            return None;
        }
        let from = self.rect.clamp(face.center());
        let to = face.clamp(from);
        (from.distance(to) > 2.0).then_some([from, to])
    }

    /// The gap between the face and a label against it, which the pointer crosses on its way to the label.
    pub fn gap(&self, face: Rect) -> Option<Rect> {
        let l = self.rect;
        Some(match self.side? {
            Side::Above => Rect::from_x_y_ranges(l.x_range(), l.bottom()..=face.top()),
            Side::Below => Rect::from_x_y_ranges(l.x_range(), face.bottom()..=l.top()),
            Side::Left => Rect::from_x_y_ranges(l.right()..=face.left(), l.y_range()),
            Side::Right => Rect::from_x_y_ranges(face.right()..=l.left(), l.y_range()),
        })
    }
}

/// How far apart two rectangles are (0 when they touch or overlap).
fn apart(a: Rect, b: Rect) -> f32 {
    let dx = (a.left() - b.right()).max(b.left() - a.right()).max(0.0);
    let dy = (a.top() - b.bottom()).max(b.top() - a.bottom()).max(0.0);
    dx.hypot(dy)
}

/// How near a label looks to a face: how far apart they are, and how far off its middle the label is.
fn nearness(label: Rect, face: Rect) -> f32 {
    apart(label, face) + 0.35 * label.center().distance(face.center())
}

/// Whether the box `outer` holds most of the smaller `inner`: a person's box holds the face in it, and a face's box a
/// smaller face in front of it. Every place against `inner` is on or by `outer`, so neither tells its places apart.
fn holds(outer: Rect, inner: Rect) -> bool {
    outer.intersects(inner) && outer.area() > inner.area() && outer.intersect(inner).area() >= 0.75 * inner.area()
}

/// What a place costs the label of face `own` among `faces`: a side other than above, a slide off the face's middle,
/// lying over a face, lying nearer another face than its own (unless a line joins it to its own), and lying away from
/// its face. A box that [`holds`] the face costs nothing.
fn cost(spot: &Spot, own: usize, faces: &[Rect]) -> f32 {
    let (l, face) = (spot.rect, faces[own]);
    let mut cost = match spot.side {
        Some(Side::Above) => 0.0,
        Some(Side::Below) => 6.0,
        Some(Side::Left | Side::Right) => 14.0,
        None => 250.0 + apart(l, face),
    };
    cost += 0.1
        * match spot.side {
            Some(Side::Above | Side::Below) => (l.center().x - face.center().x).abs(),
            Some(Side::Left | Side::Right) => (l.center().y - face.center().y).abs(),
            None => 0.0,
        };
    let mine = nearness(l, face);
    for (j, f) in faces.iter().enumerate().filter(|(_, f)| !holds(**f, face)) {
        if l.intersects(*f) {
            cost += 1000.0 + 1000.0 * l.intersect(*f).area() / f.area().max(1.0);
        } else if j != own && spot.side.is_some() {
            let theirs = nearness(l, *f);
            if theirs < mine {
                cost += 180.0 + (mine - theirs);
            }
        }
    }
    cost
}

/// Every place against a side of `face` for a label of `size`: centred on the face, and slid to just past the edges of
/// what is in its way (`taken`, and `edges`: the faces, and what else a label may want to be beside) as far as its caret
/// still meets the face; in view and clear of `taken`.
fn against(face: Rect, size: Vec2, clip: Rect, taken: &[Rect], edges: &[Rect], caret: f32) -> Vec<Spot> {
    let c = face.center();
    let free = |l: &Rect| !taken.iter().any(|o| o.intersects(*l));
    let mut spots: Vec<Spot> = Vec::new();
    for side in [Side::Above, Side::Below, Side::Left, Side::Right] {
        let min = match side {
            Side::Above => pos2(c.x - size.x / 2.0, face.top() - caret - size.y),
            Side::Below => pos2(c.x - size.x / 2.0, face.bottom() + caret),
            Side::Left => pos2(face.left() - caret - size.x, c.y - size.y / 2.0),
            Side::Right => pos2(face.right() + caret, c.y - size.y / 2.0),
        };
        let base = Rect::from_min_size(min, size);
        let along_x = matches!(side, Side::Above | Side::Below);
        // the slides: none, into view, and to just past each edge of what lies in the label's row (or column), touching
        // it included, as `free` counts a touching edge as in the way
        let mut by: Vec<f32> = if along_x {
            vec![0.0, clip.left() - base.left(), clip.right() - base.right()]
        } else {
            vec![0.0, clip.top() - base.top(), clip.bottom() - base.bottom()]
        };
        for o in taken.iter().chain(edges) {
            if along_x && o.top() <= base.bottom() && o.bottom() >= base.top() {
                by.extend([o.left() - 2.0 - base.right(), o.right() + 2.0 - base.left()]);
            } else if !along_x && o.left() <= base.right() && o.right() >= base.left() {
                by.extend([o.top() - 2.0 - base.bottom(), o.bottom() + 2.0 - base.top()]);
            }
        }
        by.sort_by(|a, b| a.abs().total_cmp(&b.abs()));
        by.dedup();
        for by in by {
            let rect = base.translate(if along_x { vec2(by, 0.0) } else { vec2(0.0, by) });
            let spot = Spot { rect, side: Some(side) };
            if clip.contains_rect(rect) && spot.meets(face, caret) && free(&rect) && !spots.contains(&spot) {
                spots.push(spot);
            }
        }
    }
    spots
}

/// The places away from `face`, for when none against it is free: from above it and from below it, each stepped up or
/// down past the labels in the way, and past those and the `faces` (the cost then takes the nearest that covers no
/// face). With no free place in view, one in view over the others.
fn away(face: Rect, size: Vec2, clip: Rect, taken: &[Rect], faces: &[Rect], caret: f32) -> Vec<Spot> {
    let left = (face.center().x - size.x / 2.0).clamp(clip.left(), (clip.right() - size.x).max(clip.left()));
    let above = Rect::from_min_size(pos2(left, face.top() - caret - size.y), size);
    let below = Rect::from_min_size(pos2(left, face.bottom() + caret), size);
    let free = |l: &Rect| !taken.iter().any(|o| o.intersects(*l));
    // (moved into view first, so the labels in its way are the ones where it will be)
    let into_view = |l: Rect| l.translate(vec2(0.0, l.top().clamp(clip.top(), (clip.bottom() - size.y).max(clip.top())) - l.top()));
    let with_faces: Vec<Rect> = taken.iter().chain(faces.iter().filter(|f| !holds(**f, face))).copied().collect();
    let shift = |start: Rect, down: bool, past: &[Rect]| {
        let mut label = into_view(start);
        for _ in 0..past.len() {
            let hit = past.iter().filter(|o| o.intersects(label));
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
    let tries = [taken, &with_faces]
        .into_iter()
        .flat_map(|past| [shift(above, false, past), shift(above, true, past), shift(below, true, past), shift(below, false, past)]);
    let spots: Vec<Spot> = tries.into_iter().filter(|l| inside(l) && free(l)).map(|rect| Spot { rect, side: None }).collect();
    let start = if above.top() >= clip.top() { above } else { below };
    if spots.is_empty() { vec![Spot { rect: into_view(shift(start, true, taken)), side: None }] } else { spots }
}

/// The best place for the label of `size` of face `own` among `faces`, clear of `taken`, and what it costs.
fn best(own: usize, size: Vec2, faces: &[Rect], clip: Rect, taken: &[Rect], caret: f32) -> (Spot, f32) {
    let face = faces[own];
    let mut spots = against(face, size, clip, taken, faces, caret);
    spots.extend(away(face, size, clip, taken, faces, caret));
    let free = |l: &Rect| !taken.iter().any(|o| o.intersects(*l));
    spots
        .into_iter()
        .map(|s| (s, cost(&s, own, faces) + if free(&s.rect) { 0.0 } else { 10_000.0 }))
        .reduce(|a, b| if b.1 < a.1 { b } else { a })
        .unwrap_or((Spot { rect: Rect::from_min_size(face.min, size), side: None }, f32::INFINITY))
}

/// Where one label goes, by its face, clear of `taken`: an invitation to name a face, which comes and goes with the
/// pointer and moves no name.
pub(in crate::panels::detail) fn place_label(face: Rect, size: Vec2, clip: Rect, taken: &[Rect], caret: f32) -> Spot {
    best(0, size, &[face], clip, taken, caret).0
}

/// The most work the names may do in all to make room for each other, in names compared with faces: enough for any
/// group whose names fit by their faces, and little enough that a denser crowd keeps up with a pan or zoom, which
/// arranges the names each frame. Names still in a poor place then stay there, clear of the others.
const ROOM_WORK: usize = 2_000_000;

/// The names being arranged: (face index, label size) among `faces`, in view in `clip` and clear of `fixed`.
struct Names<'a> {
    faces: &'a [Rect],
    names: &'a [(usize, Vec2)],
    clip: Rect,
    fixed: &'a [Rect],
    caret: f32,
    /// How much more work [`Self::made_room`] may do (see [`ROOM_WORK`]).
    room_work: Cell<usize>,
}

impl Names<'_> {
    /// What is taken for the name `but`: the fixed places and the other names'.
    fn taken(&self, spots: &[Option<Spot>], but: usize) -> Vec<Rect> {
        let others = spots.iter().enumerate().filter(|(k, _)| *k != but).filter_map(|(_, s)| s.map(|s| s.rect));
        self.fixed.iter().copied().chain(others).collect()
    }

    /// The best place for the name `k` with `taken` taken, and what it costs.
    fn best(&self, k: usize, taken: &[Rect]) -> (Spot, f32) {
        let (own, size) = self.names[k];
        best(own, size, self.faces, self.clip, taken, self.caret)
    }

    /// What the name `k`'s place costs, lying over another name counting as much as anything can.
    fn cost_in(&self, spots: &[Option<Spot>], k: usize) -> f32 {
        spots[k].map_or(f32::INFINITY, |now| cost(&now, self.names[k].0, self.faces) + self.cost_over(spots, k, now.rect))
    }

    /// What it costs the name `k` at `rect` to lie over a fixed place or another name.
    fn cost_over(&self, spots: &[Option<Spot>], k: usize, rect: Rect) -> f32 {
        let over = self.fixed.iter().any(|o| o.intersects(rect))
            || spots.iter().enumerate().any(|(j, s)| j != k && s.is_some_and(|s| s.rect.intersects(rect)));
        if over { 10_000.0 } else { 0.0 }
    }

    /// What the placed names' places cost, those that are where they are in `known` at the cost given there. A name not
    /// placed yet (a second name in the way while the first makes room) counts the same before and after a move, so it
    /// is left out rather than making both totals infinite.
    fn total(&self, spots: &[Option<Spot>], known: &[(Option<Spot>, f32)]) -> f32 {
        let placed = spots.iter().zip(known).enumerate().filter_map(|(k, (s, known))| s.map(|s| (k, s, known)));
        placed
            .map(|(k, s, (was, cost_was))| {
                let c = if *was == Some(s) { *cost_was } else { cost(&s, self.names[k].0, self.faces) };
                c + self.cost_over(spots, k, s.rect)
            })
            .sum()
    }

    /// For the name `k` in a poor place: the names arranged with it in a better place where up to two others are, those
    /// moved to where they then do best (making room in turn, `depth` more times, when that is poor), when all the
    /// names then cost less than before; the best such arrangement.
    fn made_room(&self, spots: &[Option<Spot>], k: usize, depth: u8) -> Option<Vec<Option<Spot>>> {
        let (own, size) = self.names[k];
        let before = self.cost_in(spots, k);
        // (slid past the other names' edges too, so a place just beside one is tried)
        let edges: Vec<Rect> =
            self.faces.iter().copied().chain(spots.iter().enumerate().filter(|(j, _)| *j != k).filter_map(|(_, s)| s.map(|s| s.rect))).collect();
        let mut tries: Vec<(Spot, f32)> = against(self.faces[own], size, self.clip, self.fixed, &edges, self.caret)
            .into_iter()
            .map(|s| (s, cost(&s, own, self.faces)))
            .filter(|(_, c)| c + 0.5 < before)
            .collect();
        tries.sort_by(|a, b| a.1.total_cmp(&b.1));
        // (what the names cost where they are, as a trial moves only a few of them)
        let known: Vec<(Option<Spot>, f32)> =
            spots.iter().zip(self.names).map(|(s, (own, _))| (*s, s.map_or(0.0, |s| cost(&s, *own, self.faces)))).collect();
        let was = self.total(spots, &known);
        let mut found: Option<(Vec<Option<Spot>>, f32)> = None;
        for (spot, _) in tries {
            let blockers: Vec<usize> = (0..spots.len()).filter(|&j| j != k && spots[j].is_some_and(|o| o.rect.intersects(spot.rect))).collect();
            if blockers.is_empty() || blockers.len() > 2 {
                continue;
            }
            let Some(left) = self.room_work.get().checked_sub(self.names.len() * self.faces.len()) else { break };
            self.room_work.set(left);
            let mut trial = spots.to_vec();
            trial[k] = Some(spot);
            blockers.iter().for_each(|&j| trial[j] = None);
            for &j in &blockers {
                trial[j] = Some(self.best(j, &self.taken(&trial, j)).0);
                if depth > 0
                    && self.cost_in(&trial, j) >= 50.0
                    && let Some(further) = self.made_room(&trial, j, depth - 1)
                {
                    trial = further;
                }
            }
            let now = self.total(&trial, &known);
            if now + 0.5 < was && found.as_ref().is_none_or(|(_, f)| now < *f) {
                found = Some((trial, now));
            }
        }
        found.map(|(t, _)| t)
    }
}

/// Where the names go: `names` are (face index, label size) among `faces`, each clear of `fixed` and of the others.
pub(in crate::panels::detail) fn arrange(faces: &[Rect], names: &[(usize, Vec2)], clip: Rect, fixed: &[Rect], caret: f32) -> Vec<Spot> {
    let n = Names { faces, names, clip, fixed, caret, room_work: Cell::new(ROOM_WORK) };
    // the names with the fewest good places by their faces go first, so the others don't take them
    let good = |k: usize| {
        let (own, size) = names[k];
        against(faces[own], size, clip, fixed, faces, caret).iter().filter(|s| cost(s, own, faces) < 100.0).count()
    };
    let mut order: Vec<usize> = (0..names.len()).collect();
    order.sort_by_cached_key(|&k| (good(k), k));
    let mut spots: Vec<Option<Spot>> = vec![None; names.len()];
    for &k in &order {
        spots[k] = Some(n.best(k, &n.taken(&spots, k)).0);
    }
    // then each moves to a better place the others have left free, or one that the names there make room for by moving
    // themselves (when the two or three together then cost less), until none does
    for _ in 0..3 {
        let mut moved = false;
        for &k in &order {
            let now = n.cost_in(&spots, k);
            let (spot, c) = n.best(k, &n.taken(&spots, k));
            if c + 0.5 < now {
                spots[k] = Some(spot);
                moved = true;
            } else if now >= 50.0
                && let Some(better) = n.made_room(&spots, k, 1)
            {
                spots = better;
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
    spots.into_iter().map(|s| s.unwrap_or(Spot { rect: Rect::NOTHING, side: None })).collect()
}

/// [`arrange`], kept from the last pass while nothing it depends on has changed, since a pointer move redraws the
/// overlay without moving a name.
pub(in crate::panels::detail) fn arranged(
    ctx: &egui::Context,
    faces: &[Rect],
    names: &[(usize, Vec2)],
    clip: Rect,
    fixed: &[Rect],
    caret: f32,
) -> Vec<Spot> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let rect_bits = |r: &Rect| [r.min.x, r.min.y, r.max.x, r.max.y].map(f32::to_bits);
    faces.iter().map(rect_bits).for_each(|b| b.hash(&mut h));
    names.iter().for_each(|(i, s)| (i, s.x.to_bits(), s.y.to_bits()).hash(&mut h));
    (rect_bits(&clip), fixed.iter().map(rect_bits).collect::<Vec<_>>(), caret.to_bits()).hash(&mut h);
    let inputs = h.finish();
    let key = egui::Id::unique("face-label-spots");
    if let Some((was, spots)) = ctx.data(|d| d.get_temp::<(u64, Vec<Spot>)>(key))
        && was == inputs
    {
        return spots;
    }
    let spots = arrange(faces, names, clip, fixed, caret);
    ctx.data_mut(|d| d.insert_temp(key, (inputs, spots.clone())));
    spots
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIP: Rect = Rect { min: pos2(0.0, 0.0), max: pos2(1000.0, 700.0) };

    /// Every label against its face: its caret on the face.
    fn meets_all(faces: &[Rect], names: &[(usize, Vec2)], spots: &[Spot]) -> bool {
        names.iter().zip(spots).all(|((own, _), s)| s.side.is_some() && s.meets(faces[*own], 5.0))
    }

    /// A class photo's rows: faces 60 px apart with labels wider than that. No label covers another or a face, each is
    /// against its own face, and none is nearer another face than its own.
    #[test]
    fn names_in_a_crowd_stay_clear_and_plain() {
        let mut faces = Vec::new();
        for (row, y) in [(0, 120.0), (1, 260.0), (2, 400.0)] {
            for col in 0..8 {
                let x = 100.0 + col as f32 * 110.0 + if row == 1 { 55.0 } else { 0.0 };
                faces.push(Rect::from_min_size(pos2(x, y), vec2(56.0, 64.0)));
            }
        }
        let names: Vec<(usize, Vec2)> = (0..faces.len()).map(|i| (i, vec2(if i % 3 == 0 { 170.0 } else { 120.0 }, 30.0))).collect();
        let spots = arrange(&faces, &names, CLIP, &[], 5.0);
        let mut wrong = Vec::new();
        for (k, s) in spots.iter().enumerate() {
            if spots.iter().enumerate().any(|(j, o)| j != k && o.rect.intersects(s.rect)) {
                wrong.push((k, "covers a label"));
            }
            if faces.iter().any(|f| f.intersects(s.rect)) {
                wrong.push((k, "covers a face"));
            }
            if !CLIP.contains_rect(s.rect) {
                wrong.push((k, "out of view"));
            }
            if s.side.is_some() && faces.iter().enumerate().any(|(j, f)| j != k && nearness(s.rect, *f) < nearness(s.rect, faces[k])) {
                wrong.push((k, "nearer another face"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:?}");
        assert!(meets_all(&faces, &names, &spots), "{spots:?}");
    }

    /// Two faces side by side, close, under a third whose label takes the room above them: the two names go where
    /// each is plainly its own face's, not one of them over the other face.
    #[test]
    fn a_name_is_not_put_nearer_a_neighbour() {
        let left = Rect::from_min_size(pos2(400.0, 300.0), vec2(56.0, 64.0));
        let right = Rect::from_min_size(pos2(500.0, 300.0), vec2(56.0, 64.0));
        let names = [(0, vec2(200.0, 30.0)), (1, vec2(200.0, 30.0))];
        let spots = arrange(&[left, right], &names, CLIP, &[], 5.0);
        for (k, s) in spots.iter().enumerate() {
            let (mine, theirs) = ([left, right][k], [left, right][1 - k]);
            assert!(nearness(s.rect, mine) < nearness(s.rect, theirs), "{k}: {s:?}");
        }
        assert!(!spots[0].rect.intersects(spots[1].rect));
    }

    /// A name whose only place against its face is where a neighbour's name is gets it, the neighbour's name moving a
    /// little along its own face to make room (as when a name would fit between two others if one of them slid over).
    #[test]
    fn a_neighbour_makes_room_for_a_name() {
        let patrik = Rect::from_min_size(pos2(300.0, 300.0), vec2(56.0, 64.0));
        let jimmy = Rect::from_min_size(pos2(460.0, 300.0), vec2(56.0, 64.0));
        // nothing above them, and everything right of Jimmy taken
        let fixed = [Rect::from_min_max(pos2(0.0, 0.0), pos2(1000.0, 298.0)), Rect::from_min_max(pos2(520.0, 298.0), pos2(1000.0, 700.0))];
        let names = [(0, vec2(120.0, 30.0)), (1, vec2(120.0, 30.0))];
        let spots = arrange(&[patrik, jimmy], &names, CLIP, &fixed, 5.0);
        assert!(!spots[0].rect.intersects(spots[1].rect), "{spots:?}");
        assert!(!fixed.iter().any(|f| spots.iter().any(|s| f.intersects(s.rect))), "{spots:?}");
        assert!(meets_all(&[patrik, jimmy], &names, &spots), "both against their faces: {spots:?}");
        assert!(!spots.iter().any(|s| [patrik, jimmy].iter().any(|f| f.intersects(s.rect))), "{spots:?}");
    }

    /// Three faces in a row with no room above them, the right one reaching lower, and their names too wide to all go
    /// under their faces (from a class photo where one went to the top of the photo): each goes against its face or
    /// just under the names there, joined by a line, never far from it, and none covers a face or another name.
    #[test]
    fn names_in_a_tight_row_stay_near_their_faces() {
        let faces = [
            Rect::from_min_max(pos2(133.0, 573.0), pos2(273.0, 740.0)),
            Rect::from_min_max(pos2(320.0, 558.0), pos2(452.0, 716.0)),
            Rect::from_min_max(pos2(522.0, 578.0), pos2(658.0, 742.0)),
        ];
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(804.0, 1096.0));
        // the row above, and a name at the left
        let fixed = [Rect::from_min_max(pos2(0.0, 0.0), pos2(804.0, 556.0)), Rect::from_min_max(pos2(0.0, 711.0), pos2(130.0, 768.0))];
        let names = [(0, vec2(246.0, 57.0)), (1, vec2(235.0, 57.0)), (2, vec2(222.0, 57.0))];
        let spots = arrange(&faces, &names, clip, &fixed, 5.0);
        for (k, s) in spots.iter().enumerate() {
            assert!(!faces.iter().any(|f| f.intersects(s.rect)) && !fixed.iter().any(|f| f.intersects(s.rect)), "{k}: {s:?}");
            assert!(!spots.iter().enumerate().any(|(j, o)| j != k && o.rect.intersects(s.rect)), "{k}: {s:?}");
            assert!(apart(s.rect, faces[k]) < 2.0 * 57.0, "{k}: {s:?} is far from its face");
            assert!(s.side.is_some_and(|_| s.meets(faces[k], 5.0)) || s.leader(faces[k]).is_some(), "{k}: {s:?}");
        }
    }

    /// A face inside a bigger box (a person's, or a bigger face's behind it) keeps its name against it, though every
    /// place there is on the bigger box, also when it sticks out of that box a little; the bigger box's own name is
    /// off the face.
    #[test]
    fn a_face_inside_a_bigger_box_keeps_its_name() {
        let bigger = Rect::from_min_max(pos2(300.0, 200.0), pos2(600.0, 600.0));
        for top in [380.0, 215.0, 190.0] {
            let face = Rect::from_min_size(pos2(420.0, top), vec2(56.0, 64.0));
            let faces = [bigger, face];
            let names = [(0, vec2(120.0, 30.0)), (1, vec2(120.0, 30.0))];
            let spots = arrange(&faces, &names, CLIP, &[], 5.0);
            assert!(meets_all(&faces, &names, &spots), "face at {top}: {spots:?}");
            assert!(!spots[0].rect.intersects(spots[1].rect) && !spots[0].rect.intersects(face), "face at {top}: {spots:?}");
        }
    }

    /// A name that can't go against its face goes to the nearest free place, below the names in its way when that is
    /// nearer than above them.
    #[test]
    fn a_name_away_from_its_face_goes_to_the_nearest_free_place() {
        let face = Rect::from_min_size(pos2(400.0, 300.0), vec2(100.0, 120.0));
        // names close under the face and a little above it, and nothing free beside it
        let taken = [
            Rect::from_min_max(pos2(200.0, 424.0), pos2(700.0, 460.0)),
            Rect::from_min_max(pos2(200.0, 150.0), pos2(700.0, 296.0)),
            Rect::from_min_max(pos2(0.0, 296.0), pos2(398.0, 424.0)),
            Rect::from_min_max(pos2(502.0, 296.0), pos2(1000.0, 424.0)),
        ];
        let s = place_label(face, vec2(150.0, 30.0), CLIP, &taken, 5.0);
        assert!(s.side.is_none() && s.rect.top() > face.bottom(), "{s:?} is below the face, under the names there");
    }

    /// Something that only touches the row above a face edge-on (as `Rect::intersects` counts) is slid past like
    /// anything else in the way, so the label stays above its face rather than going below it.
    #[test]
    fn a_label_slides_past_what_touches_its_row() {
        let face = Rect::from_min_max(pos2(180.0, 100.0), pos2(220.0, 140.0));
        // its bottom edge is on the top of the face, where the label's bottom would be
        let touching = Rect::from_min_max(pos2(175.0, 95.0), pos2(195.0, 95.0 + 20.0));
        let s = place_label(face, vec2(100.0, 28.0), CLIP, &[touching], 5.0);
        assert_eq!(s.side, Some(Side::Above), "{s:?}");
        assert!(!s.rect.intersects(touching) && s.meets(face, 5.0), "{s:?}");
    }

    /// A name that must go away from its face steps past a neighbour's face as well as past names, to the free row
    /// beyond it, rather than covering that face.
    #[test]
    fn a_name_away_from_its_face_steps_past_other_faces() {
        // two faces as wide as the view, one right under the other, so there is no room beside either
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 400.0));
        let faces = [Rect::from_min_max(pos2(0.0, 10.0), pos2(400.0, 100.0)), Rect::from_min_max(pos2(0.0, 101.0), pos2(400.0, 150.0))];
        let spots = arrange(&faces, &[(0, vec2(100.0, 28.0))], clip, &[], 5.0);
        assert!(!faces.iter().any(|f| f.intersects(spots[0].rect)) && clip.contains_rect(spots[0].rect), "{spots:?}");
        assert!(spots[0].leader(faces[0]).is_some(), "{spots:?}");
    }

    /// A neighbour still makes room while another name is not placed yet, as when two names are in the way and the
    /// first one moved has to make room in turn.
    #[test]
    fn a_neighbour_makes_room_while_another_name_waits() {
        let patrik = Rect::from_min_size(pos2(300.0, 300.0), vec2(56.0, 64.0));
        let jimmy = Rect::from_min_size(pos2(460.0, 300.0), vec2(56.0, 64.0));
        let waiting = Rect::from_min_size(pos2(800.0, 600.0), vec2(56.0, 64.0));
        let faces = [patrik, jimmy, waiting];
        let fixed = [Rect::from_min_max(pos2(0.0, 0.0), pos2(1000.0, 298.0)), Rect::from_min_max(pos2(520.0, 298.0), pos2(1000.0, 500.0))];
        // (Patrik's name as it is alone, centred under his face, leaves too little room under Jimmy's)
        let names = [(0, vec2(160.0, 30.0)), (1, vec2(120.0, 30.0)), (2, vec2(120.0, 30.0))];
        let n = Names { faces: &faces, names: &names, clip: CLIP, fixed: &fixed, caret: 5.0, room_work: Cell::new(ROOM_WORK) };
        // Patrik's name where it does best alone, Jimmy's where it then can go, and the third not placed yet
        let mut spots: Vec<Option<Spot>> = vec![None; 3];
        spots[0] = Some(n.best(0, &n.taken(&spots, 0)).0);
        spots[1] = Some(n.best(1, &n.taken(&spots, 1)).0);
        assert!(spots[1].is_some_and(|s| s.side.is_none()), "Jimmy's name has to go away: {spots:?}");
        let room = n.made_room(&spots, 1, 0).expect("Patrik's name makes room");
        assert!(room[1].is_some_and(|s| s.meets(jimmy, 5.0) && s.side.is_some()), "{room:?}");
        assert!(room[2].is_none(), "the waiting name is left as it was");
    }

    /// A name with no room against its face goes away from it, joined to it by a line from the label's edge to the
    /// face's.
    #[test]
    fn a_name_away_from_its_face_is_joined_to_it() {
        let face = Rect::from_min_size(pos2(470.0, 330.0), vec2(56.0, 64.0));
        // everything around the face is taken
        let ring = [
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1000.0, 328.0)),
            Rect::from_min_max(pos2(0.0, 396.0), pos2(1000.0, 520.0)),
            Rect::from_min_max(pos2(0.0, 328.0), pos2(468.0, 396.0)),
            Rect::from_min_max(pos2(528.0, 328.0), pos2(1000.0, 396.0)),
        ];
        let spots = arrange(&[face], &[(0, vec2(150.0, 30.0))], CLIP, &ring, 5.0);
        let s = spots[0];
        assert!(s.side.is_none() && !ring.iter().any(|r| r.intersects(s.rect)) && !s.rect.intersects(face), "{s:?}");
        let [from, to] = s.leader(face).expect("a line joins it");
        assert!(s.rect.expand(0.5).contains(from) && face.expand(0.5).contains(to));
    }

    /// A label against the left or right of its face has its caret on the face and its gap between them.
    #[test]
    fn a_label_beside_its_face_points_at_it() {
        let face = Rect::from_min_size(pos2(470.0, 330.0), vec2(56.0, 64.0));
        // above and below are taken
        let taken = [Rect::from_min_max(pos2(0.0, 0.0), pos2(1000.0, 328.0)), Rect::from_min_max(pos2(0.0, 396.0), pos2(1000.0, 700.0))];
        let s = place_label(face, vec2(120.0, 30.0), CLIP, &taken, 5.0);
        assert!(matches!(s.side, Some(Side::Left | Side::Right)), "{s:?}");
        let [tip, ..] = s.caret(face, 5.0).expect("a caret");
        assert!(face.expand(1.5).contains(tip) && face.y_range().contains(tip.y));
        let gap = s.gap(face).expect("a gap");
        assert!(!gap.intersects(face.shrink(1.0)) && !gap.intersects(s.rect.shrink(1.0)));
    }
}
