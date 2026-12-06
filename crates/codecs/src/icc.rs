//! ICC profiles: parsing (via `craft-cms`), matrix/TRC extraction, CMS fallback for LUT/CMYK profiles,
//! writing matrix/TRC profiles for export embedding, and reading camera (input) profiles for raw photos.

use crate::space::{NamedSpace, Trc, rgb_to_xyz_d50};
use craft_cms::{Builtin, ColorSpace, Curve, Intent, Pcs, Profile, ProfileClass, Transform, TransformOptions};
use lightcraft_color::{D50, Mat3, RgbSpace, Xy, bradford};
use serde::{Deserialize, Serialize};

/// Colour model of the profile's device space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IccColorModel {
    Rgb,
    Gray,
    Cmyk,
    Other,
}

/// How a profile can be applied.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum IccKind {
    /// RGB matrix/TRC (shaper) profile: exact, applied by us.
    MatrixTrc { to_xyz_d50: Mat3, trc: [Trc; 3] },
    /// Grayscale profile with a `kTRC`.
    Gray { trc: Trc },
    /// LUT-based (A2B), CMYK or otherwise needs a full CMS conversion.
    NeedsCms,
}

/// Summary of a parsed ICC profile.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IccInfo {
    pub model: IccColorModel,
    pub kind: IccKind,
    /// Recognised well-known RGB space (by colorants), if any.
    pub named: Option<NamedSpace>,
    pub description: Option<String>,
}

/// Parse an ICC profile. Returns `None` for malformed or unsupported data (never panics).
pub fn parse(bytes: &[u8]) -> Option<IccInfo> {
    let p = Profile::parse(bytes).ok()?;
    Some(info_of(&p))
}

fn info_of(p: &Profile) -> IccInfo {
    let desc = p.description.trim_end_matches('\0').trim().to_string();
    let description = if desc.is_empty() { None } else { Some(desc) };
    let model = match p.color_space {
        ColorSpace::Rgb => IccColorModel::Rgb,
        ColorSpace::Gray => IccColorModel::Gray,
        ColorSpace::Cmyk => IccColorModel::Cmyk,
        _ => IccColorModel::Other,
    };
    let has_lut = p.a2b[0].is_some() || p.a2b[1].is_some();
    let kind = if model == IccColorModel::Rgb && p.is_matrix_shaper() && p.pcs == Pcs::Xyz {
        let to_xyz_d50 = Mat3(p.matrix.unwrap_or([[0.0; 3]; 3]));
        let trc =
            p.trc.as_ref().map(|ts| [trc_from_icc(&ts[0]), trc_from_icc(&ts[1]), trc_from_icc(&ts[2])]).unwrap_or([Trc::Srgb, Trc::Srgb, Trc::Srgb]);
        if to_xyz_d50.determinant().abs() > 1e-6 && trc.iter().all(valid_trc) { IccKind::MatrixTrc { to_xyz_d50, trc } } else { IccKind::NeedsCms }
    } else if model == IccColorModel::Gray && p.gray_trc.is_some() && !has_lut {
        let trc = p.gray_trc.as_ref().map(trc_from_icc).unwrap_or(Trc::Srgb);
        if valid_trc(&trc) { IccKind::Gray { trc } } else { IccKind::NeedsCms }
    } else {
        IccKind::NeedsCms
    };
    let named = match &kind {
        IccKind::MatrixTrc { to_xyz_d50, .. } => NamedSpace::recognize(to_xyz_d50),
        _ => None,
    };
    IccInfo { model, kind, named, description }
}

fn valid_trc(t: &Trc) -> bool {
    match t {
        Trc::Parametric(p) => matches!(p.len(), 1 | 3 | 4 | 5 | 7) && p.iter().all(|v| v.is_finite()),
        Trc::Gamma(g) => g.is_finite() && *g > 0.0,
        _ => true,
    }
}

fn trc_from_icc(t: &Curve) -> Trc {
    match t {
        Curve::Identity => Trc::Linear,
        Curve::Gamma(g) => Trc::Gamma(*g as f32),
        Curve::Parametric { kind, p } => Trc::Parametric(p[..Curve::param_count(*kind)].iter().map(|&v| v as f32).collect()),
        Curve::Table(v) if v.is_empty() => Trc::Linear,
        Curve::Table(v) if v.len() == 1 => Trc::Gamma(v[0]),
        Curve::Table(v) => Trc::Table(v.iter().map(|&x| (x.clamp(0.0, 1.0) * 65535.0).round() as u16).collect()),
    }
}

fn trc_to_icc(t: &Trc) -> Curve {
    match t {
        Trc::Linear => Curve::Identity,
        Trc::Srgb => Curve::Parametric { kind: 3, p: [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045, 0.0, 0.0] },
        Trc::Gamma(g) => Curve::Gamma(*g as f64),
        Trc::Rec709 => Curve::Parametric { kind: 3, p: [1.0 / 0.45, 1.0 / 1.099, 0.099 / 1.099, 1.0 / 4.5, 0.081, 0.0, 0.0] },
        Trc::Parametric(p) => {
            let kind = match p.len() {
                1 => 0,
                3 => 1,
                4 => 2,
                5 => 3,
                _ => 4,
            };
            let mut arr = [0.0f64; 7];
            for (dst, &src) in arr.iter_mut().zip(p.iter()) {
                *dst = src as f64;
            }
            Curve::Parametric { kind, p: arr }
        }
        Trc::Table(v) => Curve::Table(v.iter().map(|&x| x as f32 / 65535.0).collect()),
    }
}

/// ICC PCS illuminant (D50) as stored in profiles.
const ICC_D50: [f64; 3] = [0.9642, 1.0, 0.8249];

/// Build an ICC v4 display-class matrix/TRC profile for `space` with the given encoding curve
/// (D50 PCS, Bradford `chad`), for embedding in exported files.
pub fn write_matrix_trc(space: &RgbSpace, trc: &Trc) -> Vec<u8> {
    let mut p = Builtin::Srgb.profile().clone();
    p.matrix = Some(rgb_to_xyz_d50(space).0);
    let curve = trc_to_icc(trc);
    p.trc = Some([curve.clone(), curve.clone(), curve]);
    p.white_point = ICC_D50;
    p.chad = Some(bradford(space.white, D50).0);
    p.rendering_intent = Intent::Perceptual;
    p.description = match trc {
        t if t.is_linear() => format!("{} (linear)", space.name),
        _ => space.name.to_string(),
    };
    p.copyright = "No copyright, use freely".to_string();
    let encoded = p.with_encoded_bytes();
    craft_cms::normalize_for_embedding(encoded.to_bytes().to_vec())
}

/// A profile for one of the well-known spaces with its standard curve.
pub fn write_named(n: NamedSpace) -> Vec<u8> {
    write_matrix_trc(&n.rgb_space(), &n.trc())
}

/// How far from the identity a camera profile's tone curves may be (encoded vs linear, over `[0, 1]`) and still be
/// taken as linear: half an 8-bit step.
const CAMERA_LINEAR_TOLERANCE: f32 = 0.002;

/// Whether an ICC tone curve is the identity to within [`CAMERA_LINEAR_TOLERANCE`]. A sampled table is checked at
/// every node, since it is interpolated linearly between them and a 65-entry table can match the identity on a coarse
/// grid while stepping between its points; any other curve on a grid of 1025 points.
fn is_linear_curve(c: &Curve) -> bool {
    match c {
        Curve::Table(v) if v.len() >= 2 => {
            let last = (v.len() - 1) as f32;
            v.iter().enumerate().all(|(i, &y)| (y - i as f32 / last).abs() <= CAMERA_LINEAR_TOLERANCE)
        }
        c => {
            let t = trc_from_icc(c);
            (0..=1024).all(|i| {
                let x = i as f32 / 1024.0;
                (t.to_linear(x) - x).abs() <= CAMERA_LINEAR_TOLERANCE
            })
        }
    }
}

/// A camera's ICC profile (device class "input", `scnr`) reduced to what a raw photo's colour model takes from it.
#[derive(Clone, Debug, PartialEq)]
pub struct CameraInput {
    /// White-balanced linear camera RGB → XYZ (D50), scaled so camera white (1, 1, 1) is D50 with Y = 1: a DNG
    /// `ForwardMatrix` (DNG specification 1.7, chapter 6).
    pub forward_matrix: Mat3,
    /// The profile's description (`desc`), when it has one.
    pub description: Option<String>,
}

/// Why an ICC profile can't be used as a camera profile for raw photos.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraIccError {
    /// Not a readable ICC profile.
    Unreadable,
    /// A display, colour-space or printer profile: it describes encoded images, not a camera's sensor.
    NotInput,
    /// Not an RGB profile.
    NotRgb,
    /// Lookup tables (A2B) or a Lab connection space instead of a colorant matrix.
    NeedsLut,
    /// Tone curves that aren't linear: the profile was made for gamma-encoded images.
    NonLinear,
    /// A colorant matrix that can't describe a camera (not finite, not invertible, no positive white).
    BadMatrix,
}

impl std::fmt::Display for CameraIccError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            CameraIccError::Unreadable => "not a readable ICC profile",
            CameraIccError::NotInput => {
                "a display or colour-space profile (such as sRGB or Adobe RGB), not a camera profile: it describes encoded \
                 images, not a sensor. Choose it as the export colour space, or as the display profile in Settings"
            }
            CameraIccError::NotRgb => "not an RGB camera profile",
            CameraIccError::NeedsLut => "a camera profile built from lookup tables; only matrix camera profiles are supported for raw photos so far",
            CameraIccError::NonLinear => {
                "a camera profile with non-linear tone curves, made for gamma-encoded images; raw photos need a profile \
                 made from linear camera data"
            }
            CameraIccError::BadMatrix => "a camera profile whose colour matrix can't be used",
        })
    }
}

impl std::error::Error for CameraIccError {}

/// Read a camera (input-class) ICC profile for raw photos: an RGB matrix/TRC profile with an XYZ connection space and
/// linear tone curves, as made from a linear, white-balanced, unconverted chart shot. Its colorant matrix becomes a
/// forward matrix ([`CameraInput::forward_matrix`]). Anything else is refused with the reason; never panics.
pub fn camera_input(bytes: &[u8]) -> Result<CameraInput, CameraIccError> {
    let p = Profile::parse(bytes).map_err(|_| CameraIccError::Unreadable)?;
    if p.class != ProfileClass::Input {
        return Err(CameraIccError::NotInput);
    }
    if p.color_space != ColorSpace::Rgb {
        return Err(CameraIccError::NotRgb);
    }
    if p.pcs != Pcs::Xyz || !p.is_matrix_shaper() {
        return Err(CameraIccError::NeedsLut);
    }
    let (Some(matrix), Some(trc)) = (p.matrix, p.trc.as_ref()) else {
        return Err(CameraIccError::NeedsLut);
    };
    if !trc.iter().all(is_linear_curve) {
        return Err(CameraIccError::NonLinear);
    }
    let forward_matrix = forward_matrix(Mat3(matrix)).ok_or(CameraIccError::BadMatrix)?;
    let desc = p.description.trim_end_matches('\0').trim().to_string();
    Ok(CameraInput { forward_matrix, description: (!desc.is_empty()).then_some(desc) })
}

/// A colorant matrix as a DNG forward matrix: camera white (1, 1, 1) at D50 with Y = 1. Colorants that add up to
/// another white (a profile that skipped the adaptation to the connection space) are Bradford-adapted to D50.
fn forward_matrix(m: Mat3) -> Option<Mat3> {
    if !m.0.iter().flatten().all(|v| v.is_finite()) || m.determinant().abs() < 1e-9 {
        return None;
    }
    let white = m.apply([1.0; 3]);
    if !white.iter().all(|v| v.is_finite() && *v > 0.0) {
        return None;
    }
    let xy = Xy::from_xyz(white);
    let near_d50 = (xy.x - D50.x).abs() < 1e-3 && (xy.y - D50.y).abs() < 1e-3;
    let adapted = if near_d50 { m } else { bradford(xy, D50).mul(&m) };
    let y = adapted.apply([1.0; 3])[1];
    (y.is_finite() && y > 1e-6).then(|| Mat3(adapted.0.map(|row| row.map(|v| v / y))))
}

pub(crate) fn linear_rec2020_profile() -> Profile {
    let mut p = Builtin::Rec2020.profile().clone();
    p.trc = Some([Curve::Identity, Curve::Identity, Curve::Identity]);
    p
}

/// Convert device samples (0..1, interleaved, `channels` = 1, 3 or 4 matching the profile's colour
/// model) to linear Rec.2020 through a full CMS transform. `None` if the profile cannot be applied.
pub(crate) fn cms_to_linear_rec2020(icc: &[u8], samples: &[f32], channels: usize) -> Option<Vec<[f32; 3]>> {
    let src = Profile::parse(icc).ok()?;
    let expected = match src.color_space {
        ColorSpace::Rgb => 3,
        ColorSpace::Gray => 1,
        ColorSpace::Cmyk => 4,
        _ => return None,
    };
    if channels != expected {
        return None;
    }
    let dst = linear_rec2020_profile();
    let opts = TransformOptions { intent: Intent::RelativeColorimetric, bpc: false, precise_float: true };
    let t = Transform::with_options(&src, &dst, opts).ok()?;
    let n = samples.len() / channels;
    let mut out = vec![0f32; n * 3];
    const ROWS: usize = 1 << 16;
    let src_chunks = samples.chunks(ROWS * channels);
    let dst_chunks = out.chunks_mut(ROWS * 3);
    #[cfg(feature = "parallel")]
    {
        use rayon::prelude::*;
        let pairs: Vec<_> = src_chunks.zip(dst_chunks).collect();
        let ok = pairs.into_par_iter().all(|(s, d)| t.convert_f32(s, channels, d, 3, false).is_ok());
        if !ok {
            return None;
        }
    }
    #[cfg(not(feature = "parallel"))]
    for (s, d) in src_chunks.zip(dst_chunks) {
        t.convert_f32(s, channels, d, 3, false).ok()?;
    }
    Some(out.as_chunks::<3>().0.iter().map(|c| [c[0], c[1], c[2]]).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_color::{D65, DISPLAY_P3, PROPHOTO, SRGB};

    #[test]
    fn write_then_parse_recognises() {
        for n in NamedSpace::ALL {
            let bytes = write_named(n);
            assert!(bytes.len() > 128, "{n:?}");
            let info = parse(&bytes).expect("parses");
            assert_eq!(info.named, Some(n), "{n:?}");
            match info.kind {
                IccKind::MatrixTrc { trc, .. } => assert!(trc[0].approx_eq(&n.trc(), 2e-4), "{n:?} {:?}", trc[0]),
                k => panic!("{k:?}"),
            }
        }
    }

    #[test]
    fn tags_are_aligned() {
        for n in NamedSpace::ALL {
            for trc in [n.trc(), Trc::Linear] {
                let b = write_matrix_trc(&n.rgb_space(), &trc);
                assert_eq!(b.len() % 4, 0, "{n:?}");
                assert_eq!(u32::from_be_bytes(b[0..4].try_into().unwrap()) as usize, b.len());
                let count = u32::from_be_bytes(b[128..132].try_into().unwrap()) as usize;
                for t in 0..count {
                    let off = u32::from_be_bytes(b[132 + 12 * t + 4..132 + 12 * t + 8].try_into().unwrap());
                    assert_eq!(off % 4, 0, "{n:?} tag {t}");
                }
                assert!(parse(&b).is_some_and(|i| i.named == Some(n)), "{n:?}");
            }
        }
    }

    #[test]
    fn linear_profile() {
        let bytes = write_matrix_trc(&PROPHOTO, &Trc::Linear);
        let info = parse(&bytes).unwrap();
        assert_eq!(info.named, Some(NamedSpace::ProPhoto));
        let IccKind::MatrixTrc { trc, .. } = info.kind else { panic!() };
        assert!(trc[1].is_linear());
    }

    #[test]
    fn cms_path_matches_matrix_path() {
        let bytes = write_named(NamedSpace::DisplayP3);
        let px = [0.2f32, 0.5, 0.8];
        let out = cms_to_linear_rec2020(&bytes, &px, 3).unwrap()[0];
        let lin = px.map(|v| Trc::Srgb.to_linear(v));
        let m = DISPLAY_P3.to_space(&lightcraft_color::REC2020);
        let want = m.apply_f32(lin);
        for i in 0..3 {
            assert!((out[i] - want[i]).abs() < 2e-3, "{out:?} vs {want:?}");
        }
        let _ = SRGB;
    }

    /// Two profiles for one space are byte-identical, and the header date is fixed: exports of the
    /// same photo with the same settings hash the same (#180).
    #[test]
    fn written_profiles_are_deterministic() {
        for n in NamedSpace::ALL {
            let a = write_named(n);
            let b = write_named(n);
            assert_eq!(a, b, "{n:?}");
            assert_eq!(&a[24..36], &[0u8; 12], "{n:?} header date/time");
            // the profile ID is "not computed", not a hash of a timestamp
            assert_eq!(&a[84..100], &[0u8; 16], "{n:?} profile ID");
        }
        let lin = write_matrix_trc(&PROPHOTO, &Trc::Linear);
        assert_eq!(lin, write_matrix_trc(&PROPHOTO, &Trc::Linear));
        assert_eq!(&lin[24..36], &[0u8; 12]);
    }

    #[test]
    fn garbage_is_none() {
        assert!(parse(&[]).is_none());
        assert!(parse(&[0u8; 200]).is_none());
    }

    /// A matrix/TRC profile for `space` and curve `trc` written as a camera (input-class, `scnr`) profile: the
    /// header's device class (bytes 12..16) is the only difference, and the profile ID is not computed.
    fn camera_icc(space: &RgbSpace, trc: &Trc) -> Vec<u8> {
        let mut b = write_matrix_trc(space, trc);
        b[12..16].copy_from_slice(b"scnr");
        b
    }

    fn white_xy(m: &Mat3) -> (Xy, f64) {
        let w = m.apply([1.0; 3]);
        (Xy::from_xyz(w), w[1])
    }

    #[test]
    fn a_linear_camera_profile_becomes_a_forward_matrix_to_d50() {
        // (our own "camera": primaries of no standard space)
        let camera = RgbSpace { name: "Test camera", r: Xy::new(0.70, 0.29), g: Xy::new(0.25, 0.72), b: Xy::new(0.14, 0.05), white: D65 };
        let got = camera_input(&camera_icc(&camera, &Trc::Linear)).expect("a linear matrix camera profile is accepted");
        let (xy, y) = white_xy(&got.forward_matrix);
        assert!((xy.x - D50.x).abs() < 1e-3 && (xy.y - D50.y).abs() < 1e-3 && (y - 1.0).abs() < 1e-3, "{xy:?} Y {y}");
        // camera red lands nearer the camera's red primary than its green does
        let xyz = |rgb| Xy::from_xyz(got.forward_matrix.apply(rgb));
        let (r, g) = (xyz([1.0, 0.0, 0.0]), xyz([0.0, 1.0, 0.0]));
        assert!(r.x > g.x && g.y > r.y, "{r:?} {g:?}");
    }

    /// Assigning a working space such as Adobe RGB to raw sensor data is not a camera profile: it is refused with a
    /// reason that points to where it belongs.
    #[test]
    fn display_and_colour_space_profiles_are_not_camera_profiles() {
        for n in [NamedSpace::AdobeRgb, NamedSpace::Srgb, NamedSpace::ProPhoto] {
            let err = camera_input(&write_named(n)).expect_err("not a camera profile");
            assert_eq!(err, CameraIccError::NotInput, "{n:?}");
            assert!(err.to_string().contains("export colour space"), "{err}");
        }
    }

    #[test]
    fn a_camera_profile_for_gamma_encoded_images_is_refused() {
        let camera = RgbSpace { name: "Test camera", r: Xy::new(0.70, 0.29), g: Xy::new(0.25, 0.72), b: Xy::new(0.14, 0.05), white: D65 };
        assert_eq!(camera_input(&camera_icc(&camera, &Trc::Gamma(2.2))), Err(CameraIccError::NonLinear));
        assert_eq!(camera_input(&camera_icc(&camera, &Trc::Srgb)), Err(CameraIccError::NonLinear));
        // a curve within half an 8-bit step of linear still counts as linear
        assert!(camera_input(&camera_icc(&camera, &Trc::Gamma(1.0005))).is_ok());
    }

    /// A sampled tone curve counts as linear only if every node is: a 65-entry table that holds each value for two
    /// nodes matches the identity at the 33 points of `Trc::approx_eq`'s grid, but is off by 1/64 between them.
    #[test]
    fn a_sampled_camera_curve_is_checked_at_every_node() {
        let camera = RgbSpace { name: "Test camera", r: Xy::new(0.70, 0.29), g: Xy::new(0.25, 0.72), b: Xy::new(0.14, 0.05), white: D65 };
        let u16_of = |v: f32| (v * 65535.0).round() as u16;
        let identity: Vec<u16> = (0..65).map(|i| u16_of(i as f32 / 64.0)).collect();
        assert!(camera_input(&camera_icc(&camera, &Trc::Table(identity))).is_ok());
        let stepped: Vec<u16> = (0..65).map(|i: usize| u16_of(if i == 64 { 1.0 } else { (i / 2) as f32 / 32.0 })).collect();
        assert!(Trc::Table(stepped.clone()).approx_eq(&Trc::Linear, CAMERA_LINEAR_TOLERANCE), "the coarse grid misses it");
        assert_eq!(camera_input(&camera_icc(&camera, &Trc::Table(stepped))), Err(CameraIccError::NonLinear));
    }

    #[test]
    fn damaged_camera_profiles_are_refused_without_panicking() {
        let camera = RgbSpace { name: "Test camera", r: Xy::new(0.70, 0.29), g: Xy::new(0.25, 0.72), b: Xy::new(0.14, 0.05), white: D65 };
        let good = camera_icc(&camera, &Trc::Linear);
        assert_eq!(camera_input(&[]), Err(CameraIccError::Unreadable));
        for cut in [0, 4, 64, 128, 132, good.len() / 2, good.len() - 1] {
            let _ = camera_input(&good[..cut]);
        }
        for at in (0..good.len()).step_by(7) {
            let mut b = good.clone();
            b[at] ^= 0xff;
            let _ = camera_input(&b);
        }
    }

    /// Colorants that add up to D65 instead of the connection space's D50 (a profile that skipped the adaptation)
    /// still give a forward matrix whose white is D50.
    #[test]
    fn unadapted_colorants_are_adapted_to_d50() {
        let m = forward_matrix(SRGB.to_xyz()).expect("an invertible matrix with a positive white");
        let (xy, y) = white_xy(&m);
        assert!((xy.x - D50.x).abs() < 1e-3 && (xy.y - D50.y).abs() < 1e-3 && (y - 1.0).abs() < 1e-3, "{xy:?} Y {y}");
        assert!(forward_matrix(Mat3([[1.0, 2.0, 3.0], [2.0, 4.0, 6.0], [0.1, 0.2, 0.3]])).is_none(), "singular");
        assert!(forward_matrix(Mat3([[f64::NAN, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]])).is_none(), "not finite");
    }
}
