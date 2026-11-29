//! DNG Camera Profiles (`.dcp`): the user's own camera colour profiles, read at run time from
//! files they supply (DNG specification, chapter 6 "Camera Profiles"). A `.dcp` is a TIFF-structured
//! file whose header carries the magic `RC` (0x4352) in place of 42, with the profile tags in IFD 0:
//! `UniqueCameraModel`, `ProfileName`, the colour/forward matrices and calibration illuminants, the
//! hue/saturation map, look table and tone curve. Nothing here ships a profile.

#[cfg(test)]
use craft_tiff::tags as t;

use crate::{ColorData, Mat3};

/// The magic number of a DNG camera profile file (`IIRC` / `MMCR`).
pub use craft_raw::dcp::DCP_MAGIC;

/// A parsed camera profile.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DcpProfile {
    /// `ProfileName` (empty when the file has none).
    pub name: String,
    /// `UniqueCameraModel`: the camera the profile was made for (empty when absent).
    pub camera_model: String,
    /// The colour model: illuminants, matrices and the profile look (hue/sat map, look table, tone curve).
    pub color: ColorData,
}

impl DcpProfile {
    /// `color` (a raw file's own colour facts) with this profile's colour model in place of the
    /// file's: its matrices, illuminants and look. The file's white balance (as-shot neutral or
    /// white, and its white-balance presets), analog balance and baseline exposure stay, plus its
    /// camera calibration when the profile has the same calibration illuminants (DNG 6.3:
    /// calibration belongs to the camera, the profile to the look).
    ///
    /// A profile with a forward matrix and no colour matrix (one read from a camera's ICC profile, which describes
    /// white-balanced camera RGB only) is applied by `forward_applied_to` instead.
    pub fn applied_to(&self, color: &ColorData) -> ColorData {
        if let Some(forward) = self.forward_only() {
            return self.forward_applied_to(color, forward);
        }
        let calibration = if self.color.illuminant == color.illuminant { color.camera_calibration } else { [None, None] };
        ColorData {
            illuminant: self.color.illuminant,
            color_matrix: self.color.color_matrix,
            forward_matrix: self.color.forward_matrix,
            camera_calibration: calibration,
            analog_balance: color.analog_balance,
            as_shot_neutral: color.as_shot_neutral,
            as_shot_white_xy: color.as_shot_white_xy,
            baseline_exposure: color.baseline_exposure + self.color.baseline_exposure,
            baseline_sharpness: color.baseline_sharpness,
            profile: crate::profile::ProfileLook { gain_table_map: color.profile.gain_table_map.clone(), ..self.color.profile.clone() },
            kelvin_presets: color.kelvin_presets.clone(),
        }
    }

    /// `color` developed through `forward` (white-balanced camera RGB → XYZ D50) and this profile's look. White balance
    /// stays the file's: its colour matrices, illuminants and calibration say what a neutral is under each light, which
    /// a matrix for white-balanced RGB doesn't. An ICC camera profile is made from white-balanced native camera RGB,
    /// while a DNG forward matrix meets RGB after the inverse of the calibration (`CameraCalibration`). A diagonal
    /// calibration only scales channels, which white balance undoes, so it stays as it is. A non-diagonal one (red and
    /// blue swapped, say) would make native red reach the profile as blue, so it is folded into the colour matrices:
    /// `XYZtoCamera` = AB · CC · CM is unchanged at every weight between the illuminants when the file has one such
    /// calibration (or the same for both illuminants). With two different calibrations, one of them non-diagonal, no
    /// forward matrix meets native RGB at every weight; folding keeps the colour right and interpolates the products
    /// instead of the factors, so white balance between the two illuminants differs slightly from the file's. A
    /// file without colour matrices gets the one `forward` implies at D50
    /// (the inverse: XYZ → white-balanced camera RGB), so its as-shot white still balances and white-balance changes
    /// move by the ratio between the two whites; its Kelvin scale is no more absolute than the neutral fallback's. A raw
    /// file goes through [`applied_to_shot`](Self::applied_to_shot), which gives it matrices first.
    fn forward_applied_to(&self, color: &ColorData, forward: Mat3) -> ColorData {
        let look = crate::profile::ProfileLook { gain_table_map: color.profile.gain_table_map.clone(), ..self.color.profile.clone() };
        let baseline_exposure = color.baseline_exposure + self.color.baseline_exposure;
        if crate::color::has_matrix(color) {
            let kept = ColorData { forward_matrix: [Some(forward), None], profile: look, baseline_exposure, ..color.clone() };
            if color.camera_calibration.iter().flatten().all(is_diagonal) {
                return kept;
            }
            let cc = |i: usize| color.camera_calibration[i].or(color.camera_calibration[1 - i]);
            let color_matrix = std::array::from_fn(|i| color.color_matrix[i].map(|cm| cc(i).map_or(cm, |c| c.mul(&cm))));
            return ColorData { color_matrix, camera_calibration: [None, None], ..kept };
        }
        ColorData {
            illuminant: [D50_ILLUMINANT, 0],
            color_matrix: [forward.inverse(), None],
            forward_matrix: [Some(forward), None],
            camera_calibration: [None, None],
            profile: look,
            baseline_exposure,
            ..color.clone()
        }
    }

    /// The forward matrix of a profile with no colour matrix (one read from a camera's ICC profile), else `None`.
    pub fn forward_only(&self) -> Option<Mat3> {
        if crate::color::has_matrix(&self.color) {
            return None;
        }
        self.color.forward_matrix.iter().flatten().next().copied()
    }

    /// [`applied_to`](Self::applied_to) for a raw file from camera `make` / `model`, shot with white-balance
    /// `multipliers`. A forward-only profile describes white-balanced camera RGB, not which camera values a light's
    /// white gives. With the inverse of the forward matrix alone as the colour matrix, a Nikon D800 NEF's flash-lit
    /// grey patch read as tint +150, the end of the scale, and the white-balance picker could not neutralise it. So a
    /// file without colour matrices of its own first takes its camera's measured ones ([`crate::spectral::find`]): As
    /// Shot, the presets and the picker then read the Kelvin and tint they read without the profile. For a camera with
    /// none, the inverse is anchored at the file's as-shot neutral, which then reads as `as_shot_white` (the white the
    /// file's own scale reads at As Shot, such as its Kelvin presets'; D50 when there is none), so As Shot keeps its
    /// Kelvin and tint, and other whites are reached by their ratio to it and stay near the locus. A saved temperature
    /// names the same white with the profile as without it, but the raw is balanced toward it through the profile's
    /// colour model instead of the presets, as with any camera profile, so an edit away from As Shot can render a little
    /// differently. Any other file or profile: `applied_to`.
    pub fn applied_to_shot(
        &self,
        color: &ColorData,
        make: Option<&str>,
        model: Option<&str>,
        multipliers: Option<[f32; 3]>,
        as_shot_white: Option<lightcraft_color::Xy>,
    ) -> ColorData {
        let Some(forward) = self.forward_only().filter(|_| !crate::color::has_matrix(color)) else {
            return self.applied_to(color);
        };
        let mut base = color.clone();
        let measured = model.and_then(|m| crate::spectral::find(make, m)).is_some_and(|camera| camera.fill(&mut base));
        if !measured && let (Some(n), Some(inverse)) = (color.as_shot_neutral.or_else(|| multipliers.and_then(neutral_of)), forward.inverse()) {
            base.illuminant = [D50_ILLUMINANT, 0];
            // XYZ of the as-shot white, adapted to D50, gives (1, 1, 1) through the inverse: the as-shot neutral `n`,
            // less the file's analog balance, which the colour model applies on top (AB · CM) and which stays
            let adapt = as_shot_white.map_or(Mat3::IDENTITY, |w| lightcraft_color::bradford(w, lightcraft_color::D50));
            let ab = color.analog_balance.filter(|a| a.iter().all(|v| v.is_finite() && *v > 0.0)).unwrap_or([1.0; 3]);
            base.color_matrix = [Some(Mat3::diag(n[0] / ab[0], n[1] / ab[1], n[2] / ab[2]).mul(&inverse).mul(&adapt)), None];
            base.forward_matrix = [None, None];
            base.camera_calibration = [None, None];
        }
        self.applied_to(&base)
    }
}

/// D50 (DNG `CalibrationIlluminant` 23), the white a forward matrix is relative to.
const D50_ILLUMINANT: u16 = 23;

/// Whether `m` only scales each channel, without mixing them.
fn is_diagonal(m: &Mat3) -> bool {
    (0..3).all(|r| (0..3).all(|c| r == c || m.0[r][c] == 0.0))
}

/// The camera neutral white-balance `multipliers` balance (their reciprocals, the largest 1), when they are usable.
fn neutral_of(multipliers: [f32; 3]) -> Option<[f64; 3]> {
    let r = multipliers.map(|v| 1.0 / f64::from(v));
    let largest = r.iter().copied().fold(0.0, f64::max);
    (r.iter().all(|v| v.is_finite() && *v > 0.0) && largest > 0.0).then(|| r.map(|v| v / largest))
}

pub use craft_raw::dcp::{DcpError, MAX_DCP_BYTES, is_dcp, read_dcp};

/// Parse the shared file model, keeping application color types at the boundary.
pub fn parse_dcp(bytes: &[u8]) -> Result<DcpProfile, DcpError> {
    let p = craft_raw::dcp::parse_dcp(bytes)?;
    Ok(DcpProfile { name: p.name, camera_model: p.camera_model, color: crate::convert::color(p.color) })
}

/// Write profile wire fields through craft-raw; shot/application policy is not serialized.
pub fn write_dcp(p: &DcpProfile) -> Result<Vec<u8>, DcpError> {
    let color = craft_raw::ColorData {
        illuminant: p.color.illuminant,
        color_matrix: p.color.color_matrix.map(|m| m.map(|m| m.0)),
        forward_matrix: p.color.forward_matrix.map(|m| m.map(|m| m.0)),
        baseline_exposure: p.color.baseline_exposure,
        profile: p.color.profile.clone(),
        ..Default::default()
    };
    craft_raw::dcp::write_dcp(&craft_raw::dcp::DcpProfile { name: p.name.clone(), camera_model: p.camera_model.clone(), color })
}

#[cfg(test)]
#[path = "dcp_legacy_tests.rs"]
mod legacy;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_a_profile_stops_past_the_size_limit() {
        let dir = std::env::temp_dir().join(format!("lc-read-dcp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (fits, big) = (dir.join("fits.dcp"), dir.join("big.dcp"));
        std::fs::File::create(&fits).unwrap().set_len(MAX_DCP_BYTES).unwrap();
        std::fs::File::create(&big).unwrap().set_len(MAX_DCP_BYTES + 1).unwrap();
        assert_eq!(read_dcp(&fits).unwrap().len() as u64, MAX_DCP_BYTES);
        assert_eq!(read_dcp(&big).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A minimal single-illuminant profile (our own numbers) built in memory: no profile file is
    /// committed to the repository.
    pub(crate) fn synthetic_dcp(little: bool, with_hue_sat: bool) -> Vec<u8> {
        // entries: (tag, type, count, payload bytes)
        let mut entries: Vec<(u16, u16, u32, Vec<u8>)> = Vec::new();
        let u16b = |v: u16| if little { v.to_le_bytes().to_vec() } else { v.to_be_bytes().to_vec() };
        let u32b = |v: u32| if little { v.to_le_bytes().to_vec() } else { v.to_be_bytes().to_vec() };
        let srat = |v: f64| {
            let (n, d) = ((v * 10000.0).round() as i32, 10000i32);
            let mut b = if little { n.to_le_bytes().to_vec() } else { n.to_be_bytes().to_vec() };
            b.extend(if little { d.to_le_bytes() } else { d.to_be_bytes() });
            b
        };
        let ascii = |s: &str| {
            let mut b = s.as_bytes().to_vec();
            b.push(0);
            b
        };
        entries.push((t::UNIQUE_CAMERA_MODEL, 2, 13, ascii("Test Camera1")));
        let m = [0.9, -0.3, -0.05, -0.4, 1.2, 0.2, -0.05, 0.15, 0.7];
        entries.push((t::COLOR_MATRIX_1, 10, 9, m.iter().flat_map(|v| srat(*v)).collect()));
        entries.push((t::CALIBRATION_ILLUMINANT_1, 3, 1, [u16b(21), vec![0, 0]].concat()));
        entries.push((t::PROFILE_NAME, 2, 9, ascii("My Look")));
        if with_hue_sat {
            // 2 hues × 2 sats × 1 value: hue shift, sat scale, value scale per entry (FLOAT)
            entries.push((t::PROFILE_HUE_SAT_MAP_DIMS, 4, 3, [u32b(2), u32b(2), u32b(1)].concat()));
            let f = |v: f32| if little { v.to_le_bytes().to_vec() } else { v.to_be_bytes().to_vec() };
            entries.push((
                t::PROFILE_HUE_SAT_MAP_DATA_1,
                11,
                12,
                [f(0.0), f(1.0), f(1.0), f(5.0), f(1.1), f(1.0), f(0.0), f(1.0), f(1.0), f(-5.0), f(0.9), f(1.0)].concat(),
            ));
        }
        entries.sort_by_key(|e| e.0);
        let mut out = if little { b"IIRC".to_vec() } else { b"MMCR".to_vec() };
        out.extend(u32b(8));
        let n = entries.len();
        let mut data_off = 8 + 2 + n * 12 + 4;
        let mut ifd = u16b(n as u16);
        let mut tail = Vec::new();
        for (tag, ty, count, payload) in &entries {
            ifd.extend(u16b(*tag));
            ifd.extend(u16b(*ty));
            ifd.extend(u32b(*count));
            if payload.len() <= 4 {
                let mut p = payload.clone();
                p.resize(4, 0);
                ifd.extend(p);
            } else {
                ifd.extend(u32b(data_off as u32));
                tail.extend(payload);
                data_off += payload.len();
                if data_off % 2 == 1 {
                    tail.push(0);
                    data_off += 1;
                }
            }
        }
        ifd.extend(u32b(0));
        out.extend(ifd);
        out.extend(tail);
        out
    }

    #[test]
    fn reads_a_single_illuminant_profile_in_both_byte_orders() {
        for little in [true, false] {
            let p = parse_dcp(&synthetic_dcp(little, true)).unwrap();
            assert_eq!(p.name, "My Look");
            assert_eq!(p.camera_model, "Test Camera1");
            assert_eq!(p.color.illuminant, [21, 0]);
            let m = p.color.color_matrix[0].unwrap();
            assert!((m.0[1][1] - 1.2).abs() < 1e-4, "{m:?}");
            assert!(p.color.color_matrix[1].is_none());
            assert!(p.color.profile.hue_sat_map[0].is_some());
            assert!(p.color.as_shot_neutral.is_none());
        }
        assert!(parse_dcp(&synthetic_dcp(true, false)).unwrap().color.profile.hue_sat_map[0].is_none());
    }

    #[test]
    fn rejects_other_files_and_damage_without_panicking() {
        assert_eq!(parse_dcp(b"II*\0\x08\0\0\0"), Err(DcpError::NotDcp));
        assert_eq!(parse_dcp(b""), Err(DcpError::NotDcp));
        let good = synthetic_dcp(true, true);
        for cut in [4, 8, 10, 30, good.len() / 2, good.len() - 1] {
            let _ = parse_dcp(&good[..cut]);
        }
        let mut bad = good.clone();
        bad[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_dcp(&bad).is_err());
    }

    /// The hue/saturation map's header is the user's file too: dimensions far past the data, an entry count
    /// claiming 4 billion values, or a data offset past the end drop the map (the matrix still reads) instead of
    /// allocating for the claim or reading past the file.
    #[test]
    fn a_hostile_hue_sat_map_header_drops_the_map() {
        let good = synthetic_dcp(true, true);
        let at = |needle: &[u8]| good.windows(needle.len()).position(|w| w == needle).unwrap();
        let le = |v: &[u32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        let dims = at(&le(&[2, 2, 1]));
        // the map data's directory entry: tag, FLOAT, count 12, offset
        let entry = at(&[t::PROFILE_HUE_SAT_MAP_DATA_1.to_le_bytes(), 11u16.to_le_bytes()].concat());
        let patched = |at: usize, bytes: &[u8]| {
            let mut b = good.clone();
            b[at..at + bytes.len()].copy_from_slice(bytes);
            b
        };
        for (what, bytes) in [
            ("4096³ dimensions", patched(dims, &le(&[4096, 4096, 4096]))),
            ("dimensions past u32 products", patched(dims, &le(&[u32::MAX, u32::MAX, u32::MAX]))),
            ("a zero dimension", patched(dims, &le(&[0, 2, 1]))),
            ("4 billion values", patched(entry + 4, &le(&[u32::MAX]))),
            ("data past the end", patched(entry + 8, &le(&[u32::MAX - 16]))),
        ] {
            let p = parse_dcp(&bytes).unwrap_or_else(|e| panic!("{what}: {e:?}"));
            assert!(p.color.profile.hue_sat_map[0].is_none(), "{what}: the map is dropped");
            assert!(p.color.color_matrix[0].is_some(), "{what}: the matrix still reads");
        }
    }

    #[test]
    fn written_profiles_read_back() {
        let p = parse_dcp(&synthetic_dcp(false, true)).unwrap();
        let back = parse_dcp(&write_dcp(&p).unwrap()).unwrap();
        assert_eq!(back.name, p.name);
        assert_eq!(back.camera_model, p.camera_model);
        assert_eq!(back.color.illuminant, p.color.illuminant);
        assert_eq!(back.color.profile.hue_sat_map, p.color.profile.hue_sat_map);
        let (a, b) = (back.color.color_matrix[0].unwrap(), p.color.color_matrix[0].unwrap());
        assert!(a.0.iter().flatten().zip(b.0.iter().flatten()).all(|(x, y)| (x - y).abs() < 1e-6));
    }

    #[test]
    fn applying_keeps_the_shot_and_replaces_the_look() {
        let p = parse_dcp(&synthetic_dcp(true, true)).unwrap();
        let file = ColorData { as_shot_neutral: Some([0.5, 1.0, 0.7]), baseline_exposure: 0.25, ..Default::default() };
        let c = p.applied_to(&file);
        assert_eq!(c.as_shot_neutral, Some([0.5, 1.0, 0.7]));
        assert_eq!(c.color_matrix, p.color.color_matrix);
        assert!(c.profile.hue_sat_map[0].is_some());
        assert!((c.baseline_exposure - 0.25).abs() < 1e-12);
    }

    /// A profile that is only a forward matrix (as read from a camera's ICC profile; our own numbers, white (1, 1, 1)
    /// at D50) and the camera red/blue swap it makes visible.
    fn forward_only() -> (DcpProfile, Mat3) {
        let srgb_d50 = Mat3([[0.4361, 0.3851, 0.1431], [0.2225, 0.7169, 0.0606], [0.0139, 0.0971, 0.7141]]);
        let fm = srgb_d50.mul(&Mat3([[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]]));
        let p = DcpProfile {
            name: "Forward".into(),
            camera_model: String::new(),
            color: ColorData { forward_matrix: [Some(fm), None], ..Default::default() },
        };
        (p, fm)
    }

    #[test]
    fn a_forward_matrix_profile_keeps_the_files_white_balance_matrices() {
        let (p, fm) = forward_only();
        let own = parse_dcp(&synthetic_dcp(true, false)).unwrap().color;
        let file = ColorData { as_shot_neutral: Some([0.5, 1.0, 0.7]), ..own };
        let c = p.applied_to(&file);
        assert_eq!((c.illuminant, c.color_matrix), (file.illuminant, file.color_matrix), "white balance stays the file's");
        assert_eq!(c.forward_matrix[0], Some(fm));
        assert_eq!(c.as_shot_neutral, file.as_shot_neutral);
        // the colour now goes through the profile's matrix: the camera's red channel, white balanced, is the
        // profile's first colorant (here the swapped-in blue), not what the file's own matrix makes of it
        let white = crate::color::as_shot_white_of(&c, None);
        let n = crate::color::camera_neutral(&c, white);
        let red = crate::color::camera_to_xyz_d50(&c, white).apply([n[0], 0.0, 0.0]);
        let want = fm.apply([1.0, 0.0, 0.0]);
        assert!(red.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-6), "{red:?} vs {want:?}");
        let before = crate::color::camera_to_xyz_d50(&file, white).apply([n[0], 0.0, 0.0]);
        assert!(before.iter().zip(want).any(|(a, b)| (a - b).abs() > 1e-2), "the file's own matrix differs: {before:?}");
    }

    #[test]
    fn a_forward_matrix_profile_gives_a_file_without_matrices_a_colour_model() {
        let (p, fm) = forward_only();
        let file = ColorData { as_shot_neutral: Some([0.5, 1.0, 0.7]), ..Default::default() };
        assert!(!crate::color::has_matrix(&file));
        let c = p.applied_to(&file);
        assert!(crate::color::has_matrix(&c), "no longer the neutral fallback");
        // under D50 the camera transform is the profile's own matrix
        let to_d50 = crate::color::camera_to_xyz_d50(&c, lightcraft_color::D50);
        assert!(to_d50.0.iter().flatten().zip(fm.0.iter().flatten()).all(|(a, b)| (a - b).abs() < 1e-3), "{to_d50:?} vs {fm:?}");
        // and the as-shot neutral is still neutral after white balance
        let t = crate::color::camera_transform_of(&c, crate::color::as_shot_white_of(&c, None));
        let balanced = t.matrix.apply([0.5 * f64::from(t.wb[0]), f64::from(t.wb[1]), 0.7 * f64::from(t.wb[2])]);
        let spread = balanced.iter().fold(0.0f64, |m, v| m.max((v - balanced[1]).abs()));
        assert!(spread < 1e-3 * balanced[1].abs().max(1e-9), "{balanced:?}");
    }

    /// A raw file's colour data on two illuminants (the D800's measured matrices, A and D65), shot under flash.
    fn two_illuminant_file() -> ColorData {
        let mut file = ColorData { as_shot_neutral: Some([1.0 / 2.155, 1.0, 1.0 / 1.149]), ..Default::default() };
        assert!(crate::spectral::find(Some("NIKON CORPORATION"), "NIKON D800").expect("measured").fill(&mut file));
        file
    }

    /// CodeRabbit on #4884: a camera ICC profile is made from white-balanced native camera RGB, but a DNG's forward
    /// matrix meets RGB after the inverse of its `CameraCalibration`. With a calibration that swaps red and blue (white
    /// stays neutral), native red reached the profile's matrix as blue. Folded into the colour matrices, one calibration
    /// still decides the whites, at the illuminants and at every weight between them, and native red is the profile's
    /// first colorant.
    #[test]
    fn a_forward_matrix_profile_meets_native_rgb_under_a_camera_calibration() {
        let (p, fm) = forward_only();
        let swap = Mat3([[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]]);
        // the flash's neutral as this unit records it: red and blue swapped from the reference camera's
        let shot = Some([1.0 / 1.149, 1.0, 1.0 / 2.155]);
        let file = ColorData { camera_calibration: [Some(swap), Some(swap)], as_shot_neutral: shot, ..two_illuminant_file() };
        let c = p.applied_to(&file);
        assert_eq!(c.camera_calibration, [None, None]);
        let white = crate::color::as_shot_white_of(&file, None);
        assert!(close(crate::color::as_shot_white_of(&c, None), white, 1e-9), "the as-shot white is the file's");
        for w in [lightcraft_color::D65, lightcraft_color::cct::temp_tint_to_xy(4000.0, 0.0)] {
            let (with, without) = (crate::color::camera_neutral(&c, w), crate::color::camera_neutral(&file, w));
            assert!(with.iter().zip(without).all(|(a, b)| (a - b).abs() < 1e-9), "{w:?}: {with:?} vs {without:?}");
        }
        let n = crate::color::camera_neutral(&c, white);
        let red = crate::color::camera_to_xyz_d50(&c, white).apply([n[0], 0.0, 0.0]);
        let want = fm.apply([1.0, 0.0, 0.0]);
        assert!(red.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-6), "native red is the profile's red: {red:?} vs {want:?}");
    }

    /// CodeRabbit on #4884: calibrations that only scale channels (here a different one per illuminant) are not
    /// folded, so the file's colour model is untouched at every weight between its illuminants, and native red still
    /// meets the profile as its first colorant, since white balance undoes a channel scale.
    #[test]
    fn a_forward_matrix_profile_keeps_diagonal_calibrations() {
        let (p, fm) = forward_only();
        let calibration = [Some(Mat3::diag(2.0, 1.0, 1.0)), Some(Mat3::IDENTITY)];
        let file = ColorData { camera_calibration: calibration, ..two_illuminant_file() };
        let c = p.applied_to(&file);
        assert_eq!((c.color_matrix, c.camera_calibration), (file.color_matrix, file.camera_calibration));
        let mid = lightcraft_color::cct::temp_tint_to_xy(4000.0, 0.0);
        let n = crate::color::camera_neutral(&c, mid);
        let red = crate::color::camera_to_xyz_d50(&c, mid).apply([n[0], 0.0, 0.0]);
        let want = fm.apply([1.0, 0.0, 0.0]);
        assert!(red.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-6), "{red:?} vs {want:?}");
    }

    fn close(a: lightcraft_color::Xy, b: lightcraft_color::Xy, tolerance: f64) -> bool {
        (a.x - b.x).abs() < tolerance && (a.y - b.y).abs() < tolerance
    }

    /// A raw without colour matrices from a camera with measured ones (a Nikon D800 NEF) keeps that camera's
    /// white-balance scale under a forward-only profile: As Shot and a picked grey read the whites they read without
    /// the profile, the picked grey develops neutral, and the colour is the profile's.
    #[test]
    fn a_forward_matrix_profile_keeps_a_measured_cameras_white_balance_scale() {
        let (p, fm) = forward_only();
        let (make, model) = (Some("NIKON CORPORATION"), "NIKON D800");
        // the camera set to about 5000 K; a grey under the flash (about 6100 K) gives other camera values
        let multipliers = Some([1.93, 1.0, 1.42]);
        let flash_grey = [1.0 / 2.155, 1.0, 1.0 / 1.149];
        let file = ColorData::default();
        let mut own = file.clone();
        assert!(crate::spectral::find(make, model).expect("the D800 has measured matrices").fill(&mut own));
        let c = p.applied_to_shot(&file, make, Some(model), multipliers, None);
        assert_eq!((c.illuminant, c.color_matrix), (own.illuminant, own.color_matrix), "white balance is the camera's");
        assert_eq!(c.forward_matrix, [Some(fm), None], "colour is the profile's");
        let as_shot = crate::color::as_shot_white_of(&c, multipliers);
        assert!(close(as_shot, crate::color::as_shot_white_of(&own, multipliers), 1e-9), "{as_shot:?}");
        let picked = crate::color::neutral_to_xy(&c, flash_grey);
        assert!(close(picked, crate::color::neutral_to_xy(&own, flash_grey), 1e-9), "{picked:?}");
        let t = crate::color::camera_transform_of(&c, picked);
        let balanced = t.matrix.apply(std::array::from_fn(|i| flash_grey[i] * f64::from(t.wb[i])));
        let spread = balanced.iter().fold(0.0f64, |m, v| m.max((v - balanced[1]).abs()));
        assert!(spread < 1e-3 * balanced[1].abs(), "the picked grey develops neutral: {balanced:?}");
        // without the camera's make and model it is the anchored fallback below, on another scale
        let anchored = p.applied_to_shot(&file, None, None, multipliers, None);
        assert_ne!(anchored.color_matrix, own.color_matrix);
    }

    /// A raw without colour matrices from a camera with none measured: the profile's inverse is anchored at the
    /// as-shot neutral, which reads as D50, and another white's camera values are the as-shot neutral times what the
    /// profile says white-balanced camera RGB is for it. The inverse alone read the as-shot neutral as a white well
    /// off the locus (the green the picker could not undo).
    #[test]
    fn a_forward_matrix_profile_anchors_an_unmeasured_camera_at_its_as_shot_white() {
        let (p, fm) = forward_only();
        let shot = [2.0f32, 1.0, 1.5];
        let multipliers = Some(shot);
        let file = ColorData::default();
        let c = p.applied_to_shot(&file, Some("Nobody"), Some("Unmeasured One"), multipliers, None);
        assert_eq!(c.forward_matrix, [Some(fm), None]);
        assert!(close(crate::color::as_shot_white_of(&c, multipliers), lightcraft_color::D50, 1e-3));
        let d65 = lightcraft_color::D65;
        let n = crate::color::camera_neutral(&c, d65);
        let want = fm.inverse().unwrap().apply(d65.to_xyz());
        let want: [f64; 3] = std::array::from_fn(|i| want[i] / f64::from(shot[i]));
        let ratio: [f64; 3] = std::array::from_fn(|i| n[i] / want[i]);
        assert!(ratio.iter().all(|r| (r / ratio[1] - 1.0).abs() < 1e-6), "{n:?} vs {want:?}");
        let plain = crate::color::as_shot_white_of(&p.applied_to(&file), multipliers);
        assert!(!close(plain, lightcraft_color::D50, 0.03), "the inverse alone: {plain:?}");
        // a file stating its own as-shot neutral is anchored at that, and a file with matrices keeps them
        let stated = ColorData { as_shot_neutral: Some([0.6, 1.0, 0.8]), ..Default::default() };
        let c = p.applied_to_shot(&stated, None, None, None, None);
        assert!(close(crate::color::as_shot_white_of(&c, None), lightcraft_color::D50, 1e-3));
        // CodeRabbit on #4884: with an analog balance, which the colour model multiplies in again, the as-shot
        // neutral still reads as the anchor, and the balance stays
        let balanced = ColorData { as_shot_neutral: Some([0.5, 1.0, 0.7]), analog_balance: Some([2.0, 1.0, 1.0]), ..Default::default() };
        let c = p.applied_to_shot(&balanced, None, None, None, None);
        assert_eq!(c.analog_balance, Some([2.0, 1.0, 1.0]));
        assert!(close(crate::color::as_shot_white_of(&c, None), lightcraft_color::D50, 1e-3));
        // given the white the file's own scale reads at As Shot (its Kelvin presets'), the anchor reads that instead
        let presets_white = lightcraft_color::Xy { x: 0.362, y: 0.371 };
        let c = p.applied_to_shot(&file, None, None, multipliers, Some(presets_white));
        assert!(close(crate::color::as_shot_white_of(&c, multipliers), presets_white, 1e-4));
        let own = parse_dcp(&synthetic_dcp(true, false)).unwrap().color;
        assert_eq!(p.applied_to_shot(&own, None, None, multipliers, None), p.applied_to(&own));
    }
}

#[cfg(test)]
mod shared_parity {
    use super::*;
    fn check(bytes: &[u8]) {
        let old = legacy::parse_dcp(bytes);
        let new = parse_dcp(bytes);
        match (old, new) {
            (Ok(a), Ok(b)) => {
                assert_eq!((a.name.as_str(), a.camera_model.as_str(), &a.color), (b.name.as_str(), b.camera_model.as_str(), &b.color));
                assert_eq!(legacy::write_dcp(&a).map_err(|e| e.to_string()), write_dcp(&b).map_err(|e| e.to_string()));
            }
            (Err(a), Err(b)) => assert_eq!(a.to_string(), b.to_string()),
            other => panic!("different DCP acceptance: {other:?}"),
        }
    }
    #[test]
    fn shared_reader_and_writer_match_original_on_both_endian_mutations() {
        for little in [false, true] {
            let bytes = super::tests::synthetic_dcp(little, true);
            for n in 0..=bytes.len() {
                check(&bytes[..n]);
            }
            for at in 0..bytes.len() {
                for value in [0, 0xff, 0x80] {
                    let mut mutated = bytes.clone();
                    mutated[at] = value;
                    check(&mutated);
                }
            }
        }
    }
}
