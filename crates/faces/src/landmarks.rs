//! MediaPipe's face and iris landmark models (Apache-2.0, `face_landmark.tflite` and `iris_landmark.tflite`),
//! read by [`crate::tflite`] and run by LightCraft's own interpreter ([`crate::net`]).
//!
//! - [`Landmarker`]: 468 points on a face crop ([`SIDE`] × [`SIDE`], square, eyes level, a margin around
//!   the detector's box), among them each eye's corners, which place the eye crops.
//! - [`EyeOutliner`]: the outline of one eye's lids on a close crop of it ([`EYE_SIDE`] × [`EYE_SIDE`],
//!   centred between its corners, 2.3 times as wide as they are apart, the subject's left eye mirrored).
//!   The face model's own lid points stay near an average eye and keep shut eyes looking open; this
//!   outline follows the lids, so it is what tells an open eye from a closed one.
//!
//! Crops are RGB in 0..1, channel after channel; points come back in the crop's pixels.

use crate::net::{Net, Tensor};
use crate::tflite::TfliteError;

/// Side of the square crop the model reads.
pub const SIDE: usize = 192;
/// Points the model places.
pub const POINTS: usize = 468;
/// Side of the square eye crop the iris model reads.
pub const EYE_SIDE: usize = 64;
/// Points of the iris model's eye outline (lids, then rings around them).
pub const EYE_POINTS: usize = 71;
/// Where the lids are in the iris model's outline: corners (outer, inner), then three upper-lid points paired with
/// the three lower-lid points beneath them. Its first 16 points are the lid line (lower lid corner to corner, then
/// the upper lid), in the order of the face model's eye ring.
pub const OUTLINE_LIDS: EyePoints = EyePoints { corners: (0, 8), upper: [11, 12, 13], lower: [3, 4, 5] };

/// Eyelid points of the subject's right eye (on the picture's left): corners (outer, inner), then three
/// upper-lid points paired with the three lower-lid points beneath them.
pub const RIGHT_EYE: EyePoints = EyePoints { corners: (33, 133), upper: [160, 159, 158], lower: [144, 145, 153] };
/// The subject's left eye, likewise.
pub const LEFT_EYE: EyePoints = EyePoints { corners: (263, 362), upper: [387, 386, 385], lower: [373, 374, 380] };
/// The full outline of each eye (for its centre and extent).
pub const RIGHT_RING: [usize; 16] = [33, 7, 163, 144, 145, 153, 154, 155, 133, 173, 157, 158, 159, 160, 161, 246];
pub const LEFT_RING: [usize; 16] = [263, 249, 390, 373, 374, 380, 381, 382, 362, 398, 384, 385, 386, 387, 388, 466];

/// Indices of an eye's outline points.
#[derive(Clone, Copy, Debug)]
pub struct EyePoints {
    pub corners: (usize, usize),
    pub upper: [usize; 3],
    pub lower: [usize; 3],
}

#[derive(Debug, thiserror::Error)]
pub enum LandmarkError {
    #[error(transparent)]
    Model(#[from] TfliteError),
    #[error("the landmark model is not usable: {0}")]
    Net(String),
}

/// The points on one face crop.
#[derive(Clone, Debug)]
pub struct FacePoints {
    /// (x, y) in crop pixels, and depth.
    pub points: Vec<[f32; 3]>,
    /// How sure the model is that the crop holds a face (0 to 1).
    pub presence: f32,
}

impl FacePoints {
    pub fn at(&self, i: usize) -> Option<(f32, f32)> {
        self.points.get(i).map(|p| (p[0], p[1]))
    }

    /// How open an eye is: the mean gap between its lids over its width (an eye aspect ratio). Open eyes read
    /// about 0.25 to 0.4, closed ones under about 0.1.
    pub fn eye_openness(&self, eye: &EyePoints) -> Option<f32> {
        openness(&self.points.iter().map(|p| (p[0], p[1])).collect::<Vec<_>>(), eye)
    }

    /// An eye's centre and width (crop pixels), from its outline.
    pub fn eye_centre(&self, ring: &[usize]) -> Option<((f32, f32), f32)> {
        let pts: Option<Vec<(f32, f32)>> = ring.iter().map(|i| self.at(*i)).collect();
        let pts = pts?;
        let n = pts.len().max(1) as f32;
        let c = (pts.iter().map(|p| p.0).sum::<f32>() / n, pts.iter().map(|p| p.1).sum::<f32>() / n);
        let (x0, x1) = pts.iter().fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p.0), b.max(p.0)));
        Some((c, x1 - x0))
    }
}

pub struct Landmarker {
    net: Net,
}

/// Points (x, y) and the eye aspect ratio of `eye` among them.
fn openness(points: &[(f32, f32)], eye: &EyePoints) -> Option<f32> {
    let d = |a: usize, b: usize| -> Option<f32> {
        let (p, q) = (points.get(a)?, points.get(b)?);
        Some(((p.0 - q.0).powi(2) + (p.1 - q.1).powi(2)).sqrt())
    };
    let width = d(eye.corners.0, eye.corners.1)?;
    if !(width.is_finite() && width > 1e-3) {
        return None;
    }
    let gaps: Option<Vec<f32>> = eye.upper.iter().zip(&eye.lower).map(|(u, l)| d(*u, *l)).collect();
    let gaps = gaps?;
    let r = gaps.iter().sum::<f32>() / (gaps.len() as f32 * width);
    r.is_finite().then_some(r)
}

/// One eye's outline from the iris model, in eye-crop pixels.
#[derive(Clone, Debug)]
pub struct EyeOutline {
    pub points: Vec<(f32, f32)>,
}

impl EyeOutline {
    /// How open the eye is: the mean gap between its lids over its width. Open eyes read about 0.3 to 0.45.
    pub fn openness(&self) -> Option<f32> {
        openness(&self.points, &OUTLINE_LIDS)
    }
}

/// MediaPipe's iris model, for the lids of one eye.
pub struct EyeOutliner {
    net: Net,
}

impl EyeOutliner {
    /// The model from its `.tflite` bytes.
    pub fn new(tflite: &[u8]) -> Result<EyeOutliner, LandmarkError> {
        let graph = crate::tflite::load(tflite)?;
        let net = Net::new(graph).map_err(|e| LandmarkError::Net(e.to_string()))?;
        if net.input_shape() != Some(&[1, 3, EYE_SIDE, EYE_SIDE][..]) {
            return Err(LandmarkError::Net("its input is not a 64 × 64 colour picture".into()));
        }
        Ok(EyeOutliner { net })
    }

    /// The outline on an eye crop: `rgb` is [`EYE_SIDE`] × [`EYE_SIDE`] pixels, channel after channel, 0 to 1.
    pub fn run(&self, rgb: Vec<f32>) -> Result<EyeOutline, LandmarkError> {
        let input = Tensor::new(vec![1, 3, EYE_SIDE, EYE_SIDE], rgb).map_err(|e| LandmarkError::Net(e.to_string()))?;
        let out = self.net.run(input).map_err(|e| LandmarkError::Net(e.to_string()))?;
        out.into_iter()
            .find(|(_, t)| t.data.len() == EYE_POINTS * 3)
            .map(|(_, t)| EyeOutline { points: t.data.chunks_exact(3).map(|c| (c[0], c[1])).collect() })
            .ok_or_else(|| LandmarkError::Net("its outputs hold no 71-point eye outline".into()))
    }
}

impl Landmarker {
    /// The model from its `.tflite` bytes.
    pub fn new(tflite: &[u8]) -> Result<Landmarker, LandmarkError> {
        let graph = crate::tflite::load(tflite)?;
        let net = Net::new(graph).map_err(|e| LandmarkError::Net(e.to_string()))?;
        if net.input_shape() != Some(&[1, 3, SIDE, SIDE][..]) {
            return Err(LandmarkError::Net("its input is not a 192 × 192 colour picture".into()));
        }
        Ok(Landmarker { net })
    }

    /// The points on a crop: `rgb` is [`SIDE`] × [`SIDE`] pixels, channel after channel (R plane, G, B), 0 to 1.
    pub fn run(&self, rgb: Vec<f32>) -> Result<FacePoints, LandmarkError> {
        let input = Tensor::new(vec![1, 3, SIDE, SIDE], rgb).map_err(|e| LandmarkError::Net(e.to_string()))?;
        let out = self.net.run(input).map_err(|e| LandmarkError::Net(e.to_string()))?;
        let mut points = None;
        let mut presence = None;
        for (_, t) in out {
            match t.data.len() {
                n if n == POINTS * 3 => points = Some(t.data.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect::<Vec<_>>()),
                1 => presence = t.data.first().map(|v| 1.0 / (1.0 + (-v).exp())),
                _ => {}
            }
        }
        match (points, presence) {
            (Some(points), Some(presence)) => Ok(FacePoints { points, presence }),
            _ => Err(LandmarkError::Net("its outputs are not 468 points and a face score".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(open: f32) -> FacePoints {
        let mut points = vec![[0.0f32; 3]; POINTS];
        for (eye, x0) in [(RIGHT_EYE, 60.0), (LEFT_EYE, 120.0)] {
            points[eye.corners.0] = [x0, 80.0, 0.0];
            points[eye.corners.1] = [x0 + 30.0, 80.0, 0.0];
            for (k, (u, l)) in eye.upper.iter().zip(&eye.lower).enumerate() {
                let x = x0 + 7.5 * (k + 1) as f32;
                points[*u] = [x, 80.0 - 15.0 * open, 0.0];
                points[*l] = [x, 80.0 + 15.0 * open, 0.0];
            }
        }
        FacePoints { points, presence: 1.0 }
    }

    #[test]
    fn openness_is_the_lid_gap_over_the_eye_width() {
        let open = face(0.3).eye_openness(&RIGHT_EYE).unwrap();
        let shut = face(0.02).eye_openness(&LEFT_EYE).unwrap();
        assert!((open - 0.3).abs() < 1e-4 && (shut - 0.02).abs() < 1e-4, "{open} {shut}");
        let mut flat = face(0.3);
        flat.points[RIGHT_EYE.corners.1] = flat.points[RIGHT_EYE.corners.0];
        assert_eq!(flat.eye_openness(&RIGHT_EYE), None, "an eye of no width");
        let short = FacePoints { points: vec![[0.0; 3]; 10], presence: 1.0 };
        assert_eq!(short.eye_openness(&LEFT_EYE), None);
    }
}
