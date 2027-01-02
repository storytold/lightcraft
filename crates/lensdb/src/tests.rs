use super::*;

/// A synthetic database in the lensfun format (made-up coefficients, not lensfun data).
const DB: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<lensdatabase version="2">
  <mount><name>Test Mount</name></mount>
  <camera>
    <maker>Testcam Corporation</maker>
    <model>TC-1</model>
    <mount>Test Mount</mount>
    <cropfactor>1.5</cropfactor>
  </camera>
  <camera>
    <maker>Testcam</maker>
    <model>TC-FF</model>
    <mount>Test Mount</mount>
    <cropfactor>1</cropfactor>
  </camera>
  <lens>
    <maker>Testcam</maker>
    <model>Testcam 24-70mm f/2.8 &amp; Co</model>
    <model lang="de">Testcam 24-70mm f/2.8 Zoom</model>
    <mount>Test Mount</mount>
    <cropfactor>1</cropfactor>
    <calibration>
      <distortion model="ptlens" focal="24" a="0.01" b="-0.04" c="0" />
      <distortion model="poly3" focal="70" k1="0.01" />
      <tca model="linear" focal="24" kr="1.0004" kb="0.9997" />
      <tca model="poly3" focal="70" vr="1.0001" vb="0.9999" cr="0" cb="0" br="0.0001" bb="-0.0001" />
      <vignetting model="pa" focal="24" aperture="2.8" distance="1000" k1="-0.6" k2="0.2" k3="-0.05" />
      <vignetting model="pa" focal="24" aperture="8" distance="1000" k1="-0.2" k2="0" k3="0" />
      <vignetting model="pa" focal="70" aperture="2.8" distance="1000" k1="-0.3" k2="0" k3="0" />
    </calibration>
  </lens>
  <lens>
    <maker>Testcam</maker>
    <model>Testcam 50mm f/1.8</model>
    <mount>Other Mount</mount>
    <cropfactor>1</cropfactor>
    <calibration>
      <distortion model="poly5" focal="50" k1="-0.02" k2="0.0003" />
    </calibration>
  </lens>
  <lens>
    <maker>Fishco</maker>
    <model>Fishco 8mm f/3.5 Fisheye</model>
    <type>equisolid</type>
    <cropfactor>1</cropfactor>
    <calibration>
      <distortion model="poly3" focal="8" k1="0.5" />
    </calibration>
  </lens>
  <lens><maker>Broken</maker><model>Broken 1mm</model><calibration><distortion model="poly3" focal="nan" k1="1"/></calibration></lens>
</lensdatabase>"#;

fn db() -> LensDb {
    LensDb::parse(DB).unwrap()
}

fn shot(focal: f64) -> Shot {
    Shot { focal, aperture: Some(2.8), distance: None, crop_factor: Some(1.0), width: 6000.0, height: 4000.0 }
}

/// The DNG `WarpRectilinear` source position (the pipeline's formula, radial part).
fn dng_source(wp: &EmbeddedWarp, ch: usize, x: f64, y: f64, w: f64, h: f64) -> (f64, f64) {
    let (cx, cy) = (wp.center.x * w, wp.center.y * h);
    let m = wp.radius * w.max(h);
    let (dx, dy) = ((x - cx) / m, (y - cy) / m);
    let r2 = dx * dx + dy * dy;
    let [k0, k1, k2, k3, ..] = wp.planes[ch];
    let f = k0 + r2 * (k1 + r2 * (k2 + r2 * k3));
    (cx + dx * f * m, cy + dy * f * m)
}

#[test]
fn parses_cameras_lenses_and_skips_invalid_entries() {
    let db = db();
    assert_eq!(db.cameras.len(), 2);
    assert_eq!(db.lenses.len(), 3, "the lens without valid calibration points is dropped");
    let z = &db.lenses[0];
    assert_eq!(z.models[0], "Testcam 24-70mm f/2.8 & Co", "entities decoded");
    assert_eq!(z.distortion.len(), 2);
    assert_eq!(z.tca.len(), 2);
    assert_eq!(z.vignetting.len(), 3);
    assert_eq!(z.aspect_ratio, 1.5);
    assert!(!db.lenses[2].rectilinear);
}

#[test]
fn rejects_mismatched_xml_closing_tags() {
    assert!(LensDb::parse("<lensdatabase><lens><maker>X</lensdatabase><model>L</model></lens>").is_err());
}

#[test]
fn malformed_documents_are_errors_not_panics() {
    assert!(LensDb::parse("").is_err());
    // a truncated document is an error, not an empty database
    assert!(matches!(LensDb::parse("<lensdatabase><lens><maker>"), Err(Error::Xml(_))));
    assert!(LensDb::parse("<other/>").is_err());
    let deep = "<a>".repeat(100);
    assert_eq!(LensDb::parse(&deep), Err(Error::TooLarge));
}

#[test]
fn finds_cameras_by_exif_strings() {
    let db = db();
    assert_eq!(db.find_camera("TESTCAM CORPORATION", "TC-1").unwrap().crop_factor, Some(1.5));
    assert_eq!(db.find_camera("Testcam", "tc-ff").unwrap().crop_factor, Some(1.0));
    assert!(db.find_camera("Testcam", "TC-2").is_none());
    assert!(db.find_camera("Other", "TC-1").is_none());
}

#[test]
fn finds_lenses_by_exif_model_with_or_without_the_maker() {
    let db = db();
    let cam = db.find_camera("Testcam", "TC-FF");
    let l = db.find_lens(None, "24-70mm F2.8 Zoom", cam).unwrap();
    assert_eq!(l.maker, "Testcam");
    assert!(db.find_lens(Some("Testcam"), "Testcam 50mm F1.8", cam).is_some());
    assert!(db.find_lens(None, "24-105mm F4", cam).is_none(), "focal lengths must agree");
    assert!(db.find_lens(Some("Otherco"), "24-70mm f/2.8 Zoom", cam).is_none(), "lens maker must agree");
    assert!(db.find_lens(None, "", cam).is_none());
}

/// Issue #5151: Sigma's files name the edition by its year ("Art 012"), which most database names leave out, writing the
/// product line in several ways. Another lens of the same focal length and aperture is no match.
#[test]
fn a_sigma_edition_code_only_the_file_has_does_not_hide_the_lens() {
    let find = |names: &[&str], exif: &str| {
        let lens = |name: &&str| {
            format!(
                r#"<lens><maker>Sigma</maker><model>{name}</model><cropfactor>1</cropfactor>
                  <calibration><distortion model="poly3" focal="50" k1="-0.01" /></calibration></lens>"#
            )
        };
        let db = LensDb::parse(&format!("<lensdatabase>{}</lensdatabase>", names.iter().map(lens).collect::<String>())).unwrap();
        db.find_lens(None, exif, None).map(|l| l.models[0].clone())
    };
    let fifty = "50mm F1.4 DG HSM | Art 014";
    for right in ["Sigma 50mm f/1.4 DG HSM | A", "Sigma 50mm f/1.4 DG HSM [A]", "Sigma 50mm F1.4 DG HSM Art", "50mm F1.4 DG HSM | Art 014"] {
        for names in [["Sigma 50mm f/1.4 EX DG HSM", right], [right, "Sigma 50mm f/1.4 EX DG HSM"]] {
            assert_eq!(find(&names, fifty).as_deref(), Some(right));
        }
    }
    for other in ["Sigma 50mm f/1.4 EX DG HSM", "Sigma 50mm f/1.4 DG DN | A", "Sigma 50mm f/1.4 DG HSM | C", "Sigma 50mm f/1.4 DG HSM | Art 015"] {
        assert_eq!(find(&[other], fifty), None, "{other}");
    }
    // the name with the same code wins over the one without, wherever it stands
    let plain = "Sigma 20mm f/1.4 DG HSM | A";
    for coded in ["Sigma 20mm f/1.4 DG HSM | Art 015", "Sigma 20mm f/1.4 DG HSM | A 015"] {
        for names in [[coded, plain], [plain, coded]] {
            assert_eq!(find(&names, "20mm F1.4 DG HSM | Art 015").as_deref(), Some(coded));
        }
    }
}

/// The zoom (at least 1) that makes colour plane `ch` of the model of `lens` at `focal` (distortion, and TCA for red
/// and blue) fill the `w × h` frame, `n` px to one lensfun radius: the smallest for which no border point of the
/// zoomed frame reads past the image's edge, by bisection.
fn model_fill_zoom(lens: &Profile, focal: f64, w: f64, h: f64, n: f64, ch: usize) -> f64 {
    let reads_past = |z: f64| {
        (0..=400).any(|i| {
            let t = i as f64 / 400.0;
            [(t * w / 2.0, h / 2.0), (w / 2.0, t * h / 2.0)].iter().any(|&(x, y)| {
                let r = x.hypot(y) / n / z;
                let d = lens.distortion_ratio(focal, r);
                let k = d * lens.tca_ratio(focal, ch, r * d) / z;
                x * k > w / 2.0 + 1e-9 || y * k > h / 2.0 + 1e-9
            })
        })
    };
    if !reads_past(1.0) {
        return 1.0;
    }
    let (mut lo, mut hi) = (1.0, 2.0);
    for _ in 0..60 {
        let z = (lo + hi) / 2.0;
        if reads_past(z) { lo = z } else { hi = z }
    }
    hi
}

#[test]
fn distortion_matches_the_model_within_half_a_pixel_on_a_grid() {
    let db = db();
    let lens = &db.lenses[0];
    let (w, h) = (6000.0, 4000.0);
    // 70 mm stretches the corners, and at 24 and 40 mm the red plane's TCA reads a hair (0.03 to 0.04 %) past the
    // corner: all are zoomed in to fill the frame, by the plane that needs the most
    for focal in [24.0, 40.0, 70.0] {
        let wp = lens.correction(&shot(focal)).unwrap().warp.unwrap();
        // lensfun normalisation: r = 1 at half the shorter side (full frame, 3:2)
        let n = h / 2.0;
        let z = (0..3).map(|ch| model_fill_zoom(lens, focal, w, h, n, ch)).fold(1.0, f64::max);
        assert!(z > 1.0, "{focal} mm: zoom {z}");
        let mut worst: f64 = 0.0;
        for gy in 0..=20 {
            for gx in 0..=30 {
                let (x, y) = (gx as f64 * w / 30.0, gy as f64 * h / 20.0);
                let (sx, sy) = dng_source(&wp, 1, x, y, w, h);
                let (dx, dy) = ((x - w / 2.0) / n / z, (y - h / 2.0) / n / z);
                let r = dx.hypot(dy);
                let k = lens.distortion_ratio(focal, r);
                let (ex, ey) = (w / 2.0 + dx * k * n, h / 2.0 + dy * k * n);
                worst = worst.max((sx - ex).hypot(sy - ey));
            }
        }
        assert!(worst < 0.5, "{focal} mm: {worst} px");
    }
}

/// A made-up profile shaped like the one in issue #3547 (not lensfun data): PTLens coefficients that keep the
/// short-edge midpoint in place and read about 3 % past the corner of a 3:2 frame.
const STRETCH: &str = r#"<lensdatabase><lens><maker>Stretchco</maker><model>Stretchco 70mm</model><cropfactor>1.5</cropfactor>
<calibration><distortion model="ptlens" focal="70" a="0.005" b="0.003" c="0.003"/></calibration></lens></lensdatabase>"#;

#[test]
fn a_stretching_profile_is_zoomed_in_to_fill_the_frame() {
    let db = LensDb::parse(STRETCH).unwrap();
    let lens = &db.lenses[0];
    // landscape and portrait-shaped frames
    for (w, h) in [(6000.0, 4000.0), (4000.0, 6000.0)] {
        let shot = Shot { focal: 70.0, aperture: None, distance: None, crop_factor: Some(1.5), width: w, height: h };
        let wp = lens.correction(&shot).unwrap().warp.unwrap();
        // how far past the image's edge (px; negative: inside) the border of the corrected frame reads, at most
        let mut past = f64::NEG_INFINITY;
        for i in 0..=400 {
            let t = i as f64 / 400.0;
            for (x, y) in [(t * w, 0.0), (t * w, h), (0.0, t * h), (w, t * h)] {
                for ch in 0..3 {
                    let (sx, sy) = dng_source(&wp, ch, x, y, w, h);
                    past = past.max((-sx).max(sx - w).max(-sy).max(sy - h));
                }
            }
        }
        assert!(past <= 0.01, "{w}×{h}: the border reads {past} px past the image's edge");
        assert!(past > -0.5, "{w}×{h}: zoomed in {} px too far", -past);
    }
}

/// The fill zoom is the largest any plane needs and keeps each colour plane's TCA: red and blue read where the model
/// puts them for the zoomed frame (made-up linear TCA on the [`STRETCH`] distortion), not where green reads, and no
/// plane reads past the image's edge.
#[test]
fn the_fill_zoom_keeps_red_and_blue_on_their_tca() {
    let xml = STRETCH.replace("</calibration>", r#"<tca model="linear" focal="70" kr="1.001" kb="0.999"/></calibration>"#);
    let db = LensDb::parse(&xml).unwrap();
    let lens = &db.lenses[0];
    let (w, h) = (6000.0, 4000.0);
    let shot = Shot { focal: 70.0, aperture: None, distance: None, crop_factor: Some(1.5), width: w, height: h };
    let wp = lens.correction(&shot).unwrap().warp.unwrap();
    // the calibration's own crop factor and aspect: r = 1 at half the shorter side
    let n = h / 2.0;
    let zooms: Vec<f64> = (0..3).map(|ch| model_fill_zoom(lens, 70.0, w, h, n, ch)).collect();
    let z = zooms.iter().copied().fold(1.0, f64::max);
    assert!(z > 1.01, "zoom {z}");
    assert!(z > zooms[1] + 1e-4, "red or blue should need more zoom than green: {zooms:?}");
    // how far past the image's edge (px; negative: inside) the border of any plane reads, at most
    let mut past = f64::NEG_INFINITY;
    for i in 0..=400 {
        let t = i as f64 / 400.0;
        for (x, y) in [(t * w, 0.0), (t * w, h), (0.0, t * h), (w, t * h)] {
            for ch in 0..3 {
                let (sx, sy) = dng_source(&wp, ch, x, y, w, h);
                past = past.max((-sx).max(sx - w).max(-sy).max(sy - h));
            }
        }
    }
    assert!(past <= 0.01, "a plane reads {past} px past the image's edge");
    for ch in 0..3 {
        let mut worst: f64 = 0.0;
        for gy in 0..=20 {
            for gx in 0..=30 {
                let (x, y) = (gx as f64 * w / 30.0, gy as f64 * h / 20.0);
                let (sx, sy) = dng_source(&wp, ch, x, y, w, h);
                let (dx, dy) = ((x - w / 2.0) / n / z, (y - h / 2.0) / n / z);
                let r = dx.hypot(dy);
                let d = lens.distortion_ratio(70.0, r);
                let k = d * lens.tca_ratio(70.0, ch, r * d);
                worst = worst.max((sx - (w / 2.0 + dx * k * n)).hypot(sy - (h / 2.0 + dy * k * n)));
            }
        }
        assert!(worst < 0.5, "plane {ch}: {worst} px from the model");
    }
}

#[test]
fn straight_lines_stay_straight_after_correction() {
    // A synthetic barrel-distorted chart: the camera recorded straight scene lines at r_d = r_u·ratio(r_u).
    // Correcting means: for each output point of a straight line, the warp fetches the recorded point, which must
    // be that line's recorded (curved) image. So sample the curved recorded line by inverting the model, then
    // check the warp sends straight output points onto it.
    let db = db();
    let lens = &db.lenses[0];
    let (w, h) = (6000.0, 4000.0);
    let wp = lens.correction(&shot(24.0)).unwrap().warp.unwrap();
    let n = h / 2.0;
    // the red plane's TCA zooms the whole warp in a hair (0.04 %) to keep every plane inside the frame
    let z = (0..3).map(|ch| model_fill_zoom(lens, 24.0, w, h, n, ch)).fold(1.0, f64::max);
    let y_line = 300.0; // a horizontal line near the top edge
    let mut dev: f64 = 0.0;
    for i in 0..=60 {
        let x = i as f64 * w / 60.0;
        let (sx, sy) = dng_source(&wp, 1, x, y_line, w, h);
        // undo the recorded distortion of (sx, sy): find r_u with r_u·ratio(r_u) = r_d (bisection)
        let (dx, dy) = ((sx - w / 2.0) / n, (sy - h / 2.0) / n);
        let rd = dx.hypot(dy);
        let (mut lo, mut hi) = (0.0, 3.0);
        for _ in 0..80 {
            let mid = (lo + hi) / 2.0;
            if mid * lens.distortion_ratio(24.0, mid) < rd {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let s = if rd > 0.0 { lo / rd } else { 1.0 };
        let uy = h / 2.0 + dy * s * n;
        dev = dev.max((uy - (h / 2.0 + (y_line - h / 2.0) / z)).abs());
    }
    assert!(dev < 0.5, "line bent by {dev} px");
}

#[test]
fn tca_scales_red_and_blue_planes() {
    let db = db();
    let wp = db.lenses[0].correction(&shot(24.0)).unwrap().warp.unwrap();
    let (w, h) = (6000.0, 4000.0);
    let (rx, _) = dng_source(&wp, 0, w, h / 2.0, w, h);
    let (gx, _) = dng_source(&wp, 1, w, h / 2.0, w, h);
    let (bx, _) = dng_source(&wp, 2, w, h / 2.0, w, h);
    assert!(((rx - w / 2.0) / (gx - w / 2.0) - 1.0004).abs() < 1e-5, "{rx} {gx}");
    assert!(((bx - w / 2.0) / (gx - w / 2.0) - 0.9997).abs() < 1e-5, "{bx} {gx}");
}

#[test]
fn vignetting_interpolates_in_aperture_and_focal() {
    let db = db();
    let l = &db.lenses[0];
    let at = |f: f64, n: f64| l.vignetting_attenuation(f, Some(n), None, 1.0).unwrap();
    assert!((at(24.0, 2.8) - 0.55).abs() < 1e-12);
    assert!((at(24.0, 8.0) - 0.8).abs() < 1e-12);
    let mid = at(24.0, 2.8 * 2f64.powf((8f64 / 2.8).log2() / 2.0));
    assert!((mid - 0.675).abs() < 1e-9, "{mid}");
    assert!((at(47.0, 2.8) - 0.625).abs() < 1e-9);
    // the gain undoes the falloff at the corner
    let v = l.correction(&shot(24.0)).unwrap().vignette.unwrap();
    let g: f64 = 1.0 + v.k.coefficients().iter().enumerate().map(|(i, k)| k * 1f64.powi(2 * (i as i32 + 1))).sum::<f64>();
    assert!((g * 0.55 - 1.0).abs() < 0.01, "{g}");
}

#[test]
fn crop_factor_scales_the_profile() {
    // On a 1.5× body the image covers the centre of the full-frame calibration: much less distortion at its corner.
    let db = db();
    let l = &db.lenses[1];
    let ff = l.correction(&shot(50.0)).unwrap().warp.unwrap();
    let aps = l.correction(&Shot { crop_factor: Some(1.5), ..shot(50.0) }).unwrap().warp.unwrap();
    let corner = |wp: &EmbeddedWarp| dng_source(wp, 1, 0.0, 0.0, 6000.0, 4000.0);
    let (a, b) = (corner(&ff), corner(&aps));
    let r = |(x, y): (f64, f64)| (x - 3000.0).hypot(y - 2000.0);
    let rc = 3000f64.hypot(2000.0);
    assert!((r(a) - rc).abs() > (r(b) - rc).abs() * 1.5, "{} {}", r(a) - rc, r(b) - rc);
}

#[test]
fn fisheyes_get_no_rectilinear_warp_and_bad_shots_none() {
    let db = db();
    assert!(db.lenses[2].correction(&shot(8.0)).is_none());
    assert!(db.lenses[0].correction(&Shot { width: f64::NAN, ..shot(24.0) }).is_none());
    assert!(db.lenses[0].correction(&Shot { focal: 0.0, ..shot(24.0) }).is_none());
}

#[test]
fn load_dir_reads_xml_files_and_reports_bad_ones() {
    let dir = std::env::temp_dir().join(format!("lensdb-test-{}", std::process::id()));
    // exclusive: an existing (possibly planted) entry fails the test instead of being written through
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("a.xml"), DB).unwrap();
    std::fs::write(dir.join("b.xml"), "<lensdatabase").unwrap();
    std::fs::write(dir.join("c.txt"), "ignored").unwrap();
    let (db, errs) = LensDb::load_dir(&dir).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(db.lenses.len(), 3);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(LensDb::load_dir(Path::new("/nonexistent/lensdb")).is_err());
}

#[test]
fn tokens_split_names_like_exif_writes_them() {
    assert_eq!(tokens("FE 24-105mm F4.0 G OSS"), ["fe", "24", "105", "mm", "f", "4", "g", "oss"]);
    assert_eq!(tokens("f/2.8"), ["f", "2.8"]);
}

#[test]
fn spec_names_read_like_lens_names() {
    assert_eq!(spec_name([24.0, 70.0, 2.8, 2.8]), "24-70mm f/2.8");
    assert_eq!(spec_name([18.0, 55.0, 3.5, 5.6]), "18-55mm f/3.5-5.6");
    assert_eq!(spec_name([85.0, 85.0, 1.8, 1.8]), "85mm f/1.8");
    assert_eq!(spec_name([10.5, 10.5, 2.8, 2.8]), "10.5mm f/2.8");
}

#[test]
fn spec_names_need_an_exact_profile_name() {
    let db = db();
    let lens = db.find_lens(None, "24-70mm f/2.8", None).expect("a partial match");
    // the profile's names carry more words than the specification, so the maker-less name is not confirmed
    assert!(!lens.names_exactly("24-70mm f/2.8"));
    assert!(lens.names_exactly("testcam 24-70MM F/2.8 zoom"), "case and punctuation don't matter");
    assert!(!lens.names_exactly("24-70mm f/2.8 Zoom"), "the maker's words count: another maker's lens isn't this one");
    let mut aliased = lens.clone();
    aliased.models.push("24-70mm f/2.8".into());
    assert!(aliased.names_exactly(&spec_name([24.0, 70.0, 2.8, 2.8])));
    assert!(!aliased.names_exactly("24-105mm f/4"));
}

/// Another maker's lens with the same specification scores as high as the aliased one; coming first in the
/// database it must not hide the profile named for the specification.
#[test]
fn a_named_profile_is_found_behind_a_tie() {
    let lens = |maker: &str, models: &str| {
        format!(
            r#"<lens><maker>{maker}</maker>{models}<mount>Test Mount</mount><cropfactor>1</cropfactor>
              <calibration><distortion model="poly3" focal="18" k1="-0.01" /></calibration></lens>"#
        )
    };
    let xml = format!(
        r#"<lensdatabase version="2">{}{}</lensdatabase>"#,
        lens("Otherco", "<model>Otherco 18-55mm f/3.5-5.6</model>"),
        lens("Testcam", "<model>Testcam 18-55mm f/3.5-5.6 VR</model><model>18-55mm f/3.5-5.6</model>"),
    );
    let db = LensDb::parse(&xml).unwrap();
    let name = spec_name([18.0, 55.0, 3.5, 5.6]);
    assert_eq!(db.find_lens(None, &name, None).unwrap().maker, "Otherco", "a plain lookup keeps the first of a tie");
    assert_eq!(db.find_lens_named(None, &name, None).unwrap().maker, "Testcam");
    assert!(db.find_lens_named(None, "70-200mm f/4", None).is_none());
}

fn crop_xml(parent: &str, calibration: &str) -> String {
    format!(
        r#"<lensdatabase><lens><maker>Test</maker><model>Test 50mm</model>{parent}
          <calibration {calibration}><distortion model="poly3" focal="50" k1="-0.01" /></calibration>
        </lens></lensdatabase>"#
    )
}

#[test]
fn tied_lens_matches_prefer_a_known_calibration_crop() {
    let name = spec_name([50.0, 50.0, 1.8, 1.8]);
    for (parent, unknown, known) in [
        ("", "", r#"cropfactor="1""#),
        ("<cropfactor>bad</cropfactor>", "", r#"cropfactor="1""#),
        ("<cropfactor>1</cropfactor>", r#"cropfactor="bad""#, ""),
        ("<cropfactor>1</cropfactor>", r#"cropfactor="bad""#, r#"cropfactor="1""#),
    ] {
        let calibration = |attributes: &str| format!(r#"<calibration {attributes}><distortion model="poly3" focal="50" k1="-0.01" /></calibration>"#);
        for (first, second) in [(unknown, known), (known, unknown)] {
            let xml = format!(
                "<lensdatabase><lens><maker>Test</maker><model>{name}</model>{parent}{}{}</lens></lensdatabase>",
                calibration(first),
                calibration(second),
            );
            let db = LensDb::parse(&xml).unwrap();
            assert_eq!(db.lenses.len(), 2);
            assert_eq!(db.lenses.iter().filter(|p| p.crop_factor.is_none()).count(), 1);
            for profile in [db.find_lens(None, &name, None), db.find_lens_named(None, &name, None)] {
                let profile = profile.unwrap();
                assert_eq!(profile.crop_factor, Some(1.0), "{parent}: {first}, {second}");
                assert!(profile.correction(&shot(50.0)).is_some());
            }
        }
    }
}

#[test]
fn a_higher_lens_score_still_wins_with_unknown_crop() {
    let mut db = db();
    let camera = db.cameras[0].clone();
    let mut unknown = db.lenses[0].clone();
    unknown.crop_factor = None;
    let mut known = unknown.clone();
    known.crop_factor = Some(1.0);
    known.mounts = vec!["Other Mount".into()];
    let name = unknown.models[0].clone();
    for lenses in [vec![unknown.clone(), known.clone()], vec![known, unknown]] {
        db.lenses = lenses;
        for profile in [db.find_lens(None, &name, Some(&camera)), db.find_lens_named(None, &name, Some(&camera))] {
            assert_eq!(profile.unwrap().crop_factor, None, "the better mount match outranks crop availability");
        }
    }
}

#[test]
fn unknown_calibration_crop_is_not_assumed_full_frame() {
    for parent in [
        "",
        "<cropfactor/>",
        "<cropfactor>bad</cropfactor>",
        "<cropfactor>NaN</cropfactor>",
        "<cropfactor>inf</cropfactor>",
        "<cropfactor>0</cropfactor>",
        "<cropfactor>-1</cropfactor>",
        "<cropfactor>0.049</cropfactor>",
        "<cropfactor>21</cropfactor>",
    ] {
        let db = LensDb::parse(&crop_xml(parent, "")).unwrap();
        assert_eq!(db.lenses[0].crop_factor, None, "{parent}");
        assert!(db.lenses[0].correction(&shot(50.0)).is_none(), "unknown calibration crop: {parent}");
    }
}

#[test]
fn invalid_calibration_override_does_not_inherit_parent_crop() {
    for value in ["", "bad", "NaN", "inf", "0", "-1", "0.049", "21"] {
        let db = LensDb::parse(&crop_xml("<cropfactor>1.5</cropfactor>", &format!(r#"cropfactor="{value}""#))).unwrap();
        assert_eq!(db.lenses[0].crop_factor, None, "{value}");
        assert!(db.lenses[0].correction(&shot(50.0)).is_none(), "invalid calibration override: {value}");
    }
}

#[test]
fn calibration_crop_inherits_only_when_omitted_and_accepts_valid_overrides() {
    let inherited = LensDb::parse(&crop_xml("<cropfactor>1.5</cropfactor>", "")).unwrap();
    assert_eq!(inherited.lenses[0].crop_factor, Some(1.5));
    assert!(inherited.lenses[0].correction(&shot(50.0)).is_some());
    for parent in ["", "<cropfactor>bad</cropfactor>", "<cropfactor>1.5</cropfactor>"] {
        for value in ["0.05", "1", "2", "20"] {
            let db = LensDb::parse(&crop_xml(parent, &format!(r#"cropfactor="{value}""#))).unwrap();
            assert_eq!(db.lenses[0].crop_factor, value.parse().ok());
            // With no shot crop the valid calibration supplies the scale, even at the range boundaries.
            assert!(db.lenses[0].correction(&Shot { crop_factor: None, ..shot(50.0) }).is_some());
        }
    }
}

#[test]
fn camera_crop_preserves_unknown_and_explicit_full_frame() {
    for (crop, expected) in [
        ("", None),
        ("bad", None),
        ("NaN", None),
        ("inf", None),
        ("0", None),
        ("-1", None),
        ("0.049", None),
        ("21", None),
        ("0.05", Some(0.05)),
        ("1", Some(1.0)),
        ("20", Some(20.0)),
    ] {
        let xml = format!(r#"<lensdatabase><camera><maker>Test</maker><model>Body</model><cropfactor>{crop}</cropfactor></camera></lensdatabase>"#);
        let db = LensDb::parse(&xml).unwrap();
        assert_eq!(db.cameras[0].crop_factor, expected, "{crop}");
    }
    let db = LensDb::parse("<lensdatabase><camera><maker>Test</maker><model>Body</model></camera></lensdatabase>").unwrap();
    assert_eq!(db.cameras[0].crop_factor, None);
}

#[test]
fn direct_profile_api_rejects_invalid_calibration_and_preserves_shot_fallback() {
    let mut profile = db().lenses[0].clone();
    for crop in [None, Some(f64::NAN), Some(f64::INFINITY), Some(0.0), Some(-1.0), Some(0.049), Some(21.0)] {
        profile.crop_factor = crop;
        assert!(profile.correction(&shot(24.0)).is_none(), "{crop:?}");
    }
    profile.crop_factor = Some(1.0);
    let expected = profile.correction(&shot(24.0)).unwrap();
    for crop in [None, Some(f64::NAN), Some(f64::INFINITY), Some(0.0), Some(-1.0)] {
        assert_eq!(profile.correction(&Shot { crop_factor: crop, ..shot(24.0) }).unwrap(), expected);
    }
}

#[test]
fn built_in_lens_matches_by_camera_mount_and_focal_range() {
    let xml = r#"<lensdatabase>
  <camera><maker>Canon</maker><model>Canon PowerShot S5 IS</model><model lang="en">PowerShot S5 IS</model><mount>canonS5</mount><cropfactor>6.0</cropfactor></camera>
  <lens><maker>Canon</maker><model>Canon PowerShot S5 IS &amp; compatibles</model><mount>canonS5</mount><cropfactor>6.0</cropfactor>
    <calibration><distortion model="poly3" focal="6" k1="0.01" /><distortion model="poly3" focal="72" k1="0.0" /></calibration></lens>
  <lens><maker>Canon</maker><model>Canon EF 50mm f/1.8</model><mount>Canon EF</mount>
    <calibration><distortion model="poly3" focal="50" k1="0.01" /></calibration></lens>
</lensdatabase>"#;
    let db = LensDb::parse(xml).unwrap();
    let cam = db.find_camera("Canon", "Canon PowerShot S5 IS");
    assert!(cam.is_some());
    assert!(db.find_camera("Canon", "PowerShot S5 IS").is_some());
    let l = db.find_lens(None, "6.0-72.0 mm f/2.7-3.5", cam).unwrap();
    assert_eq!(l.mounts, ["canonS5"]);
    assert!(db.find_lens(None, "6.0-72.0 mm f/2.7-3.5", None).is_none());
    // a file with no make still finds the camera by its full model name
    assert!(db.find_camera("", "Canon PowerShot S5 IS").is_some());
    // the exact-name lookup never falls back to the camera's mount
    assert!(db.find_lens_named(None, "6.0-72.0 mm f/2.7-3.5", cam).is_none());
    let wrong_mount = "Canon EF 50mm f/1.8";
    assert!(db.find_lens_named(None, wrong_mount, None).is_some());
    assert!(db.find_lens_named(None, wrong_mount, cam).is_none());
    assert!(db.find_lens(None, wrong_mount, cam).is_none());
    // a focal length that overflows to infinity is ignored, not taken as an unbounded range
    let huge = format!("6.0-{}9 mm f/2.7-3.5", "9".repeat(400));
    assert_eq!(db.find_lens(None, &huge, cam).unwrap().mounts, ["canonS5"]);
    assert_eq!(exif_focal_range(&tokens(&huge)), Some((6.0, 6.0)));
}

/// A file that names no lens gets its camera's built-in lens, and only a camera with a fixed lens has one: on a
/// body's mount a lone profile is some lens, not the lens (#3855).
#[test]
fn a_built_in_lens_needs_a_fixed_lens_camera() {
    let xml = r#"<lensdatabase>
  <camera><maker>Testcam</maker><model>Testcam Compact C1</model><mount>testcamC1</mount><cropfactor>2.7</cropfactor></camera>
  <camera><maker>Testcam</maker><model>TC-K</model><mount>Testcam K</mount><cropfactor>1</cropfactor></camera>
  <camera><maker>Testcam</maker><model>TC-0</model><cropfactor>1</cropfactor></camera>
  <lens><maker>Testcam</maker><model>Testcam Compact C1 &amp; compatibles</model><model lang="en">fixed lens</model>
    <mount>testcamC1</mount><cropfactor>2.7</cropfactor>
    <calibration><distortion model="poly3" focal="8.8" k1="-0.03" /><distortion model="poly3" focal="36.8" k1="0.004" /></calibration></lens>
  <lens><maker>Otherlens</maker><model>Otherlens Makro 2/100</model><mount>Testcam K</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="100" k1="0.002" /></calibration></lens>
</lensdatabase>"#;
    let mut db = LensDb::parse(xml).unwrap();
    let cam = |model: &str| db.find_camera("Testcam", model).cloned().unwrap();
    let (compact, body, mountless) = (cam("Testcam Compact C1"), cam("TC-K"), cam("TC-0"));
    assert_eq!(db.find_built_in_lens("", &compact).unwrap().mounts, ["testcamC1"]);
    assert_eq!(db.find_built_in_lens("8.8-36.8mm f/1.8-2.8", &compact).unwrap().mounts, ["testcamC1"]);
    assert!(db.find_built_in_lens("", &body).is_none(), "any lens of the mount could be on a body");
    assert!(db.find_built_in_lens("100mm f/2", &body).is_none());
    assert!(db.find_built_in_lens("", &mountless).is_none());
    let mut cased = db.clone();
    cased.lenses[0].mounts = vec!["TestcamC1".into()];
    assert!(cased.find_built_in_lens("8.8-36.8mm f/1.8-2.8", &compact).is_none(), "mount identity is case sensitive");
    // nor does such a profile make the camera's own ambiguous
    cased.lenses.push(db.lenses[0].clone());
    assert_eq!(cased.find_built_in_lens("8.8-36.8mm f/1.8-2.8", &compact).unwrap().mounts, ["testcamC1"]);
    // a profile named by focal length has to name the whole specification, whatever number its camera has
    for (name, found) in [
        ("Testcam C 1 8.8-36.8 mm f/1.8-2.8", true),
        ("Testcam 8.8-36.8mm f/1.8-2.8 & compatibles", true),
        ("Testcam 8.8-36.8mm f/1.8-4", false),
        ("Testcam 4-8.8-36.8mm f/1.8-2.8", false),
        ("Testcam 36.8mm f/1.8-2.8", false),
        ("Testcam C1 8.8 - 36.8 mm f/1.8 - 2.8", true),
        ("Testcam C1 8.8  -  36.8  mm f/1.8-2.8", true),
        ("Testcam C1 - 8.8-36.8mm f/1.8-2.8", true),
        ("Testcam 8.8-36.8mm f/1.8-2.8 - compatibles", true),
        ("Testcam 4 - 8.8-36.8mm f/1.8-2.8", false),
        ("Testcam 4 mm - 8.8-36.8 mm f/1.8-2.8", false),
    ] {
        let mut named = db.clone();
        named.lenses[0].models = vec![name.into()];
        assert_eq!(named.find_built_in_lens("8.8-36.8mm f/1.8-2.8", &compact).is_some(), found, "{name}");
        assert!(named.find_built_in_lens("", &compact).is_some(), "no specification, one profile: {name}");
    }
    // a second profile on the compact's mount (the lens with a converter): the focal range picks, and nothing does without it
    let mut converter = db.lenses[0].clone();
    converter.models = vec!["Testcam Compact C1 with tele converter".into()];
    converter.distortion = vec![(62.0, converter.distortion[0].1)];
    db.lenses.push(converter);
    assert_eq!(db.find_built_in_lens("8.8-36.8mm f/1.8-2.8", &compact).unwrap().models[0], "Testcam Compact C1 & compatibles");
    assert!(db.find_built_in_lens("", &compact).is_none());
    // a converter calibrated at the lens's own focal lengths fits the range as well: ambiguous, in either order
    let n = db.lenses.len();
    db.lenses[n - 1].distortion = db.lenses[0].distortion.clone();
    assert!(db.find_built_in_lens("8.8-36.8mm f/1.8-2.8", &compact).is_none());
    db.lenses.swap(0, n - 1);
    assert!(db.find_built_in_lens("8.8-36.8mm f/1.8-2.8", &compact).is_none());
}

/// A lens the database does not know by name, on a body whose lens can be changed, gets no profile: the few profiles
/// on the mount named without a focal length (converters) are not its lens, however well their focal lengths fit (#6058).
#[test]
fn an_unknown_lens_on_a_body_gets_no_profile() {
    let xml = r#"<lensdatabase>
  <camera><maker>Sony</maker><model>ILCE-7RM2</model><mount>Sony E</mount><cropfactor>1</cropfactor></camera>
  <lens><maker>Sony</maker><model>Sony VCL-ECF1 fisheye converter</model><type>equisolid</type><mount>Sony E</mount><cropfactor>1.5</cropfactor>
    <calibration><distortion model="poly3" focal="10" k1="0.02" /></calibration></lens>
  <lens><maker>Sony</maker><model>Sony VCL-ECU1 ultra wide converter</model><mount>Sony E</mount><cropfactor>1.5</cropfactor>
    <calibration><distortion model="poly3" focal="12" k1="-0.03" /></calibration></lens>
  <lens><maker>Zeiss</maker><model>Touit 2.8/12</model><mount>Sony E</mount><cropfactor>1.5</cropfactor>
    <calibration><distortion model="poly3" focal="12" k1="-0.01" /></calibration></lens>
  <lens><maker>Sony</maker><model>FE 16-35mm F2.8 GM</model><mount>Sony E</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="16" k1="-0.02" /><distortion model="poly3" focal="35" k1="0.01" /></calibration></lens>
</lensdatabase>"#;
    let db = LensDb::parse(xml).unwrap();
    let body = db.find_camera("Sony", "ILCE-7RM2");
    assert!(body.is_some());
    assert!(db.find_lens(None, "FE 16-35mm F2.8 GM", body).is_some(), "a lens the database names is still found");
    for unknown in ["FE 12-24mm F2.8 GM", "8-15mm F4 OSS", "10-18mm F4 OSS"] {
        assert!(db.find_lens(None, unknown, body).is_none(), "{unknown}");
    }
}

#[test]
fn tied_built_in_lens_matches_prefer_a_known_calibration_crop() {
    let mut db = db();
    // a compact: only a camera with a fixed lens is matched by focal range (#6058)
    let mut cam = db.cameras[0].clone();
    cam.mount = "testcamCompact".into();
    let mut unknown = db.lenses[0].clone();
    unknown.models = vec!["Testcam Compact".into()];
    unknown.mounts = vec![cam.mount.clone()];
    unknown.crop_factor = None;
    let mut known = unknown.clone();
    known.crop_factor = Some(1.5);
    for lenses in [vec![unknown.clone(), known.clone()], vec![known, unknown]] {
        db.lenses = lenses;
        let lens = db.find_lens(None, "24-70 mm f/2.8", Some(&cam)).unwrap();
        assert_eq!(lens.crop_factor, Some(1.5), "an exact focal-range score tie prefers the known crop in either order");
        assert!(lens.correction(&shot(24.0)).is_some());
    }
}

#[test]
fn a_higher_built_in_lens_score_still_wins_with_unknown_crop() {
    let mut db = db();
    // a compact: only a camera with a fixed lens is matched by focal range (#6058)
    let mut cam = db.cameras[0].clone();
    cam.mount = "testcamCompact".into();
    let mut unknown = db.lenses[0].clone();
    unknown.models = vec!["Testcam Compact".into()];
    unknown.mounts = vec![cam.mount.clone()];
    unknown.crop_factor = None;
    unknown.tca.clear();
    unknown.vignetting.clear();
    let mut known = unknown.clone();
    known.crop_factor = Some(1.5);
    known.distortion[1].0 = 100.0;
    for lenses in [vec![unknown.clone(), known.clone()], vec![known, unknown]] {
        db.lenses = lenses;
        let lens = db.find_lens(None, "24-70 mm f/2.8", Some(&cam)).unwrap();
        assert_eq!(lens.crop_factor, None, "the higher focal-range score remains the primary criterion in either order");
    }
}

/// A hand-edited or corrupt database may carry any number: infinities, NaN, enormous or negative
/// coefficients, absurd crop factors and aspect ratios. Whatever loads must give corrections that
/// are `None` or entirely finite, for any shot including nonsense ones; names of any shape find
/// nothing rather than panic.
#[test]
fn hostile_numbers_give_finite_corrections_or_none() {
    let values = ["inf", "-inf", "NaN", "1e300", "-1e300", "1e-300", "0", "-1", "1e6", "99999"];
    let mut cases = 0;
    for v in values {
        for xml in [
            format!(
                r#"<lens><maker>M</maker><model>M 1</model><cropfactor>{v}</cropfactor><aspect-ratio>{v}</aspect-ratio><calibration><distortion model="poly3" focal="24" k1="0.01"/><vignetting model="pa" focal="24" aperture="2.8" k1="-0.3"/></calibration></lens>"#
            ),
            format!(
                r#"<lens><maker>M</maker><model>M 1</model><calibration cropfactor="1" aspect-ratio="{v}"><distortion model="ptlens" focal="24" a="{v}" b="{v}" c="{v}"/><tca model="poly3" focal="24" vr="{v}" vb="{v}" cr="{v}" cb="{v}" br="{v}" bb="{v}"/></calibration></lens>"#
            ),
            format!(
                r#"<lens><maker>M</maker><model>M 1</model><cropfactor>1</cropfactor><calibration><distortion model="poly5" focal="{v}" k1="{v}" k2="{v}"/><distortion model="poly3" focal="50" k1="{v}"/><vignetting model="pa" focal="{v}" aperture="{v}" distance="{v}" k1="{v}" k2="{v}" k3="{v}"/><tca model="linear" focal="{v}" kr="{v}" kb="{v}"/></calibration></lens>"#
            ),
        ] {
            let Ok(db) = LensDb::parse(&format!("<lensdatabase>{xml}</lensdatabase>")) else { continue };
            for p in &db.lenses {
                for focal in [f64::NAN, f64::INFINITY, -1.0, 0.0, 1e-9, 8.0, 24.0, 50.0, 1e9] {
                    for (w, h) in [(0.0, 0.0), (1.0, 1.0), (2.0, 2.0), (6000.0, 4000.0), (1e9, 1.0), (f64::NAN, 10.0), (f64::INFINITY, 4000.0)] {
                        for aperture in [None, Some(f64::NAN), Some(-2.0), Some(0.0), Some(2.8), Some(1e9)] {
                            for crop in [None, Some(0.0), Some(f64::NAN), Some(-1.0), Some(1.5), Some(1e9)] {
                                let shot = Shot { focal, aperture, distance: Some(f64::NAN), crop_factor: crop, width: w, height: h };
                                cases += 1;
                                let Some(c) = p.correction(&shot) else { continue };
                                let planes =
                                    c.warp.iter().flat_map(|wp| wp.planes.iter().flatten().copied().chain([wp.radius, wp.center.x, wp.center.y]));
                                let vig =
                                    c.vignette.iter().flat_map(|vg| vg.k.coefficients().into_iter().chain([vg.radius, vg.center.x, vg.center.y]));
                                assert!(planes.chain(vig).all(f64::is_finite), "{v}: focal {focal} {w}x{h} {aperture:?} {crop:?}");
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(cases > 1000);

    let db = db();
    let long = "x".repeat(100_000);
    for s in ["", " ", "\t\n", "\0", "ß İ ǅ", "....", "1.2.3.4mm", "-mm", long.as_str()] {
        let _ = db.find_camera(s, s);
        let _ = db.find_lens(Some(s), s, db.cameras.first());
        let _ = db.find_lens(None, s, None);
    }
    assert!(db.find_camera("", "").is_none());
    assert!(db.find_lens(None, "  ", None).is_none());
}

#[test]
fn calibrations_past_the_shared_copy_budget_are_left_out() {
    let name = "x".repeat(400_000);
    let cal = "<calibration focal=\"50\"><distortion model=\"poly3\" focal=\"50\" k1=\"0.01\"/></calibration>";
    let xml = format!("<lensdatabase><lens><maker>M</maker><model>{name}</model>{}</lens></lensdatabase>", cal.repeat(2000));
    let db = LensDb::parse(&xml).unwrap();
    assert!(!db.lenses.is_empty());
    assert!(db.lenses.len() * 400_000 <= MAX_PROFILE_COPY_BYTES);
}

/// Unusable calibrations (nothing to apply) are not copied or charged, so they can't use up the
/// budget a later usable one of the same lens needs.
#[test]
fn unusable_calibrations_do_not_spend_the_copy_budget() {
    let name = "x".repeat(8 << 20);
    let empty = "<calibration focal=\"50\"></calibration>";
    let good = "<calibration focal=\"50\"><distortion model=\"poly3\" focal=\"50\" k1=\"0.01\"/></calibration>";
    let xml = format!("<lensdatabase><lens><maker>M</maker><model>{name}</model>{}{good}</lens></lensdatabase>", empty.repeat(4));
    let db = LensDb::parse(&xml).unwrap();
    assert_eq!(db.lenses.len(), 1, "the usable calibration after the empty ones is kept");
}

/// Many tiny names cost their allocations, not only their bytes.
#[test]
fn many_tiny_names_are_charged_their_allocations() {
    let models = "<model>a</model>".repeat(400_000);
    let good = "<calibration focal=\"50\"><distortion model=\"poly3\" focal=\"50\" k1=\"0.01\"/></calibration>";
    let xml = format!("<lensdatabase><lens><maker>M</maker>{models}{good}{good}{good}{good}</lens></lensdatabase>");
    let db = LensDb::parse(&xml).unwrap();
    let names: usize = db.lenses.iter().map(|p| p.models.len()).sum();
    assert!(db.lenses.len() < 4 && names * std::mem::size_of::<String>() <= MAX_PROFILE_COPY_BYTES, "{} profiles", db.lenses.len());
}

#[cfg(unix)]
#[test]
fn load_dir_refuses_a_non_regular_xml_entry() {
    let dir = std::env::temp_dir().join(format!("lensdb-test-dev-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    std::os::unix::fs::symlink("/dev/zero", dir.join("z.xml")).unwrap();
    let (db, errs) = LensDb::load_dir(&dir).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(db.is_empty());
    assert_eq!(errs.len(), 1, "{errs:?}");
}

/// A FIFO named `*.xml` is refused without opening it: opening a FIFO for reading blocks until a writer appears.
#[cfg(unix)]
#[test]
fn load_dir_refuses_a_fifo_without_blocking() {
    let dir = std::env::temp_dir().join(format!("lensdb-test-fifo-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let fifo = dir.join("f.xml");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status().is_ok_and(|s| s.success());
    if !made {
        std::fs::remove_dir_all(&dir).unwrap();
        return;
    }
    // Also exercise the open itself, as if a FIFO replaced an ordinary
    // file between the pathname and handle checks.
    let path = fifo.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(open_profile(&path).unwrap().metadata().unwrap().is_file());
    });
    let result = rx.recv_timeout(std::time::Duration::from_secs(5));
    if result.is_err() {
        use std::os::unix::fs::OpenOptionsExt;
        let _ = std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&fifo);
    }
    assert!(!result.expect("waited for a FIFO writer"));
    let (db, errs) = LensDb::load_dir(&dir).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(db.is_empty());
    assert_eq!(errs.len(), 1, "{errs:?}");
}

#[test]
fn teleconverter_combo_does_not_inherit_base_profile() {
    // The database has only the bare 400 mm profile. A teleconverter combo is a
    // different optical system, so find_lens must not return the base profile --
    // not even when the converter is a digit-free suffix such as "Z TC".
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<lensdatabase version="2">
  <lens>
    <maker>Nikon</maker>
    <model>NIKKOR Z 400mm f/4.5 VR S</model>
    <mount>Z</mount>
    <calibration>
      <distortion model="poly3" focal="400" k1="0.001" />
    </calibration>
  </lens>
</lensdatabase>"#;
    let db = LensDb::parse(xml).unwrap();
    assert!(db.find_lens(Some("Nikon"), "NIKKOR Z 400mm f/4.5 VR S", None).is_some(), "the base profile matches its own name");
    // A digit-free teleconverter suffix must not inherit the 400 mm profile:
    // name_score finds every base-profile number token present and would score 0.78.
    assert!(db.find_lens(Some("Nikon"), "NIKKOR Z 400mm f/4.5 VR S Z TC", None).is_none(), "teleconverter combos do not inherit the base profile");
    // A converter factor ("1.4") is a numeric token the base profile lacks, so the
    // combo matches nothing either.
    assert!(
        db.find_lens(Some("Nikon"), "NIKKOR Z 400mm f/4.5 VR S Z TC-1.4x", None).is_none(),
        "teleconverter combos do not inherit the base profile",
    );
}

/// lensfun's `<mount>` records say which other mounts' lenses fit a body (an EF-S body takes EF and, adapted, M42
/// lenses); the records and the cameras using them can be in different files.
#[test]
fn mount_records_list_the_mounts_whose_lenses_fit() {
    let mut db = LensDb::parse(
        r#"<lensdatabase><mount><name>Canon EF-S</name><compat>Canon EF</compat><compat>M42</compat></mount>
        <mount><name>Canon EF</name><compat>M42</compat></mount></lensdatabase>"#,
    )
    .unwrap();
    db.extend(
        LensDb::parse(r#"<lensdatabase><mount><name>canon ef-s</name><compat>M42</compat><compat>T2</compat></mount></lensdatabase>"#).unwrap(),
    );
    assert_eq!(db.mounts_fitting("Canon EF-S"), ["Canon EF-S", "Canon EF", "M42", "T2"], "its own first, each once");
    assert_eq!(db.mounts_fitting("Canon EF"), ["Canon EF", "M42"]);
    assert_eq!(db.mounts_fitting("Sony E"), ["Sony E"], "no record: its own only");
}

/// `<mount><compat>` chains are followed transitively, and cycles terminate with each mount listed once (#7747).
#[test]
fn mount_records_follow_transitive_compat_and_cycles() {
    let db = LensDb::parse(
        r#"<lensdatabase>
          <mount><name>Nikon Z</name><compat>Nikon F AF</compat></mount>
          <mount><name>Nikon F AF</name><compat>Nikon F</compat></mount>
          <mount><name>Mount A</name><compat>Mount B</compat></mount>
          <mount><name>Mount B</name><compat>mount a</compat><compat>Mount C</compat></mount>
        </lensdatabase>"#,
    )
    .unwrap();
    assert_eq!(db.mounts_fitting("Nikon Z"), ["Nikon Z", "Nikon F AF", "Nikon F"]);
    assert_eq!(db.mounts_fitting("Mount A"), ["Mount A", "Mount B", "Mount C"]);
    assert_eq!(db.mounts_fitting("Mount B"), ["Mount B", "mount a", "Mount C"]);
}

/// A body's compatible mounts (direct and transitive) outrank unrelated mounts, and an exact mount still outranks a
/// compatible one on an equal name score; a fixed-lens compact never accepts another mount even through `<compat>`
/// (#7747).
#[test]
fn compatible_mounts_outrank_unrelated_mounts_and_yield_to_exact_mounts() {
    let xml = r#"<lensdatabase>
      <mount><name>Nikon Z</name><compat>Nikon F AF</compat></mount>
      <mount><name>Nikon F AF</name><compat>Nikon F</compat></mount>
      <mount><name>compactZ</name><compat>Nikon F AF</compat></mount>
      <camera><maker>Nikon</maker><model>NIKON Z 6</model><mount>Nikon Z</mount><cropfactor>1</cropfactor></camera>
      <camera><maker>Testcam</maker><model>Compact Z</model><mount>compactZ</mount><cropfactor>2.7</cropfactor></camera>
      <lens><maker>Tamron</maker><model>Tamron SP 70-200mm f/2.8 Di VC USD</model><mount>Canon EF</mount><cropfactor>1</cropfactor>
        <calibration><distortion model="poly3" focal="70" k1="-0.01" /></calibration></lens>
      <lens><maker>Tamron</maker><model>Tamron SP 70-200mm f/2.8 Di VC USD</model><mount>Nikon F AF</mount><cropfactor>1</cropfactor>
        <calibration><distortion model="poly3" focal="70" k1="-0.02" /></calibration></lens>
      <lens><maker>Testlens</maker><model>Testlens 50mm f/1.4</model><mount>Canon EF</mount><cropfactor>1</cropfactor>
        <calibration><distortion model="poly3" focal="50" k1="-0.01" /></calibration></lens>
      <lens><maker>Testlens</maker><model>Testlens 50mm f/1.4</model><mount>Nikon F</mount><cropfactor>1</cropfactor>
        <calibration><distortion model="poly3" focal="50" k1="-0.02" /></calibration></lens>
      <lens><maker>Tamron</maker><model>Tamron 28-75mm f/2.8</model><mount>Nikon F AF</mount><cropfactor>1</cropfactor>
        <calibration><distortion model="poly3" focal="28" k1="-0.01" /></calibration></lens>
      <lens><maker>Tamron</maker><model>Tamron 28-75mm f/2.8</model><mount>Nikon Z</mount><cropfactor>1</cropfactor>
        <calibration><distortion model="poly3" focal="28" k1="-0.02" /></calibration></lens>
    </lensdatabase>"#;
    let db = LensDb::parse(xml).unwrap();
    let nikon_z = db.find_camera("Nikon", "NIKON Z 6");
    assert!(nikon_z.is_some());
    assert_eq!(
        db.find_lens(Some("Tamron"), "Tamron SP 70-200mm f/2.8 Di VC USD", nikon_z).unwrap().mounts,
        ["Nikon F AF"],
        "direct compatible mount beats unrelated mount listed first",
    );
    assert_eq!(
        db.find_lens(Some("Testlens"), "Testlens 50mm f/1.4", nikon_z).unwrap().mounts,
        ["Nikon F"],
        "transitive compatible mount beats unrelated mount listed first",
    );
    assert_eq!(
        db.find_lens(Some("Tamron"), "Tamron 28-75mm f/2.8", nikon_z).unwrap().mounts,
        ["Nikon Z"],
        "exact mount beats compatible mount listed first",
    );
    let compact = db.find_camera("Testcam", "Compact Z");
    assert!(
        db.find_lens(Some("Tamron"), "Tamron SP 70-200mm f/2.8 Di VC USD", compact).is_none(),
        "a fixed-lens compact refuses non-exact mounts even with a compat record",
    );
}

/// Compatible-mount lenses keep their full name score instead of suffering the 0.8 mismatch penalty, so partial
/// token matches in `[0.60, 0.75)` still resolve on Nikon Z while unrelated mounts remain penalized (#7747).
#[test]
fn compatible_mount_lenses_match_partial_names_without_mismatch_penalty() {
    let xml = r#"<lensdatabase>
      <mount><name>Nikon Z</name><compat>Nikon F AF</compat></mount>
      <mount><name>Nikon F AF</name><compat>Nikon F</compat></mount>
      <camera><maker>Nikon</maker><model>NIKON Z 6</model><mount>Nikon Z</mount><cropfactor>1</cropfactor></camera>
      <lens><maker>Nikon</maker><model>Nikon AF-S Nikkor 50mm f/1.8G</model><mount>Nikon F AF</mount><cropfactor>1</cropfactor>
        <calibration><distortion model="poly3" focal="50" k1="-0.01" /></calibration></lens>
      <lens><maker>Nikon</maker><model>Nikon AI-S Nikkor 105mm f/2.5</model><mount>Nikon F</mount><cropfactor>1</cropfactor>
        <calibration><distortion model="poly3" focal="105" k1="-0.01" /></calibration></lens>
      <lens><maker>Canon</maker><model>Canon EF USM 85mm f/1.8</model><mount>Canon EF</mount><cropfactor>1</cropfactor>
        <calibration><distortion model="poly3" focal="85" k1="-0.01" /></calibration></lens>
    </lensdatabase>"#;
    let db = LensDb::parse(xml).unwrap();
    let nikon_z = db.find_camera("Nikon", "NIKON Z 6");
    // 5 of 8 non-maker tokens (0.625): would drop to 0.50 < 0.60 if penalized as mismatched
    assert_eq!(db.find_lens(Some("Nikon"), "50mm f/1.8G", nikon_z).unwrap().mounts, ["Nikon F AF"]);
    // 5 of 7 non-maker tokens (0.714): transitive compat avoids dropping to 0.571 < 0.60
    assert_eq!(db.find_lens(Some("Nikon"), "Nikkor 105mm f/2.5", nikon_z).unwrap().mounts, ["Nikon F"]);
    // 4 of 6 non-maker tokens (0.667): matches with no camera, but unrelated mount still drops to 0.533 < 0.60
    assert!(db.find_lens(Some("Canon"), "85mm f/1.8", None).is_some());
    assert!(db.find_lens(Some("Canon"), "85mm f/1.8", nikon_z).is_none());
}

/// The mount only settles equal name scores: the exact name on a compatible mount beats a partly matching name on the
/// camera's own mount (#7747).
#[test]
fn an_exact_name_on_a_compatible_mount_beats_a_partial_name_on_the_cameras_mount() {
    let db = LensDb::parse(
        r#"<lensdatabase>
      <mount><name>Nikon Z</name><compat>Nikon F AF</compat></mount>
      <camera><maker>Nikon</maker><model>NIKON Z 6</model><mount>Nikon Z</mount><cropfactor>1</cropfactor></camera>
      <lens><maker>Testlens</maker><model>Testlens 50mm f/1.4 VC Di</model><mount>Nikon Z</mount><cropfactor>1</cropfactor>
        <calibration><distortion model="poly3" focal="50" k1="-0.01" /></calibration></lens>
      <lens><maker>Testlens</maker><model>Testlens 50mm f/1.4 VC</model><mount>Nikon F AF</mount><cropfactor>1</cropfactor>
        <calibration><distortion model="poly3" focal="50" k1="-0.02" /></calibration></lens>
    </lensdatabase>"#,
    )
    .unwrap();
    let nikon_z = db.find_camera("Nikon", "NIKON Z 6");
    assert!(nikon_z.is_some());
    // the camera's own mount scores 5 of 6 words, more than an exact name would with the 0.8 mismatch penalty
    assert_eq!(db.find_lens(Some("Testlens"), "50mm f/1.4 VC", nikon_z).unwrap().mounts, ["Nikon F AF"]);
}

/// Original synthetic calibration with the steep wide-end curves seen on superzooms.
#[test]
fn wide_zoom_keeps_distortion_and_shading_at_both_apertures() {
    let db = LensDb::parse(
        r#"<lensdatabase><lens><maker>Testcam</maker><model>Wide zoom</model>
        <cropfactor>1</cropfactor><calibration>
        <distortion model="ptlens" focal="24" a="0.03" b="-0.12" c="0.10"/>
        <tca model="linear" focal="24" kr="1.0003" kb="0.9997"/>
        <vignetting model="pa" focal="24" aperture="4" k1="-0.8" k2="-0.3" k3="0.05"/>
        <vignetting model="pa" focal="24" aperture="8" k1="-0.25" k2="-0.35" k3="-0.5"/>
        </calibration></lens></lensdatabase>"#,
    )
    .unwrap();
    let profile = db.find_lens(None, "Wide zoom", None).unwrap();
    for aperture in [4.0, 5.6, 8.0] {
        let shot = Shot { aperture: Some(aperture), ..shot(24.0) };
        let lens = profile.correction(&shot).expect("both wide-end corrections were lost");
        let vignette = lens.vignette.expect("wide-end shading");
        for i in 0..=1024 {
            let r = f64::from(i) / 1024.0;
            let attenuation = profile.vignetting_attenuation(shot.focal, shot.aperture, None, r).unwrap();
            let expected = 1.0 / attenuation.max(0.05);
            assert!((vignette.gain_at_radius_squared(r * r) / expected - 1.0).abs() <= MAX_VIGNETTE_ERROR);
        }
        let warp = lens.warp.expect("wide-end distortion and lateral CA");
        // the red plane reads a hair past the frame, so every plane is zoomed in by the one the planes need most
        let z = (0..3).map(|ch| model_fill_zoom(profile, shot.focal, 6000.0, 4000.0, 2000.0, ch)).fold(1.0, f64::max);
        for ch in 0..3 {
            for i in 0..=1024 {
                let r = f64::from(i) / 1024.0;
                let rl = r * 3.25_f64.sqrt() / z;
                let d = profile.distortion_ratio(shot.focal, rl);
                let expected = r / z * d * profile.tca_ratio(shot.focal, ch, rl * d);
                let [k0, k1, k2, k3, ..] = warp.planes[ch];
                let r2 = r * r;
                let actual = r * (k0 + r2 * (k1 + r2 * (k2 + r2 * k3)));
                assert!((expected - actual).abs() <= MAX_WARP_ERROR);
            }
        }
    }
}

/// Two made-up barrel lenses with the same fit error: only the one removing far more displacement is worth it.
#[test]
fn warp_error_limit_scales_with_the_distortion_removed() {
    let db = LensDb::parse(
        r#"<lensdatabase><lens><maker>Testcam</maker><model>Strong zoom</model>
        <cropfactor>1</cropfactor><calibration>
        <distortion model="ptlens" focal="24" a="0.08" b="-0.2" c="0.17"/>
        </calibration></lens>
        <lens><maker>Testcam</maker><model>Weak zoom</model>
        <cropfactor>1</cropfactor><calibration>
        <distortion model="ptlens" focal="24" a="0.08" b="-0.23" c="0.17"/>
        </calibration></lens></lensdatabase>"#,
    )
    .unwrap();
    let strong = db.find_lens(None, "Strong zoom", None).unwrap();
    let warp = strong.correction(&shot(24.0)).and_then(|lens| lens.warp).expect("strong distortion");
    // the warp is zoomed in to fill the frame: compare it with the model zoomed the same way, and measure the
    // distortion removed on the profile before the zoom
    let z = model_fill_zoom(strong, 24.0, 6000.0, 4000.0, 2000.0, 1);
    assert!(z > 1.0, "the strong profile stretches the corner: zoom {z}");
    let (mut worst, mut removed) = (0.0_f64, 0.0_f64);
    for i in 0..=1024 {
        let r = f64::from(i) / 1024.0;
        let unzoomed = r * strong.distortion_ratio(24.0, r * 3.25_f64.sqrt());
        let expected = r / z * strong.distortion_ratio(24.0, r * 3.25_f64.sqrt() / z);
        let [k0, k1, k2, k3, ..] = warp.planes[1];
        let r2 = r * r;
        let actual = r * (k0 + r2 * (k1 + r2 * (k2 + r2 * k3)));
        worst = worst.max((expected - actual).abs());
        removed = removed.max((unzoomed - r).abs());
    }
    assert!(worst < removed / 10.0, "error {worst} against {removed} removed");
    let weak = db.find_lens(None, "Weak zoom", None).unwrap();
    assert!(weak.correction(&shot(24.0)).and_then(|lens| lens.warp).is_none(), "weak distortion");
}

/// One plane needing the reweighted fit must not leave the others on plain least squares: the planes would then
/// differ by more than the calibrated lateral CA.
#[test]
fn colour_planes_share_one_warp_fit_method() {
    let db = LensDb::parse(
        r#"<lensdatabase><lens><maker>Testcam</maker><model>Wide zoom</model>
        <cropfactor>1</cropfactor><calibration>
        <distortion model="ptlens" focal="24" a="0.0261903" b="-0.1047612" c="0.087301"/>
        <tca model="linear" focal="24" kr="1.0003" kb="0.9997"/>
        </calibration></lens></lensdatabase>"#,
    )
    .unwrap();
    let profile = db.find_lens(None, "Wide zoom", None).unwrap();
    let warp = profile.correction(&shot(24.0)).and_then(|lens| lens.warp).expect("distortion and lateral CA");
    let displacement = |ch: usize, r: f64| {
        let [k0, k1, k2, k3, ..] = warp.planes[ch];
        let r2 = r * r;
        r * (k0 + r2 * (k1 + r2 * (k2 + r2 * k3)))
    };
    let worst = |ch: usize, scale: f64| {
        (0..=1024).map(|i| f64::from(i) / 1024.0).map(|r| (displacement(ch, r) - scale * displacement(1, r)).abs()).fold(0.0, f64::max)
    };
    assert!(worst(0, 1.0003) < 0.0001, "red follows green by the calibrated CA");
    assert!(worst(2, 0.9997) < 0.0001, "blue follows green by the calibrated CA");
}
