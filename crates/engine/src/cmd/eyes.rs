//! Assisted culling's eye check: find the faces in a photo with the YuNet detector the user
//! downloaded (Settings ▸ Faces), then measure each face's eyes ([`lightcraft_pipeline::eyes`]):
//! how sharp they are and whether they look open.
//!
//! The photo is read at preview size (2560 px on the long edge), turned upright, and the detector
//! looks at a 1280 px copy of it brought to a normal brightness; the eyes are measured on the
//! 2560 px picture. Faces whose eyes are under [`lightcraft_pipeline::eyes::MIN_IOD`] pixels apart
//! there are left out: too small to judge.

use lightcraft_catalog::{EyeScore, PhotoId};
use lightcraft_faces::yunet::{Detector, Face, Options};
use lightcraft_pipeline::eyes::{self, FaceEyes};
use lightcraft_raster::Rgb32f;
use serde_json::{Value, json};

use crate::Session;
use crate::media::SourceLevel;

/// Long edge of the copy the detector looks at.
const LOOK_EDGE: usize = 1280;
/// Detections less sure than this are not judged (higher than Detect Faces' 0.6: a false face's
/// "eyes" would read as closed).
const MIN_SCORE: f32 = 0.75;

/// A face and its eyes.
pub(crate) struct Judged {
    pub face: Face,
    pub eyes: FaceEyes,
    /// Size of the upright picture the eyes were measured on.
    pub size: (usize, usize),
}

/// What the eye check found in a photo.
pub(crate) struct PhotoEyes {
    pub faces: Vec<Judged>,
    /// Faces found but too small to judge.
    pub small: usize,
}

impl PhotoEyes {
    pub fn score(&self) -> EyeScore {
        let largest = self.faces.iter().max_by(|a, b| a.eyes.iod.total_cmp(&b.eyes.iod));
        EyeScore {
            faces: u16::try_from(self.faces.len()).unwrap_or(u16::MAX),
            closed: u16::try_from(self.faces.iter().filter(|j| j.eyes.closed()).count()).unwrap_or(u16::MAX),
            sharpness: largest.map(|j| (j.eyes.sharpness() * 10.0).round() / 10.0),
        }
    }

    pub fn json(&self) -> Value {
        let faces: Vec<Value> = self
            .faces
            .iter()
            .map(|j| {
                let (w, h) = (j.size.0.max(1) as f32, j.size.1.max(1) as f32);
                let eye = |e: &eyes::Eye| {
                    json!({
                        "at": [e.x / w, e.y / h],
                        "state": e.state.as_str(),
                        "sharpness": (e.sharpness * 10.0).round() / 10.0,
                        "openness": (e.openness * 1000.0).round() / 1000.0,
                        "bright": (e.bright * 100.0).round() / 100.0,
                    })
                };
                json!({
                    "rect": {"x0": j.face.x0, "y0": j.face.y0, "x1": j.face.x1, "y1": j.face.y1},
                    "score": j.face.score,
                    "eyeDistance": j.eyes.iod.round(),
                    "fineDetail": j.eyes.fine_detail(),
                    "closed": j.eyes.closed(),
                    "eyes": [eye(&j.eyes.eyes[0]), eye(&j.eyes.eyes[1])],
                })
            })
            .collect();
        let s = self.score();
        json!({"faces": faces, "tooSmall": self.small, "closed": s.closed, "sharpness": s.sharpness})
    }
}

/// The photo upright at preview size (linear light, as decoded).
pub(crate) fn upright_source(s: &mut Session, id: PhotoId) -> Result<Rgb32f, String> {
    let orientation = s.catalog.photo(id).ok_or("no such photo")?.develop.orientation;
    let src = s.source_now(id, SourceLevel::Preview)?;
    Ok(src.oriented(orientation))
}

/// `img` (linear) as 8-bit sRGB at most `edge` pixels long, its middle tone brought to a mid grey
/// (a dark raw would hide faces from the detector).
fn detector_rgb(img: &Rgb32f, edge: usize) -> (Vec<u8>, usize, usize) {
    use lightcraft_raster::resample::{Filter, fit};
    let small = fit(img, edge, edge, Filter::Box);
    let mut l: Vec<f32> = small.data.iter().step_by(7).map(|c| 0.2627 * c[0] + 0.678 * c[1] + 0.0593 * c[2]).filter(|v| v.is_finite()).collect();
    l.sort_by(f32::total_cmp);
    let mid = l.get(l.len() / 2).copied().unwrap_or(0.18);
    let gain = if mid > 1e-6 { (0.18 / mid).clamp(0.5, 8.0) } else { 1.0 };
    let enc = |v: f32| (lightcraft_color::transfer::linear_to_srgb((v * gain).clamp(0.0, 1.0)) * 255.0).round() as u8;
    let rgb = small.data.iter().flat_map(|c| [enc(c[0]), enc(c[1]), enc(c[2])]).collect();
    (rgb, small.width, small.height)
}

/// Find the faces in `img` (upright, linear) and measure their eyes.
pub(crate) fn check_image(img: &Rgb32f, detector: &Detector) -> Result<PhotoEyes, String> {
    let (rgb, w, h) = detector_rgb(img, LOOK_EDGE);
    let found = detector.detect(&rgb, w, h, &Options { score: MIN_SCORE, ..Options::default() }).map_err(|e| e.to_string())?;
    let (iw, ih) = (img.width as f32, img.height as f32);
    let mut out = PhotoEyes { faces: Vec::new(), small: 0 };
    for face in found {
        let [r, l, ..] = face.landmarks;
        match eyes::measure(img, (r.0 * iw, r.1 * ih), (l.0 * iw, l.1 * ih)) {
            Some(e) => out.faces.push(Judged { face, eyes: e, size: (img.width, img.height) }),
            None => out.small += 1,
        }
    }
    Ok(out)
}

/// The eye check of photo `id`.
pub(crate) fn check(s: &mut Session, id: PhotoId, detector: &Detector) -> Result<PhotoEyes, String> {
    let img = upright_source(s, id)?;
    check_image(&img, detector)
}

/// Sort key for a burst's best photo: fewer closed eyes first, then photos where eyes were judged,
/// then focus (the eyes' when judged, else the frame's). Larger is better.
pub(crate) fn best_key(frame_sharpness: f32, eyes: Option<EyeScore>) -> (i32, bool, f32) {
    match eyes {
        Some(e) if e.faces > 0 => (-i32::from(e.closed), true, e.sharpness.unwrap_or(frame_sharpness)),
        _ => (0, false, frame_sharpness),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_eyes_beat_sharper_closed_ones_and_judged_eyes_beat_none() {
        let open = Some(EyeScore { faces: 1, closed: 0, sharpness: Some(40.0) });
        let shut = Some(EyeScore { faces: 1, closed: 1, sharpness: Some(90.0) });
        let none = Some(EyeScore { faces: 0, closed: 0, sharpness: None });
        assert!(best_key(50.0, open) > best_key(80.0, shut), "open eyes win over a sharper blink");
        assert!(best_key(10.0, open) > best_key(95.0, none), "a face whose eyes were judged wins over a frame without one");
        assert!(best_key(10.0, None) < best_key(20.0, None), "no eye check: frame focus decides");
        let crisper = Some(EyeScore { faces: 1, closed: 0, sharpness: Some(70.0) });
        assert!(best_key(30.0, crisper) > best_key(90.0, open), "between open eyes, the sharper eyes win");
    }
}
