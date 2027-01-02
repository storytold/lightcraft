//! Whole Photo masks in a sidecar's `lc:settings`, for LightCraft versions without them (catalog format 45 and older).
//!
//! Such a version can't read an `lc:settings` with a mask shape it doesn't know, so it would take none of the develop
//! settings, and its next save would replace them all. [`settings_json`] therefore writes each Whole Photo as a radial
//! gradient vastly larger than the photo, which covers it the same way, with a feather of [`MARK_FEATHER`], and
//! [`restore`] turns one back. That version reads it, and writes it again as it is when it saves the sidecar.

use lightcraft_develop::{DevelopSettings, MaskShape};
use lightcraft_geom::Point;

/// The radii of the gradient written, in long edges of the photo.
const RADIUS: f64 = 1e6;
/// The smallest radii still taken for it: an older version that converts a mask to the photo's own coordinates scales
/// them a little. No gradient drawn on a photo comes near.
const LEAST_RADIUS: f64 = RADIUS / 10.0;
/// How far from the photo's corner the gradient's centre may have been moved and still surely cover the photo.
const MOST_CENTER: f64 = 100.0;
/// The feather of the gradient written, which tells it from a gradient of that size that someone made. Moving a mask
/// onto the photo or turning it leaves a feather as it is, and every feather from 0 to 1 renders alike.
const MARK_FEATHER: f64 = 0.7372;

/// `develop` as the JSON of `lc:settings`.
pub(super) fn settings_json(develop: &DevelopSettings) -> String {
    let whole = |shape: &MaskShape| *shape == MaskShape::WholePhoto;
    let json = if develop.masks.iter().flat_map(|m| &m.components).any(|c| whole(&c.shape)) {
        let mut older = develop.clone();
        for component in older.masks.iter_mut().flat_map(|m| &mut m.components).filter(|c| whole(&c.shape)) {
            component.shape =
                MaskShape::Radial { center: Point::new(0.5, 0.5), rx: RADIUS, ry: RADIUS, angle: 0.0, feather: MARK_FEATHER, invert: false };
        }
        serde_json::to_string(&older)
    } else {
        serde_json::to_string(develop)
    };
    json.unwrap_or_default()
}

/// Turn the gradients of [`settings_json`] in `settings` (a sidecar's `lc:settings`) back into Whole Photo. One that an
/// older version resized or inverted no longer covers the photo, and stays a gradient, as does one it gave another
/// feather.
pub(super) fn restore(settings: &mut DevelopSettings) {
    for component in settings.masks.iter_mut().flat_map(|m| &mut m.components) {
        if let MaskShape::Radial { center, rx, ry, feather, invert: false, .. } = component.shape
            && feather == MARK_FEATHER
            && rx >= LEAST_RADIUS
            && ry >= LEAST_RADIUS
            && center.x.abs() <= MOST_CENTER
            && center.y.abs() <= MOST_CENTER
        {
            component.shape = MaskShape::WholePhoto;
        }
    }
}
