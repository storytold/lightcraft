//! Eye checks for assisted culling: given where a face detector put the two eyes, measure how
//! sharp each eye is and whether it looks open. Classical image statistics, no learned model
//! beyond the detector that found the face.
//!
//! Each eye is resampled into a small patch aligned with the line between the eyes (so a tilted
//! head reads like an upright one) at a fixed scale, [`NORM_IOD`] pixels between the eyes, so
//! scores compare across photos whatever the size of the face in the frame.
//!
//! - **Sharpness** (0 to 100): the detail energy (Laplacian) of the patch's busiest fifth, relative
//!   to the patch's contrast, so a dim eye and a bright eye of the same focus score alike.
//! - **Openness** (a fraction of the distance between the eyes): how tall the dark band through the
//!   middle of the eye is. An open eye shows the iris and pupil, about a fifth of that distance
//!   tall less what the lids cover; a closed eye shows a thin lash line.
//! - **Catchlight / sclera** (0 to 1): how much brighter than the eye's surroundings the brightest
//!   part of its middle band is. An open eye has white of the eye and often a catchlight; a closed
//!   eye is skin.
//!
//! These are heuristics: dark glasses, heavy shadow, strong make-up and eyes seen from the side
//! fool them, which is why the result is [`EyeState::Unsure`] rather than a guess when the cues
//! disagree or the face is too small. On real photos they miss most closed eyes, so when a face
//! landmark model has outlined the eyelids ([`face_crop`] makes its input) the lids decide
//! instead ([`FaceEyes::with_lids`]): the gap between them over the eye's width.

use lightcraft_raster::Rgb32f;

/// Distance between the eyes, in patch pixels, that every eye is measured at.
pub const NORM_IOD: f32 = 128.0;
/// Smallest distance between the eyes, in source pixels, an eye is judged at all.
pub const MIN_IOD: f32 = 24.0;
/// Below this distance between the eyes (source pixels) the patch is magnified: the photo has too
/// few pixels for fine focus, so sharpness only tells a gross miss.
pub const DETAIL_IOD: f32 = 64.0;
/// Patch width and height as fractions of the distance between the eyes.
const PATCH_W: f32 = 0.6;
const PATCH_H: f32 = 0.44;
/// Half-height of the band through the eye's middle the dark run must cross, a fraction of the
/// distance between the eyes.
const BAND: f32 = 0.08;

/// Openness at or above this (fraction of the distance between the eyes) reads as open.
pub const OPEN_AT: f32 = 0.085;
/// Openness at or below this reads as closed.
pub const CLOSED_AT: f32 = 0.05;
/// Sclera / catchlight cue below this, with a thin dark band, confirms a closed eye.
pub const DULL_AT: f32 = 0.35;
/// Lid gap over eye width (from an eye landmark model's lid outline) at or above this reads as open. Set on 96
/// hand-labelled eyes from real portraits and events: open eyes read 0.30 to 0.41 (a quarter 0.25 to 0.30), eyes
/// half shut or squinting 0.19 to 0.33, closed eyes 0.09 to 0.24 (median 0.20).
pub const LIDS_OPEN_AT: f32 = 0.25;
/// Lid gap over eye width at or below this reads as closed: on those eyes, 23 of 26 closed eyes and none of 41
/// open ones (2 of 19 half-shut ones).
pub const LIDS_CLOSED_AT: f32 = 0.22;
/// An eye seen less than this wide, against the other eye, is turned too far away to judge.
const TURNED_AWAY: f32 = 0.45;

/// What an eye looks like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EyeState {
    Open,
    Closed,
    /// The cues disagree, or there is too little to go on.
    Unsure,
}

impl EyeState {
    pub fn as_str(self) -> &'static str {
        match self {
            EyeState::Open => "open",
            EyeState::Closed => "closed",
            EyeState::Unsure => "unsure",
        }
    }
}

/// One eye's measurements.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Eye {
    /// Where the detector put it, in pixels of the image measured.
    pub x: f32,
    pub y: f32,
    /// 0 (blurred) to 100 (crisp).
    pub sharpness: f32,
    /// With the eyelids outlined ([`FaceEyes::lids`]): the gap between them over the eye's width. Without: the
    /// height of the dark band through the eye, a fraction of the distance between the eyes.
    pub openness: f32,
    /// How much the brightest part of the eye's middle stands out (0 to 1).
    pub bright: f32,
    pub state: EyeState,
}

/// Both eyes of a face.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FaceEyes {
    /// Distance between the eyes in pixels of the image measured.
    pub iod: f32,
    /// The subject's right eye (left in the picture) and left eye.
    pub eyes: [Eye; 2],
    /// Open or closed was read from the eyelids a landmark model outlined, not from image statistics.
    pub lids: bool,
}

/// One eye as a landmark model outlined it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lids {
    /// The gap between the lids over the eye's width.
    pub ratio: f32,
    /// How wide the eye is, in any unit common to both eyes (to tell a face turned away).
    pub width: f32,
}

impl FaceEyes {
    /// Whether the photo had pixels enough for fine focus on this face (see [`DETAIL_IOD`]).
    pub fn fine_detail(&self) -> bool {
        self.iod >= DETAIL_IOD
    }
    /// The face's eyes read closed: both closed, or one closed and the other unsure.
    pub fn closed(&self) -> bool {
        let [a, b] = self.eyes.map(|e| e.state);
        matches!((a, b), (EyeState::Closed, EyeState::Closed) | (EyeState::Closed, EyeState::Unsure) | (EyeState::Unsure, EyeState::Closed))
    }
    /// Both eyes read open.
    pub fn open(&self) -> bool {
        self.eyes.iter().all(|e| e.state == EyeState::Open)
    }
    /// The sharper eye's sharpness (the eye a photographer focuses on is the one that should be crisp).
    pub fn sharpness(&self) -> f32 {
        self.eyes[0].sharpness.max(self.eyes[1].sharpness)
    }
    /// Open or closed from the eyelids instead: each eye's lid gap over its width. An eye seen far narrower than the
    /// other (the face turned away) is unsure, as is an eye the model did not outline.
    pub fn with_lids(mut self, lids: [Option<Lids>; 2]) -> FaceEyes {
        let widest = lids.iter().flatten().map(|l| l.width).fold(0.0f32, f32::max);
        for (eye, l) in self.eyes.iter_mut().zip(lids) {
            (eye.openness, eye.state) = match l {
                Some(l) if l.ratio.is_finite() && l.width >= TURNED_AWAY * widest => (l.ratio, lid_state(l.ratio)),
                Some(l) => (l.ratio, EyeState::Unsure),
                None => (0.0, EyeState::Unsure),
            };
        }
        self.lids = true;
        self
    }
}

fn lid_state(ratio: f32) -> EyeState {
    if ratio >= LIDS_OPEN_AT {
        EyeState::Open
    } else if ratio <= LIDS_CLOSED_AT {
        EyeState::Closed
    } else {
        EyeState::Unsure
    }
}

/// A square crop of a face turned so its eyes are level, for a face landmark model, and how its pixels map back
/// to the image's.
#[derive(Clone, Debug)]
pub struct FaceCrop {
    /// Its side in pixels.
    pub side: usize,
    /// Red plane, then green, then blue: sRGB-encoded, 0 to 1, the face brought to a normal brightness.
    pub rgb: Vec<f32>,
    centre: (f32, f32),
    /// Unit vector along the eye line, in the image.
    axis: (f32, f32),
    /// Image pixels per crop pixel.
    scale: f32,
    /// Mirrored left to right.
    mirror: bool,
}

impl FaceCrop {
    /// Where a crop pixel is in the image.
    pub fn to_image(&self, x: f32, y: f32) -> (f32, f32) {
        let half = self.side as f32 / 2.0;
        let u = if self.mirror { half - x } else { x - half };
        let (du, dv) = (u * self.scale, (y - half) * self.scale);
        (self.centre.0 + du * self.axis.0 - dv * self.axis.1, self.centre.1 + du * self.axis.1 + dv * self.axis.0)
    }
    /// Image pixels per crop pixel.
    pub fn scale(&self) -> f32 {
        self.scale
    }
}

/// Crop the face centred on `centre`, `size` image pixels across, turned so the line from `right` to `left` eye is
/// level, to `side` × `side` pixels. `None` for a degenerate face or crop.
pub fn face_crop(img: &Rgb32f, centre: (f32, f32), size: f32, right: (f32, f32), left: (f32, f32), side: usize) -> Option<FaceCrop> {
    crop(img, centre, size, right, left, side, false)
}

/// Width of an eye crop as a multiple of the distance between the eye's corners.
const EYE_CROP: f32 = 2.3;

/// Crop one eye for an eye landmark model: centred between its corners `from` and `to` (image pixels), level along
/// the line from one to the other, [`EYE_CROP`] times as wide as they are apart, `side` × `side` pixels; `mirror`
/// flips it left to right (a model of one eye reads the other eye mirrored).
pub fn eye_crop(img: &Rgb32f, from: (f32, f32), to: (f32, f32), side: usize, mirror: bool) -> Option<FaceCrop> {
    let centre = ((from.0 + to.0) / 2.0, (from.1 + to.1) / 2.0);
    let size = EYE_CROP * ((to.0 - from.0).powi(2) + (to.1 - from.1).powi(2)).sqrt();
    crop(img, centre, size, from, to, side, mirror)
}

fn crop(img: &Rgb32f, centre: (f32, f32), size: f32, right: (f32, f32), left: (f32, f32), side: usize, mirror: bool) -> Option<FaceCrop> {
    let (dx, dy) = (left.0 - right.0, left.1 - right.1);
    let len = (dx * dx + dy * dy).sqrt();
    if !(len.is_finite() && len > 1e-3 && size.is_finite() && size >= 1.0 && centre.0.is_finite() && centre.1.is_finite())
        || side == 0
        || side > 1024
        || img.width == 0
        || img.height == 0
    {
        return None;
    }
    let mut crop = FaceCrop { side, rgb: Vec::new(), centre, axis: (dx / len, dy / len), scale: size / side as f32, mirror };
    let sub = (crop.scale.ceil() as usize).clamp(1, 4);
    let mut px = Vec::with_capacity(side * side);
    for y in 0..side {
        for x in 0..side {
            let mut acc = [0f32; 3];
            for sy in 0..sub {
                for sx in 0..sub {
                    let (fx, fy) = (x as f32 + (sx as f32 + 0.5) / sub as f32, y as f32 + (sy as f32 + 0.5) / sub as f32);
                    let (ix, iy) = crop.to_image(fx, fy);
                    let c = img.sample_bilinear(ix, iy);
                    acc = [acc[0] + c[0], acc[1] + c[1], acc[2] + c[2]];
                }
            }
            px.push(acc.map(|v| v / (sub * sub) as f32));
        }
    }
    let mid = quantile(&px.iter().map(|c| luma(*c)).collect::<Vec<_>>(), 0.5);
    let gain = if mid > 1e-6 { (0.18 / mid).clamp(0.25, 32.0) } else { 1.0 };
    let n = side * side;
    crop.rgb = vec![0.0; 3 * n];
    for (i, c) in px.iter().enumerate() {
        for (ch, v) in c.iter().enumerate() {
            if let Some(o) = crop.rgb.get_mut(ch * n + i) {
                *o = lightcraft_color::transfer::linear_to_srgb((v * gain).clamp(0.0, 1.0));
            }
        }
    }
    Some(crop)
}

/// A patch of sRGB-encoded luminance.
struct Patch {
    w: usize,
    h: usize,
    v: Vec<f32>,
}

impl Patch {
    fn at(&self, x: usize, y: usize) -> f32 {
        self.v.get(y * self.w + x).copied().unwrap_or(0.0)
    }
}

fn luma(c: [f32; 3]) -> f32 {
    0.2627 * c[0] + 0.678 * c[1] + 0.0593 * c[2]
}

/// `q`-quantile (0..1) of `v` (sorted copy).
fn quantile(v: &[f32], q: f32) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s: Vec<f32> = v.iter().copied().filter(|x| x.is_finite()).collect();
    if s.is_empty() {
        return 0.0;
    }
    s.sort_by(f32::total_cmp);
    let i = ((s.len() - 1) as f32 * q.clamp(0.0, 1.0)).round() as usize;
    s.get(i).copied().unwrap_or(0.0)
}

/// Linear luminance of the patch around `c` along the eye axis `e` (unit) at `scale` source pixels
/// per patch pixel, averaging `sub × sub` points per patch pixel when the source is finer.
fn sample(img: &Rgb32f, c: (f32, f32), e: (f32, f32), scale: f32) -> Patch {
    let w = (PATCH_W * NORM_IOD).round() as usize;
    let h = (PATCH_H * NORM_IOD).round() as usize;
    let n = (-e.1, e.0); // perpendicular, pointing down the face for an upright face
    let sub = (scale.ceil() as usize).clamp(1, 4);
    let mut v = Vec::with_capacity(w * h);
    for py in 0..h {
        for px in 0..w {
            let mut acc = 0.0;
            for sy in 0..sub {
                for sx in 0..sub {
                    let du = (px as f32 + (sx as f32 + 0.5) / sub as f32 - w as f32 / 2.0) * scale;
                    let dv = (py as f32 + (sy as f32 + 0.5) / sub as f32 - h as f32 / 2.0) * scale;
                    let x = c.0 + du * e.0 + dv * n.0;
                    let y = c.1 + du * e.1 + dv * n.1;
                    acc += luma(img.sample_bilinear(x, y));
                }
            }
            v.push(acc / (sub * sub) as f32);
        }
    }
    Patch { w, h, v }
}

/// Sharpness 0..100 of a patch (sRGB-encoded): Laplacian energy of its busiest fifth over its contrast squared.
fn sharpness(p: &Patch, contrast: f32) -> f32 {
    let mut lap = Vec::with_capacity(p.w * p.h);
    for y in 1..p.h.saturating_sub(1) {
        for x in 1..p.w.saturating_sub(1) {
            let l = 4.0 * p.at(x, y) - p.at(x - 1, y) - p.at(x + 1, y) - p.at(x, y - 1) - p.at(x, y + 1);
            lap.push(l * l);
        }
    }
    if lap.is_empty() {
        return 0.0;
    }
    lap.sort_by(f32::total_cmp);
    let top = lap.get(lap.len() * 4 / 5..).unwrap_or_default();
    let e = top.iter().sum::<f32>() / top.len().max(1) as f32;
    let v = e / (contrast * contrast).max(0.0025);
    let s = 100.0 * (1.0 - (-v / 0.06).exp());
    if s.is_finite() { s } else { 0.0 }
}

/// Openness and the bright cue of a patch (sRGB-encoded).
fn openness(p: &Patch) -> (f32, f32) {
    let (lo, mid, hi) = (quantile(&p.v, 0.05), quantile(&p.v, 0.5), quantile(&p.v, 0.98));
    let contrast = (hi - lo).max(0.02);
    let dark = lo + 0.5 * (mid - lo);
    let cy = p.h as f32 / 2.0;
    let band = BAND * NORM_IOD;
    let (y0, y1) = ((cy - band).max(0.0) as usize, ((cy + band) as usize).min(p.h.saturating_sub(1)));
    let (x0, x1) = ((p.w as f32 * 0.25) as usize, (p.w as f32 * 0.75) as usize);
    let mut runs = Vec::new();
    for x in x0..x1 {
        // the longest run of dark pixels in this column that crosses the band
        let (mut best, mut start) = (0usize, None::<usize>);
        for y in 0..=p.h {
            let is_dark = y < p.h && p.at(x, y) < dark;
            match (is_dark, start) {
                (true, None) => start = Some(y),
                (false, Some(s)) => {
                    if s <= y1 && y > y0 {
                        best = best.max(y - s);
                    }
                    start = None;
                }
                _ => {}
            }
        }
        runs.push(best as f32);
    }
    let open = quantile(&runs, 0.75) / NORM_IOD;
    // bright: the brightest of the band's middle half against the patch's middle, over its contrast
    let mut band_px = Vec::new();
    for y in y0..=y1 {
        for x in (p.w / 8)..(p.w - p.w / 8) {
            band_px.push(p.at(x, y));
        }
    }
    let bright = ((quantile(&band_px, 0.97) - mid) / contrast).clamp(0.0, 1.0);
    (open, bright)
}

fn state(open: f32, bright: f32) -> EyeState {
    if open >= OPEN_AT {
        EyeState::Open
    } else if open <= CLOSED_AT && bright < DULL_AT {
        EyeState::Closed
    } else {
        EyeState::Unsure
    }
}

/// Measure the eyes at `right` and `left` (the subject's right eye, on the picture's left, and left
/// eye, in pixels of `img`, linear light, upright). `None` when the eyes are too close together in
/// pixels to judge, or not in the picture.
pub fn measure(img: &Rgb32f, right: (f32, f32), left: (f32, f32)) -> Option<FaceEyes> {
    let (dx, dy) = (left.0 - right.0, left.1 - right.1);
    let iod = (dx * dx + dy * dy).sqrt();
    if !iod.is_finite() || iod < MIN_IOD {
        return None;
    }
    let inside = |p: (f32, f32)| p.0 >= 0.0 && p.1 >= 0.0 && p.0 < img.width as f32 && p.1 < img.height as f32;
    if !inside(right) || !inside(left) {
        return None;
    }
    let e = (dx / iod, dy / iod);
    let scale = iod / NORM_IOD;
    let patches = [sample(img, right, e, scale), sample(img, left, e, scale)];
    // one exposure for both eyes: their surroundings' middle brought to a mid grey, then sRGB-encoded
    let mid = quantile(&patches.iter().flat_map(|p| p.v.iter().copied()).collect::<Vec<_>>(), 0.5);
    let gain = if mid > 1e-6 { (0.18 / mid).clamp(0.25, 32.0) } else { 1.0 };
    let measure_one = |mut p: Patch, at: (f32, f32)| {
        for v in &mut p.v {
            *v = lightcraft_color::transfer::linear_to_srgb((*v * gain).clamp(0.0, 1.0));
        }
        let contrast = (quantile(&p.v, 0.95) - quantile(&p.v, 0.05)).max(0.05);
        let s = sharpness(&p, contrast);
        let (open, bright) = openness(&p);
        Eye { x: at.0, y: at.1, sharpness: s, openness: open, bright, state: state(open, bright) }
    };
    let [a, b] = patches;
    Some(FaceEyes { iod, eyes: [measure_one(a, right), measure_one(b, left)], lids: false })
}

/// The patch an eye is measured on, as 8-bit grey (sRGB-encoded, the face's exposure brought to a
/// mid grey), with its size: for looking at what the measurements saw.
pub fn patch_grey(img: &Rgb32f, right: (f32, f32), left: (f32, f32), which: usize) -> Option<(Vec<u8>, usize, usize)> {
    let (dx, dy) = (left.0 - right.0, left.1 - right.1);
    let iod = (dx * dx + dy * dy).sqrt();
    if !iod.is_finite() || iod < MIN_IOD {
        return None;
    }
    let e = (dx / iod, dy / iod);
    let patches = [sample(img, right, e, iod / NORM_IOD), sample(img, left, e, iod / NORM_IOD)];
    let mid = quantile(&patches.iter().flat_map(|p| p.v.iter().copied()).collect::<Vec<_>>(), 0.5);
    let gain = if mid > 1e-6 { (0.18 / mid).clamp(0.25, 32.0) } else { 1.0 };
    let p = patches.into_iter().nth(which)?;
    let px = p.v.iter().map(|v| (lightcraft_color::transfer::linear_to_srgb((v * gain).clamp(0.0, 1.0)) * 255.0).round() as u8).collect();
    Some((px, p.w, p.h))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A synthetic face patch: skin, and at each eye either an open eye (white almond, dark iris,
    /// catchlight) or a closed one (a thin dark lash line), blurred by `blur` pixels.
    fn face(open: bool, blur: usize, iod: f32) -> (Rgb32f, (f32, f32), (f32, f32)) {
        let (w, h) = ((iod * 3.0) as usize, (iod * 2.0) as usize);
        let mut img = Rgb32f::new(w, h);
        let skin = [0.35, 0.22, 0.16];
        let r = (iod, iod * 0.9);
        let l = (iod * 2.0, iod * 0.9);
        for y in 0..h {
            for x in 0..w {
                let mut c = skin;
                for e in [r, l] {
                    let (dx, dy) = ((x as f32 - e.0) / iod, (y as f32 - e.1) / iod);
                    if open {
                        // almond: |dx| < 0.15, |dy| < 0.07 shaped
                        let almond = (dx / 0.15).powi(2) + (dy / 0.07).powi(2) < 1.0;
                        let iris = dx * dx + dy * dy < 0.09f32.powi(2) && dy.abs() < 0.075;
                        let glint = (dx - 0.02).powi(2) + (dy + 0.02).powi(2) < 0.012f32.powi(2);
                        if glint {
                            c = [0.9, 0.9, 0.9];
                        } else if iris {
                            c = [0.03, 0.025, 0.02];
                        } else if almond {
                            c = [0.6, 0.58, 0.55];
                        }
                    } else if dx.abs() < 0.15 && (dy - 0.01 * (dx * 20.0).cos()).abs() < 0.012 {
                        c = [0.04, 0.03, 0.03];
                    }
                    // a little skin texture
                    if c == skin {
                        let t = (((x * 7919 + y * 104_729) % 97) as f32 / 97.0 - 0.5) * 0.02;
                        c = [c[0] + t, c[1] + t, c[2] + t];
                    }
                }
                img.data[y * w + x] = c;
            }
        }
        (box_blur(&img, blur), r, l)
    }

    fn box_blur(img: &Rgb32f, r: usize) -> Rgb32f {
        if r == 0 {
            return img.clone();
        }
        let (w, h) = (img.width, img.height);
        let mut out = img.clone();
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0f32; 3];
                let mut n = 0.0;
                for yy in y.saturating_sub(r)..(y + r + 1).min(h) {
                    for xx in x.saturating_sub(r)..(x + r + 1).min(w) {
                        let c = img.data[yy * w + xx];
                        acc = [acc[0] + c[0], acc[1] + c[1], acc[2] + c[2]];
                        n += 1.0;
                    }
                }
                out.data[y * w + x] = acc.map(|v| v / n);
            }
        }
        out
    }

    #[test]
    fn open_and_closed_eyes_read_apart() {
        for iod in [60.0, 200.0] {
            let (img, r, l) = face(true, 0, iod);
            let open = measure(&img, r, l).unwrap();
            assert!(open.open(), "open eyes at iod {iod}: {open:?}");
            let (img, r, l) = face(false, 0, iod);
            let shut = measure(&img, r, l).unwrap();
            assert!(shut.closed(), "closed eyes at iod {iod}: {shut:?}");
            assert!(open.eyes[0].openness > shut.eyes[0].openness * 2.0);
        }
    }

    #[test]
    fn a_blurred_eye_is_less_sharp_and_a_tilted_face_reads_the_same() {
        let (img, r, l) = face(true, 0, 160.0);
        let (soft, ..) = face(true, 6, 160.0);
        let (a, b) = (measure(&img, r, l).unwrap(), measure(&soft, r, l).unwrap());
        assert!(a.sharpness() > b.sharpness() + 10.0, "sharp {} vs blurred {}", a.sharpness(), b.sharpness());
        // the same face turned upside down (eyes swapped and the axis reversed) reads the same
        let mut flipped = img.clone();
        flipped.data.reverse();
        let (w, h) = (img.width as f32, img.height as f32);
        let f = measure(&flipped, (w - l.0, h - l.1), (w - r.0, h - r.1)).unwrap();
        assert!(f.open() && (f.sharpness() - a.sharpness()).abs() < 10.0, "{f:?} vs {a:?}");
    }

    #[test]
    fn the_lids_decide_once_outlined_and_a_face_turned_away_is_unsure() {
        let (img, r, l) = face(true, 0, 160.0);
        let classical = measure(&img, r, l).unwrap();
        let lid = |ratio, width| Some(Lids { ratio, width });
        let blink = classical.with_lids([lid(0.05, 30.0), lid(0.04, 31.0)]);
        assert!(blink.closed() && blink.lids && blink.sharpness() == classical.sharpness(), "{blink:?}");
        assert!(classical.with_lids([lid(0.3, 30.0), lid(0.28, 29.0)]).open());
        let turned = classical.with_lids([lid(0.02, 30.0), lid(0.03, 6.0)]);
        assert_eq!(turned.eyes[1].state, EyeState::Unsure, "the far eye of a turned face");
        assert!(turned.closed(), "the near eye still reads closed, and the far one cannot clear it");
        assert!(!classical.with_lids([None, lid(0.03, 20.0)]).open());
    }

    #[test]
    fn a_face_crop_levels_the_eyes_and_maps_back() {
        let (img, r, l) = face(true, 0, 100.0);
        // the face turned a quarter: the eyes one above the other
        let mut turned = Rgb32f::new(img.height, img.width);
        for y in 0..img.height {
            for x in 0..img.width {
                turned.data[x * img.height + (img.height - 1 - y)] = img.data[y * img.width + x];
            }
        }
        let rot = |p: (f32, f32)| (img.height as f32 - p.1, p.0);
        let (tr, tl) = (rot(r), rot(l));
        let centre = ((tr.0 + tl.0) / 2.0, (tr.1 + tl.1) / 2.0);
        let crop = face_crop(&turned, centre, 250.0, tr, tl, 100).unwrap();
        assert_eq!(crop.rgb.len(), 3 * 100 * 100);
        // the eyes come out level, either side of the middle, and map back to where they were
        let (cr, cl) = ((50.0 - 20.0, 50.0), (50.0 + 20.0, 50.0));
        let (br, bl) = (crop.to_image(cr.0, cr.1), crop.to_image(cl.0, cl.1));
        assert!((br.0 - tr.0).abs() < 1.0 && (br.1 - tr.1).abs() < 1.0 && (bl.0 - tl.0).abs() < 1.0, "{br:?} {tr:?} {bl:?} {tl:?}");
        // the iris (dark) is at the eye, skin (lighter) above it
        let red = |x: usize, y: usize| crop.rgb[y * 100 + x];
        assert!(red(30, 50) < red(30, 35), "iris {} skin {}", red(30, 50), red(30, 35));
        assert!(face_crop(&turned, centre, 250.0, tr, tr, 100).is_none(), "no eye line");
        // an eye crop, and the same eye mirrored: its middle maps to the same place, its sides swap
        let a = (tr.0, tr.1 - 15.0);
        let b = (tr.0, tr.1 + 15.0);
        let (plain, mirrored) = (eye_crop(&turned, a, b, 64, false).unwrap(), eye_crop(&turned, a, b, 64, true).unwrap());
        let (p, m) = (plain.to_image(32.0, 32.0), mirrored.to_image(32.0, 32.0));
        assert!((p.0 - m.0).abs() < 1e-3 && (p.1 - m.1).abs() < 1e-3);
        let (p, m) = (plain.to_image(10.0, 32.0), mirrored.to_image(54.0, 32.0));
        assert!((p.0 - m.0).abs() < 1e-3 && (p.1 - m.1).abs() < 1e-3, "{p:?} {m:?}");
        assert!((plain.rgb[32 * 64 + 10] - mirrored.rgb[32 * 64 + 53]).abs() < 1e-4);
        assert!(face_crop(&turned, centre, f32::NAN, tr, tl, 100).is_none());
    }

    #[test]
    fn tiny_or_outside_faces_are_not_judged() {
        let (img, ..) = face(true, 0, 60.0);
        assert!(measure(&img, (10.0, 10.0), (20.0, 10.0)).is_none(), "eyes 10 px apart");
        assert!(measure(&img, (-50.0, 10.0), (50.0, 10.0)).is_none(), "an eye outside");
        assert!(measure(&img, (f32::NAN, 10.0), (50.0, 10.0)).is_none());
        let empty = Rgb32f::new(0, 0);
        assert!(measure(&empty, (0.0, 0.0), (40.0, 0.0)).is_none());
    }
}
