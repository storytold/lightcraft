//! Tiles that keep their places when their list is sorted again: the Unnamed faces of the People view, and More on a
//! person's page.
//!
//! Naming or confirming a face changes what is suggested for the others, and the engine's order with it. A click is
//! aimed at a place on the screen, so the faces on screen stay where they are, the face after one that leaves moves into
//! its place, and everything out of sight is in the new order.

use std::collections::{HashMap, HashSet};

use lightcraft_geom::Rect;

/// Where a list lies on the screen, as last drawn: how many tiles are wholly above the window and how many are at least
/// partly in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    pub above: usize,
    pub on_screen: usize,
}

/// What tells a face apart from one list to the next: its photo, a box of its own (as bits) and which of the photo's
/// faces with that very box it is. Not its region index: removing a box renumbers the later regions of the photo, and a
/// tile must stay with its face.
type Spot = (u64, [u64; 4], usize);

/// A face by its photo and its own box (as bits), for what is remembered of it while boxes of the photo come and go.
pub fn own_box(photo: u64, r: &Rect) -> (u64, [u64; 4]) {
    (photo, [r.x0.to_bits(), r.y0.to_bits(), r.x1.to_bits(), r.y1.to_bits()])
}

/// A face that left its place (named, or its box removed) and the face that came after it then: an undo that brings it
/// back puts it before that face again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Left {
    face: Spot,
    next: Option<Spot>,
}

/// What is remembered of a list while it is looked at: where it lay on the screen when last drawn, and the faces that
/// left. A list that was not drawn in the previous egui pass, or is another one, is looked at anew: nothing of it is on
/// the screen, so it is shown in the engine's order.
#[derive(Clone, Debug, Default)]
pub struct Seen {
    of: String,
    pass: u64,
    pub shown: Option<Shown>,
    pub left: Vec<Left>,
    /// The list was put on the screen by [`keep_places`] during this visit, so it need not be in the engine's order.
    pub kept: bool,
    /// Where on the screen the list started when faces of it were last in view, and how many it had. Kept once its last
    /// face has left, for as long as the place where they were is not below the window.
    held: Option<(f32, usize)>,
}

impl Seen {
    /// The list `of` is drawn in egui pass `pass`. Whether the caller must drop the list it still has: this is a new
    /// visit, and during the last one faces kept their places in that list.
    #[must_use]
    pub fn visit(&mut self, of: &str, pass: u64) -> bool {
        let mut stale = false;
        if pass > self.pass.saturating_add(1) || self.of != of {
            stale = self.kept;
            *self = Seen { of: of.to_string(), ..Seen::default() };
        }
        self.pass = pass;
        stale
    }

    /// The tiles `first..end` of `count` are at least partly in the window. The list starts at `top` on the screen, and
    /// `below` says that this is below the window.
    pub fn see(&mut self, first: usize, end: usize, count: usize, top: f32, below: bool) {
        let above = first.min(count);
        let on_screen = end.min(count).saturating_sub(above);
        self.shown = Some(Shown { above, on_screen });
        if on_screen > 0 {
            self.held = Some((top, count));
        } else if count > 0 || below {
            self.held = None;
        }
    }

    /// Whether the list is being looked at: faces of it are in view, or were when the last one left.
    pub fn in_view(&self) -> bool {
        self.held.is_some()
    }

    /// The list was empty when last drawn and has `count` faces now, those that left among them (an undo): where on the
    /// screen it started when they were last in view.
    pub fn back_at(&self, count: usize) -> Option<f32> {
        let emptied = self.shown.is_some_and(|shown| shown.on_screen == 0);
        self.held.filter(|(_, had)| emptied && count >= *had).map(|(top, _)| top)
    }
}

/// How many faces that left are remembered for an undo: as many as `faces.unnamed` lists, since they can all be named at
/// once.
const LEFT_KEPT: usize = 600;

fn spots<T>(faces: &[T], at: &impl Fn(&T) -> (u64, Rect)) -> Vec<Spot> {
    let mut seen: HashMap<(u64, [u64; 4]), usize> = HashMap::new();
    faces
        .iter()
        .map(|f| {
            let (photo, r) = at(f);
            let key = own_box(photo, &r);
            let nth = seen.entry(key).or_insert(0);
            *nth += 1;
            (key.0, key.1, *nth - 1)
        })
        .collect()
}

/// The list `new` (in the engine's order) as it is put on the screen over `old`, the list shown now, of which `shown`
/// lies on the screen. `at` gives a face's photo and a box of its own.
/// - The faces at least partly in view keep their places and their order, with what the new list says of them.
/// - When faces in view leave, the faces that followed them in `old` move up into the places freed, those below the
///   window too: the face after one that left takes its place.
/// - The same number of faces as before stays above them.
/// - Every other place, above and below, is filled from the new order.
/// - A face that comes back (an undo) goes back before the face that came after it when it left, when that one is kept
///   in view. `left` remembers the faces that left; when none are left in the list, also those above the window, so that
///   an undo brings the whole list back as it was.
pub fn keep_places<T: Clone>(old: &[T], new: Vec<T>, at: impl Fn(&T) -> (u64, Rect), shown: Shown, left: &mut Vec<Left>) -> Vec<T> {
    let (old_spots, new_spots) = (spots(old, &at), spots(&new, &at));
    let (start, end) = if new.is_empty() {
        (0, old.len())
    } else {
        let start = shown.above.min(old.len());
        (start, start.saturating_add(shown.on_screen).min(old.len()))
    };
    let holder: HashMap<Spot, usize> = new_spots.iter().enumerate().map(|(i, spot)| (*spot, i)).collect();
    let mut taken: HashSet<usize> = HashSet::new();
    let mut kept: Vec<(Spot, T)> = Vec::new();
    // (past the window, only as many as fill the places that faces in view left)
    for (n, spot) in old_spots.iter().enumerate().skip(start) {
        if n >= end && kept.len() >= end - start {
            break;
        }
        match holder.get(spot).and_then(|i| Some((*i, new.get(*i)?))) {
            Some((i, face)) => {
                taken.insert(i);
                kept.push((*spot, face.clone()));
            }
            None => left.push(Left { face: *spot, next: old_spots.get(n + 1).copied() }),
        }
    }
    // (the last that left first, so that several that left together come back in their order)
    let before: HashSet<Spot> = old_spots.iter().copied().collect();
    for i in (0..left.len()).rev() {
        let Some(gone) = left.get(i).copied() else { continue };
        let back = holder.get(&gone.face).copied().filter(|j| !taken.contains(j) && !before.contains(&gone.face));
        let Some((j, face)) = back.and_then(|j| Some((j, new.get(j)?))) else { continue };
        left.remove(i);
        let place = match gone.next {
            Some(next) => kept.iter().position(|(spot, _)| *spot == next),
            None => Some(kept.len()),
        };
        if let Some(place) = place {
            kept.insert(place, (gone.face, face.clone()));
            taken.insert(j);
        }
    }
    if left.len() > LEFT_KEPT {
        left.drain(..left.len() - LEFT_KEPT);
    }
    let mut faces: Vec<T> = new.into_iter().enumerate().filter(|(i, _)| !taken.contains(i)).map(|(_, face)| face).collect();
    let below = faces.split_off(start.min(faces.len()));
    faces.extend(kept.into_iter().map(|(_, face)| face));
    faces.extend(below);
    faces
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A face: its photo, and something the list says of it that may change.
    type Face = (u64, &'static str);

    fn at(face: &Face) -> (u64, Rect) {
        (face.0, Rect { x0: 0.1, y0: 0.1, x1: 0.2, y1: 0.2 })
    }

    fn faces(photos: &[u64]) -> Vec<Face> {
        photos.iter().map(|p| (*p, "")).collect()
    }

    fn photos(list: &[Face]) -> Vec<u64> {
        list.iter().map(|f| f.0).collect()
    }

    #[test]
    fn the_faces_in_view_stay_and_the_rest_is_in_the_new_order() {
        let old = faces(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let new: Vec<Face> = [8, 7, 6, 5, 4, 3, 2, 1].iter().map(|p| (*p, "new")).collect();
        let shown = Shown { above: 2, on_screen: 3 };
        let placed = keep_places(&old, new, at, shown, &mut Vec::new());
        assert_eq!(
            photos(&placed),
            [8, 7, 3, 4, 5, 6, 2, 1],
            "3, 4 and 5 where they were, two faces above them, the others as the new list has them"
        );
        assert!(placed.iter().all(|f| f.1 == "new"), "every face is as the new list says");
    }

    #[test]
    fn the_face_after_one_that_left_takes_its_place_from_below_the_window_too() {
        let old = faces(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let shown = Shown { above: 2, on_screen: 3 };
        // 4 is named; the engine now lists 7 first
        let placed = keep_places(&old, faces(&[7, 1, 2, 3, 5, 6, 8]), at, shown, &mut Vec::new());
        assert_eq!(photos(&placed)[2..5], [3, 5, 6], "5 moved into the place of 4, and 6 came into view after it");
        assert_eq!(photos(&placed)[..2], [7, 1], "two faces are above, as before");
        // every face in view is named at once: the next ones fill the window
        let placed = keep_places(&old, faces(&[1, 2, 6, 7, 8]), at, shown, &mut Vec::new());
        assert_eq!(photos(&placed), [1, 2, 6, 7, 8]);
    }

    #[test]
    fn an_undo_puts_a_face_back_where_it_was() {
        let old = faces(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let shown = Shown { above: 2, on_screen: 3 };
        let mut left = Vec::new();
        let without = keep_places(&old, faces(&[1, 2, 3, 5, 6, 7, 8]), at, shown, &mut left);
        assert_eq!(photos(&without), [1, 2, 3, 5, 6, 7, 8]);
        // undone: the engine lists 4 somewhere else now
        let back = keep_places(&without, faces(&[4, 8, 7, 6, 5, 3, 2, 1]), at, shown, &mut left);
        assert_eq!(photos(&back)[2..5], [3, 4, 5], "4 is back between 3 and 5");
        assert!(left.is_empty());
        // a face that is new to the list, and left nothing, takes its place in the new order
        let found = keep_places(&old, faces(&[9, 1, 2, 3, 4, 5, 6, 7, 8]), at, shown, &mut left);
        assert_eq!(photos(&found), [9, 1, 3, 4, 5, 2, 6, 7, 8]);
    }

    #[test]
    fn an_undo_after_every_face_left_brings_the_list_back_as_it_was() {
        let old = faces(&[5, 2, 8, 1, 7, 3]);
        let mut left = Vec::new();
        let none = keep_places(&old, Vec::new(), at, Shown { above: 2, on_screen: 2 }, &mut left);
        assert!(none.is_empty());
        let back = keep_places(&none, faces(&[1, 2, 3, 5, 7, 8]), at, Shown::default(), &mut left);
        assert_eq!(photos(&back), photos(&old), "the faces that were above and below the window too");
    }

    #[test]
    fn two_faces_of_a_photo_with_the_same_box_are_both_kept() {
        let old = vec![(1, "a"), (1, "b"), (2, "")];
        let placed = keep_places(&old, vec![(2, ""), (1, "a"), (1, "b")], at, Shown { above: 0, on_screen: 2 }, &mut Vec::new());
        assert_eq!(placed, [(1, "a"), (1, "b"), (2, "")]);
    }

    #[test]
    fn odd_numbers_of_what_is_shown_are_no_trouble() {
        let old = faces(&[1, 2, 3]);
        for shown in [Shown { above: 0, on_screen: 0 }, Shown { above: 9, on_screen: 9 }, Shown { above: usize::MAX, on_screen: usize::MAX }] {
            let placed = keep_places(&old, faces(&[3, 2, 1, 4]), at, shown, &mut Vec::new());
            assert_eq!(placed.len(), 4, "{shown:?}");
        }
        assert!(keep_places(&old, Vec::new(), at, Shown { above: 1, on_screen: 1 }, &mut Vec::new()).is_empty());
    }
}
