//! Lightroom's saved Upright matrices (issue #205): which slot each mode reads, what is refused,
//! the conversion into LightCraft's frame, the geometry against measurements of Lightroom's own
//! exports, and the import, re-read and save paths.
//!
//! The matrices below come from public Lightroom Classic 12 sidecars of public raws
//! (github.com/zjqc/photographing-art, MIT): numbers only, no image data.

use std::path::Path;

use lightcraft_develop::{DevelopSettings, Upright};
use lightcraft_geom::{Homography, Orientation, Point};
use serde_json::{Value, json};

use crate::Session;
use crate::crs::{Props, SavedUpright, Target, saved_upright, to_partial, upright_in_frame, upright_mode};
use crate::tests_xmp::temp_dir;

const IDENTITY: &str = "1.000000000,0.000000000,0.000000000,0.000000000,1.000000000,0.000000000,0.000000000,0.000000000,1.000000000";

/// The six matrices Lightroom saved for DSC_1457.NEF (slots 0 Off, 1 Auto, 2 Full, 3 Level,
/// 4 Vertical, 5 Guided).
const SLOTS: [&str; 6] = [
    IDENTITY,
    "1.010477639,-0.008540717,-0.006124940,0.014938050,1.011645918,-0.015359712,-0.007190889,-0.003396748,1.000000000",
    "1.000410884,-0.014998297,0.000328989,0.012818795,1.012962929,-0.022290590,-0.000090999,-0.018590990,1.000000000",
    "1.015108937,-0.006862808,-0.004123065,0.015441320,1.015108937,-0.015275128,0.000000000,0.000000000,1.000000000",
    "1.000505332,-0.014999682,0.000327389,0.012654172,1.013013074,-0.022230588,-0.000000003,-0.018592354,1.000000000",
    IDENTITY,
];

const ORIENTATIONS: [Orientation; 8] = [
    Orientation::Normal,
    Orientation::FlipH,
    Orientation::Rotate180,
    Orientation::FlipV,
    Orientation::Transpose,
    Orientation::Rotate90,
    Orientation::Transverse,
    Orientation::Rotate270,
];

/// An XMP packet in Lightroom's form: `fields` (attribute text) plus the six saved slots.
fn packet(fields: &str) -> String {
    let slots: String = SLOTS.iter().enumerate().map(|(i, m)| format!(r#" crs:UprightTransform_{i}="{m}""#)).collect();
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
        crs:Exposure2012="+0.30" crs:UprightCenterMode="0" crs:UprightCenterNormX="0.5" crs:UprightCenterNormY="0.5"
        crs:UprightFocalMode="0" crs:UprightFocalLength35mm="267.885" crs:UprightPreview="False"
        crs:UprightFourSegmentsCount="0" {fields}{slots}/>
    </rdf:RDF></x:xmpmeta>"#
    )
}

fn lightroom(mode: u8) -> String {
    packet(&format!(r#"crs:PerspectiveUpright="{mode}" crs:UprightVersion="151388160" crs:UprightTransformCount="6""#))
}

fn props(x: &str) -> Props {
    lightcraft_meta::parse_xmp(x).unwrap().properties
}

fn matrix(text: &str) -> [f64; 9] {
    let v: Vec<f64> = text.split(',').map(|t| t.trim().parse().unwrap()).collect();
    v.try_into().unwrap()
}

fn apply(m: &[f64; 9], p: Point) -> Point {
    Homography(*m).apply(p)
}

#[test]
fn perspective_upright_values_name_lightroom_modes() {
    let expect = [Upright::Off, Upright::Auto, Upright::Full, Upright::Level, Upright::Vertical, Upright::Guided];
    for (value, mode) in expect.into_iter().enumerate() {
        assert_eq!(upright_mode(value as f64), Some(mode));
    }
    for odd in [6.0, -1.0, 1.5, f64::NAN, f64::INFINITY] {
        assert_eq!(upright_mode(odd), None, "{odd}");
    }
    // a stated mode never keeps a transform solved for another one
    for (value, name) in [(2, "full"), (3, "level"), (4, "vertical")] {
        let partial = to_partial(&props(&lightroom(value)), Target::Any);
        assert_eq!(partial["geometry"]["upright"], name, "{value}");
        assert!(partial["geometry"]["upright_transform"].is_null(), "{partial}");
        let mut before = DevelopSettings::default();
        before.geometry.upright_transform = Some(Homography([1.1, 0.0, 0.0, 0.0, 1.1, 0.0, 0.0, 0.0, 1.0]));
        assert_eq!(lightcraft_develop::apply_partial(&before, &partial, 1.0).geometry.upright_transform, None);
    }
}

#[test]
fn each_mode_reads_its_own_slot() {
    for (value, mode) in [(1, Upright::Auto), (2, Upright::Full), (3, Upright::Level), (4, Upright::Vertical)] {
        let saved = saved_upright(&props(&lightroom(value))).unwrap();
        assert_eq!(saved, SavedUpright { mode, matrix: matrix(SLOTS[value as usize]) });
    }
    // Off has nothing to apply; Guided's slot holds no result (Lightroom solves it from the guides)
    assert_eq!(saved_upright(&props(&lightroom(0))), None);
    assert_eq!(saved_upright(&props(&lightroom(5))), None);
    // the shapes that identify the slots: Level is a rotation about the centre, Vertical has no
    // horizontal keystone, Full has both
    let level = matrix(SLOTS[3]);
    assert_eq!((level[6], level[7]), (0.0, 0.0));
    assert!(apply(&level, Point::new(0.5, 0.5)).dist(Point::new(0.5, 0.5)) < 1e-8);
    assert!(matrix(SLOTS[4])[6].abs() < 1e-6 && matrix(SLOTS[4])[7].abs() > 1e-3);
    assert!(matrix(SLOTS[2])[6].abs() > 1e-5 && matrix(SLOTS[2])[7].abs() > 1e-3);
}

#[test]
fn saved_matrices_lightcraft_cannot_apply_are_refused() {
    let base = lightroom(1);
    let auto = SLOTS[1];
    let refused = |what: &str, xmp: String| assert_eq!(saved_upright(&props(&xmp)), None, "{what}");
    refused("no version", base.replace(r#" crs:UprightVersion="151388160""#, ""));
    refused("another version", base.replace("151388160", "151388161"));
    refused("a version that isn't a number", base.replace("151388160", "9.6"));
    refused("no count", base.replace(r#" crs:UprightTransformCount="6""#, ""));
    refused("a count without the slot", base.replace(r#"crs:UprightTransformCount="6""#, r#"crs:UprightTransformCount="1""#));
    refused("a count that isn't a number", base.replace(r#"crs:UprightTransformCount="6""#, r#"crs:UprightTransformCount="six""#));
    refused("a negative count", base.replace(r#"crs:UprightTransformCount="6""#, r#"crs:UprightTransformCount="-6""#));
    refused("no matrix for the mode", base.replace(&format!(r#" crs:UprightTransform_1="{auto}""#), ""));
    refused("an empty matrix", base.replace(auto, ""));
    refused("an unknown mode", base.replace(r#"crs:PerspectiveUpright="1""#, r#"crs:PerspectiveUpright="9""#));
    refused("a fractional mode", base.replace(r#"crs:PerspectiveUpright="1""#, r#"crs:PerspectiveUpright="1.5""#));
    for (what, m) in [
        ("eight numbers", "1,0,0,0,1,0,0,0"),
        ("ten numbers", "1,0,0,0,1,0,0,0,1,0"),
        ("text", "1,0,0,0,one,0,0,0,1"),
        ("NaN", "1,0,0,0,NaN,0,0,0,1"),
        ("infinity", "1,0,0,0,inf,0,0,0,1"),
        ("an overflow", "1,0,0,0,1e400,0,0,0,1"),
        ("a zero last element", "1,0,0,0,1,0,0,0,0"),
        ("a huge element", "1,0,250,0,1,0,0,0,1"),
        ("the horizon inside the photo", "1,0,0,0,1,0,-2,0,1"),
        ("a mirror", "-1,0,1,0,1,0,0,0,1"),
        ("a collapse", "1,1,0,1,1,0,0,0,1"),
        ("separators only", ",,,,,,,,"),
    ] {
        refused(what, base.replace(auto, m));
    }
    // a matrix scaled by its last element is the same correction
    let scaled: Vec<String> = matrix(auto).iter().map(|v| format!("{}", v * 2.0)).collect();
    let saved = saved_upright(&props(&base.replace(auto, &scaled.join(", ")))).unwrap();
    assert!(saved.matrix.iter().zip(matrix(auto)).all(|(a, b)| (a - b).abs() < 1e-12), "{saved:?}");
}

/// A deterministic stream of hostile field values: none may panic, and whatever is accepted maps
/// to finite coordinates in every orientation.
#[test]
fn hostile_upright_fields_never_panic() {
    let pieces = ["1", "0", "-0", "1e308", "-1e308", "1e-320", "NaN", "inf", "", " ", ",", "0.5", "2", "-3", "x", "1e400", "١"];
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..4000 {
        let n = (next() % 12) as usize;
        let m: Vec<&str> = (0..n).map(|_| pieces[(next() % pieces.len() as u64) as usize]).collect();
        let mode = ["1", "2", "3", "4", "0", "5", "-1", "1e9", "x"][(next() % 9) as usize];
        let count = ["6", "0", "5", "-1", "18446744073709551616", "x"][(next() % 6) as usize];
        let version = ["151388160", "0", "x", "-151388160"][(next() % 4) as usize];
        let xmp = packet(&format!(r#"crs:PerspectiveUpright="{mode}" crs:UprightVersion="{version}" crs:UprightTransformCount="{count}""#))
            .replace(SLOTS[1], &m.join(","))
            .replace(SLOTS[3], &m.join(","));
        let Ok(d) = lightcraft_meta::parse_xmp(&xmp) else { continue };
        if let Some(saved) = saved_upright(&d.properties) {
            for o in ORIENTATIONS {
                for (w, h) in [(3.0, 2.0), (1.0, 1e-300), (1e300, 1.0), (f64::NAN, 1.0), (0.0, 1.0)] {
                    if let Some(t) = upright_in_frame(&saved, o, w, h) {
                        assert!(t.0.iter().all(|v| v.is_finite()), "{saved:?} {o:?}");
                    }
                }
            }
        }
    }
}

/// Lightroom's own reading of a matrix (stored, normalized coordinates) and LightCraft's reading of
/// the converted one (oriented, centred coordinates) move every point of the photo to the same
/// place, in every orientation; converting back gives Lightroom's matrix.
#[test]
fn frame_conversion_agrees_with_lightroom_point_for_point() {
    let (sw, sh) = (6000.0, 4000.0);
    for slot in [1, 2, 3, 4] {
        let saved = SavedUpright { mode: Upright::Auto, matrix: matrix(SLOTS[slot]) };
        for o in ORIENTATIONS {
            let h = upright_in_frame(&saved, o, sw, sh).unwrap();
            let (ow, oh) = if o.swaps_axes() { (sh, sw) } else { (sw, sh) };
            let l = ow.max(oh) / 2.0;
            let oriented = |p: Point| {
                let (x, y) = o.map(p.x * sw, p.y * sh, sw, sh);
                Point::new(x, y)
            };
            for i in 0..=10 {
                for j in 0..=10 {
                    let p = Point::new(i as f64 / 10.0, j as f64 / 10.0);
                    let want = oriented(apply(&saved.matrix, p));
                    let a = oriented(p);
                    let c = h.apply(Point::new((a.x - ow / 2.0) / l, (a.y - oh / 2.0) / l));
                    let got = Point::new(c.x * l + ow / 2.0, c.y * l + oh / 2.0);
                    assert!(got.dist(want) < 1e-6, "slot {slot} {o:?} {p:?}: {got:?} vs {want:?}");
                }
            }
            // and back: LightCraft's homography read in Lightroom's frame is the saved matrix
            let corners = [Point::new(0.0, 0.0), Point::new(1.0, 0.0), Point::new(1.0, 1.0), Point::new(0.0, 1.0)];
            let moved = corners.map(|p| {
                let a = oriented(p);
                let c = h.apply(Point::new((a.x - ow / 2.0) / l, (a.y - oh / 2.0) / l));
                stored_from_oriented(o, Point::new(c.x * l + ow / 2.0, c.y * l + oh / 2.0), sw, sh)
            });
            let back = Homography::from_quads(&corners, &moved).unwrap();
            assert!(back.0.iter().zip(saved.matrix).all(|(a, b)| (a - b).abs() < 1e-9), "slot {slot} {o:?}: {back:?}");
        }
    }
    // identity stays identity, in every orientation and frame
    let identity = SavedUpright { mode: Upright::Auto, matrix: matrix(IDENTITY) };
    for o in ORIENTATIONS {
        for (w, h) in [(6000.0, 4000.0), (40.0, 24.0), (1.0, 1.0), (24.0, 40.0)] {
            let t = upright_in_frame(&identity, o, w, h).unwrap();
            assert!(t.0.iter().zip(Homography::IDENTITY.0).all(|(a, b)| (a - b).abs() < 1e-12), "{o:?} {t:?}");
        }
    }
    for (w, h) in [(0.0, 1.0), (1.0, -1.0), (f64::NAN, 1.0), (1.0, f64::INFINITY)] {
        assert_eq!(upright_in_frame(&identity, Orientation::Normal, w, h), None);
    }
}

/// Oriented px (an oriented image of the stored `sw × sh`) → normalized stored coordinates.
fn stored_from_oriented(o: Orientation, p: Point, sw: f64, sh: f64) -> Point {
    // invert `Orientation::map` from three of its points (it is affine)
    let at = |x: f64, y: f64| {
        let (u, v) = o.map(x, y, 1.0, 1.0);
        Point::new(u, v)
    };
    let (z, ex, ey) = (at(0.0, 0.0), at(1.0, 0.0), at(0.0, 1.0));
    let fwd = Homography([ex.x - z.x, ey.x - z.x, z.x, ex.y - z.y, ey.y - z.y, z.y, 0.0, 0.0, 1.0]);
    let (ow, oh) = if o.swaps_axes() { (sh, sw) } else { (sw, sh) };
    fwd.inverse().unwrap().apply(Point::new(p.x / ow, p.y / oh))
}

/// Lightroom's Level matrix is a rotation about the centre of the stored image: in LightCraft's
/// isotropic coordinates it is a rotation about the origin, of the same angle.
#[test]
fn level_matrix_is_a_rotation_in_lightcraft_coordinates() {
    let saved = SavedUpright { mode: Upright::Level, matrix: matrix(SLOTS[3]) };
    let h = upright_in_frame(&saved, Orientation::Normal, 4800.0, 3200.0).unwrap().0;
    // (the saved matrix has nine decimals: its centre stays put to about 1e-9)
    assert!(h[2].abs() < 1e-8 && h[5].abs() < 1e-8 && h[6].abs() < 1e-12 && h[7].abs() < 1e-12, "{h:?}");
    assert!((h[0] - h[4]).abs() < 1e-9 && (h[1] + h[3]).abs() < 2e-6, "{h:?}");
    let degrees = h[3].atan2(h[0]).to_degrees();
    assert!((degrees - 0.581).abs() < 0.001, "{degrees}");
}

/// One Lightroom export of a public raw with Upright Auto, measured (SIFT matches between
/// LightCraft's render without geometry and Lightroom's export, RANSAC, then least squares on
/// the inliers): the fitted map from LightCraft's base pixels to export pixels.
struct Reference {
    name: &'static str,
    /// `crs:UprightTransform_1` of the export's own packet.
    auto: &'static str,
    orientation: Orientation,
    /// Lightroom's stored image (its default crop), before orientation.
    stored: (f64, f64),
    /// Where Lightroom's oriented image starts inside LightCraft's (LightCraft decodes these NEFs
    /// a little larger), in oriented pixels; measured on Upright Off exports to 0.5 px.
    inset: (f64, f64),
    crop: [f64; 4],
    export: (usize, usize),
    /// Base px → export px (OpenCV pixel coordinates: centres at whole numbers).
    fit: [f64; 9],
}

const REFERENCES: [Reference; 3] = [
    Reference {
        name: "DSC_1457 (landscape)",
        auto: SLOTS[1],
        orientation: Orientation::Normal,
        stored: (4800.0, 3200.0),
        inset: (6.0, 6.0),
        crop: [0.0, 0.0, 1.0, 1.0],
        export: (4800, 3200),
        fit: [
            1.0103827566515864,
            -0.012910769838480735,
            -35.18705406883105,
            0.009940071369263049,
            1.0117804655183038,
            -55.14972108764364,
            -1.5048134911065293e-06,
            -1.0989184648032297e-06,
            1.0,
        ],
    },
    Reference {
        name: "DSC_1316 (portrait, EXIF orientation 8)",
        auto: "1.014491182,0.006583939,-0.010537101,-0.014802884,1.014513584,0.000149262,0.000001442,0.000009357,0.999998558",
        orientation: Orientation::Rotate270,
        stored: (6000.0, 4000.0),
        inset: (10.0, 18.0),
        crop: [0.0, 0.0, 1.0, 1.0],
        export: (4000, 6000),
        fit: [
            1.0145773365814015,
            0.00989331650336279,
            -69.00371740408151,
            -0.009872550000906167,
            1.0145972704719037,
            -42.124240481845156,
            -1.2235571140649089e-09,
            1.328135644733238e-08,
            1.0,
        ],
    },
    Reference {
        name: "DSC_2051 (cropped, Constrain Crop on)",
        auto: "1.015255953,0.006622517,-0.010961914,-0.016162078,1.014735275,0.000170720,0.000065470,-0.001142520,1.000000000",
        orientation: Orientation::Normal,
        stored: (4800.0, 3200.0),
        inset: (6.0, 6.0),
        crop: [0.127635, 0.195079, 0.85347, 0.920914],
        export: (3484, 2323),
        fit: [
            1.0154458088182998,
            0.010299904328396522,
            -672.1052981190101,
            -0.01076867585799946,
            1.0153630727100376,
            -629.6318219157675,
            1.638771482679291e-08,
            -2.8365852308384464e-07,
            1.0,
        ],
    },
];

/// LightCraft's render mapping (`Frame`: crop, perspective) with the imported matrix agrees with
/// Lightroom's exports to about a pixel at full resolution; without it, by tens of pixels.
#[test]
fn imported_upright_renders_like_lightroom_exports() {
    for r in &REFERENCES {
        let (ow, oh) = if r.orientation.swaps_axes() { (r.stored.1, r.stored.0) } else { r.stored };
        let saved = SavedUpright { mode: Upright::Auto, matrix: matrix(r.auto) };
        let error = |transform: Option<Homography>| {
            let mut s = DevelopSettings::default();
            s.geometry.upright = Upright::Auto;
            s.geometry.upright_transform = transform;
            let [x0, y0, x1, y1] = r.crop;
            s.crop.geometry.rect = lightcraft_geom::Rect { x0, y0, x1, y1 };
            let f = lightcraft_pipeline::geometry::Frame::new(ow as usize, oh as usize, &s, true);
            let to_oriented = f.out_to_oriented(r.export.0, r.export.1);
            let fit = Homography(r.fit).inverse().unwrap();
            let (mut worst, mut sum, mut n) = (0.0f64, 0.0, 0.0);
            for i in 0..9 {
                for j in 0..9 {
                    let e = Point::new((0.05 + 0.1125 * i as f64) * r.export.0 as f64, (0.05 + 0.1125 * j as f64) * r.export.1 as f64);
                    // continuous coordinates (pixel centres at +0.5) through LightCraft's frame
                    let t = to_oriented.apply(Point::new(e.x + 0.5, e.y + 0.5));
                    let src = f.warp.as_ref().map_or(t, |w| w.to_corrected(t));
                    let predicted = Point::new(src.x - 0.5 + r.inset.0, src.y - 0.5 + r.inset.1);
                    let d = predicted.dist(fit.apply(e));
                    worst = worst.max(d);
                    sum += d;
                    n += 1.0;
                }
            }
            (sum / n, worst)
        };
        let (mean, worst) = error(upright_in_frame(&saved, r.orientation, r.stored.0, r.stored.1));
        assert!(mean < 0.75 && worst < 1.25, "{}: mean {mean:.3} px, worst {worst:.3} px", r.name);
        let (mean_without, _) = error(None);
        assert!(mean_without > 15.0, "{}: {mean_without:.1} px without the saved matrix", r.name);
    }
}

fn write_png(path: &Path) {
    let (w, h) = (40usize, 24usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 6) as u8, (i / w * 9) as u8, 90, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// A 40 × 24 JPEG stored on its side: EXIF orientation 6 shows it 24 × 40.
fn write_turned_jpeg(path: &Path) {
    write_jpeg(path, 40, 24, 6);
}

/// A `w × h` JPEG (stored size) with EXIF orientation `exif`.
fn write_jpeg(path: &Path, w: usize, h: usize, exif: u16) {
    write_jpeg_seeded(path, w, h, exif, 30);
}

/// [`write_jpeg`] with its own pixels (`seed`), so two of them aren't duplicates.
fn write_jpeg_seeded(path: &Path, w: usize, h: usize, exif: u16, seed: u8) {
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 6) as u8, (i / w * 9) as u8, seed, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let exif = lightcraft_codecs::exif::minimal_exif(exif);
    let meta = lightcraft_codecs::EncodeMeta { exif: Some(&exif), ..Default::default() };
    let bytes =
        lightcraft_codecs::encode_jpeg(&lightcraft_codecs::EncodeImage::rgba8(&img), 90, lightcraft_codecs::ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn upright_warnings(report: &Value) -> Vec<Value> {
    report["warnings"].as_array().map(|w| w.iter().filter(|w| w["code"] == "uprightGeometry").cloned().collect()).unwrap_or_default()
}

fn geometry(s: &Session) -> lightcraft_develop::Geometry {
    s.catalog.photos().next().unwrap().develop.geometry.clone()
}

fn placed(slot: usize, o: Orientation, w: f64, h: f64) -> Homography {
    upright_in_frame(&SavedUpright { mode: Upright::Auto, matrix: matrix(SLOTS[slot]) }, o, w, h).unwrap()
}

#[test]
fn import_keeps_lightroom_upright_and_rereads_follow_the_sidecar() {
    let src = temp_dir("upright-import");
    let photo = src.join("tower.png");
    write_png(&photo);
    let sidecar = src.join("tower.xmp");
    std::fs::write(&sidecar, lightroom(1)).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap();
    assert!(upright_warnings(&r).is_empty(), "{r}");
    // the analysis record is not an adjustment that was lost
    let warnings = r["warnings"].as_array().cloned().unwrap_or_default();
    let mut unmapped = warnings.iter().filter(|w| w["code"] == "unmappedXmp").flat_map(|w| w["fields"].as_array().cloned().unwrap_or_default());
    assert!(unmapped.all(|f| !f.as_str().unwrap_or_default().starts_with("Upright")), "{r}");
    let g = geometry(&s);
    assert_eq!(g.upright, Upright::Auto);
    assert_eq!(g.upright_transform, Some(placed(1, Orientation::Normal, 40.0, 24.0)));
    let id = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();

    // re-reading follows a changed mode to its own slot
    std::fs::write(&sidecar, lightroom(4)).unwrap();
    let reread = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert!(upright_warnings(&reread).is_empty(), "{reread}");
    let g = geometry(&s);
    assert_eq!((g.upright, g.upright_transform), (Upright::Vertical, Some(placed(4, Orientation::Normal, 40.0, 24.0))));

    // Guided: Lightroom keeps no result to import, so it is solved here and says so
    std::fs::write(&sidecar, lightroom(5)).unwrap();
    let reread = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(upright_warnings(&reread).first().map(|w| w["mode"].clone()), Some(json!("guided")), "{reread}");
    assert_eq!((geometry(&s).upright, geometry(&s).upright_transform), (Upright::Guided, None));

    // an Upright version whose convention is unknown: solved again, with the warning
    std::fs::write(&sidecar, lightroom(3).replace("151388160", "151388161")).unwrap();
    let reread = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(upright_warnings(&reread).first().map(|w| w["mode"].clone()), Some(json!("level")), "{reread}");
    assert_eq!((geometry(&s).upright, geometry(&s).upright_transform), (Upright::Level, None));

    // Upright Off: Lightroom applies none of its saved matrices, so nothing is lost
    std::fs::write(&sidecar, lightroom(0)).unwrap();
    let reread = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert!(upright_warnings(&reread).is_empty(), "{reread}");
    assert_eq!((geometry(&s).upright, geometry(&s).upright_transform), (Upright::Off, None));
    let _ = std::fs::remove_dir_all(&src);
}

/// The matrix is in the stored image's frame: a photo shown on its side gets it turned with it.
#[test]
fn import_turns_lightroom_upright_with_the_file_orientation() {
    let src = temp_dir("upright-turned");
    let photo = src.join("turned.jpg");
    write_turned_jpeg(&photo);
    std::fs::write(src.join("turned.xmp"), lightroom(1)).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap();
    assert!(upright_warnings(&r).is_empty(), "{r}");
    let p = s.catalog.photos().next().unwrap().clone();
    assert_eq!((p.width, p.height), (24, 40));
    let turned = placed(1, Orientation::Rotate90, 40.0, 24.0);
    assert_eq!(p.develop.geometry.upright_transform, Some(turned));
    assert_ne!(Some(turned), Some(placed(1, Orientation::Normal, 24.0, 40.0)));
    let _ = std::fs::remove_dir_all(&src);
}

/// LightCraft's own sidecar keeps the imported correction exactly (round trip through
/// `lc:settings`), and another library importing it gets the same geometry.
#[test]
fn imported_upright_round_trips_through_lightcraft_sidecars() {
    let src = temp_dir("upright-roundtrip");
    let photo = src.join("hall.png");
    write_png(&photo);
    std::fs::write(src.join("hall.xmp"), lightroom(2)).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap();
    let first = geometry(&s);
    assert_eq!((first.upright, first.upright_transform), (Upright::Full, Some(placed(2, Orientation::Normal, 40.0, 24.0))));
    let id = s.catalog.photos().next().unwrap().id;
    s.execute("photo.saveMetadataToFile", &json!({"ids": [id.0]})).unwrap();
    let saved = std::fs::read_to_string(src.join("hall.xmp")).unwrap();
    assert!(saved.contains("crs:UprightTransform_2"), "Lightroom's fields are kept byte for byte");
    let mut again = Session::new().with_fs();
    let r = again.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap();
    assert!(upright_warnings(&r).is_empty(), "{r}");
    assert_eq!(geometry(&again), first);
    let _ = std::fs::remove_dir_all(&src);
}

/// Lightroom's matrix placed in the frame the file's orientation gives, then turned with the
/// photo's own Rotate Left / Right, is the matrix placed in the composed frame: for every pair.
/// Not turning it would leave DSC_1457's correction tens of pixels off after a Rotate Right.
#[test]
fn a_kept_upright_turns_with_the_photo_orientation() {
    let saved = SavedUpright { mode: Upright::Auto, matrix: matrix(SLOTS[1]) };
    let (sw, sh) = (4800.0, 3200.0);
    for file in ORIENTATIONS {
        for user in ORIENTATIONS {
            let turned = lightcraft_pipeline::upright::turned(&upright_in_frame(&saved, file, sw, sh).unwrap(), user);
            let direct = upright_in_frame(&saved, file.then(user), sw, sh).unwrap();
            assert!(turned.0.iter().zip(direct.0).all(|(a, b)| (a - b).abs() < 1e-12), "{file:?} then {user:?}");
        }
    }
    // the unturned matrix after Rotate Right, in pixels of the 3200 × 4800 frame
    let (right, stale) =
        (upright_in_frame(&saved, Orientation::Rotate90, sw, sh).unwrap(), upright_in_frame(&saved, Orientation::Normal, sw, sh).unwrap());
    let worst = (0..=8)
        .flat_map(|i| (0..=8).map(move |j| Point::new(i as f64 / 8.0 * 2.0 / 3.0 * 2.0 - 2.0 / 3.0, j as f64 / 8.0 * 2.0 - 1.0)))
        .map(|c| right.apply(c).dist(stale.apply(c)) * 2400.0)
        .fold(0.0, f64::max);
    assert!(worst > 15.0, "{worst:.1} px");
}

/// Rotate Right, then Read Metadata from File; and Read Metadata, then Rotate Right: the same
/// correction, in the turned frame. Two more turns bring it back.
#[test]
fn rotating_and_rereading_keep_lightroom_upright_in_the_photo_frame() {
    let src = temp_dir("upright-rotate");
    let photo = src.join("arch.png");
    write_png(&photo);
    std::fs::write(src.join("arch.xmp"), lightroom(1)).unwrap();
    let want = placed(1, Orientation::Rotate90, 40.0, 24.0);
    let close = |a: Option<Homography>, b: Homography| a.is_some_and(|a| a.0.iter().zip(b.0).all(|(x, y)| (x - y).abs() < 1e-12));
    for read_first in [false, true] {
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap();
        let id = s.catalog.photos().next().unwrap().id;
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        if read_first {
            s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
            s.execute("photo.rotateRight", &json!({})).unwrap();
        } else {
            s.execute("photo.rotateRight", &json!({})).unwrap();
            let r = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
            assert!(upright_warnings(&r).is_empty(), "{r}");
        }
        let g = geometry(&s);
        assert!(close(g.upright_transform, want), "read first: {read_first}: {g:?}");
        s.execute("photo.rotateLeft", &json!({})).unwrap();
        assert!(close(geometry(&s).upright_transform, placed(1, Orientation::Normal, 40.0, 24.0)), "back");
        s.execute("photo.flipHorizontal", &json!({})).unwrap();
        assert!(close(geometry(&s).upright_transform, placed(1, Orientation::Normal, 40.0, 24.0)), "a flip of the output leaves it");
    }
    let _ = std::fs::remove_dir_all(&src);
}

fn crop_packet(fields: &str) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:HasCrop="True" {fields}/>
    </rdf:RDF></x:xmpmeta>"#
    )
}

fn crop_of(s: &Session) -> lightcraft_geom::CropGeometry {
    s.catalog.photos().next().unwrap().develop.crop.geometry
}

/// DSC_1486.NEF (zjqc/photographing-art) is stored 3:2 and shown in portrait (EXIF 8); its
/// Lightroom crop cuts the stored image's left 20.7 %, which is the bottom of the portrait, and
/// Lightroom exports 3200 × 3808. The sidecar crop used to cut the portrait's left instead.
#[test]
fn a_sidecar_crop_on_a_turned_photo_lands_where_lightroom_puts_it() {
    let src = temp_dir("crop-portrait");
    let photo = src.join("portrait.jpg");
    write_jpeg(&photo, 60, 40, 8);
    let sidecar = src.join("portrait.xmp");
    std::fs::write(&sidecar, crop_packet(r#"crs:CropLeft="0.206655" crs:CropTop="0" crs:CropRight="1" crs:CropBottom="1" crs:CropAngle="0""#))
        .unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap();
    let check = |s: &Session, what: &str| {
        let g = crop_of(s);
        let r = [g.rect.x0, g.rect.y0, g.rect.x1, g.rect.y1].map(|v| (v * 1e6).round() / 1e6);
        assert_eq!(r, [0.0, 0.0, 1.0, 0.793345], "{what}");
        let (w, h) = s.catalog.photos().next().unwrap().shown_size();
        assert!((w / h - 3200.0 / 3808.0).abs() < 1e-3, "{what}: {w} × {h}");
    };
    check(&s, "import");
    let id = s.catalog.photos().next().unwrap().id;
    s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    check(&s, "read metadata");
    let _ = std::fs::remove_dir_all(&src);
}

/// Straightened crops from a real Lightroom Classic catalog (stored 9504 × 6336, the sizes of the
/// JPEGs Lightroom exported from it, the same numbers as the catalog import's test): the same
/// fields in a sidecar give the same frame, upright and on its side.
#[test]
fn a_straightened_sidecar_crop_matches_lightroom_exports() {
    for (fields, exif, export) in [
        (
            r#"crs:CropAngle="-9.34444" crs:CropBottom="0.802034" crs:CropLeft="0.05499" crs:CropRight="0.94501" crs:CropTop="0.197966""#,
            1,
            (7725.0, 5150.0),
        ),
        (
            r#"crs:CropAngle="-1.48964" crs:CropBottom="0.962457" crs:CropLeft="0.010429" crs:CropRight="0.989571" crs:CropTop="0.037543""#,
            6,
            (6100.0, 9150.0),
        ),
    ] {
        let src = temp_dir(&format!("crop-straightened-{exif}"));
        let photo = src.join("hall.jpg");
        write_jpeg(&photo, 48, 32, exif);
        std::fs::write(src.join("hall.xmp"), crop_packet(fields)).unwrap();
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap();
        let r = crop_of(&s).rect;
        let (ow, oh) = if exif == 6 { (6336.0, 9504.0) } else { (9504.0, 6336.0) };
        let (w, h) = (r.width() * ow, r.height() * oh);
        assert!((w - export.0).abs() <= 3.0 && (h - export.1).abs() <= 3.0, "EXIF {exif}: {w:.1} × {h:.1}, Lightroom exported {export:?}");
        let _ = std::fs::remove_dir_all(&src);
    }
}

/// A straightened crop on top of a saved Upright isn't measured yet: the mode is solved again
/// and the warning says so.
#[test]
fn a_straightened_crop_on_a_saved_upright_is_solved_again_with_the_warning() {
    let src = temp_dir("upright-straightened");
    let photo = src.join("bridge.png");
    write_png(&photo);
    let xmp = lightroom(1).replace(r#"crs:UprightFourSegmentsCount="0""#, r#"crs:UprightFourSegmentsCount="0" crs:HasCrop="True" crs:CropLeft="0.1" crs:CropTop="0.1" crs:CropRight="0.9" crs:CropBottom="0.9" crs:CropAngle="2.5""#);
    std::fs::write(src.join("bridge.xmp"), xmp).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap();
    assert_eq!(upright_warnings(&r).first().map(|w| w["mode"].clone()), Some(json!("auto")), "{r}");
    assert_eq!((geometry(&s).upright, geometry(&s).upright_transform), (Upright::Auto, None));
    let _ = std::fs::remove_dir_all(&src);
}

/// Guided Upright's guides aren't read: a packet with guides and no automatic matrices still says
/// so; without guides or matrices nothing is lost.
#[test]
fn guided_upright_guides_that_are_not_read_are_reported() {
    let src = temp_dir("upright-guides");
    let photo = src.join("tower.png");
    write_png(&photo);
    let guides = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="+0.30"
        crs:PerspectiveUpright="5" crs:UprightFourSegmentsCount="2"
        crs:UprightFourSegments_0="0.21, 0.12, 0.23, 0.88" crs:UprightFourSegments_1="0.78, 0.10, 0.76, 0.90"/>
    </rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("tower.xmp"), guides).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap();
    assert_eq!(upright_warnings(&r).first().map(|w| w["mode"].clone()), Some(json!("guided")), "{r}");
    let none = props(
        &guides
            .replace(r#"crs:UprightFourSegmentsCount="2""#, r#"crs:UprightFourSegmentsCount="0""#)
            .replace(r#"crs:UprightFourSegments_0="0.21, 0.12, 0.23, 0.88" crs:UprightFourSegments_1="0.78, 0.10, 0.76, 0.90""#, ""),
    );
    assert_eq!(crate::crs::upright_at_risk(&none), None);
    let _ = std::fs::remove_dir_all(&src);
}

// ------------------------------------------------------------------ settings moved between photos

fn dev(s: &Session, id: lightcraft_catalog::PhotoId) -> DevelopSettings {
    (*s.catalog.photo(id).unwrap().develop).clone()
}

fn same(a: Option<Homography>, b: Homography) -> bool {
    a.is_some_and(|a| a.0.iter().zip(b.0).all(|(x, y)| (x - y).abs() < 1e-12))
}

/// A 60 × 40 JPEG `name` with EXIF `exif` (and, with `sidecar`, that XMP next to it), imported.
fn import_jpeg(s: &mut Session, dir: &Path, name: &str, exif: u16, sidecar: Option<&str>) -> lightcraft_catalog::PhotoId {
    let photo = dir.join(format!("{name}.jpg"));
    // each name its own pixels: identical files would be skipped as duplicates
    write_jpeg_seeded(&photo, 60, 40, exif, name.bytes().fold(17u8, |a, b| a.wrapping_mul(31).wrapping_add(b)));
    if let Some(x) = sidecar {
        std::fs::write(dir.join(format!("{name}.xmp")), x).unwrap();
    }
    s.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap();
    s.catalog.photos().find(|p| p.file_name == format!("{name}.jpg")).unwrap().id
}

/// Paste, Sync and Paste from Previous carry an Upright correction into the target photo's frame:
/// a virtual copy turned a quarter right gets the original's correction turned with it (the
/// transferred matrix used to keep the original's frame: about 15 px off at 3200 × 4800).
#[test]
fn transferred_upright_lands_in_the_target_photo_frame() {
    for command in ["develop.paste", "develop.sync", "develop.pastePrevious"] {
        let src = temp_dir(&format!("upright-transfer-{}", command.replace('.', "-")));
        let mut s = Session::new().with_fs();
        let id = import_jpeg(&mut s, &src, "hall", 1, Some(&lightroom(1)));
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        let copy = lightcraft_catalog::PhotoId(s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
        s.execute("library.select", &json!({"ids": [copy.0]})).unwrap();
        s.execute("photo.rotateRight", &json!({})).unwrap();
        let turned = placed(1, Orientation::Rotate90, 60.0, 40.0);
        assert!(same(dev(&s, copy).geometry.upright_transform, turned));
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        s.execute("develop.copy", &json!({"groups": ["geometry"]})).unwrap();
        if command == "develop.sync" {
            s.selection = crate::Selection { ids: vec![id, copy], active: Some(id) };
        } else {
            s.execute("library.select", &json!({"ids": [copy.0]})).unwrap();
        }
        s.execute(command, &json!({"groups": ["geometry"]})).unwrap();
        assert!(same(dev(&s, copy).geometry.upright_transform, turned), "{command}: {:?}", dev(&s, copy).geometry.upright_transform);
        assert!(same(dev(&s, id).geometry.upright_transform, placed(1, Orientation::Normal, 60.0, 40.0)), "{command}: the source is untouched");
        let _ = std::fs::remove_dir_all(&src);
    }
}

/// A saved Upright matrix is one photo's own analysis: between different files only the mode and
/// the Transform sliders move (as Lightroom does when it syncs the Upright mode). A target with the
/// same mode keeps its own correction; one whose mode changes solves its own. (Converting the
/// source's matrix into another file's frame was wrong whenever a frame wasn't recorded.)
#[test]
fn transfers_between_files_carry_the_upright_mode_not_the_matrix() {
    for command in ["develop.paste", "develop.sync", "develop.pastePrevious"] {
        let src = temp_dir(&format!("upright-between-files-{}", command.replace('.', "-")));
        let mut s = Session::new().with_fs();
        let a = import_jpeg(&mut s, &src, "a", 8, Some(&lightroom(1)));
        // b has its own saved Auto matrix (another one), c has Upright Off
        let b = import_jpeg(&mut s, &src, "b", 8, Some(&lightroom(1).replace(SLOTS[1], SLOTS[2])));
        let c = import_jpeg(&mut s, &src, "c", 6, None);
        let own_b = upright_in_frame(&SavedUpright { mode: Upright::Auto, matrix: matrix(SLOTS[2]) }, Orientation::Rotate270, 60.0, 40.0).unwrap();
        assert!(same(dev(&s, b).geometry.upright_transform, own_b));
        s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
        s.execute("develop.copy", &json!({"groups": ["geometry"]})).unwrap();
        for target in [b, c] {
            if command == "develop.sync" {
                s.selection = crate::Selection { ids: vec![a, target], active: Some(a) };
            } else {
                s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
                s.execute("library.select", &json!({"ids": [target.0]})).unwrap();
            }
            s.execute(command, &json!({"groups": ["geometry"]})).unwrap();
        }
        let gb = dev(&s, b).geometry;
        assert!(gb.upright == Upright::Auto && same(gb.upright_transform, own_b), "{command}: b keeps its own: {gb:?}");
        let gc = dev(&s, c).geometry;
        assert_eq!((gc.upright, gc.upright_transform), (Upright::Auto, None), "{command}: c solves its own");
        let _ = std::fs::remove_dir_all(&src);
    }
}

/// Issue #7397: a virtual copy relinked to another file is a photo of that file, so its correction and the original's
/// stay apart, whichever way the settings go. Relinked to the same picture elsewhere, it still takes the correction.
#[test]
fn a_virtual_copy_relinked_to_another_file_keeps_its_own_upright() {
    let auto_sync = "develop.merge";
    for (i, command) in ["develop.paste", "develop.sync", "develop.pastePrevious", auto_sync].into_iter().enumerate() {
        for (same_picture, from_copy) in [(false, false), (false, true), (true, false), (true, true)] {
            let src = temp_dir(&format!("upright-relinked-{i}-{same_picture}-{from_copy}"));
            let mut s = Session::new().with_fs();
            let id = import_jpeg(&mut s, &src, "arch", 1, Some(&lightroom(1)));
            let other = src.join("other.jpg");
            if same_picture {
                std::fs::copy(src.join("arch.jpg"), &other).unwrap();
            } else {
                write_jpeg_seeded(&other, 60, 40, 1, 99);
            }
            s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
            let copy = lightcraft_catalog::PhotoId(s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
            s.execute("photo.relink", &json!({"id": copy.0, "path": other.to_string_lossy()})).unwrap();
            assert_ne!(s.catalog.photo(copy).unwrap().source, s.catalog.photo(id).unwrap().source);
            let (from, to) = if from_copy { (copy, id) } else { (id, copy) };
            let set = |h: Homography| json!({"settings": {"geometry": {"upright": "auto", "upright_transform": h}}});
            let (moved, own) = (placed(2, Orientation::Normal, 60.0, 40.0), placed(4, Orientation::Normal, 60.0, 40.0));
            s.execute("library.select", &json!({"ids": [to.0]})).unwrap();
            s.execute("develop.merge", &set(own)).unwrap();
            s.execute("library.select", &json!({"ids": [from.0]})).unwrap();
            if command == auto_sync {
                s.selection = crate::Selection { ids: vec![from, to], active: Some(from) };
                s.execute("develop.autoSync", &json!({"on": true})).unwrap();
                s.execute(command, &set(moved)).unwrap();
            } else {
                s.execute("develop.merge", &set(moved)).unwrap();
                s.execute("develop.copy", &json!({"groups": ["geometry"]})).unwrap();
                if command == "develop.sync" {
                    s.selection = crate::Selection { ids: vec![from, to], active: Some(from) };
                } else {
                    s.execute("library.select", &json!({"ids": [to.0]})).unwrap();
                }
                s.execute(command, &json!({"groups": ["geometry"]})).unwrap();
            }
            let got = dev(&s, to).geometry;
            let want = if same_picture { moved } else { own };
            assert!(
                got.upright == Upright::Auto && same(got.upright_transform, want),
                "{command}, same picture {same_picture}, from the copy {from_copy}: {got:?}"
            );
            let _ = std::fs::remove_dir_all(&src);
        }
    }
}

/// Settings copied from a photo still count as its file's after the file is renamed or converted to DNG, and after that
/// step is undone and redone: the virtual copy, which moved along, takes the copied correction. Neither file is told by a
/// stored content hash: the renamed one has none, and the DNG has another.
#[test]
fn copied_upright_follows_its_file_through_a_rename_and_a_dng_conversion() {
    for convert in [false, true] {
        for steps in [&[][..], &["edit.undo"], &["edit.undo", "edit.redo"]] {
            let src = temp_dir(&format!("upright-follow-{convert}-{}", steps.len()));
            let mut s = Session::new().with_fs();
            let id = if convert {
                // a synthetic raw (stored as DNG, catalogued as a NEF so Convert to DNG takes it)
                let raw = src.join("shot.dng");
                std::fs::write(&raw, crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
                s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
                let id = s.catalog.photos().next().unwrap().id;
                let source = s.catalog.photo(id).unwrap().source.clone();
                s.catalog
                    .apply(lightcraft_catalog::Op::Relink { id, file_name: "shot.dng".into(), source, format: Some("NEF".into()), kind: None })
                    .unwrap();
                id
            } else {
                let id = import_jpeg(&mut s, &src, "arch", 1, Some(&lightroom(1)));
                forget_hash(&mut s, id);
                id
            };
            s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
            let copy = lightcraft_catalog::PhotoId(s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
            let (moved, own) = (placed(2, Orientation::Normal, 60.0, 40.0), placed(4, Orientation::Normal, 60.0, 40.0));
            copy_geometry_of(&mut s, copy, own, id, moved);
            let before = s.catalog.photo(id).unwrap().source.clone();
            s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
            if convert {
                let r = s.execute("photo.convertToDng", &json!({"ids": [id.0]})).unwrap();
                assert_eq!(r["converted"].as_array().unwrap().len(), 1, "{r}");
            } else {
                s.execute("photo.rename", &json!({"ids": [id.0], "template": "{name}-renamed"})).unwrap();
            }
            assert_ne!(s.catalog.photo(copy).unwrap().source, before);
            for step in steps {
                s.execute(step, &json!({})).unwrap();
            }
            s.execute("library.select", &json!({"ids": [copy.0]})).unwrap();
            s.execute("develop.paste", &json!({})).unwrap();
            let got = dev(&s, copy).geometry;
            assert!(same(got.upright_transform, moved), "convert {convert}, then {steps:?}: {got:?}");
            let _ = std::fs::remove_dir_all(&src);
        }
    }
}

/// `photo.relink` can point at another picture, so settings copied before it stay the old file's: the virtual copy still
/// at that file takes the correction, also once it is the only one left there and is renamed.
#[test]
fn copied_upright_stays_with_the_old_file_after_a_relink() {
    for rename in [None, Some("original"), Some("copy")] {
        let src = temp_dir(&format!("upright-follow-relink-{}", rename.unwrap_or("none")));
        let mut s = Session::new().with_fs();
        let id = import_jpeg(&mut s, &src, "arch", 1, Some(&lightroom(1)));
        forget_hash(&mut s, id);
        let other = src.join("other.jpg");
        write_jpeg_seeded(&other, 60, 40, 1, 99);
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        let copy = lightcraft_catalog::PhotoId(s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
        let (moved, own) = (placed(2, Orientation::Normal, 60.0, 40.0), placed(4, Orientation::Normal, 60.0, 40.0));
        copy_geometry_of(&mut s, copy, own, id, moved);
        s.execute("photo.relink", &json!({"id": id.0, "path": other.to_string_lossy()})).unwrap();
        if let Some(which) = rename {
            let target = if which == "copy" { copy } else { id };
            s.execute("photo.rename", &json!({"ids": [target.0], "template": "{name}-renamed"})).unwrap();
        }
        s.execute("library.select", &json!({"ids": [copy.0]})).unwrap();
        s.execute("develop.paste", &json!({})).unwrap();
        let got = dev(&s, copy).geometry;
        assert!(same(got.upright_transform, moved), "renamed {rename:?}: {got:?}");
        let _ = std::fs::remove_dir_all(&src);
    }
}

/// Give `target` the Upright correction `own` and `from` the correction `copied`, and copy `from`'s Geometry.
fn copy_geometry_of(s: &mut Session, target: lightcraft_catalog::PhotoId, own: Homography, from: lightcraft_catalog::PhotoId, copied: Homography) {
    for (id, h) in [(target, own), (from, copied)] {
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"geometry": {"upright": "auto", "upright_transform": h}}})).unwrap();
    }
    s.execute("develop.copy", &json!({"groups": ["geometry"]})).unwrap();
}

/// Drop `id`'s stored content hash, as a catalog import that read only headers leaves it.
fn forget_hash(s: &mut Session, id: lightcraft_catalog::PhotoId) {
    let p = s.catalog.photo(id).unwrap();
    let op = lightcraft_catalog::Op::SetContent {
        id,
        width: p.width,
        height: p.height,
        file_size: p.file_size,
        content_hash: None,
        preview_only: p.preview_only.clone(),
        preview_checked: p.content_stamp().to_owned(),
    };
    s.catalog.apply(op).unwrap();
}

/// The same for a copy relinked to a file that can't be read: the content on record was the original's.
#[test]
fn a_virtual_copy_relinked_to_an_unreadable_file_keeps_its_own_upright() {
    let src = temp_dir("upright-relinked-unreadable");
    let mut s = Session::new().with_fs();
    let id = import_jpeg(&mut s, &src, "arch", 1, Some(&lightroom(1)));
    let other = src.join("other.jpg");
    std::fs::write(&other, b"not a picture").unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let copy = lightcraft_catalog::PhotoId(s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
    s.execute("photo.relink", &json!({"id": copy.0, "path": other.to_string_lossy()})).unwrap();
    let set = |h: Homography| json!({"settings": {"geometry": {"upright": "auto", "upright_transform": h}}});
    let (moved, own) = (placed(2, Orientation::Normal, 60.0, 40.0), placed(4, Orientation::Normal, 60.0, 40.0));
    s.execute("library.select", &json!({"ids": [copy.0]})).unwrap();
    s.execute("develop.merge", &set(own)).unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("develop.merge", &set(moved)).unwrap();
    s.execute("develop.copy", &json!({"groups": ["geometry"]})).unwrap();
    s.execute("library.select", &json!({"ids": [copy.0]})).unwrap();
    s.execute("develop.paste", &json!({"groups": ["geometry"]})).unwrap();
    let got = dev(&s, copy).geometry;
    assert!(same(got.upright_transform, own), "{got:?}");
    let _ = std::fs::remove_dir_all(&src);
}

/// Issue #7571: an original relinked to a file that can't be read no longer shares its old content hash with
/// its virtual copies, so Upright corrections do not transfer in either direction across Paste, Sync,
/// Paste from Previous or Auto Sync. Undo restores the shared file, Redo separates them again, a new copy
/// made at the unreadable file still shares with the original (not the old copy), and a later readable
/// relink to the same picture restores the shared content match.
#[test]
fn an_original_relinked_to_an_unreadable_file_keeps_its_own_upright() {
    let auto_sync = "develop.merge";
    let set = |h: Homography| json!({"settings": {"geometry": {"upright": "auto", "upright_transform": h}}});
    let (moved, own) = (placed(2, Orientation::Normal, 60.0, 40.0), placed(4, Orientation::Normal, 60.0, 40.0));
    for (i, command) in ["develop.paste", "develop.sync", "develop.pastePrevious", auto_sync].into_iter().enumerate() {
        for from_original in [true, false] {
            let src = temp_dir(&format!("upright-relinked-orig-unreadable-{i}-{from_original}"));
            let mut s = Session::new().with_fs();
            let id = import_jpeg(&mut s, &src, "arch", 1, Some(&lightroom(1)));
            let other = src.join("other.jpg");
            std::fs::write(&other, b"not a picture").unwrap();
            s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
            let copy = lightcraft_catalog::PhotoId(s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
            s.execute("photo.relink", &json!({"id": id.0, "path": other.to_string_lossy()})).unwrap();
            assert_ne!(s.catalog.photo(id).unwrap().source, s.catalog.photo(copy).unwrap().source);
            let (from, to) = if from_original { (id, copy) } else { (copy, id) };
            s.execute("library.select", &json!({"ids": [to.0]})).unwrap();
            s.execute("develop.merge", &set(own)).unwrap();
            s.execute("library.select", &json!({"ids": [from.0]})).unwrap();
            if command == auto_sync {
                s.selection = crate::Selection { ids: vec![from, to], active: Some(from) };
                s.execute("develop.autoSync", &json!({"on": true})).unwrap();
                s.execute(command, &set(moved)).unwrap();
            } else {
                s.execute("develop.merge", &set(moved)).unwrap();
                s.execute("develop.copy", &json!({"groups": ["geometry"]})).unwrap();
                if command == "develop.sync" {
                    s.selection = crate::Selection { ids: vec![from, to], active: Some(from) };
                } else {
                    s.execute("library.select", &json!({"ids": [to.0]})).unwrap();
                }
                s.execute(command, &json!({"groups": ["geometry"]})).unwrap();
            }
            let got = dev(&s, to).geometry;
            assert!(got.upright == Upright::Auto && same(got.upright_transform, own), "{command}, from original {from_original}: {got:?}");
            let _ = std::fs::remove_dir_all(&src);
        }
    }

    // New copy at the unreadable file shares with the original (same path) but not with the old copy,
    // and Undo / Redo / later readable relink to the same picture all stay consistent.
    let src = temp_dir("upright-relinked-orig-unreadable-lifecycle");
    let mut s = Session::new().with_fs();
    let id = import_jpeg(&mut s, &src, "arch", 1, Some(&lightroom(1)));
    let other = src.join("other.jpg");
    std::fs::write(&other, b"not a picture").unwrap();
    let same_elsewhere = src.join("same.jpg");
    std::fs::copy(src.join("arch.jpg"), &same_elsewhere).unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let copy1 = lightcraft_catalog::PhotoId(s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
    s.execute("photo.relink", &json!({"id": id.0, "path": other.to_string_lossy()})).unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let copy2 = lightcraft_catalog::PhotoId(s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());

    // copy2 shares the unreadable file's path with id, not with copy1
    copy_geometry_of(&mut s, copy2, own, id, moved);
    s.execute("library.select", &json!({"ids": [copy2.0]})).unwrap();
    s.execute("develop.paste", &json!({"groups": ["geometry"]})).unwrap();
    assert!(same(dev(&s, copy2).geometry.upright_transform, moved), "same unreadable path");
    copy_geometry_of(&mut s, copy1, own, copy2, moved);
    s.execute("library.select", &json!({"ids": [copy1.0]})).unwrap();
    s.execute("develop.paste", &json!({"groups": ["geometry"]})).unwrap();
    assert!(same(dev(&s, copy1).geometry.upright_transform, own), "copy2 at unreadable file must not swap with copy1");

    // Undo -> Redo preserves separation across history; undoing back to before the relink restores the shared file.
    let src2 = temp_dir("upright-relinked-orig-unreadable-undo");
    let mut s2 = Session::new().with_fs();
    let id2 = import_jpeg(&mut s2, &src2, "arch", 1, Some(&lightroom(1)));
    let other2 = src2.join("other.jpg");
    std::fs::write(&other2, b"not a picture").unwrap();
    let same2 = src2.join("same.jpg");
    std::fs::copy(src2.join("arch.jpg"), &same2).unwrap();
    s2.execute("library.select", &json!({"ids": [id2.0]})).unwrap();
    let c2 = lightcraft_catalog::PhotoId(s2.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
    let undo_before_relink = s2.undo.len();
    s2.execute("photo.relink", &json!({"id": id2.0, "path": other2.to_string_lossy()})).unwrap();
    s2.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s2.catalog.photo(id2).unwrap().source, s2.catalog.photo(c2).unwrap().source);
    s2.execute("edit.redo", &json!({})).unwrap();
    assert_ne!(s2.catalog.photo(id2).unwrap().source, s2.catalog.photo(c2).unwrap().source);
    copy_geometry_of(&mut s2, c2, own, id2, moved);
    s2.execute("library.select", &json!({"ids": [c2.0]})).unwrap();
    s2.execute("develop.paste", &json!({"groups": ["geometry"]})).unwrap();
    assert!(same(dev(&s2, c2).geometry.upright_transform, own), "after redo, separated again");

    while s2.undo.len() > undo_before_relink {
        s2.execute("edit.undo", &json!({})).unwrap();
    }
    assert_eq!(s2.catalog.photo(id2).unwrap().source, s2.catalog.photo(c2).unwrap().source);
    copy_geometry_of(&mut s2, c2, own, id2, moved);
    s2.execute("library.select", &json!({"ids": [c2.0]})).unwrap();
    s2.execute("develop.paste", &json!({"groups": ["geometry"]})).unwrap();
    assert!(same(dev(&s2, c2).geometry.upright_transform, moved), "after undo, back at same file");

    // Later readable relink (from unreadable) to a copy of the same picture restores content-hash matching
    s2.execute("photo.relink", &json!({"id": id2.0, "path": other2.to_string_lossy()})).unwrap();
    s2.execute("photo.relink", &json!({"id": id2.0, "path": same2.to_string_lossy()})).unwrap();
    copy_geometry_of(&mut s2, c2, own, id2, moved);
    s2.execute("library.select", &json!({"ids": [c2.0]})).unwrap();
    s2.execute("develop.paste", &json!({"groups": ["geometry"]})).unwrap();
    assert!(same(dev(&s2, c2).geometry.upright_transform, moved), "readable relink to same picture matches again");

    // Settings copied before an unreadable relink stay with the old file: pasting them onto the relinked
    // original does not carry the old correction, while pasting onto the copy still at the old file does.
    let src3 = temp_dir("upright-relinked-orig-unreadable-clipboard");
    let mut s3 = Session::new().with_fs();
    let id3 = import_jpeg(&mut s3, &src3, "arch", 1, Some(&lightroom(1)));
    let other3 = src3.join("other.jpg");
    std::fs::write(&other3, b"not a picture").unwrap();
    s3.execute("library.select", &json!({"ids": [id3.0]})).unwrap();
    let c3 = lightcraft_catalog::PhotoId(s3.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
    copy_geometry_of(&mut s3, c3, own, id3, moved);
    s3.execute("photo.relink", &json!({"id": id3.0, "path": other3.to_string_lossy()})).unwrap();
    s3.execute("library.select", &json!({"ids": [id3.0]})).unwrap();
    s3.execute("develop.merge", &set(own)).unwrap();
    s3.execute("develop.paste", &json!({"groups": ["geometry"]})).unwrap();
    assert!(same(dev(&s3, id3).geometry.upright_transform, own), "pre-relink clipboard must not match unreadable original");
    s3.execute("library.select", &json!({"ids": [c3.0]})).unwrap();
    s3.execute("develop.paste", &json!({"groups": ["geometry"]})).unwrap();
    assert!(same(dev(&s3, c3).geometry.upright_transform, moved), "pre-relink clipboard still matches copy at old file");

    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&src2);
    let _ = std::fs::remove_dir_all(&src3);
}

/// A crop paste carries the source's rotation: the target's own Upright correction turns with it.
#[test]
fn a_crop_paste_that_turns_the_photo_turns_its_upright() {
    let src = temp_dir("upright-crop-paste");
    let mut s = Session::new().with_fs();
    let id = import_jpeg(&mut s, &src, "tower", 1, Some(&lightroom(1)));
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let copy = lightcraft_catalog::PhotoId(s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
    s.execute("library.select", &json!({"ids": [copy.0]})).unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("develop.copy", &json!({"groups": ["crop"]})).unwrap();
    s.execute("library.select", &json!({"ids": [copy.0]})).unwrap();
    s.execute("develop.paste", &json!({})).unwrap();
    let d = dev(&s, copy);
    assert_eq!(d.orientation, Orientation::Normal);
    assert!(same(d.geometry.upright_transform, placed(1, Orientation::Normal, 60.0, 40.0)), "{:?}", d.geometry);
    let _ = std::fs::remove_dir_all(&src);
}

/// Auto Sync carries an edit of the correction into each selected photo's own frame.
#[test]
fn auto_sync_carries_upright_into_each_photos_frame() {
    let src = temp_dir("upright-auto-sync");
    let mut s = Session::new().with_fs();
    let id = import_jpeg(&mut s, &src, "nave", 1, Some(&lightroom(1)));
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let copy = lightcraft_catalog::PhotoId(s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
    s.execute("library.select", &json!({"ids": [copy.0]})).unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    s.selection = crate::Selection { ids: vec![id, copy], active: Some(id) };
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    let full = placed(2, Orientation::Normal, 60.0, 40.0);
    s.execute("develop.merge", &json!({"settings": {"geometry": {"upright": "full", "upright_transform": full}}})).unwrap();
    assert!(same(dev(&s, id).geometry.upright_transform, full));
    assert!(same(dev(&s, copy).geometry.upright_transform, placed(2, Orientation::Rotate90, 60.0, 40.0)), "{:?}", dev(&s, copy).geometry);
    let _ = std::fs::remove_dir_all(&src);
}

// ------------------------------------------------------------------ Synchronize Folder

fn bump(path: &Path, seconds: u64) {
    let f = std::fs::File::options().write(true).open(path).unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(seconds)).unwrap();
}

/// Synchronize Folder reads a sidecar in the photo's frame, as import does: an unchanged packet
/// (only its time moved) changes nothing; a real change keeps the crop and the saved Upright where
/// import put them; what can't be kept is reported (it used to undo import's conversion silently).
#[test]
fn synchronize_folder_reads_sidecars_in_the_photo_frame() {
    let src = temp_dir("upright-folder-sync");
    let mut s = Session::new().with_fs();
    let crop = r#"crs:HasCrop="True" crs:CropLeft="0.206655" crs:CropTop="0" crs:CropRight="1" crs:CropBottom="1" crs:CropAngle="0""#;
    let packet = |exposure: &str| lightroom(1).replace(r#"crs:Exposure2012="+0.30""#, &format!(r#"crs:Exposure2012="{exposure}" {crop}"#));
    let id = import_jpeg(&mut s, &src, "portrait", 8, Some(&packet("+0.30")));
    let before = dev(&s, id);
    let r = [before.crop.geometry.rect.x0, before.crop.geometry.rect.y0, before.crop.geometry.rect.x1, before.crop.geometry.rect.y1];
    assert_eq!(r.map(|v| (v * 1e6).round() / 1e6), [0.0, 0.0, 1.0, 0.793345]);
    assert!(same(before.geometry.upright_transform, placed(1, Orientation::Rotate270, 60.0, 40.0)));
    let dir = src.to_string_lossy().to_string();
    let sidecar = src.join("portrait.xmp");
    let sync = |s: &mut Session| s.execute("folder.synchronize", &json!({"path": dir, "readMetadata": true, "importNew": false})).unwrap();

    bump(&sidecar, 5);
    let r = sync(&mut s);
    assert_eq!(dev(&s, id), before, "an unchanged packet changed the photo: {r}");

    std::fs::write(&sidecar, packet("+0.80")).unwrap();
    bump(&sidecar, 10);
    let r = sync(&mut s);
    let after = dev(&s, id);
    assert_eq!(after.light.exposure, 0.8, "{r}");
    assert_eq!(after.crop.geometry, before.crop.geometry, "{r}");
    assert_eq!(after.geometry.upright_transform, before.geometry.upright_transform, "{r}");

    // Guided guides can't be read: the synchronize report says so
    std::fs::write(
        &sidecar,
        packet("+0.80").replace(r#"crs:PerspectiveUpright="1""#, r#"crs:PerspectiveUpright="5""#).replace(
            r#"crs:UprightFourSegmentsCount="0""#,
            r#"crs:UprightFourSegmentsCount="2" crs:UprightFourSegments_0="0.2, 0.1, 0.25, 0.9" crs:UprightFourSegments_1="0.8, 0.1, 0.75, 0.9""#,
        ),
    )
    .unwrap();
    bump(&sidecar, 15);
    let r = sync(&mut s);
    let warned = r["warnings"].as_array().into_iter().flatten().any(|w| w["code"] == "uprightGeometry" && w["mode"] == "guided");
    assert!(warned, "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

// ------------------------------------------------------------------ round three: presets, merge, stale frames

/// The catalog keeps its format: nothing about the file's frame is written into it (a recorded
/// frame would be dropped by an older build that reads format 7, and go stale when the file
/// changes).
#[test]
fn catalogs_keep_their_format() {
    let src = temp_dir("upright-catalog-format");
    let mut s = Session::new().with_fs();
    import_jpeg(&mut s, &src, "a", 8, Some(&lightroom(1)));
    assert!(!s.catalog.to_snapshot().contains("file_orientation"));
    let _ = std::fs::remove_dir_all(&src);
}

/// Sidecars are read in the frame the file has now: a file whose EXIF orientation changed (8 to 6)
/// gets its crop and saved Upright in the new frame on Read Metadata from File and Synchronize
/// Folder (a frame recorded at import used to stay, 19 px off, the crop on the wrong end). Both
/// reload the changed content too, so the render is that of a fresh import, and Undo restores it.
#[test]
fn sidecars_are_read_in_the_files_current_frame() {
    let crop = r#"crs:HasCrop="True" crs:CropLeft="0.206655" crs:CropTop="0" crs:CropRight="1" crs:CropBottom="1" crs:CropAngle="0""#;
    let packet = |exposure: &str| lightroom(1).replace(r#"crs:Exposure2012="+0.30""#, &format!(r#"crs:Exposure2012="{exposure}" {crop}"#));
    for via_sync in [false, true] {
        let src = temp_dir(&format!("upright-current-frame-{via_sync}"));
        let mut s = Session::new().with_fs();
        let id = import_jpeg(&mut s, &src, "turned", 8, Some(&packet("+0.30")));
        // the old pixels are cached when the file changes
        s.render_now(id, 256, 256).unwrap();
        let old_hash = s.catalog.photo(id).unwrap().content_hash.clone();
        let old_settings = dev(&s, id);
        write_jpeg_seeded(&src.join("turned.jpg"), 60, 40, 6, b"turned".iter().fold(17u8, |a, b| a.wrapping_mul(31).wrapping_add(*b)));
        let sidecar = src.join("turned.xmp");
        std::fs::write(&sidecar, packet("+0.60")).unwrap();
        if via_sync {
            bump(&sidecar, 5);
            let r = s.execute("folder.synchronize", &json!({"path": src.to_string_lossy(), "readMetadata": true, "importNew": false})).unwrap();
            assert_eq!(r["read"], 1, "{r}");
        } else {
            s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
        }
        let d = dev(&s, id);
        assert_eq!(d.light.exposure, 0.6);
        let r = [d.crop.geometry.rect.x0, d.crop.geometry.rect.y0, d.crop.geometry.rect.x1, d.crop.geometry.rect.y1];
        assert_eq!(r.map(|v| (v * 1e6).round() / 1e6), [0.0, 0.206655, 1.0, 1.0], "sync: {via_sync}");
        assert!(same(d.geometry.upright_transform, placed(1, Orientation::Rotate90, 60.0, 40.0)), "sync: {via_sync}: {:?}", d.geometry);
        assert_ne!(s.catalog.photo(id).unwrap().content_hash, old_hash, "sync: {via_sync}");
        let mut fresh = Session::new().with_fs();
        fresh.execute("library.import", &json!({"paths": [src.join("turned.jpg").to_string_lossy()]})).unwrap();
        let new = fresh.catalog.photos().next().unwrap().id;
        assert!(s.render_now(id, 256, 256).unwrap().image == fresh.render_now(new, 256, 256).unwrap().image, "sync: {via_sync}");
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap().content_hash, old_hash, "sync: {via_sync}");
        assert_eq!(dev(&s, id), old_settings, "sync: {via_sync}");
        let _ = std::fs::remove_dir_all(&src);
    }
}

/// A preset keeps the Upright mode and the Transform sliders, never a saved correction: made from a
/// photo turned right and applied after it is turned back, the photo keeps its own correction (the
/// preset used to restore the quarter-turned one); a photo with another mode solves its own.
#[test]
fn presets_carry_the_upright_mode_not_a_correction() {
    let src = temp_dir("upright-presets");
    let mut s = Session::new().with_fs();
    let id = import_jpeg(&mut s, &src, "a", 1, Some(&lightroom(1)));
    let other = import_jpeg(&mut s, &src, "b", 1, None);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let pid = s.execute("preset.create", &json!({"name": "Upright", "groups": ["geometry"]})).unwrap()["id"].as_str().unwrap().to_string();
    let preset = s.presets.iter().find(|p| p.id == pid).unwrap().clone();
    assert!(preset.settings.pointer("/geometry/upright_transform").is_none_or(Value::is_null), "{}", preset.settings);
    s.execute("photo.rotateLeft", &json!({})).unwrap();
    s.execute("preset.apply", &json!({"id": pid})).unwrap();
    assert!(same(dev(&s, id).geometry.upright_transform, placed(1, Orientation::Normal, 60.0, 40.0)), "{:?}", dev(&s, id).geometry);
    s.execute("library.select", &json!({"ids": [other.0]})).unwrap();
    s.execute("preset.apply", &json!({"id": pid})).unwrap();
    assert_eq!((dev(&s, other).geometry.upright, dev(&s, other).geometry.upright_transform), (Upright::Auto, None));
    let _ = std::fs::remove_dir_all(&src);
}

/// Settings JSON (develop.merge: MCP `set_develop`, the CLI) that only turns the photo turns the
/// correction it keeps, as Rotate does; one that changes the mode drops it to be solved again; an
/// explicit correction is taken as given. Undo restores each step.
#[test]
fn merging_settings_json_keeps_upright_in_the_photo_frame() {
    let src = temp_dir("upright-merge");
    let mut s = Session::new().with_fs();
    let id = import_jpeg(&mut s, &src, "a", 1, Some(&lightroom(1)));
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let original = placed(1, Orientation::Normal, 60.0, 40.0);
    s.execute("photo.rotateRight", &json!({})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"orientation": "Normal"}})).unwrap();
    assert!(same(dev(&s, id).geometry.upright_transform, original), "{:?}", dev(&s, id).geometry);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(same(dev(&s, id).geometry.upright_transform, placed(1, Orientation::Rotate90, 60.0, 40.0)));
    s.execute("edit.redo", &json!({})).unwrap();
    let given = placed(2, Orientation::Rotate90, 60.0, 40.0);
    s.execute("develop.merge", &json!({"settings": {"orientation": "Rotate90", "geometry": {"upright_transform": given}}})).unwrap();
    assert!(same(dev(&s, id).geometry.upright_transform, given));
    s.execute("develop.merge", &json!({"settings": {"geometry": {"upright": "vertical"}}})).unwrap();
    assert_eq!((dev(&s, id).geometry.upright, dev(&s, id).geometry.upright_transform), (Upright::Vertical, None));
    let _ = std::fs::remove_dir_all(&src);
}

/// Masks a reread brings go onto the photo with the lens the reload reads from the changed file,
/// as on a photo that had that lens before (they used to be placed with the old, lensless frame).
#[test]
fn reread_masks_go_onto_the_frame_the_reload_leaves() {
    let gradient = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="0.2">
       <crs:GradientBasedCorrections><rdf:Seq><rdf:li><rdf:Description crs:What="Correction" crs:CorrectionAmount="1" crs:CorrectionActive="true" crs:LocalExposure2012="0.25">
        <crs:CorrectionMasks><rdf:Seq><rdf:li crs:What="Mask/Gradient" crs:ZeroX="0.2" crs:ZeroY="0.1" crs:FullX="0.3" crs:FullY="0.4"/></rdf:Seq></crs:CorrectionMasks>
       </rdf:Description></rdf:li></rdf:Seq></crs:GradientBasedCorrections>
      </rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let lens = lightcraft_develop::EmbeddedLens {
        warp: Some(lightcraft_develop::EmbeddedWarp { planes: [[1.0, -0.08, 0.0, 0.0, 0.0, 0.0]; 3], radius: 0.6, ..Default::default() }),
        ..Default::default()
    };
    let masks = [false, true].map(|had_lens| {
        let dir = temp_dir(&format!("review-reread-mask-lens-{had_lens}"));
        let file = dir.join("warped.jpg");
        let mut s = Session::new().with_fs();
        // the file as changed, for the photo that has the lens already; else the one before
        let id = import_jpeg(&mut s, &dir, "warped", 1, None);
        write_jpeg_seeded(&file, 60, 40, 1, 200);
        if had_lens {
            s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
            s.catalog.apply(lightcraft_catalog::Op::SetEmbeddedLens { id, lens: Some(Box::new(lens)) }).unwrap();
            s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
            s.execute("develop.merge", &json!({"settings": {"optics": {"lens_profile": true}}})).unwrap();
        } else {
            let probe = s.media.file_probe.clone().unwrap();
            s.media.file_probe = Some(std::sync::Arc::new(move |path: &str| {
                let mut info = probe(path)?;
                info.embedded_lens = Some(lens);
                Ok(info)
            }));
        }
        std::fs::write(dir.join("warped.xmp"), gradient).unwrap();
        let r = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
        assert!(r["failed"].as_array().unwrap().is_empty(), "{r}");
        let p = s.catalog.photo(id).unwrap();
        assert!(p.embedded_lens.is_some() && p.develop.optics.lens_profile, "lens corrections are on: {had_lens}");
        let masks = p.develop.masks.clone();
        let _ = std::fs::remove_dir_all(&dir);
        masks
    });
    let [reread, before] = masks;
    assert_eq!(reread, before);
    let start = match reread.first().and_then(|m| m.components.first()).map(|c| &c.shape) {
        Some(lightcraft_develop::MaskShape::Linear { start, .. }) => *start,
        other => panic!("{other:?}"),
    };
    assert!((start.x - 0.3).hypot(start.y - 0.4) > 1e-4, "the lens warps the gradient: {start:?}");
}

/// A sidecar whose only change is a crop the photo's file can't be read to place is still reported
/// by Synchronize Folder (holding the crop used to hide the change, and with it the warning).
#[test]
fn review_a_crop_only_change_that_cant_be_placed_is_reported() {
    let src = temp_dir("upright-held-crop");
    let mut s = Session::new().with_fs();
    let crop = |left: &str| crop_packet(&format!(r#"crs:CropLeft="{left}" crs:CropTop="0" crs:CropRight="1" crs:CropBottom="1" crs:CropAngle="0""#));
    let id = import_jpeg(&mut s, &src, "gone", 8, Some(&crop("0.206655")));
    let before = dev(&s, id);
    std::fs::write(src.join("gone.jpg"), b"not a photo any more").unwrap();
    let sidecar = src.join("gone.xmp");
    std::fs::write(&sidecar, crop("0.3")).unwrap();
    bump(&sidecar, 5);
    let r = s.execute("folder.synchronize", &json!({"path": src.to_string_lossy(), "readMetadata": true, "importNew": false})).unwrap();
    assert_eq!(dev(&s, id).crop, before.crop, "{r}");
    let held = r["warnings"].as_array().into_iter().flatten().any(|w| w["code"] == "unmappedXmp" && w["fields"].to_string().contains("Crop"));
    assert!(held, "{r}");
    let again = s.execute("folder.scanChanges", &json!({"path": src.to_string_lossy()})).unwrap();
    assert!(again["metadata"].as_array().unwrap().is_empty(), "{again}");
    std::fs::write(&sidecar, crop("0.4")).unwrap();
    bump(&sidecar, 6);
    let changed = s.execute("folder.scanChanges", &json!({"path": src.to_string_lossy()})).unwrap();
    assert_eq!(changed["metadata"].as_array().unwrap().len(), 1, "{changed}");
    let _ = std::fs::remove_dir_all(&src);
}

// ------------------------------------------------------------------ sweeps over every frame

/// The correction `m` (a matrix on the stored 60 × 40 image) in the frame of a photo whose file is
/// turned by `file` and then by the user's `user`, built from coordinate maps alone.
fn oracle(file: Orientation, user: Orientation, m: [f64; 9]) -> Homography {
    let (sw, sh) = if file.swaps_axes() { (40.0, 60.0) } else { (60.0, 40.0) };
    let (ow, oh) = if user.swaps_axes() { (sh, sw) } else { (sw, sh) };
    let l = f64::max(ow, oh) / 2.0;
    let at = |x: f64, y: f64| {
        let (u, v) = file.map(x * 60.0, y * 40.0, 60.0, 40.0);
        let (u, v) = user.map(u, v, sw, sh);
        Point::new((u - ow / 2.0) / l, (v - oh / 2.0) / l)
    };
    let (o, x, y) = (at(0.0, 0.0), at(1.0, 0.0), at(0.0, 1.0));
    let c = Homography([x.x - o.x, y.x - o.x, o.x, x.y - o.y, y.y - o.y, o.y, 0.0, 0.0, 1.0]);
    let h = c.mul(&Homography(m)).mul(&c.inverse().unwrap());
    Homography(h.0.map(|v| v / h.0[8]))
}

const TURNS: [Orientation; 4] = [Orientation::Normal, Orientation::Rotate90, Orientation::Rotate180, Orientation::Rotate270];

/// A photo of a 60 × 40 file (`path`) with EXIF `file`, shown turned `user`, with saved Auto
/// correction `m` in its frame.
fn sweep_photo(id: u64, path: &str, file: Orientation, user: Orientation, m: [f64; 9]) -> lightcraft_catalog::Photo {
    let (w, h) = if file.swaps_axes() { (40, 60) } else { (60, 40) };
    let mut p = lightcraft_catalog::Photo::new(
        lightcraft_catalog::PhotoId(id),
        lightcraft_catalog::Source::File { path: path.into() },
        "a.jpg",
        "JPEG",
        w,
        h,
        "2026-01-01T00:00:00",
    );
    let mut d = DevelopSettings { orientation: user, ..Default::default() };
    d.geometry.upright = Upright::Auto;
    d.geometry.upright_transform = Some(oracle(file, user, m));
    p.develop = std::sync::Arc::new(d);
    p
}

fn sweep_transfer(s: &mut Session, command: &str, groups: &[&str]) {
    let (a, b) = (lightcraft_catalog::PhotoId(1), lightcraft_catalog::PhotoId(2));
    s.selection = crate::Selection::single(a);
    s.execute("develop.copy", &json!({"groups": groups})).unwrap();
    if command == "develop.sync" {
        s.selection = crate::Selection { ids: vec![a, b], active: Some(a) };
    } else {
        s.previous_active = Some(a);
        s.selection = crate::Selection::single(b);
    }
    s.execute(command, &json!({"groups": groups})).unwrap();
}

/// Paste, Sync and Paste from Previous, every source and target EXIF orientation and user turn and
/// the Geometry, Crop and both groups: between different files (9,216 cases, each with its own
/// scene) each target keeps its own correction, in the frame it ends up in; within one file
/// (original to copy, copy to original, copy to copy: 3,456 cases) the correction moves into the
/// target's frame. Undo restores every paste exactly.
#[test]
fn transfers_in_every_frame_and_group() {
    let (mine, theirs) = (matrix(SLOTS[1]), matrix(SLOTS[2]));
    let mut cases = 0;
    for command in ["develop.paste", "develop.sync", "develop.pastePrevious"] {
        for groups in [&["geometry"][..], &["crop"][..], &["geometry", "crop"][..]] {
            for fa in ORIENTATIONS {
                for fb in ORIENTATIONS {
                    for ua in TURNS {
                        for ub in TURNS {
                            let a = sweep_photo(1, "/sweep/a.jpg", fa, ua, mine);
                            let b = sweep_photo(2, "/sweep/b.jpg", fb, ub, theirs);
                            let mut s = Session::new();
                            s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(a) }).unwrap();
                            s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(b) }).unwrap();
                            let before = dev(&s, lightcraft_catalog::PhotoId(2));
                            sweep_transfer(&mut s, command, groups);
                            let got = dev(&s, lightcraft_catalog::PhotoId(2));
                            let user = if groups.contains(&"crop") { ua } else { ub };
                            assert_eq!(got.orientation, user);
                            assert!(
                                same(got.geometry.upright_transform, oracle(fb, user, theirs)),
                                "{command} {groups:?} {fa:?}/{ua:?} -> {fb:?}/{ub:?}"
                            );
                            if command == "develop.paste" {
                                s.execute("edit.undo", &json!({})).unwrap();
                                assert_eq!(dev(&s, lightcraft_catalog::PhotoId(2)), before);
                            }
                            cases += 1;
                        }
                    }
                }
                // the same file: original to copy, copy to original, copy to copy
                for (copy_a, copy_b) in [(None, Some(1)), (Some(2), None), (Some(9), Some(9))] {
                    for ua in TURNS {
                        for ub in TURNS {
                            let mut a = sweep_photo(1, "/sweep/a.jpg", fa, ua, mine);
                            let mut b = sweep_photo(2, "/sweep/a.jpg", fa, ub, mine);
                            a.copy_of = copy_a.map(lightcraft_catalog::PhotoId);
                            b.copy_of = copy_b.map(lightcraft_catalog::PhotoId);
                            let mut s = Session::new();
                            s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(a) }).unwrap();
                            s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(b) }).unwrap();
                            sweep_transfer(&mut s, command, groups);
                            let got = dev(&s, lightcraft_catalog::PhotoId(2));
                            let user = if groups.contains(&"crop") { ua } else { ub };
                            assert!(
                                same(got.geometry.upright_transform, oracle(fa, user, mine)),
                                "same file {copy_a:?}/{copy_b:?} {command} {groups:?} {fa:?} {ua:?} -> {ub:?}"
                            );
                            cases += 1;
                        }
                    }
                }
            }
        }
    }
    assert_eq!(cases, 9216 + 3 * 1152);
}

/// Auto Sync of an edited correction (develop.merge on the active photo) for every source and
/// target EXIF orientation and user turn (1,024 cases): a virtual copy of the same file gets it in
/// its own frame, another file keeps its own.
#[test]
fn auto_sync_in_every_frame() {
    let (mine, theirs, edited) = (matrix(SLOTS[1]), matrix(SLOTS[2]), matrix(SLOTS[4]));
    let mut cases = 0;
    for fa in ORIENTATIONS {
        for fb in ORIENTATIONS {
            for ua in TURNS {
                for ub in TURNS {
                    let same_file = fa == fb && cases % 2 == 0;
                    let a = sweep_photo(1, "/sweep/a.jpg", fa, ua, mine);
                    let mut b = if same_file { sweep_photo(2, "/sweep/a.jpg", fb, ub, mine) } else { sweep_photo(2, "/sweep/b.jpg", fb, ub, theirs) };
                    if same_file {
                        b.copy_of = Some(lightcraft_catalog::PhotoId(1));
                    }
                    let mut s = Session::new();
                    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(a) }).unwrap();
                    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(b) }).unwrap();
                    s.selection = crate::Selection {
                        ids: vec![lightcraft_catalog::PhotoId(1), lightcraft_catalog::PhotoId(2)],
                        active: Some(lightcraft_catalog::PhotoId(1)),
                    };
                    s.auto_sync = true;
                    s.execute("develop.merge", &json!({"settings": {"geometry": {"upright_transform": oracle(fa, ua, edited)}}})).unwrap();
                    let got = dev(&s, lightcraft_catalog::PhotoId(2)).geometry.upright_transform;
                    let want = if same_file { oracle(fb, ub, edited) } else { oracle(fb, ub, theirs) };
                    assert!(same(got, want), "same file {same_file}: {fa:?}/{ua:?} -> {fb:?}/{ub:?}");
                    cases += 1;
                }
            }
        }
    }
    assert_eq!(cases, 1024);
}

// ------------------------------------------------------------------ round four

/// Settings JSON that states only a correction is an edit of it, even one that mirrors the current
/// correction (it used to count as the current one, in a flipped frame, and be ignored).
#[test]
fn settings_json_with_only_a_mirrored_correction_is_taken_as_given() {
    let src = temp_dir("upright-mirrored-edit");
    let mut s = Session::new().with_fs();
    let id = import_jpeg(&mut s, &src, "a", 1, Some(&lightroom(1)));
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    for shear in [0.2, -0.2] {
        let given = Homography([1.0, shear, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
        s.execute("develop.merge", &json!({"settings": {"geometry": {"upright_transform": given}}})).unwrap();
        assert_eq!(dev(&s, id).geometry.upright_transform, Some(given));
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// Settings JSON sent back whole (`develop.get`, the rotation changed, `develop.merge`) states the
/// photo's unchanged correction: it is turned with the photo all the same (it used to stay in the
/// old frame, 15.5 px off), on the photo and, through Auto Sync, on its virtual copy.
#[test]
fn whole_settings_json_round_trip_turns_the_correction() {
    let src = temp_dir("upright-round-trip");
    let mut s = Session::new().with_fs();
    let id = import_jpeg(&mut s, &src, "a", 6, Some(&lightroom(1)));
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let copy = lightcraft_catalog::PhotoId(s.execute("photo.virtualCopy", &json!({})).unwrap()["ids"][0].as_u64().unwrap());
    let original = placed(1, Orientation::Rotate90, 60.0, 40.0);
    s.selection = crate::Selection { ids: vec![id, copy], active: Some(id) };
    s.execute("photo.rotateRight", &json!({})).unwrap();
    s.selection = crate::Selection { ids: vec![id, copy], active: Some(id) };
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    let mut whole = s.execute("develop.get", &json!({"id": id.0})).unwrap();
    whole["orientation"] = json!("Normal");
    s.execute("develop.merge", &json!({"settings": whole})).unwrap();
    for x in [id, copy] {
        let d = dev(&s, x);
        assert_eq!(d.orientation, Orientation::Normal);
        assert!(same(d.geometry.upright_transform, original), "{x:?}: {:?}", d.geometry);
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// The matrix in settings JSON `v` with each number rounded to `digits` decimals, as a program that
/// writes numbers its own way would send it.
fn rounded(mut v: Value, digits: i32) -> Value {
    let k = 10f64.powi(digits);
    for x in v.pointer_mut("/geometry/upright_transform").and_then(Value::as_array_mut).into_iter().flatten() {
        *x = json!((x.as_f64().unwrap() * k).round() / k);
    }
    v
}

/// An agent reads the settings once and sends its copy back whole after each change: the rotation
/// set back to Normal, the same copy again, then with Exposure changed. After the first send the
/// copy's correction is no longer the photo's current one; it is still the photo's own, in the
/// frame it was read in, so every send leaves the correction in the photo's frame (the second and
/// third used to put it back in the old frame: 15.5 px mean, 28.2 px max at 3200 x 4800).
#[test]
fn a_local_copy_of_the_settings_sent_whole_again_keeps_the_correction_in_frame() {
    let src = temp_dir("upright-local-copy");
    let mut s = Session::new().with_fs();
    let id = import_jpeg(&mut s, &src, "a", 6, Some(&lightroom(1)));
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let original = placed(1, Orientation::Rotate90, 60.0, 40.0);
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let mut local = s.execute("develop.get", &json!({"id": id.0})).unwrap();
    local["orientation"] = json!("Normal");
    for send in ["first", "the same again", "with Exposure"] {
        if send == "with Exposure" {
            local["light"]["exposure"] = json!(0.5);
        }
        s.execute("develop.merge", &json!({"settings": local})).unwrap();
        let d = dev(&s, id);
        assert_eq!(d.orientation, Orientation::Normal, "{send}");
        assert!(same(d.geometry.upright_transform, original), "{send}: {:?}", d.geometry.upright_transform);
    }
    assert_eq!(dev(&s, id).light.exposure, 0.5);
    let _ = std::fs::remove_dir_all(&src);
}

/// Settings JSON whose matrix another program wrote with fewer decimals (12, 9, 6) still names the
/// photo's own correction, so a change of rotation turns it (it used to be stored as given, in the
/// old frame). A correction that differs by more than rounding (1e-4 in one element), or another
/// analysis's, is taken as given.
#[test]
fn settings_json_with_re_rounded_numbers_names_the_photos_own_correction() {
    let src = temp_dir("upright-re-rounded");
    let mut s = Session::new().with_fs();
    let id = import_jpeg(&mut s, &src, "a", 6, Some(&lightroom(1)));
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let original = placed(1, Orientation::Rotate90, 60.0, 40.0);
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let mut read = s.execute("develop.get", &json!({"id": id.0})).unwrap();
    read["orientation"] = json!("Normal");
    for digits in [12, 9, 6] {
        s.execute("develop.merge", &json!({"settings": rounded(read.clone(), digits)})).unwrap();
        let d = dev(&s, id);
        assert!(same(d.geometry.upright_transform, original), "{digits}: {:?}", d.geometry);
        s.execute("edit.undo", &json!({})).unwrap();
    }
    let mut nudged = placed(1, Orientation::Rotate90, 60.0, 40.0);
    nudged.0[1] += 1e-4;
    let other = placed(2, Orientation::Rotate90, 60.0, 40.0);
    for given in [nudged, other] {
        let mut sent = read.clone();
        sent["geometry"]["upright_transform"] = serde_json::to_value(given).unwrap();
        s.execute("develop.merge", &json!({"settings": sent})).unwrap();
        assert_eq!(dev(&s, id).geometry.upright_transform, Some(given));
        s.execute("edit.undo", &json!({})).unwrap();
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// Every file orientation, every orientation the settings were read at and two later ones: the
/// copy read once is sent whole with the first, the same copy again, then with the second and an
/// Exposure change, exact and with its numbers rounded to 6 decimals (24,576 sends). After each,
/// the correction is the photo's own in the stated orientation's frame, from coordinate maps alone.
#[test]
fn settings_json_sent_whole_in_every_frame() {
    let m = matrix(SLOTS[1]);
    let mut sends = 0;
    for file in ORIENTATIONS {
        for read_at in ORIENTATIONS {
            for digits in [None, Some(6)] {
                for first in ORIENTATIONS {
                    for then in ORIENTATIONS {
                        let mut s = Session::new();
                        s.catalog
                            .apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(sweep_photo(1, "/sweep/a.jpg", file, read_at, m)) })
                            .unwrap();
                        let id = lightcraft_catalog::PhotoId(1);
                        s.selection = crate::Selection::single(id);
                        let read = s.execute("develop.get", &json!({"id": 1})).unwrap();
                        let mut local = digits.map_or(read.clone(), |n| rounded(read, n));
                        for (i, o) in [first, first, then].into_iter().enumerate() {
                            local["orientation"] = serde_json::to_value(o).unwrap();
                            if i == 2 {
                                local["light"]["exposure"] = json!(0.5);
                            }
                            s.execute("develop.merge", &json!({"settings": local})).unwrap();
                            let d = dev(&s, id);
                            assert_eq!(d.orientation, o);
                            assert!(
                                same(d.geometry.upright_transform, oracle(file, o, m)),
                                "file {file:?}, read at {read_at:?}, {digits:?} decimals, send {i} to {o:?}: {:?}",
                                d.geometry.upright_transform
                            );
                            sends += 1;
                        }
                    }
                }
            }
        }
    }
    assert_eq!(sends, 24_576);
}

/// Copy, open another library, Paste: photo ids start again in each library, so a photo there with
/// the copied photo's id is another file and keeps its own correction (it used to get the copied
/// one).
#[test]
fn paste_after_opening_another_library_keeps_each_photos_own() {
    let (lib_a, lib_b, src) = (temp_dir("upright-lib-a"), temp_dir("upright-lib-b"), temp_dir("upright-lib-src"));
    let mut s = Session::new().with_fs();
    s.open_library(&lib_a, false).unwrap();
    let a = import_jpeg(&mut s, &src, "a", 1, Some(&lightroom(1)));
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    s.execute("develop.copy", &json!({"groups": ["geometry"]})).unwrap();
    s.open_library(&lib_b, false).unwrap();
    let b = import_jpeg(&mut s, &src, "b", 1, Some(&lightroom(1).replace(SLOTS[1], SLOTS[2])));
    assert_eq!(a, b, "the regression needs the same id in both libraries");
    s.execute("library.select", &json!({"ids": [b.0]})).unwrap();
    s.execute("develop.paste", &json!({})).unwrap();
    let own = upright_in_frame(&SavedUpright { mode: Upright::Auto, matrix: matrix(SLOTS[2]) }, Orientation::Normal, 60.0, 40.0).unwrap();
    assert!(same(dev(&s, b).geometry.upright_transform, own), "{:?}", dev(&s, b).geometry);
    for d in [lib_a, lib_b, src] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// "No crop" needs no frame: on a photo whose file can't be read, a sidecar saying HasCrop="False"
/// removes the crop without a warning (it used to be held, warned about, and listed again on every
/// Synchronize Folder).
#[test]
fn a_sidecar_without_a_crop_needs_no_frame() {
    let src = temp_dir("upright-no-crop");
    let mut s = Session::new().with_fs();
    let crop = crop_packet(r#"crs:CropLeft="0.206655" crs:CropTop="0" crs:CropRight="1" crs:CropBottom="1" crs:CropAngle="0""#);
    let id = import_jpeg(&mut s, &src, "gone", 8, Some(&crop));
    assert!(!dev(&s, id).crop.geometry.is_identity());
    std::fs::write(src.join("gone.jpg"), b"not a photo any more").unwrap();
    let sidecar = src.join("gone.xmp");
    std::fs::write(&sidecar, crop.replace(r#"crs:HasCrop="True""#, r#"crs:HasCrop="False""#)).unwrap();
    let dir = src.to_string_lossy().to_string();
    let sync = |s: &mut Session| s.execute("folder.synchronize", &json!({"path": dir, "readMetadata": true, "importNew": false})).unwrap();
    bump(&sidecar, 5);
    let r = sync(&mut s);
    assert!(dev(&s, id).crop.geometry.is_identity(), "{r}");
    assert!(r.get("warnings").is_none(), "{r}");
    bump(&sidecar, 10);
    let r = sync(&mut s);
    assert_eq!(r["read"], 0, "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// Synchronize Folder learns a file's orientation through the session's file probe (the one import
/// uses, inside its memory budget), not by reading the file on its own.
#[test]
fn synchronize_folder_probes_files_through_the_session() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let src = temp_dir("upright-sync-probe");
    let mut s = Session::new().with_fs();
    let (_, fs_probe) = crate::files::fs_hooks();
    let probes = std::sync::Arc::new(AtomicUsize::new(0));
    let counted = probes.clone();
    s.media.frame_probe = Some(std::sync::Arc::new(move |p: &str| {
        counted.fetch_add(1, Ordering::Relaxed);
        fs_probe(p)
    }));
    let crop = r#"crs:HasCrop="True" crs:CropLeft="0.206655" crs:CropTop="0" crs:CropRight="1" crs:CropBottom="1" crs:CropAngle="0""#;
    let packet = |exposure: &str| lightroom(1).replace(r#"crs:Exposure2012="+0.30""#, &format!(r#"crs:Exposure2012="{exposure}" {crop}"#));
    let id = import_jpeg(&mut s, &src, "portrait", 8, Some(&packet("+0.30")));
    let before = dev(&s, id);
    probes.store(0, Ordering::Relaxed);
    let sidecar = src.join("portrait.xmp");
    std::fs::write(&sidecar, packet("+0.70")).unwrap();
    bump(&sidecar, 5);
    let r = s.execute("folder.synchronize", &json!({"path": src.to_string_lossy(), "readMetadata": true, "importNew": false})).unwrap();
    assert_eq!(dev(&s, id).light.exposure, 0.7, "{r}");
    assert_eq!((dev(&s, id).crop, dev(&s, id).geometry), (before.crop, before.geometry));
    assert!(probes.load(Ordering::Relaxed) > 0, "the file's orientation was read around the session's probe");
    let _ = std::fs::remove_dir_all(&src);
}

/// Read Metadata from Files for a folder runs inside the frame pump: for a photo whose sidecar has a crop it reads the
/// file's frame without hashing the file, and only a file whose size changed gets the full probe (and its reload).
#[test]
fn folder_read_hashes_a_file_only_when_its_size_changed() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let src = temp_dir("upright-folder-read-probe");
    let mut s = Session::new().with_fs();
    let (_, fs_probe) = crate::files::fs_hooks();
    let (frames, fulls) = (std::sync::Arc::new(AtomicUsize::new(0)), std::sync::Arc::new(AtomicUsize::new(0)));
    let (counted_frames, counted_fulls) = (frames.clone(), fulls.clone());
    let frame_probe = s.media.frame_probe.clone().unwrap();
    s.media.frame_probe = Some(std::sync::Arc::new(move |p: &str| {
        counted_frames.fetch_add(1, Ordering::Relaxed);
        frame_probe(p)
    }));
    s.media.file_probe = Some(std::sync::Arc::new(move |p: &str| {
        counted_fulls.fetch_add(1, Ordering::Relaxed);
        fs_probe(p)
    }));
    let crop = r#"crs:HasCrop="True" crs:CropLeft="0.206655" crs:CropTop="0" crs:CropRight="1" crs:CropBottom="1" crs:CropAngle="0""#;
    let packet = lightroom(1).replace(r#"crs:Exposure2012="+0.30""#, &format!(r#"crs:Exposure2012="+0.70" {crop}"#));
    let id = import_jpeg(&mut s, &src, "portrait", 8, Some(&packet));
    let folder = src.to_string_lossy().to_string();
    let read = |s: &mut Session| {
        frames.store(0, Ordering::Relaxed);
        fulls.store(0, Ordering::Relaxed);
        s.execute("folder.readMetadata", &json!({"path": folder})).unwrap()
    };
    let before = dev(&s, id);
    let r = read(&mut s);
    assert_eq!(r["read"].as_array().map(Vec::len), Some(1), "{r}");
    assert!(frames.load(Ordering::Relaxed) > 0, "the frame was read");
    assert_eq!(fulls.load(Ordering::Relaxed), 0, "the unchanged file was not hashed");
    assert_eq!(dev(&s, id).crop, before.crop, "{r}");
    // another size: the file is probed in full, so that it can be reloaded
    let swapped = std::sync::Arc::new(AtomicUsize::new(0));
    let counted = swapped.clone();
    let probe = s.media.frame_probe.clone().unwrap();
    s.media.frame_probe = Some(std::sync::Arc::new(move |p: &str| {
        let mut info = probe(p)?;
        counted.fetch_add(1, Ordering::Relaxed);
        info.width += 1;
        Ok(info)
    }));
    read(&mut s);
    assert!(swapped.load(Ordering::Relaxed) > 0);
    assert!(fulls.load(Ordering::Relaxed) > 0, "a file of another size was probed in full");
    let _ = std::fs::remove_dir_all(&src);
}

/// A photo whose read panics on the worker fails with the reason, and the photos after it are read.
#[test]
fn a_paced_folder_read_goes_on_after_a_photo_whose_read_panics() {
    let src = temp_dir("upright-folder-read-panic");
    let mut s = Session::new().with_fs();
    let packet = crop_packet(r#"crs:CropLeft="0.206655" crs:CropTop="0" crs:CropRight="1" crs:CropBottom="1" crs:CropAngle="0""#);
    // (a good photo on either side, so that one comes after the bad one in any order)
    let [first, bad, last] = ["a", "b", "c"].map(|name| import_jpeg(&mut s, &src, name, 6, Some(&packet)));
    let (_, fs_probe) = crate::files::fs_hooks();
    let probe: crate::media::FileProbe = std::sync::Arc::new(move |p: &str| {
        assert!(!p.ends_with("b.jpg"), "a file that can't be read");
        fs_probe(p)
    });
    (s.media.frame_probe, s.media.file_probe) = (Some(probe.clone()), Some(probe));
    s.execute("folder.readMetadata", &json!({"path": src.to_string_lossy(), "background": true})).unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let r = loop {
        let r = s.execute("folder.metadataPump", &json!({})).unwrap();
        if r["running"] == false {
            break r["result"].clone();
        }
        assert!(std::time::Instant::now() < until, "the read never ended: {r}");
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    let mut read: Vec<_> = r["read"].as_array().unwrap().iter().filter_map(|p| p["id"].as_u64()).collect();
    read.sort_unstable();
    assert_eq!((read, &r["failed"][0]["id"]), (vec![first.0, last.0], &json!(bad.0)), "{r}");
    assert!(r["failed"][0]["error"].as_str().is_some_and(|e| e.contains("a file that can't be read")), "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// Read Metadata from Files for a folder is pumped once a frame: the original that a sidecar's crop needs is read and
/// hashed on a worker, which holds up no pump beyond its budget. An orientation changed outside LightCraft (the same
/// shown size) reloads the file, so that the crop lands on the pixels it was placed in; a file written again while the
/// worker reads it is left for another read.
#[test]
fn a_paced_folder_read_probes_originals_on_a_worker() {
    use std::sync::{Arc, Mutex, mpsc};
    let wait = std::time::Duration::from_secs(60);
    let src = temp_dir("upright-folder-read-worker");
    let mut s = Session::new().with_fs();
    let packet = crop_packet(r#"crs:CropLeft="0.206655" crs:CropTop="0" crs:CropRight="1" crs:CropBottom="1" crs:CropAngle="0""#);
    let id = import_jpeg(&mut s, &src, "portrait", 6, Some(&packet));
    let (photo, imported) = (src.join("portrait.jpg"), s.catalog.photo(id).unwrap().clone());
    // the probe says when it starts, then waits to be let go
    let (_, fs_probe) = crate::files::fs_hooks();
    let (started, probing) = mpsc::channel();
    let (release, gate) = mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    s.media.file_probe = Some(Arc::new(move |p: &str| {
        let _ = started.send(());
        let _ = gate.lock().unwrap().recv_timeout(wait);
        fs_probe(p)
    }));
    let folder = src.to_string_lossy().to_string();
    let pump = |s: &mut Session| s.execute("folder.metadataPump", &json!({})).unwrap();
    let read = |s: &mut Session, meanwhile: &dyn Fn()| {
        s.execute("folder.readMetadata", &json!({"path": folder, "background": true})).unwrap();
        for _ in 0..2 {
            let r = pump(s);
            assert_eq!((&r["running"], &r["done"]), (&json!(true), &json!(0)), "the pump waited for the worker: {r}");
        }
        probing.recv_timeout(wait).unwrap();
        meanwhile();
        release.send(()).unwrap();
        loop {
            let r = pump(s);
            if r["running"] == false {
                break r["result"].clone();
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    };
    // turned the other way round: as wide and as high as before
    write_jpeg(&photo, 60, 40, 8);
    let r = read(&mut s, &|| bump(&photo, 5));
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(s.catalog.photo(id).unwrap().develop, imported.develop, "{r}");
    let r = read(&mut s, &|| {});
    assert_eq!(r["read"].as_array().map(Vec::len), Some(1), "{r}");
    let now = s.catalog.photo(id).unwrap();
    assert_ne!(now.content_hash, imported.content_hash, "the turned file was not reloaded");
    let mut fresh = Session::new().with_fs();
    fresh.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap();
    assert_eq!(now.develop.crop, fresh.catalog.photos().next().unwrap().develop.crop, "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// An edit made while the worker reads a photo's files stays: the pump that merges the worker's result doesn't put the
/// sidecar's rating over it, and the photo is left unread.
#[test]
fn a_photo_edited_while_a_paced_folder_read_works_keeps_its_edit() {
    use std::sync::{Arc, Mutex, mpsc};
    let wait = std::time::Duration::from_secs(60);
    let src = temp_dir("upright-folder-read-edit");
    let mut s = Session::new().with_fs();
    let packet = crop_packet(
        r#"xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="3" crs:CropLeft="0.206655" crs:CropTop="0" crs:CropRight="1" crs:CropBottom="1" crs:CropAngle="0""#,
    );
    let id = import_jpeg(&mut s, &src, "portrait", 6, Some(&packet));
    assert_eq!(s.catalog.photo(id).unwrap().rating, 3, "the sidecar's rating was imported");
    s.execute("library.xmpPreferences", &json!({"autoWrite": false})).unwrap();
    s.execute("photo.rate", &json!({"ids": [id.0], "rating": 1})).unwrap();
    // (a session that hasn't seen the content probes the file in full, which is held on the worker)
    s.decoded_orientations.lock().unwrap().clear();
    let (_, fs_probe) = crate::files::fs_hooks();
    let (started, probing) = mpsc::channel();
    let (release, gate) = mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    s.media.file_probe = Some(Arc::new(move |p: &str| {
        let _ = started.send(());
        let _ = gate.lock().unwrap().recv_timeout(wait);
        fs_probe(p)
    }));
    s.execute("folder.readMetadata", &json!({"path": src.to_string_lossy(), "background": true})).unwrap();
    let r = s.execute("folder.metadataPump", &json!({})).unwrap();
    assert_eq!((&r["running"], &r["done"]), (&json!(true), &json!(0)), "the pump waited for the worker: {r}");
    probing.recv_timeout(wait).unwrap();
    s.execute("photo.rate", &json!({"ids": [id.0], "rating": 5})).unwrap();
    release.send(()).unwrap();
    let r = loop {
        let r = s.execute("folder.metadataPump", &json!({})).unwrap();
        if r["running"] == false {
            break r["result"].clone();
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    assert_eq!((r["read"].as_array().map(Vec::len), r["failed"].as_array().map(Vec::len)), (Some(0), Some(1)), "{r}");
    assert!(r["failed"][0]["error"].as_str().is_some_and(|e| e.contains("changed")), "{r}");
    assert_eq!(s.catalog.photo(id).unwrap().rating, 5, "the edit was kept: {r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// #7445: a folder's read reloads a changed file for its virtual copies too. One edited after its file was read, while the
/// rest of the folder still was, keeps the edit.
#[test]
fn a_virtual_copy_edited_while_its_folder_is_read_keeps_its_edit() {
    let src = temp_dir("upright-folder-read-copy");
    let mut s = Session::new().with_fs();
    let packet = crop_packet(r#"crs:CropLeft="0.206655" crs:CropTop="0" crs:CropRight="1" crs:CropBottom="1" crs:CropAngle="0""#);
    let ids = ["a", "b"].map(|name| import_jpeg(&mut s, &src, name, 6, Some(&packet)));
    for id in ids {
        let meta = lightcraft_catalog::Meta { camera: "Before".into(), ..s.catalog.photo(id).unwrap().meta.clone() };
        s.catalog.apply(lightcraft_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    }
    let copies = s.execute("photo.virtualCopy", &json!({"ids": ids.map(|id| id.0)})).unwrap()["ids"].clone();
    let copies: Vec<_> = copies.as_array().unwrap().iter().map(|id| lightcraft_catalog::PhotoId(id.as_u64().unwrap())).collect();
    let imported: Vec<_> = copies.iter().map(|id| s.catalog.photo(*id).unwrap().content_hash.clone()).collect();
    // another app wrote another camera's name into the files, which the copies take too
    let camera = lightcraft_meta::Metadata { model: Some("Corrected".into()), ..Default::default() };
    let exif = lightcraft_meta::write_exif(&camera);
    for (name, blue) in [("a", 91), ("b", 92)] {
        let image = lightcraft_raster::Rgba8::from_fn(60, 40, |x, y| [x as u8 * 4, y as u8 * 6, blue, 255]);
        let meta = lightcraft_codecs::EncodeMeta { exif: Some(&exif), ..Default::default() };
        let image = lightcraft_codecs::EncodeImage::rgba8(&image);
        let bytes = lightcraft_codecs::encode_jpeg(&image, 90, lightcraft_codecs::ChromaSubsampling::S444, &meta).unwrap();
        std::fs::write(src.join(format!("{name}.jpg")), bytes).unwrap();
    }
    s.execute("folder.readMetadata", &json!({"path": src.to_string_lossy(), "background": true})).unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut titled = false;
    let r = loop {
        let r = s.execute("folder.metadataPump", &json!({"budgetMs": 0})).unwrap();
        if r["running"] == false {
            break r["result"].clone();
        }
        if r["done"] == 1 && !titled {
            s.execute("photo.setMeta", &json!({"ids": [copies[0].0, copies[1].0], "title": "Proof print"})).unwrap();
            titled = true;
        }
        assert!(std::time::Instant::now() < until, "the read never ended: {r}");
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    assert!(titled, "both photos were read in one pump: {r}");
    assert_eq!((r["read"].as_array().map(Vec::len), r["failed"].as_array().map(Vec::len)), (Some(2), Some(0)), "{r}");
    for (copy, imported) in copies.iter().zip(&imported) {
        let now = s.catalog.photo(*copy).unwrap();
        assert_ne!(now.content_hash, *imported, "the changed file was not reloaded for the copy");
        assert_eq!((now.meta.camera.as_str(), now.meta.title.as_str()), ("Corrected", "Proof print"));
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// A folder's read keeps the text of a packet to its end only for a file that has changed, which has it parsed again, and
/// none of the XMP a full probe found in a file: the padded packets of a large folder would fill the memory.
#[test]
fn a_folder_read_keeps_only_the_packets_it_parses_again() {
    let src = temp_dir("upright-folder-read-padding");
    let mut s = Session::new().with_fs();
    let ids = ["a", "b", "cropped", "changed"].map(|name| import_jpeg(&mut s, &src, name, 6, None));
    // a copy of a photo doesn't make its packet needed
    s.execute("photo.virtualCopy", &json!({"ids": [ids[0].0]})).unwrap();
    let rated = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4"/>
    </rdf:RDF></x:xmpmeta>"#;
    for name in ["a", "b"] {
        std::fs::write(src.join(format!("{name}.xmp")), format!("{rated}{}", " ".repeat(64 * 1024))).unwrap();
    }
    let crop = crop_packet(r#"crs:CropLeft="0.2" crs:CropTop="0" crs:CropRight="1" crs:CropBottom="1" crs:CropAngle="0""#);
    for name in ["cropped", "changed"] {
        std::fs::write(src.join(format!("{name}.xmp")), &crop).unwrap();
    }
    write_jpeg_seeded(&src.join("changed.jpg"), 90, 60, 6, 7);
    // a raw whose crop is in its embedded XMP: its full probe finds that text in the file
    let raw = src.join("embedded.NEF");
    write_embedded_raw(&raw, &format!("{crop}{}", " ".repeat(64 * 1024)));
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let embedded = s.catalog.photos().find(|p| p.file_name == "embedded.NEF").unwrap().id;
    // (as in a library just opened: a crop has its file read in full, changed or not)
    s.decoded_orientations.lock().unwrap().clear();
    let folder = src.to_string_lossy().to_string();
    let mut job = crate::cmd::folder_metadata::FolderMetadataJob::plan(&s, crate::cmd::folder_metadata::Direction::Read, &folder).unwrap();
    while job.step(&mut s) {}
    assert_eq!(job.texts_kept(), [ids[3]]);
    let r = s.execute_fn("test.finish", |s| job.finish(s)).unwrap();
    assert_eq!(r["read"].as_array().map(Vec::len), Some(5), "{r}");
    assert!(ids[..2].iter().all(|id| s.catalog.photo(*id).unwrap().rating == 4), "{r}");
    assert!([ids[2], ids[3], embedded].iter().all(|id| !dev(&s, *id).crop.geometry.is_identity()), "{r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// A raw container shown by its embedded 48 × 32 JPEG, with `xmp` embedded in it (TIFF tag 700): no sidecar beside it,
/// so a read of its packet reads the whole file.
fn write_embedded_raw(path: &Path, xmp: &str) {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let px: Vec<u8> = (0..48 * 32).flat_map(|i| [(i % 251) as u8, 91, 45]).collect();
    let j = encode_jpeg(&EncodeImage::new(48, 32, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &EncodeMeta::default()).unwrap();
    let xmp_off = 8 + 2 + 36 + 4;
    let jpeg_off = xmp_off + xmp.len();
    let mut f = b"II*\0\x08\0\0\0\x03\0".to_vec();
    for (tag, v) in [(513u16, jpeg_off as u32), (514, j.len() as u32)] {
        f.extend_from_slice(&tag.to_le_bytes());
        f.extend_from_slice(&[4, 0, 1, 0, 0, 0]);
        f.extend_from_slice(&v.to_le_bytes());
    }
    f.extend_from_slice(&700u16.to_le_bytes());
    f.extend_from_slice(&[1, 0]);
    f.extend_from_slice(&(xmp.len() as u32).to_le_bytes());
    f.extend_from_slice(&(xmp_off as u32).to_le_bytes());
    f.extend_from_slice(&[0, 0, 0, 0]);
    f.extend_from_slice(xmp.as_bytes());
    f.extend_from_slice(&j);
    std::fs::write(path, f).unwrap();
}

/// A paced folder read of a raw whose crop is in its embedded XMP (no sidecar beside it) reads the file's packet, its
/// orientation and its frame on the worker and merges what the worker read: the session thread reads none of them, and
/// reads the packet no second time. The probe overwrites the packet with another crop of the same length and
/// restores the file's time once the worker has read it, which only a second read would see.
#[test]
fn a_paced_folder_read_of_an_embedded_raw_packet_reads_it_once_on_the_worker() {
    use std::sync::{Arc, Mutex};
    let src = temp_dir("upright-folder-read-embedded-raw");
    let mut s = Session::new().with_fs();
    let theirs = r#"crs:CropLeft="0.206655" crs:CropTop="0" crs:CropRight="1" crs:CropBottom="1" crs:CropAngle="0""#;
    let packet = crop_packet(theirs);
    let raw = src.join("embedded.NEF");
    write_embedded_raw(&raw, &packet);
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let imported = s.catalog.photo(id).unwrap().clone();
    assert!(!imported.develop.crop.geometry.is_identity(), "the embedded crop was imported");
    // (a session that hasn't seen the content probes the file in full, once the packet is read)
    s.decoded_orientations.lock().unwrap().clear();
    let (_, fs_probe) = crate::files::fs_hooks();
    let session_thread = std::thread::current().id();
    let threads = Arc::new(Mutex::new(Vec::new()));
    let (seen, path) = (threads.clone(), raw.clone());
    s.media.file_probe = Some(Arc::new(move |p: &str| {
        seen.lock().unwrap().push(std::thread::current().id());
        let found = fs_probe(p);
        // the packet as it was read stands; a read after this one would see another crop
        let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        let at = bytes.windows(8).position(|w| w == b"0.206655").unwrap();
        bytes[at..at + 8].copy_from_slice(b"0.306655");
        std::fs::write(&path, &bytes).unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(stamp).unwrap();
        found
    }));
    s.execute("folder.readMetadata", &json!({"path": src.to_string_lossy(), "background": true})).unwrap();
    let r = loop {
        let r = s.execute("folder.metadataPump", &json!({})).unwrap();
        if r["running"] == false {
            break r["result"].clone();
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    assert_eq!(r["read"].as_array().map(Vec::len), Some(1), "{r}");
    let threads = threads.lock().unwrap();
    assert!(!threads.is_empty(), "the file was probed in full");
    assert!(threads.iter().all(|t| *t != session_thread), "the pump probed a file itself");
    let now = s.catalog.photo(id).unwrap();
    assert_eq!(now.content_hash, imported.content_hash, "{r}");
    assert_eq!(now.develop.crop, imported.develop.crop, "the packet was read a second time: {r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// The catalog doesn't record an orientation, so a session that hasn't seen a photo's content (the library was
/// opened again) reads and hashes its original at the first folder read, and not at the next one.
#[test]
fn a_folder_read_hashes_content_it_has_not_seen_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let src = temp_dir("upright-folder-read-unseen");
    let mut s = Session::new().with_fs();
    let packet = crop_packet(r#"crs:CropLeft="0.206655" crs:CropTop="0" crs:CropRight="1" crs:CropBottom="1" crs:CropAngle="0""#);
    import_jpeg(&mut s, &src, "portrait", 6, Some(&packet));
    s.decoded_orientations.lock().unwrap().clear();
    let (_, fs_probe) = crate::files::fs_hooks();
    let fulls = std::sync::Arc::new(AtomicUsize::new(0));
    let counted = fulls.clone();
    s.media.file_probe = Some(std::sync::Arc::new(move |p: &str| {
        counted.fetch_add(1, Ordering::Relaxed);
        fs_probe(p)
    }));
    for read in 0..2 {
        let r = s.execute("folder.readMetadata", &json!({"path": src.to_string_lossy()})).unwrap();
        assert_eq!(r["read"].as_array().map(Vec::len), Some(1), "read {read}: {r}");
        assert_eq!(fulls.load(Ordering::Relaxed), 1, "read {read}");
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// A preset saved before presets stopped holding a correction still has one: it is ignored at any
/// amount and as an import preset; a photo keeps its own, or gets the mode and solves its own.
#[test]
fn older_presets_holding_a_correction_are_ignored() {
    let src = temp_dir("upright-old-preset");
    let mut s = Session::new().with_fs();
    let theirs = upright_in_frame(&SavedUpright { mode: Upright::Auto, matrix: matrix(SLOTS[2]) }, Orientation::Normal, 60.0, 40.0).unwrap();
    s.presets.push(lightcraft_develop::Preset {
        id: "user.old-upright".into(),
        name: "Old Upright".into(),
        group: "User Presets".into(),
        settings: json!({"geometry": {"upright": "auto", "upright_transform": theirs}}),
        favorite: false,
        builtin: false,
    });
    let own = import_jpeg(&mut s, &src, "own", 1, Some(&lightroom(1)));
    let off = import_jpeg(&mut s, &src, "off", 1, None);
    for amount in [50.0, 100.0, 150.0] {
        s.execute("library.select", &json!({"ids": [own.0, off.0]})).unwrap();
        s.execute("preset.apply", &json!({"id": "user.old-upright", "amount": amount})).unwrap();
        assert!(same(dev(&s, own).geometry.upright_transform, placed(1, Orientation::Normal, 60.0, 40.0)), "{amount}");
        assert_eq!((dev(&s, off).geometry.upright, dev(&s, off).geometry.upright_transform), (Upright::Auto, None), "{amount}");
        s.execute("edit.undo", &json!({})).unwrap();
    }
    // as an import preset, after the sidecar
    let photo = src.join("late.jpg");
    write_jpeg_seeded(&photo, 60, 40, 1, 211);
    std::fs::write(src.join("late.xmp"), lightroom(1)).unwrap();
    s.execute("library.import", &json!({"paths": [photo.to_string_lossy()], "preset": "user.old-upright"})).unwrap();
    let late = s.catalog.photos().find(|p| p.file_name == "late.jpg").unwrap().id;
    assert!(same(dev(&s, late).geometry.upright_transform, placed(1, Orientation::Normal, 60.0, 40.0)));
    let _ = std::fs::remove_dir_all(&src);
}

/// What the Presets panel previews (`Session::preset_applied`) is what Apply stores: a preset that
/// changes the mode leaves no correction, one that turns the photo turns it (the panel used to
/// preview `Preset::apply` alone: up to 15.4 px off).
#[test]
fn preset_previews_match_what_apply_stores() {
    let src = temp_dir("upright-preset-preview");
    let mut s = Session::new().with_fs();
    let id = import_jpeg(&mut s, &src, "a", 1, Some(&lightroom(1)));
    let preset = |pid: &str, settings: Value| lightcraft_develop::Preset {
        id: pid.into(),
        name: pid.into(),
        group: "User Presets".into(),
        settings,
        favorite: false,
        builtin: false,
    };
    for p in [preset("vertical", json!({"geometry": {"upright": "vertical"}})), preset("turned", json!({"orientation": "Rotate90"}))] {
        s.presets.push(p.clone());
        let preview = s.preset_applied(id, &p, 1.0).unwrap();
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        s.execute("preset.apply", &json!({"id": p.id})).unwrap();
        assert_eq!(dev(&s, id), preview, "{}", p.id);
        s.execute("edit.undo", &json!({})).unwrap();
    }
    let turned = s.presets.iter().find(|p| p.id == "turned").unwrap().clone();
    let turned = s.preset_applied(id, &turned, 1.0).unwrap();
    assert!(same(turned.geometry.upright_transform, placed(1, Orientation::Rotate90, 60.0, 40.0)));
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn review_fresh_import_holds_a_crop_when_the_frame_is_unknown() {
    let dir = temp_dir("review-unframed-import");
    let photo = dir.join("unknown.nef");
    std::fs::write(&photo, b"synthetic input handled by the test probe").unwrap();
    let xmp = crop_packet(r#"crs:CropLeft="0.1" crs:CropTop="0.2" crs:CropRight="0.6" crs:CropBottom="0.9" crs:Exposure2012="0.3""#);
    let mut session = Session::new().with_fs();
    session.media.file_probe = Some(std::sync::Arc::new(move |_| {
        Ok(crate::media::ProbeInfo {
            width: 20,
            height: 10,
            format: "NEF".into(),
            kind: lightcraft_catalog::MediaKind::Raw,
            preview_only: Some("synthetic unsupported coding".into()),
            xmp: Some(xmp.clone()),
            ..Default::default()
        })
    }));
    let report = session.execute("library.import", &json!({"paths":[photo.to_string_lossy()]})).unwrap();
    let imported = session.catalog.photos().next().unwrap();
    assert_eq!(imported.develop.crop.geometry, lightcraft_geom::CropGeometry::default());
    assert_eq!(imported.develop.light.exposure, 0.3);
    assert!(report["warnings"].to_string().contains("orientation couldn't be read"), "{report}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// A rendered file's own packet gives no develop settings (they are baked into its pixels); the same
/// packet in a sidecar beside it is read, its crop converted into the shown frame.
#[test]
fn review_jpeg_crop_is_converted_on_metadata_reread_from_a_sidecar_only() {
    let dir = temp_dir("review-embedded-jpeg-crop");
    let file = dir.join("portrait.jpg");
    let image = lightcraft_raster::Rgba8::from_fn(40, 24, |x, y| [(x * 5) as u8, (y * 8) as u8, 80, 255]);
    let exif = lightcraft_codecs::exif::minimal_exif(6);
    let xmp = crop_packet(r#"crs:CropLeft="0.1" crs:CropRight="0.6" crs:CropTop="0.2" crs:CropBottom="0.9""#);
    let metadata = lightcraft_codecs::EncodeMeta { exif: Some(&exif), xmp: Some(&xmp), ..Default::default() };
    let bytes = lightcraft_codecs::encode_jpeg(&lightcraft_codecs::EncodeImage::rgba8(&image), 90, Default::default(), &metadata).unwrap();
    std::fs::write(&file, bytes).unwrap();
    let mut session = Session::new().with_fs();
    session.execute("library.import", &json!({"paths":[file.to_string_lossy()]})).unwrap();
    let id = session.catalog.photos().next().unwrap().id;
    session.execute("photo.readMetadataFromFile", &json!({"ids":[id.0]})).unwrap();
    assert_eq!(session.catalog.photo(id).unwrap().develop.crop.geometry, lightcraft_geom::CropGeometry::default(), "embedded");
    std::fs::write(dir.join("portrait.xmp"), &xmp).unwrap();
    session.execute("photo.readMetadataFromFile", &json!({"ids":[id.0]})).unwrap();
    let crop = session.catalog.photo(id).unwrap().develop.crop.geometry;
    let edges = [crop.rect.x0, crop.rect.y0, crop.rect.x1, crop.rect.y1].map(|v| (v * 1e9).round() / 1e9);
    assert_eq!(edges, [0.1, 0.1, 0.8, 0.6]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn review_metadata_reread_refreshes_pixels_after_exif_changes() {
    use crate::media::SourceLevel;
    let dir = temp_dir("review-reread-pixels");
    let mut s = Session::new().with_fs();
    let xmp = crop_packet(r#"crs:CropLeft="0.1" crs:CropTop="0.2" crs:CropRight="0.6" crs:CropBottom="0.9""#);
    let id = import_jpeg(&mut s, &dir, "rotated", 1, Some(&xmp));
    let path = dir.join("rotated.jpg");
    let load = s.media.file_loader.clone().unwrap();
    for level in [SourceLevel::Thumb, SourceLevel::Preview, SourceLevel::Full] {
        let (image, _) = load(path.to_str().unwrap(), level.max_edge(), Default::default()).unwrap();
        s.media.insert(id, level, std::sync::Arc::new(image));
        assert!(s.media.has_source(id, level));
    }
    let old_hash = s.catalog.photo(id).unwrap().content_hash.clone();
    write_jpeg(&path, 60, 40, 6);
    let r = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert!(r["failed"].as_array().unwrap().is_empty(), "{r}");
    for level in [SourceLevel::Thumb, SourceLevel::Preview, SourceLevel::Full] {
        assert!(!s.media.has_source(id, level), "{level:?} still holds the old orientation");
    }
    let p = s.catalog.photo(id).unwrap();
    assert_eq!((p.width, p.height), (40, 60));
    assert_ne!(p.content_hash, old_hash);
    let (image, _) = load(path.to_str().unwrap(), usize::MAX, Default::default()).unwrap();
    assert_eq!((image.width, image.height), (40, 60));
    s.undo_step().unwrap();
    assert_eq!((s.catalog.photo(id).unwrap().width, s.catalog.photo(id).unwrap().height), (60, 40));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn review_metadata_reread_keeps_the_camera_fields_its_reload_fills() {
    let dir = temp_dir("review-reread-meta-fill");
    let mut s = Session::new().with_fs();
    let xmp = crop_packet(r#"crs:Exposure2012="0.3""#);
    let id = import_jpeg(&mut s, &dir, "filled", 1, Some(&xmp));
    assert!(s.catalog.photo(id).unwrap().meta.camera.is_empty(), "the synthetic JPEG names no camera");
    // the changed file names its camera and lens, which the catalog lacks
    let probe = s.media.file_probe.clone().unwrap();
    s.media.file_probe = Some(std::sync::Arc::new(move |path: &str| {
        let mut info = probe(path)?;
        info.meta.camera = "Synthetic Camera".into();
        info.meta.lens = "Synthetic Lens".into();
        Ok(info)
    }));
    write_jpeg(&dir.join("filled.jpg"), 60, 40, 1);
    let r = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert!(r["failed"].as_array().unwrap().is_empty(), "{r}");
    let p = s.catalog.photo(id).unwrap();
    assert_eq!((p.meta.camera.as_str(), p.meta.lens.as_str()), ("Synthetic Camera", "Synthetic Lens"));
    assert_eq!(p.develop.light.exposure, 0.3, "and the sidecar's settings still apply");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A reread of a changed file runs the reload first. For an unedited photo whose file now
/// carries lens data, the reload turns the lens correction on. A sidecar that only sets a crop
/// used to write the settings from before the reload back over it.
#[test]
fn review_metadata_reread_keeps_the_lens_correction_its_reload_turns_on() {
    let dir = temp_dir("review-reread-lens");
    let mut s = Session::new().with_fs();
    let id = import_jpeg(&mut s, &dir, "lens", 1, None);
    let p = s.catalog.photo(id).unwrap();
    assert!(p.embedded_lens.is_none() && !p.is_edited() && !p.develop.optics.lens_profile, "an unedited photo without lens data");
    let probe = s.media.file_probe.clone().unwrap();
    s.media.file_probe = Some(std::sync::Arc::new(move |path: &str| {
        let mut info = probe(path)?;
        info.embedded_lens = Some(lightcraft_develop::EmbeddedLens::default());
        Ok(info)
    }));
    write_jpeg(&dir.join("lens.jpg"), 60, 40, 1);
    let xmp = crop_packet(r#"crs:CropLeft="0.1" crs:CropTop="0.2" crs:CropRight="0.6" crs:CropBottom="0.9""#);
    std::fs::write(dir.join("lens.xmp"), xmp).unwrap();
    let r = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert!(r["failed"].as_array().unwrap().is_empty(), "{r}");
    let p = s.catalog.photo(id).unwrap();
    assert!(p.embedded_lens.is_some(), "the reload read the lens data");
    assert_ne!(p.develop.crop.geometry, lightcraft_geom::CropGeometry::default(), "the sidecar's crop applies");
    assert!(p.develop.optics.lens_profile, "and the reload's lens correction stays on");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The capture time a reload reads from the changed file is kept over the sidecar's, as
/// [`crate::sidecar::merge_into`] keeps one the photo already had.
#[test]
fn review_metadata_reread_keeps_the_capture_time_its_reload_reads() {
    let dir = temp_dir("review-reread-captured");
    let mut s = Session::new().with_fs();
    let id = import_jpeg(&mut s, &dir, "dated", 1, None);
    // (a photo imported before its capture time was read: import now takes the file's date)
    s.catalog.apply(lightcraft_catalog::Op::SetCaptured { id, captured: None }).unwrap();
    let probe = s.media.file_probe.clone().unwrap();
    s.media.file_probe = Some(std::sync::Arc::new(move |path: &str| {
        let mut info = probe(path)?;
        info.captured = Some("2024-01-02T03:04:05".into());
        Ok(info)
    }));
    write_jpeg(&dir.join("dated.jpg"), 60, 40, 1);
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:exif="http://ns.adobe.com/exif/1.0/" xmlns:xmp="http://ns.adobe.com/xap/1.0/" exif:DateTimeOriginal="2020-05-06T07:08:09" xmp:Rating="3"/>
    </rdf:RDF></x:xmpmeta>"#;
    std::fs::write(dir.join("dated.xmp"), xmp).unwrap();
    let r = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert!(r["failed"].as_array().unwrap().is_empty(), "{r}");
    let p = s.catalog.photo(id).unwrap();
    assert_eq!(p.rating, 3, "the sidecar applies");
    assert_eq!(p.captured.as_deref(), Some("2024-01-02T03:04:05"), "with the file's capture time");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn review_mirrored_sidecar_crops_use_exif_4_5_and_7() {
    for (exif, expected) in [(4, [0.1, 0.1, 0.6, 0.8]), (5, [0.2, 0.1, 0.9, 0.6]), (7, [0.1, 0.4, 0.8, 0.9])] {
        let dir = temp_dir(&format!("review-mirrored-crop-{exif}"));
        let mut s = Session::new().with_fs();
        let xmp = crop_packet(r#"crs:CropLeft="0.1" crs:CropTop="0.2" crs:CropRight="0.6" crs:CropBottom="0.9""#);
        let id = import_jpeg(&mut s, &dir, "mirror", exif, Some(&xmp));
        for reread in [false, true] {
            if reread {
                s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
            }
            let r = dev(&s, id).crop.geometry.rect;
            let edges = [r.x0, r.y0, r.x1, r.y1].map(|v| (v * 1e9).round() / 1e9);
            assert_eq!(edges, expected, "EXIF {exif}, reread {reread}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
