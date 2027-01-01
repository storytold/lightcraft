//! The loupe toolbar's line that says who is in the photo: the names of the named faces, then how many
//! are not named. Read from the photo's face regions on every frame, so it follows every edit at once.

use lightcraft_meta::{Region, RegionKind};
use lightcraft_pipeline::geometry::Frame;

/// Who the face regions of a photo are: the distinct names, left to right, and how many faces have none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Who {
    pub names: Vec<String>,
    pub unnamed: usize,
}

/// Count the face regions (other regions are not faces). A name is trimmed; two spellings that differ only in
/// case are one person (as the People view groups them) and the first, left to right, is shown. Left to right is as
/// the photo is shown: regions are stored on the unturned photo, and `shown` turns, flips, straightens and crops it (the
/// face boxes are placed the same way).
pub fn who(regions: &[Region], shown: &Frame) -> Who {
    let [w, h] = super::detail::output_px(shown);
    let to_shown = shown.norm_to_out(w, h);
    let mut faces: Vec<(f64, &Region)> = regions
        .iter()
        .filter(|r| r.kind == RegionKind::Face)
        .map(|r| {
            let centre = to_shown.apply(shown.orient.map_norm_rect(r.rect).center()).x;
            (if centre.is_finite() { centre } else { 0.0 }, r)
        })
        .collect();
    // stable: faces at the same place keep their order in the file
    faces.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out = Who::default();
    let mut seen: Vec<String> = Vec::new();
    for (_, region) in faces {
        match region.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
            Some(name) => {
                let key = name.to_lowercase();
                if !seen.contains(&key) {
                    seen.push(key);
                    out.names.push(name.to_string());
                }
            }
            None => out.unnamed += 1,
        }
    }
    out
}

/// The text for `who`, in the UI language; `None` when the photo has no face boxes.
pub fn text(who: &Who) -> Option<String> {
    let n = who.unnamed;
    if who.names.is_empty() {
        return match n {
            0 => None,
            1 => Some(crate::i18n::tr_format!("{n} unnamed person", n = n)),
            _ => Some(crate::i18n::tr_format!("{n} unnamed people", n = n)),
        };
    }
    let names = who.names.join(", ");
    Some(if n == 0 { names } else { crate::i18n::tr_format!("{names}, {n} unnamed", names = names, n = n) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_develop::{Crop, DevelopSettings};
    use lightcraft_geom::{Orientation, Rect};

    /// A 400 × 300 photo turned, flipped horizontally and straightened by `angle` degrees.
    fn shown(orientation: Orientation, flip_h: bool, angle: f64) -> Frame {
        let mut crop = Crop { flip_h, ..Default::default() };
        crop.geometry.angle = angle;
        Frame::new(400, 300, &DevelopSettings { orientation, crop, ..Default::default() }, true)
    }

    fn face(x: f64, name: Option<&str>) -> Region {
        Region { rect: Rect { x0: x, y0: 0.2, x1: x + 0.1, y1: 0.4 }, kind: RegionKind::Face, name: name.map(str::to_string), description: None }
    }

    fn say(regions: &[Region]) -> Option<String> {
        text(&who(regions, &shown(Orientation::Normal, false, 0.0)))
    }

    #[test]
    fn a_turned_photo_lists_the_names_as_it_is_shown() {
        let mut high = face(0.6, Some("Bruno"));
        (high.rect.y0, high.rect.y1) = (0.6, 0.8);
        let r = [face(0.1, Some("Amelia")), high];
        let half_turn = Orientation::Normal.rotated(true).rotated(true);
        assert_eq!(text(&who(&r, &shown(half_turn, false, 0.0))).as_deref(), Some("Bruno, Amelia"));
        // after a quarter turn, the two orders are the two ways round: which face was higher up decides
        let turned = |cw| who(&r, &shown(Orientation::Normal.rotated(cw), false, 0.0)).names;
        assert_ne!(turned(true), turned(false));
    }

    #[test]
    fn a_photo_flipped_horizontally_lists_the_names_the_other_way_round() {
        let r = [face(0.1, Some("Amelia")), face(0.6, Some("Bruno"))];
        assert_eq!(text(&who(&r, &shown(Orientation::Normal, true, 0.0))).as_deref(), Some("Bruno, Amelia"));
        // a half turn and a flip together put them back in the stored order
        let half_turn = Orientation::Normal.rotated(true).rotated(true);
        assert_eq!(text(&who(&r, &shown(half_turn, true, 0.0))).as_deref(), Some("Amelia, Bruno"));
    }

    #[test]
    fn a_straightened_photo_lists_the_names_as_it_is_shown() {
        // Amelia is at the top, a little left of Bruno at the bottom: turning the photo clockwise moves her past him
        let mut low = face(0.45, Some("Bruno"));
        (low.rect.y0, low.rect.y1) = (0.8, 1.0);
        let mut high = face(0.4, Some("Amelia"));
        (high.rect.y0, high.rect.y1) = (0.0, 0.2);
        let r = [low, high];
        let said = |flip_h, angle| text(&who(&r, &shown(Orientation::Normal, flip_h, angle)));
        assert_eq!(said(false, 0.0).as_deref(), Some("Amelia, Bruno"));
        assert_eq!(said(false, 20.0).as_deref(), Some("Bruno, Amelia"));
        assert_eq!(said(false, -20.0).as_deref(), Some("Amelia, Bruno"));
        // a flip mirrors what is shown, the straightening with it
        assert_eq!(said(true, 20.0).as_deref(), Some("Amelia, Bruno"));
    }

    #[test]
    fn names_are_listed_left_to_right_each_once() {
        let r = [face(0.7, Some("Bruno")), face(0.1, Some("Amelia")), face(0.4, Some("amelia ")), face(0.5, Some("Bruno"))];
        assert_eq!(say(&r).as_deref(), Some("Amelia, Bruno"));
    }

    #[test]
    fn only_unnamed_faces_are_counted() {
        assert_eq!(say(&[face(0.1, None)]).as_deref(), Some("1 unnamed person"));
        assert_eq!(say(&[face(0.1, None), face(0.3, Some("  ")), face(0.5, None)]).as_deref(), Some("3 unnamed people"));
    }

    #[test]
    fn names_are_followed_by_the_count_of_the_rest() {
        let r = [face(0.1, Some("Amelia")), face(0.3, None), face(0.5, Some("Bruno"))];
        assert_eq!(say(&r).as_deref(), Some("Amelia, Bruno, 1 unnamed"));
    }

    #[test]
    fn no_faces_say_nothing_and_other_regions_are_not_faces() {
        assert_eq!(say(&[]), None);
        let mut pet = face(0.1, Some("Rex"));
        pet.kind = RegionKind::Pet;
        assert_eq!(say(&[pet]), None);
    }

    #[test]
    fn a_region_with_a_broken_rect_does_not_panic() {
        let mut r = face(f64::NAN, None);
        r.rect.x1 = f64::INFINITY;
        assert_eq!(say(&[r]).as_deref(), Some("1 unnamed person"));
    }
}
