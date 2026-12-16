//! Find Film Defects: dust, hairs and scratches on a film scan become ordinary heal spots.

use lightcraft_geom::Orientation;
use serde_json::json;

use crate::{PhotoId, Session};

const W: usize = 640;
const H: usize = 480;

/// Where the specks of the scan are, and a scratch's ends.
const SPECKS: [(f32, f32); 2] = [(150.0, 330.0), (480.0, 110.0)];
const SCRATCH: [(f32, f32); 2] = [(250.0, 150.0), (400.0, 330.0)];

/// A scan of a negative: an orange-masked gradient with grain, dark neutral specks and a scratch.
fn scan(defects: bool) -> Vec<u8> {
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        ((state >> 40) as f32 + 0.5) / (1u64 << 24) as f32
    };
    let dist = |x: f32, y: f32| {
        let (dx, dy) = (SCRATCH[1].0 - SCRATCH[0].0, SCRATCH[1].1 - SCRATCH[0].1);
        let t = (((x - SCRATCH[0].0) * dx + (y - SCRATCH[0].1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        (x - SCRATCH[0].0 - t * dx).hypot(y - SCRATCH[0].1 - t * dy)
    };
    let mut data = Vec::with_capacity(W * H);
    for i in 0..W * H {
        let (x, y) = ((i % W) as f32 + 0.5, (i / W) as f32 + 0.5);
        let mut dark = 0.0f32;
        for (cx, cy) in SPECKS.iter().filter(|_| defects).copied() {
            dark = dark.max((5.0 - (x - cx).hypot(y - cy)).clamp(0.0, 1.0));
        }
        if defects {
            dark = dark.max((2.5 - dist(x, y)).clamp(0.0, 1.0));
        }
        let base = 0.30 + 0.2 * (y / H as f32);
        let px: [f32; 3] = std::array::from_fn(|c| {
            let g = (next() + next() + next() + next() - 2.0) * 1.7; // about unit variance
            let v = base * [1.0, 0.8, 0.6][c] * (0.03 * g).exp() * (-dark).exp();
            let s = if v <= 0.003_130_8 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
            s * 255.0
        });
        data.push([px[0] as u8, px[1] as u8, px[2] as u8, 255]);
    }
    lightcraft_codecs::encode_png(
        &lightcraft_codecs::EncodeImage::rgba8(&lightcraft_raster::Rgba8 { width: W, height: H, data }),
        &Default::default(),
    )
    .unwrap()
}

fn session(tag: &str) -> (Session, PhotoId, std::path::PathBuf) {
    session_of(tag, true)
}

fn session_of(tag: &str, defects: bool) -> (Session, PhotoId, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("lc-film-defects-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("scan.png"), scan(defects)).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.join("scan.png").to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    s.execute("develop.negative", &json!({"on": true})).unwrap();
    (s, id, dir)
}

/// The summed difference between two renders of the same size.
fn difference(a: &lightcraft_raster::Rgba8, b: &lightcraft_raster::Rgba8) -> i64 {
    assert_eq!((a.width, a.height), (b.width, b.height));
    a.data.iter().zip(&b.data).map(|(p, q)| i64::from((i32::from(p[1]) - i32::from(q[1])).abs())).sum()
}

/// One run adds ordinary heal spots (dots and strokes) in one undo step, a second run adds none,
/// and a deleted spot is found again.
#[test]
fn film_defects_are_heal_spots_in_one_undo_step_and_a_rerun_adds_none() {
    let (mut s, id, dir) = session("undo");
    let before = s.develop_of(id).unwrap().spots.len();
    let steps = s.undo.len();
    let r = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250})).unwrap();
    let added = r["added"].as_u64().unwrap() as usize;
    assert!(added >= 3, "{r}");
    let d = s.develop_of(id).unwrap();
    assert_eq!(d.spots.len(), before + added);
    assert!(d.spots.iter().all(|sp| sp.mode == lightcraft_develop::SpotMode::Heal && sp.source_offset.is_some()));
    assert!(d.spots.iter().any(|sp| sp.points.len() == 1) && d.spots.iter().any(|sp| sp.points.len() > 1), "dots and strokes");
    assert_eq!(s.undo.len(), steps + 1, "one undo step");
    let again = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250})).unwrap();
    assert_eq!(again["added"], 0, "{again}");
    s.execute("spot.delete", &json!({"index": before})).unwrap();
    let third = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250})).unwrap();
    assert!(third["added"].as_u64().unwrap() >= 1, "{third}");
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.develop_of(id).unwrap().spots.len(), before);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The healed positive is closer to the same scan without defects than the unhealed one, wherever
/// the photo is turned and cropped: the spots sit on the defects.
#[test]
fn findings_heal_the_defects_after_orientation_crop_and_straighten() {
    for (orientation, rect, angle) in [
        (Orientation::Normal, [0.0, 0.0, 1.0, 1.0], 0.0),
        (Orientation::Rotate90, [0.2, 0.2, 0.8, 0.8], 0.0),
        (Orientation::FlipH, [0.2, 0.2, 0.8, 0.8], 3.0),
        (Orientation::Transverse, [0.15, 0.25, 0.85, 0.75], -2.0),
    ] {
        let render = |s: &mut Session, id: PhotoId| {
            let mut d = (*s.develop_of(id).unwrap()).clone();
            d.orientation = orientation;
            d.crop.geometry.rect = lightcraft_geom::Rect::new(rect[0], rect[1], rect[2], rect[3]);
            d.crop.geometry.angle = angle;
            s.set_develop(id, d, "geometry").unwrap();
            s.render_now(id, 640, 640).unwrap().image
        };
        let (mut s, id, dir) = session("geometry");
        let (mut clean, cid, cdir) = session_of("clean", false);
        // (the twin converts with the same measurement, so the two differ only by the defects)
        let mut d = (*clean.develop_of(cid).unwrap()).clone();
        d.negative = s.develop_of(id).unwrap().negative.clone();
        clean.set_develop(cid, d, "negative").unwrap();
        let reference = render(&mut clean, cid);
        let before = difference(&render(&mut s, id), &reference);
        let r = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250})).unwrap();
        assert!(r["added"].as_u64().unwrap() >= 3, "{orientation:?}: {r}");
        let after = difference(&s.render_now(id, 640, 640).unwrap().image, &reference);
        assert!(after * 2 < before, "{orientation:?}: the distance to the clean scan went from {before} to {after}");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&cdir);
    }
}

/// An area limits the search to it, and `add: false` only reports.
#[test]
fn an_area_limits_the_search_and_add_false_changes_nothing() {
    let (mut s, id, dir) = session("area");
    let steps = s.undo.len();
    let r = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250, "add": false, "area": {"x0": 0.0, "y0": 0.0, "x1": 1.0, "y1": 0.3}})).unwrap();
    let n = r["spots"].as_array().unwrap().len();
    assert!(n == 1 && r["spots"][0]["y"].as_f64().unwrap() < 0.3, "only the speck at the top: {r}");
    let r = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250, "add": false, "area": [0.4, 0.4, 0.6, 0.6]})).unwrap();
    assert!(!r["spots"].as_array().unwrap().is_empty(), "{r}");
    assert_eq!(s.undo.len(), steps);
    assert!(s.develop_of(id).unwrap().spots.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Junk parameters are errors or defaults, never a panic.
#[test]
fn junk_parameters_do_not_panic() {
    let (mut s, _id, dir) = session("junk");
    for p in [
        json!({"sensitivity": "x"}),
        json!({"sensitivity": -1e308}),
        json!({"area": {"x0": 1.0}}),
        json!({"area": [0.5, 0.5, 0.5, 0.5]}),
        json!({"area": [1e300, -1e300, 5.0, 5.0]}),
        json!({"add": 3}),
        json!(null),
    ] {
        let _ = s.execute("spot.findFilmDefects", &p);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A TIFF's resolution tag, in either byte order and unit, gives the pixels per millimeter the search
/// scales its sizes by; a file that says nothing sensible gives none.
#[test]
fn a_tiffs_resolution_tag_sets_the_scale() {
    let tiff = |little: bool, unit: u16, num: u32| {
        let w16 = |v: u16| if little { v.to_le_bytes() } else { v.to_be_bytes() };
        let w32 = |v: u32| if little { v.to_le_bytes() } else { v.to_be_bytes() };
        let mut b = if little { vec![0x49, 0x49, 42, 0] } else { vec![0x4d, 0x4d, 0, 42] };
        b.extend(w32(8));
        b.extend(w16(2));
        // XResolution at offset 38 (rational), then ResolutionUnit
        for (tag, ty, value) in [(282u16, 5u16, 38u32), (296, 3, u32::from(unit) << if little { 0 } else { 16 })] {
            b.extend(w16(tag));
            b.extend(w16(ty));
            b.extend(w32(1));
            b.extend(w32(value));
        }
        b.extend(w32(0));
        b.extend(w32(num));
        b.extend(w32(1));
        b
    };
    let dir = std::env::temp_dir().join(format!("lc-film-defects-tiff-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let read = |bytes: Vec<u8>| {
        let p = dir.join("a.tif");
        std::fs::write(&p, bytes).unwrap();
        super::super::cmd::film_defects::tiff_px_per_mm(&p.to_string_lossy())
    };
    let inch = read(tiff(true, 2, 6400)).unwrap();
    assert!((inch - 252.0).abs() < 0.5, "{inch}");
    assert_eq!(read(tiff(false, 2, 6400)), Some(inch), "big endian");
    let cm = read(tiff(true, 3, 2520)).unwrap();
    assert!((cm - 252.0).abs() < 0.5, "{cm}");
    assert_eq!(read(tiff(true, 2, 72)), None, "a screen resolution is not a scan's");
    assert_eq!(read(b"not a tiff at all".to_vec()), None);
    let _ = std::fs::remove_dir_all(&dir);
}
