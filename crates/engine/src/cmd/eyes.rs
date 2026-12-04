//! Assisted culling's eye check: find the faces in a photo with the YuNet detector, place each
//! face's eyes with MediaPipe's face landmark model and outline each eye's lids with its iris model
//! (all three downloaded in Settings ▸ Faces), then measure each eye
//! ([`lightcraft_pipeline::eyes`]): how sharp it is, and from the gap between its lids whether it
//! is open.
//!
//! The photo is read at preview size (2560 px on the long edge), turned upright, and the detector
//! looks at a 1280 px copy of it brought to a normal brightness. Each face is cropped from the
//! 2560 px picture (square, eyes level, half again the detector's box) for the face landmark model;
//! each eye is cropped from it again, between the corners that model found, for the iris model; and
//! the eyes' focus is measured where the face model put them. Faces whose eyes are under
//! [`lightcraft_pipeline::eyes::MIN_IOD`] pixels apart there are left out: too small to judge.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use lightcraft_catalog::{EyeScore, PhotoId};
use lightcraft_faces::known::{EYE_LANDMARKS_ID, FACE_LANDMARKS_ID};
use lightcraft_faces::landmarks::{self, EyeOutliner, FacePoints, Landmarker};
use lightcraft_faces::yunet::{Detector, Face, Options};
use lightcraft_pipeline::eyes::{self, FaceEyes, Lids};
use lightcraft_raster::Rgb32f;
use serde_json::{Value, json};

use crate::media::SourceLevel;
use crate::{AiModel, EngineError, Session};

/// Long edge of the copy the detector looks at.
const LOOK_EDGE: usize = 1280;
/// Detections less sure than this are not judged (higher than Detect Faces' 0.6: a false face's
/// "eyes" would read as closed).
const MIN_SCORE: f32 = 0.75;
/// The landmark model's crop, as a multiple of the detector's box.
const CROP: f32 = 1.5;
/// Below this the landmark model doubts the crop holds a face (on real photos, faces read 0.94 to 1; a profile it
/// misread, 0.39): its eyes are not judged open or closed.
const MIN_PRESENCE: f32 = 0.9;
/// The landmark models are 1.2 and 2.6 MB; a file this much larger in their folder is not one.
const MAX_LANDMARKS_BYTES: u64 = 8 << 20;
const NO_LANDMARKS: &str =
    "telling open eyes from closed needs the eyelid models (MediaPipe face and eye landmarks, 3.9 MB, Apache-2.0): download them in Settings > Faces";

/// The models the eye check runs.
pub(crate) struct Models {
    pub detector: Arc<Detector>,
    pub landmarker: Arc<Landmarker>,
    pub outliner: Arc<EyeOutliner>,
}

/// Each landmark model loaded last, and from where.
static FACE: Mutex<Option<(PathBuf, Arc<Landmarker>)>> = Mutex::new(None);
static EYE: Mutex<Option<(PathBuf, Arc<EyeOutliner>)>> = Mutex::new(None);

/// The landmark model `id` from the models folder, loaded once and kept in `slot`.
fn load<T, E: std::fmt::Display>(
    s: &Session,
    cmd: &str,
    id: &str,
    slot: &Mutex<Option<(PathBuf, Arc<T>)>>,
    make: impl Fn(&[u8]) -> Result<T, E>,
) -> Result<Arc<T>, EngineError> {
    let dir = s.face_models_dir.as_deref().ok_or_else(|| super::bad(cmd, "this build has nowhere to keep face models (the desktop app does)"))?;
    let home = dir.join(id);
    let path = home.join("model.tflite");
    // installing writes the manifest last, so a folder without one is not (yet) a model
    if !path.is_file() || !home.join("face-model.json").is_file() {
        return Err(EngineError::ModelMissing { model: AiModel::FaceLandmarks, msg: super::bad(cmd, NO_LANDMARKS).to_string() });
    }
    let mut loaded = slot.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((p, m)) = loaded.as_ref()
        && *p == path
    {
        return Ok(m.clone());
    }
    let unusable = |e: &dyn std::fmt::Display| super::bad(cmd, format!("{e}: remove the eyelid models in Settings > Faces and download them again"));
    let len = std::fs::metadata(&path).map_err(|e| unusable(&e))?.len();
    if len > MAX_LANDMARKS_BYTES {
        return Err(unusable(&"a model file is far bigger than the model"));
    }
    let bytes = std::fs::read(&path).map_err(|e| unusable(&e))?;
    let m = Arc::new(make(&bytes).map_err(|e| unusable(&e))?);
    *loaded = Some((path, m.clone()));
    Ok(m)
}

/// The installed detector and landmark models, loaded once and kept; command `cmd`'s error when one is missing
/// ([`crate::ErrorKind::ModelMissing`], so a frontend offers the download) or unusable.
pub(crate) fn models(s: &Session, cmd: &str) -> Result<Models, EngineError> {
    let detector = super::face_detect::detector(s).map_err(|e| e.into_error(cmd))?;
    let landmarker = load(s, cmd, FACE_LANDMARKS_ID, &FACE, Landmarker::new)?;
    let outliner = load(s, cmd, EYE_LANDMARKS_ID, &EYE, EyeOutliner::new)?;
    Ok(Models { detector, landmarker, outliner })
}

/// A face and its eyes.
pub(crate) struct Judged {
    pub face: Face,
    pub eyes: FaceEyes,
    /// How sure the landmark model was that it outlined a face (0 to 1).
    pub presence: f32,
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
                    "presence": (j.presence * 100.0).round() / 100.0,
                    "lids": j.eyes.lids,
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

/// The eyelids the landmark model outlined on a face: each eye's centre in the image, and its lids.
struct Outlined {
    centres: [(f32, f32); 2],
    lids: [Option<Lids>; 2],
    presence: f32,
}

/// Outline the eyelids of the face in `face`'s box, its eyes near `right` and `left` (image pixels).
fn outline(img: &Rgb32f, models: &Models, face: &Face, right: (f32, f32), left: (f32, f32)) -> Option<Outlined> {
    let (iw, ih) = (img.width as f32, img.height as f32);
    let centre = ((face.x0 + face.x1) * iw / 2.0, (face.y0 + face.y1) * ih / 2.0);
    let size = CROP * ((face.x1 - face.x0) * iw).max((face.y1 - face.y0) * ih);
    let crop = eyes::face_crop(img, centre, size, right, left, landmarks::SIDE)?;
    let points: FacePoints = models.landmarker.run(crop.rgb.clone()).ok()?;
    let eye = |ring: &[usize], corners: &landmarks::EyePoints| {
        let ((cx, cy), width) = points.eye_centre(ring)?;
        // the eye crop runs from the corner on the picture's left to the one on its right; the iris model reads the
        // subject's right eye as it is and the left one mirrored
        let (a, b) = (points.at(corners.corners.0)?, points.at(corners.corners.1)?);
        let (a, b) = (crop.to_image(a.0, a.1), crop.to_image(b.0, b.1));
        let mirror = corners.corners == landmarks::LEFT_EYE.corners;
        let (from, to) = if mirror { (b, a) } else { (a, b) };
        let eye = eyes::eye_crop(img, from, to, landmarks::EYE_SIDE, mirror)?;
        let ratio = models.outliner.run(eye.rgb).ok()?.openness()?;
        Some((crop.to_image(cx, cy), Lids { ratio, width }))
    };
    let (r, l) = (eye(&landmarks::RIGHT_RING, &landmarks::RIGHT_EYE), eye(&landmarks::LEFT_RING, &landmarks::LEFT_EYE));
    Some(Outlined { centres: [r.map_or(right, |e| e.0), l.map_or(left, |e| e.0)], lids: [r.map(|e| e.1), l.map(|e| e.1)], presence: points.presence })
}

/// Find the faces in `img` (upright, linear) and measure their eyes.
pub(crate) fn check_image(img: &Rgb32f, models: &Models) -> Result<PhotoEyes, String> {
    let (rgb, w, h) = detector_rgb(img, LOOK_EDGE);
    let found = models.detector.detect(&rgb, w, h, &Options { score: MIN_SCORE, ..Options::default() }).map_err(|e| e.to_string())?;
    let (iw, ih) = (img.width as f32, img.height as f32);
    let mut out = PhotoEyes { faces: Vec::new(), small: 0 };
    for face in found {
        let [r, l, ..] = face.landmarks;
        let (r, l) = ((r.0 * iw, r.1 * ih), (l.0 * iw, l.1 * ih));
        // the outlined eyes are where to measure focus too: the detector's eye points stray on turned faces
        let outlined = outline(img, models, &face, r, l);
        let (mr, ml) = match &outlined {
            Some(o) if o.presence >= MIN_PRESENCE => (o.centres[0], o.centres[1]),
            _ => (r, l),
        };
        let Some(measured) = eyes::measure(img, mr, ml) else {
            out.small += 1;
            continue;
        };
        let presence = outlined.as_ref().map_or(0.0, |o| o.presence);
        // a crop the model doubts is a face: its lids say nothing, so neither eye is judged open or closed
        let lids = outlined.filter(|o| o.presence >= MIN_PRESENCE).map_or([None, None], |o| o.lids);
        out.faces.push(Judged { face, eyes: measured.with_lids(lids), presence, size: (img.width, img.height) });
    }
    Ok(out)
}

/// The eye check of photo `id`.
pub(crate) fn check(s: &mut Session, id: PhotoId, models: &Models) -> Result<PhotoEyes, String> {
    let img = upright_source(s, id)?;
    check_image(&img, models)
}

/// Sort key for a burst's best photo: fewer closed eyes first, then photos where eyes were judged,
/// then focus (the eyes' when judged, else the frame's). Larger is better. A face whose eyes were only
/// unsure still had its eye focus measured, and that outranks a photo with frame focus alone: the two
/// scales don't compare, and mixing them would let a sharp background beat sharp eyes.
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
