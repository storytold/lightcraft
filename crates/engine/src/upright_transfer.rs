//! An Upright correction (`Geometry::upright_transform`) is one photo's own analysis result: the
//! correction found for that image (by LightCraft, or Lightroom's saved one for it), stored so
//! previews and exports agree, in the frame the photo is shown in. When settings move or change
//! (issue #205):
//!
//! - between entries of the same file the correction moves too, turned by the difference in their
//!   Rotate Left / Right. Entries are the same file when they have the same path, or when they
//!   belong to the same original (a photo and its virtual copies) and have the same stored content
//!   hash; a virtual copy relinked to another file is not. Copied settings remember their file
//!   through a rename, a move, a DNG conversion and the other steps that take a file along, and
//!   their undo and redo, but not through `photo.relink`, which can point at another picture:
//!   what was copied stays the old file's;
//! - between different files the rest of the Geometry group moves (the Upright mode, the Transform
//!   sliders, Guided guides, Constrain Crop), not the correction: the target keeps its own while
//!   its mode stays the same, else solves its own (a correction found for one scene is wrong for
//!   another). A virtual copy that was relinked to another file is a photo of that file;
//! - presets never carry a correction (they are for other photos);
//! - a change that turns a photo turns the correction it keeps, and a change of mode drops it to
//!   be solved again;
//! - settings JSON (`develop.merge`) that also states the orientation, as whole settings do, and
//!   states the photo's own correction, in whatever frame it was read and with its numbers
//!   rounded, names that correction, which is kept as above; any other correction it states is
//!   taken as given. Without an orientation, a stated correction is an edit: taken as given while
//!   the Upright mode stays, and with a new mode it names the photo's own only as that is now.
//!
//! [`settle`] applies this to a paste, sync or Auto Sync, [`settle_preset`] to a preset,
//! [`settle_json`] to settings JSON and [`settle_edit`] to any other change.

use lightcraft_catalog::{Catalog, Op, Photo, PhotoId, Source};
use lightcraft_develop::DevelopSettings;
use lightcraft_geom::{Homography, Orientation};
use serde_json::Value;

use crate::cmd::missing::stored_hash;

/// The photo settings were taken from, as far as its Upright correction is concerned.
#[derive(Clone, Debug)]
pub struct UprightSource {
    /// The photo they were taken from.
    photo: PhotoId,
    source: Source,
    master: PhotoId,
    /// Its file's stored content hash, when it has one.
    content: Option<String>,
    /// Its Rotate Left / Right when the settings were taken.
    user: Orientation,
    /// The library it was in (photo ids start again in each library).
    library: std::sync::Weak<()>,
}

impl UprightSource {
    /// Whether it was taken in the library `identity` is the identity of
    /// (`Session::library_identity`). Photo ids belong to one library, so a source from another
    /// one can't be matched to a photo by id.
    pub fn taken_in(&self, identity: &std::sync::Arc<()>) -> bool {
        std::sync::Weak::ptr_eq(&self.library, &std::sync::Arc::downgrade(identity))
    }

    /// The photo whose move by `op` takes this source's file along: the photo the settings were
    /// taken from, or, when that one no longer shows the file (relinked, removed), its original or
    /// another of its virtual copies that does. `None`: `op` leaves the file where it is. Ask
    /// before `op` is applied, then give the photo as it is afterwards to [`Self::follow`]. Only for
    /// a step that keeps each photo on its own file (never `photo.relink`).
    pub(crate) fn moved_by(&self, catalog: &Catalog, op: &Op) -> Option<PhotoId> {
        let shows = |id| catalog.photo(id).filter(|p| p.source == self.source);
        let source_shows = shows(self.photo).is_some();
        let mut pending = vec![op];
        while let Some(op) = pending.pop() {
            match op {
                Op::Batch { ops } => pending.extend(ops),
                Op::SetFile { id, .. } | Op::Relink { id, .. } => {
                    let takes = |p: &&std::sync::Arc<Photo>| p.id == self.photo || !source_shows && p.copy_of.unwrap_or(p.id) == self.master;
                    if let Some(p) = shows(*id).filter(takes) {
                        return Some(p.id);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Take the path and content hash of `p` ([`Self::moved_by`]) if it is now at another path.
    pub(crate) fn follow(&mut self, p: &Photo) {
        if p.source != self.source {
            self.source = p.source.clone();
            self.content = stored_hash(p).map(str::to_owned);
        }
    }
}

/// Photo `p` with settings `s`, in the library whose identity is `library`, as the source of a
/// transfer.
pub fn source_of(p: &Photo, s: &DevelopSettings, library: &std::sync::Arc<()>) -> UprightSource {
    UprightSource {
        photo: p.id,
        source: p.source.clone(),
        master: p.copy_of.unwrap_or(p.id),
        content: stored_hash(p).map(str::to_owned),
        user: s.orientation,
        library: std::sync::Arc::downgrade(library),
    }
}

/// Whether photo `p` (in the library `from` was taken in) shows the same file as `from`: it has the
/// same path, or it is the photo itself, its original or another of its virtual copies with the same
/// content (the file was moved or renamed for one of them). Being a virtual copy isn't enough: one
/// can be relinked to another file on its own (issue #7397).
fn same_file(from: &UprightSource, p: &Photo) -> bool {
    from.source == p.source || (from.master == p.copy_of.unwrap_or(p.id) && from.content.is_some() && from.content.as_deref() == stored_hash(p))
}

/// The turn that takes a photo shown with `from` to `to` (both after the file's own orientation).
fn turn(from: Orientation, to: Orientation) -> Orientation {
    from.inverse().then(to)
}

/// Settings `after` of photo `p` (which had `before`) once `patch` was applied, with its Upright
/// correction settled as the module describes. `source`: the photo the patch was taken from, in
/// this photo's library (`None`: none, as for a preset).
pub fn settle(p: &Photo, before: &DevelopSettings, after: &mut DevelopSettings, patch: &Value, source: Option<&UprightSource>) {
    match source.filter(|from| same_file(from, p)) {
        // the same file's correction, in this entry's rotation
        Some(from) if patch.pointer("/geometry/upright_transform").is_some() => {
            after.geometry.upright_transform =
                after.geometry.upright_transform.map(|h| lightcraft_pipeline::upright::turned(&h, turn(from.user, after.orientation)));
        }
        _ => settle_preset(before, after, patch),
    }
}

/// [`settle`] with no source photo, as for a preset: a correction `patch` states is another
/// photo's, so this one keeps its own while the mode stays (unless Guided guides changed).
pub fn settle_preset(before: &DevelopSettings, after: &mut DevelopSettings, patch: &Value) {
    if patch.pointer("/geometry/upright_transform").is_none() {
        return settle_edit(before, after);
    }
    let g = &mut after.geometry;
    let guided_guides_changed = g.upright == lightcraft_develop::Upright::Guided && g.guides != before.geometry.guides;
    g.upright_transform = if g.upright == before.geometry.upright && !guided_guides_changed {
        before.geometry.upright_transform.map(|h| lightcraft_pipeline::upright::turned(&h, turn(before.orientation, after.orientation)))
    } else {
        None
    };
}

/// A change of a photo's own settings (`before` to `after`) that doesn't state a correction: one
/// that turns the photo turns the correction it keeps; one that changes the Upright mode (or
/// Guided guides) drops it to be solved again.
pub fn settle_edit(before: &DevelopSettings, after: &mut DevelopSettings) {
    settle_edit_inner(before, after, true);
}

fn settle_edit_inner(before: &DevelopSettings, after: &mut DevelopSettings, invalidate_guided_guides: bool) {
    let g = &mut after.geometry;
    let guided_guides_changed = invalidate_guided_guides && g.upright == lightcraft_develop::Upright::Guided && g.guides != before.geometry.guides;
    if g.upright != before.geometry.upright || guided_guides_changed {
        g.upright_transform = None;
    } else if after.orientation != before.orientation {
        g.upright_transform = g.upright_transform.map(|h| lightcraft_pipeline::upright::turned(&h, turn(before.orientation, after.orientation)));
    }
}

/// Settings `after` of a photo (which had `before`) once settings JSON `patch` was merged into them
/// (`develop.merge`), with its Upright correction settled. A correction the JSON states that is the
/// photo's own ([`names_own`]) counts as not stated: the photo keeps its correction, turned to the
/// stated orientation, or drops it for a new mode ([`settle_edit`]). Any other stated correction is
/// taken as given.
///
/// Which frames count as the photo's own depends on the JSON. Settings sent back whole state the
/// orientation, and carry the correction as they were read: before a turn, or before an earlier
/// send turned it, and maybe with the numbers rewritten, so any frame counts. JSON without an
/// orientation is an edit: with the mode unchanged its correction (or `null`) is taken as given,
/// a mirrored copy of the current one included; with a new mode only the current frame counts.
pub fn settle_json(before: &DevelopSettings, after: &mut DevelopSettings, patch: &Value) {
    if let Some(v) = patch.pointer("/geometry/upright_transform") {
        let whole = patch.get("orientation").is_some();
        if !whole && after.geometry.upright == before.geometry.upright {
            return;
        }
        let frames: &[Orientation] = if whole { &FRAMES } else { &[Orientation::Normal] };
        let stated = serde_json::from_value::<Option<Homography>>(v.clone()).ok();
        if !stated.is_some_and(|h| names_own(h, before.geometry.upright_transform, frames)) {
            return;
        }
        let keep_guides = matches!(
            (stated, before.geometry.upright_transform),
            (Some(Some(s)), Some(o))
                if frames.iter().copied().any(|f| {
                    same_correction(&s, &lightcraft_pipeline::upright::turned(&o, f))
                        && guides_match_frame(&after.geometry.guides, &before.geometry.guides, f)
                })
        );
        after.geometry.upright_transform = before.geometry.upright_transform;
        // Recognized own correction: keep mode-change and orientation handling, and keep the solve
        // only while the guides still describe the same lines in that frame.
        return settle_edit_inner(before, after, !keep_guides);
    }
    settle_edit(before, after);
}

const SAME_GUIDE: f64 = 1e-5;

fn turn_point(p: lightcraft_geom::Point, q: Orientation) -> lightcraft_geom::Point {
    let (x, y) = q.map(p.x, p.y, 1.0, 1.0);
    lightcraft_geom::Point::new(x, y)
}

fn same_guide_point(a: lightcraft_geom::Point, b: lightcraft_geom::Point) -> bool {
    (a.x - b.x).abs() <= SAME_GUIDE && (a.y - b.y).abs() <= SAME_GUIDE
}

fn same_guide_segment(a: (lightcraft_geom::Point, lightcraft_geom::Point), b: (lightcraft_geom::Point, lightcraft_geom::Point)) -> bool {
    (same_guide_point(a.0, b.0) && same_guide_point(a.1, b.1)) || (same_guide_point(a.0, b.1) && same_guide_point(a.1, b.0))
}

fn guides_match_frame(
    after_guides: &[(lightcraft_geom::Point, lightcraft_geom::Point)],
    before_guides: &[(lightcraft_geom::Point, lightcraft_geom::Point)],
    frame: Orientation,
) -> bool {
    after_guides.len() == before_guides.len()
        && after_guides.iter().zip(before_guides.iter()).all(|(ag, bg)| same_guide_segment(*ag, (turn_point(bg.0, frame), turn_point(bg.1, frame))))
}

/// The eight frames a photo's correction can be read in (any Rotate Left / Right and flip).
const FRAMES: [Orientation; 8] = [
    Orientation::Normal,
    Orientation::FlipH,
    Orientation::Rotate180,
    Orientation::FlipV,
    Orientation::Transpose,
    Orientation::Rotate90,
    Orientation::Transverse,
    Orientation::Rotate270,
];

/// Whether correction `stated` is the photo's own correction `own`, read in one of its `frames`
/// (`upright::turned` only swaps and negates elements, so each frame's copy is exact), up to
/// [`SAME_CORRECTION`]. Whichever frames match, keeping `own` turned to the stated orientation gives
/// the same result.
fn names_own(stated: Option<Homography>, own: Option<Homography>, frames: &[Orientation]) -> bool {
    match (stated, own) {
        (None, None) => true,
        (Some(s), Some(o)) => frames.iter().any(|f| same_correction(&s, &lightcraft_pipeline::upright::turned(&o, *f))),
        _ => false,
    }
}

/// How far apart two corrections may be, per element with each scaled so its last element is 1,
/// and still be the same correction.
///
/// - A program that writes the numbers its own way may round them. At 6 decimals that moves an
///   element by at most 5e-7, about twice that after the scaling, and at 9 or 12 by far less: the
///   limit is ten times the 6-decimal error.
/// - Corrections this close make the same picture. Moving each element of a typical correction by
///   1e-5 moves no corner of the photo by more than about 6e-5 of half its long edge: under 0.2 px at
///   6000 px. So a correction stated on purpose and found this close to the photo's own (two
///   photos' Level corrections can be) loses at most that much by being taken as the photo's own,
///   and anything further apart is taken as given.
const SAME_CORRECTION: f64 = 1e-5;

/// Whether corrections `a` and `b` are the same up to [`SAME_CORRECTION`] (never for a matrix that
/// can't be scaled: a last element of 0 or not finite).
fn same_correction(a: &Homography, b: &Homography) -> bool {
    let ([.., sa], [.., sb]) = (a.0, b.0);
    sa.is_finite() && sb.is_finite() && sa != 0.0 && sb != 0.0 && a.0.iter().zip(b.0.iter()).all(|(x, y)| (x / sa - y / sb).abs() <= SAME_CORRECTION)
}

/// Preset settings without a saved Upright correction (the mode and the sliders stay).
pub fn without_correction(mut settings: Value) -> Value {
    if let Some(g) = settings.get_mut("geometry").and_then(Value::as_object_mut) {
        g.remove("upright_transform");
    }
    settings
}
