//! Which part of the rendered photo to measure. Shared by the read commands and the live scopes.

use lightcraft_raster::Rgba8;

/// Left, top, right and bottom in the cropped photo, in fractions of its width and height.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct ScopeArea([f32; 4]);

impl ScopeArea {
    pub fn new(bounds: [f32; 4]) -> Option<Self> {
        let [left, top, right, bottom] = bounds;
        (bounds.iter().all(|v| (0.0..=1.0).contains(v)) && left < right && top < bottom).then_some(Self(bounds))
    }

    /// An explicit null restores the whole photo.
    pub fn parse(value: &serde_json::Value) -> Result<Option<Self>, &'static str> {
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(value.clone())
            .ok()
            .and_then(Self::new)
            .map(Some)
            .ok_or("`area` must be [left, top, right, bottom] from 0 to 1 with positive width and height")
    }

    pub fn bounds(self) -> [f32; 4] {
        self.0
    }

    /// The position of a photo point on the plot, if it is in the measured rectangle.
    pub fn relative(self, [x, y]: [f32; 2]) -> Option<[f32; 2]> {
        let [l, t, r, b] = self.0;
        ((l..=r).contains(&x) && (t..=b).contains(&y)).then(|| [(x - l) / (r - l), (y - t) / (b - t)])
    }

    /// Measure every pixel touched by the rectangle, even for an area smaller than a preview pixel.
    pub fn crop(self, image: &Rgba8) -> Rgba8 {
        let [l, t, r, b] = self.0;
        // A boundary such as 0.7 is inexact in f32. If the nearest pixel edge
        // maps back to that same fraction, don't include a sliver of its neighbour.
        fn pixel(edge: f32, size: usize) -> f64 {
            let at = f64::from(edge) * size as f64;
            let nearest = at.round();
            if size > 0 && (nearest / size as f64) as f32 == edge { nearest } else { at }
        }
        let x = pixel(l, image.width).floor() as usize;
        let y = pixel(t, image.height).floor() as usize;
        let end_x = pixel(r, image.width).ceil() as usize;
        let end_y = pixel(b, image.height).ceil() as usize;
        image.crop(x, y, end_x.saturating_sub(x), end_y.saturating_sub(y))
    }
}
