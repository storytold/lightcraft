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
    if defects { scan_of(&SPECKS, true) } else { scan_of(&[], false) }
}

/// [`scan`] with the given specks, and the scratch when `scratch`.
fn scan_of(specks: &[(f32, f32)], scratch: bool) -> Vec<u8> {
    scan_depths(&specks.iter().map(|&(x, y)| (x, y, 1.0)).collect::<Vec<_>>(), scratch)
}

/// [`scan_of`] with a depth for each speck (1: fully dark).
fn scan_depths(specks: &[(f32, f32, f32)], scratch: bool) -> Vec<u8> {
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
        for (cx, cy, depth) in specks.iter().copied() {
            dark = dark.max((5.0 - (x - cx).hypot(y - cy)).clamp(0.0, 1.0) * depth);
        }
        if scratch {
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
    session_with(tag, scan(defects))
}

fn session_with(tag: &str, png: Vec<u8>) -> (Session, PhotoId, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("lc-film-defects-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("scan.png"), png).unwrap();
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
    // (the result has the shape of one that adds: nothing was refused by the spot area limit)
    assert!(r["added"] == 0 && r["overLimit"] == 0, "{r}");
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
    let tiff = |little: bool, unit: u16, num: u32, den: u32| {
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
        b.extend(w32(den));
        b
    };
    let dir = std::env::temp_dir().join(format!("lc-film-defects-tiff-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let read = |bytes: Vec<u8>| {
        let p = dir.join("a.tif");
        std::fs::write(&p, bytes).unwrap();
        super::super::cmd::film_defects::tiff_px_per_mm(&p.to_string_lossy())
    };
    let inch = read(tiff(true, 2, 6400, 1)).unwrap();
    assert!((inch - 252.0).abs() < 0.5, "{inch}");
    assert_eq!(read(tiff(false, 2, 6400, 1)), Some(inch), "big endian");
    let cm = read(tiff(true, 3, 2520, 1)).unwrap();
    assert!((cm - 252.0).abs() < 0.5, "{cm}");
    assert_eq!(read(tiff(true, 2, 72, 1)), None, "a screen resolution is not a scan's");
    for print in [240, 300, 600] {
        assert_eq!(read(tiff(true, 2, print, 1)), None, "{print} dpi is a print's resolution, not a scan's");
    }
    assert_eq!(read(tiff(true, 2, 6400, 0)), None, "a zero denominator states nothing, as a missing tag");
    assert_eq!(read(b"not a tiff at all".to_vec()), None);
    // a BigTIFF: 8-byte counts and offsets, and the rational in the entry itself
    let big_tiff = |little: bool| {
        let put = |b: &mut Vec<u8>, v: u64, n: usize| {
            let bytes = v.to_le_bytes();
            if little { b.extend(&bytes[..n]) } else { b.extend(bytes[..n].iter().rev()) }
        };
        let mut b = if little { vec![0x49, 0x49] } else { vec![0x4d, 0x4d] };
        for (v, n) in [(43, 2), (8, 2), (0, 2), (16, 8), (2, 8)] {
            put(&mut b, v, n);
        }
        for (v, n) in [(282, 2), (5, 2), (1, 8), (6400, 4), (1, 4), (296, 2), (3, 2), (1, 8), (2, 2), (0, 6)] {
            put(&mut b, v, n);
        }
        b
    };
    assert_eq!((read(big_tiff(true)), read(big_tiff(false))), (Some(inch), Some(inch)), "BigTIFF");
    let _ = std::fs::remove_dir_all(&dir);
}

/// With a geometry offset the area is the one the spots are reported in: a speck inside it is found
/// where the warp puts it, and the same area moved just past the speck finds none.
#[test]
fn an_area_follows_the_geometry_warp() {
    let (mut s, id, dir) = session("area-warp");
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.geometry.offset_x = 40.0;
    s.set_develop(id, d, "offset").unwrap();
    let all = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250, "add": false})).unwrap();
    let speck =
        all["spots"].as_array().unwrap().iter().find(|v| v["kind"] == "dot" && v["y"].as_f64().unwrap() > 0.5).expect("the speck in the lower left");
    let (x, y) = (speck["x"].as_f64().unwrap(), speck["y"].as_f64().unwrap());
    let around = |dx: f64| json!({"x0": x - 0.03 + dx, "y0": y - 0.03, "x1": x + 0.03 + dx, "y1": y + 0.03});
    let inside = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250, "add": false, "area": around(0.0)})).unwrap();
    let found = inside["spots"].as_array().unwrap();
    assert!(found.iter().any(|v| (v["x"].as_f64().unwrap() - x).abs() < 0.01 && (v["y"].as_f64().unwrap() - y).abs() < 0.01), "{inside}");
    assert!(
        found.iter().all(|v| (v["x"].as_f64().unwrap() - x).abs() <= 0.03 + 1e-9 && (v["y"].as_f64().unwrap() - y).abs() <= 0.03 + 1e-9),
        "{inside}"
    );
    let beside = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250, "add": false, "area": around(0.07)})).unwrap();
    assert!(beside["spots"].as_array().unwrap().iter().all(|v| (v["x"].as_f64().unwrap() - x).abs() > 0.02), "{beside}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Findings inside an existing spot do not count against the spot limit: with five specks, one of
/// them under an existing spot, a limit of four adds four spots and drops none.
#[test]
fn the_spot_limit_counts_what_is_added_not_what_is_found() {
    let specks = [(100.0, 100.0), (250.0, 120.0), (400.0, 200.0), (150.0, 350.0), (500.0, 400.0)];
    let (mut s, id, dir) = session_with("cap", scan_of(&specks, false));
    let plan = |s: &mut Session| super::super::cmd::film_defects::plan(s, &json!({"pxPerMm": 250}), "spot.findFilmDefects").unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let all = super::super::cmd::film_defects::run_capped(&plan(&mut s), &cancel, &|_, _| {}, 400).unwrap();
    assert_eq!(all.spots.len(), 5);
    let covered = &all.spots[0];
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.spots.push(lightcraft_develop::Spot {
        mode: lightcraft_develop::SpotMode::Heal,
        points: covered.points.clone(),
        size: 0.02,
        feather: 30.0,
        opacity: 100.0,
        source_offset: None,
    });
    s.set_develop(id, d, "spot").unwrap();
    let found = super::super::cmd::film_defects::run_capped(&plan(&mut s), &cancel, &|_, _| {}, 4).unwrap();
    assert_eq!((found.spots.len(), found.capped, found.duplicates), (4, 0, 1));
    let _ = std::fs::remove_dir_all(&dir);
}

/// An automatic Upright stored without its transform moves the spots as the renderer moves the picture.
#[test]
fn a_spot_follows_an_upright_that_is_not_solved_yet() {
    use crate::media::{DecodedSource, SourceRef};
    use lightcraft_develop::Upright;
    let (mut s, _id, dir) = session("upright");
    // wide bands tilted by 3 degrees, and a speck far from the center in the middle of one
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let (sx, sy) = (520.0f32, 122.7f32);
    let mut img = lightcraft_raster::Rgb32f::new(W, H);
    for (i, px) in img.data.iter_mut().enumerate() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let noise = (state >> 40) as f32 / (1u64 << 24) as f32 - 0.5;
        let (x, y) = ((i % W) as f32 + 0.5, (i / W) as f32 + 0.5);
        let band = ((y + x * 3f32.to_radians().tan()) / 100.0).floor() as i32 % 2;
        let dark = (5.0 - (x - sx).hypot(y - sy)).clamp(0.0, 1.0);
        let v = (if band == 0 { 0.3 } else { 0.42 }) * (0.08 * noise - dark).exp();
        *px = [v, 0.8 * v, 0.6 * v];
    }
    let mut plan = super::super::cmd::film_defects::plan(&mut s, &json!({"pxPerMm": 250, "sensitivity": 60}), "spot.findFilmDefects").unwrap();
    let mut settings = (*plan.settings).clone();
    let mut speck = |settings: &lightcraft_develop::DevelopSettings| {
        plan.settings = std::sync::Arc::new(settings.clone());
        plan.source = SourceRef::Loaded(Box::new(DecodedSource::new(std::sync::Arc::new(img.clone()), None)));
        let found = super::super::cmd::film_defects::run(&plan, &std::sync::atomic::AtomicBool::new(false), &|_, _| {}).unwrap();
        let near = |p: &lightcraft_geom::Point| (p.x - f64::from(sx) / W as f64).hypot(p.y - f64::from(sy) / H as f64);
        let dots = found.spots.iter().filter(|sp| sp.points.len() == 1).map(|sp| sp.points[0]);
        dots.min_by(|a, b| near(a).total_cmp(&near(b))).filter(|p| near(p) < 0.08).expect("the speck")
    };
    let off = speck(&settings);
    settings.geometry.upright = Upright::Level;
    settings.geometry.upright_transform = None;
    let unsolved = speck(&settings);
    let solved = lightcraft_pipeline::upright::resolve(&img, &lightcraft_pipeline::SourceInfo::default(), &settings).into_owned();
    let stored = speck(&solved);
    assert!((stored.x - off.x).hypot(stored.y - off.y) > 0.01, "the bands are leveled: {off:?} {stored:?}");
    assert!((unsolved.x - stored.x).hypot(unsolved.y - stored.y) < 1e-6, "{unsolved:?} {stored:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// In a picture that Geometry scales down, a spot shrinks with it and its source stays clear of it.
#[test]
fn a_spot_scales_with_the_geometry() {
    let (mut s, id, dir) = session("scale");
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.geometry.scale = 50.0;
    s.set_develop(id, d, "scale").unwrap();
    s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250})).unwrap();
    let d = s.develop_of(id).unwrap();
    assert!(!d.spots.is_empty());
    for sp in &d.spots {
        let o = sp.source_offset.unwrap();
        let away = (o.x * W as f64).hypot(o.y * H as f64);
        assert!(away >= 2.0 * sp.size * W as f64, "the source is {away} px away from a spot of radius {} px", sp.size * W as f64);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Geometry's Aspect stretches the picture one way: a spot grows with the stretch, whichever way its source lies, and
/// every speck still gets one.
#[test]
fn a_spot_covers_a_defect_that_aspect_stretches() {
    let specks = [(100.0, 100.0), (250.0, 120.0), (400.0, 200.0), (150.0, 350.0), (500.0, 400.0)];
    let (mut s, id, dir) = session_with("aspect", scan_of(&specks, false));
    let mut sizes = |aspect: f64| {
        let mut d = (*s.develop_of(id).unwrap()).clone();
        d.geometry.aspect = aspect;
        s.set_develop(id, d, "aspect").unwrap();
        let r = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250, "add": false})).unwrap();
        r["spots"].as_array().unwrap().iter().map(|v| v["size"].as_f64().unwrap()).collect::<Vec<_>>()
    };
    let (plain, stretched) = (sizes(0.0), sizes(100.0));
    assert_eq!((plain.len(), stretched.len()), (5, 5));
    assert!(plain.iter().zip(&stretched).all(|(a, b)| *b > 1.2 * a), "{plain:?} {stretched:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Geometry's Aspect makes a spot's circle reach further on the scan along the compressed direction: with two specks at any
/// distance from each other, no source reads a speck where the photo shows it, also one the detector refused.
#[test]
fn a_source_stays_off_other_defects_that_aspect_brings_closer() {
    use lightcraft_geom::Point;
    use lightcraft_pipeline::{geometry::Frame, spots};
    // pairs of specks, each a little further apart than the one before, side by side and one above the other
    let pairs: Vec<[(f32, f32); 2]> = (0..8)
        .flat_map(|i| {
            let (x, y, apart) = (60.0 + 75.0 * i as f32, 90.0, 24.0 + 4.0 * i as f32);
            [[(x, y), (x, y + apart)], [(x - 0.5 * apart, y + 200.0), (x + 0.5 * apart, y + 200.0)]]
        })
        .collect();
    let specks: Vec<(f32, f32)> = pairs.into_iter().flatten().collect();
    let (mut s, id, dir) = session_with("aspect-source", scan_of(&specks, false));
    for aspect in [100.0, -100.0] {
        let mut d = (*s.develop_of(id).unwrap()).clone();
        d.geometry.aspect = aspect;
        d.spots.clear();
        s.set_develop(id, d, "aspect").unwrap();
        s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250})).unwrap();
        let d = s.develop_of(id).unwrap();
        assert!(d.spots.len() > specks.len() / 2, "{aspect}: {} spots", d.spots.len());
        let frame = Frame::new(W, H, &d, false);
        let warp = frame.warp.as_ref().expect("aspect warps");
        // the edges of the specks, where the render shows them
        let dark: Vec<(f32, f32)> = specks
            .iter()
            .flat_map(|c| (0..16).map(move |k| (c, f64::from(k) / 16.0 * std::f64::consts::TAU)))
            .map(|(c, a)| warp.from_source(Point::new(f64::from(c.0) + 4.0 * a.cos(), f64::from(c.1) + 4.0 * a.sin())).unwrap())
            .map(|p| (p.x as f32, p.y as f32))
            .collect();
        for spot in &d.spots {
            let Some(l) = spots::layout(spot, &frame, W, H, frame.px_per_long(W)) else { continue };
            let ((x, y), (dx, dy)) = (l.pts[0], l.offset.unwrap());
            let near = dark.iter().map(|q| (q.0 - x - dx).hypot(q.1 - y - dy)).fold(f32::INFINITY, f32::min);
            assert!(near > l.r, "{aspect}: the source of ({x}, {y}) reaches a speck {near} px from its middle, radius {}", l.r);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Geometry can push a part of the scan out of the photo: a speck there gets no spot and does not use up the limit.
#[test]
fn a_speck_outside_the_photo_gets_no_spot() {
    let (mut s, id, dir) = session_with("outside", scan_of(&[(30.0, 240.0), (330.0, 250.0), (610.0, 230.0)], false));
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.geometry.scale = 150.0;
    s.set_develop(id, d, "scale").unwrap();
    let r = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250})).unwrap();
    assert_eq!((&r["added"], &r["capped"]), (&json!(1), &json!(0)), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The report counts findings, not the spots they take: a scratch of several spots that the limit leaves out is one, and so
/// is one that existing spots cover.
#[test]
fn the_report_counts_findings() {
    use super::super::cmd::film_defects::{plan, run_capped};
    let (mut s, _id, dir) = session_with("units", scan_of(&[], true));
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let params = json!({"pxPerMm": 250});
    let run = |s: &mut Session, max: usize| run_capped(&plan(s, &params, "spot.findFilmDefects").unwrap(), &cancel, &|_, _| {}, max).unwrap();
    let all = run(&mut s, 400);
    assert!(all.findings == 1 && all.spots.len() > 1, "one scratch, several spots: {}", all.spots.len());
    let none = run(&mut s, all.spots.len() - 1);
    assert_eq!((none.spots.len(), none.capped), (0, 1));
    s.execute("spot.findFilmDefects", &params).unwrap();
    let again = run(&mut s, 400);
    assert_eq!((again.spots.len(), again.duplicates, again.capped, again.unsourced), (0, 1, 0, 0));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A spot with no opacity heals nothing, so the speck under it is still found.
#[test]
fn a_transparent_spot_does_not_cover_a_defect() {
    let (mut s, id, dir) = session_with("transparent", scan_of(&[(250.0, 120.0)], false));
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.spots.push(lightcraft_develop::Spot { opacity: 0.0, ..spot_at(250.0, 120.0) });
    s.set_develop(id, d, "spot").unwrap();
    let r = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250})).unwrap();
    assert_eq!(r["added"], 1, "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A smart preview standing in for an offline original is refused rather than searched.
#[test]
fn a_smart_preview_is_not_searched() {
    use crate::media::{DecodedSource, SourceRef};
    let (mut s, _id, dir) = session("proxy");
    let mut plan = super::super::cmd::film_defects::plan(&mut s, &json!({}), "spot.findFilmDefects").unwrap();
    let proxy = DecodedSource { from_proxy: true, ..DecodedSource::new(std::sync::Arc::new(lightcraft_raster::Rgb32f::new(64, 48)), None) };
    plan.source = SourceRef::Loaded(Box::new(proxy));
    let e = super::super::cmd::film_defects::run(&plan, &std::sync::atomic::AtomicBool::new(false), &|_, _| {}).err().expect("refused");
    assert!(e.contains("reconnect"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An existing spot over the point `(x, y)` of the scan.
fn spot_at(x: f32, y: f32) -> lightcraft_develop::Spot {
    lightcraft_develop::Spot {
        mode: lightcraft_develop::SpotMode::Heal,
        points: vec![lightcraft_geom::Point::new(f64::from(x) / W as f64, f64::from(y) / H as f64)],
        size: 0.02,
        feather: 30.0,
        opacity: 100.0,
        source_offset: None,
    }
}

/// Findings outside the area are refused before the detector's cap: with a limit of four spots, sixteen
/// stronger specks just outside the area do not use up the findings, and the weaker one inside is added.
#[test]
fn findings_outside_the_area_do_not_use_up_the_cap() {
    // (8 pixels outside the edge of the area, apart from each other)
    let mut specks: Vec<(f32, f32, f32)> =
        (0..5).flat_map(|k| [(190.0 + 70.0 * k as f32, 112.0, 1.0), (190.0 + 70.0 * k as f32, 368.0, 1.0)]).collect();
    specks.extend((0..3).flat_map(|k| [(152.0, 180.0 + 60.0 * k as f32, 1.0), (488.0, 180.0 + 60.0 * k as f32, 1.0)]));
    specks.push((320.0, 240.0, 0.5));
    let (mut s, _id, dir) = session_with("cap-area", scan_depths(&specks, false));
    let area = json!({"pxPerMm": 250, "area": {"x0": 0.25, "y0": 0.25, "x1": 0.75, "y1": 0.75}});
    let plan = super::super::cmd::film_defects::plan(&mut s, &area, "spot.findFilmDefects").unwrap();
    let found = super::super::cmd::film_defects::run_capped(&plan, &std::sync::atomic::AtomicBool::new(false), &|_, _| {}, 4).unwrap();
    assert_eq!(found.spots.len(), 1, "the speck inside the area");
    let p = found.spots[0].points[0];
    assert!((p.x - 0.5).abs() < 0.01 && (p.y - 0.5).abs() < 0.01, "{p:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Findings under an existing spot are refused before the detector's cap: when the strongest ones
/// all have spots already, a weaker one without is still found.
#[test]
fn findings_under_existing_spots_do_not_use_up_the_cap() {
    let strong: Vec<(f32, f32)> = (0..8).map(|k| (80.0 + 70.0 * (k % 4) as f32, 90.0 + 90.0 * (k / 4) as f32)).collect();
    let mut specks: Vec<(f32, f32, f32)> = strong.iter().map(|&(x, y)| (x, y, 1.0)).collect();
    specks.push((500.0, 400.0, 0.5));
    let (mut s, id, dir) = session_with("cap-covered", scan_depths(&specks, false));
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.spots.extend(strong.iter().map(|&(x, y)| spot_at(x, y)));
    s.set_develop(id, d, "spots").unwrap();
    let plan = super::super::cmd::film_defects::plan(&mut s, &json!({"pxPerMm": 250}), "spot.findFilmDefects").unwrap();
    let found = super::super::cmd::film_defects::run_capped(&plan, &std::sync::atomic::AtomicBool::new(false), &|_, _| {}, 2).unwrap();
    assert_eq!((found.spots.len(), found.duplicates, found.capped), (1, 8, 0), "the uncovered speck");
    let p = found.spots[0].points[0];
    assert!((p.x - 500.0 / W as f64).abs() < 0.01 && (p.y - 400.0 / H as f64).abs() < 0.01, "{p:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The strongest findings of a run can all lack a source, however many they are: a weaker one that has one still gets the
/// spot, so a run that adds nothing left nothing to heal.
#[test]
fn findings_without_a_source_do_not_use_up_the_cap() {
    // (at half the reference resolution, whose widest scale does not join the row into one mark)
    // a row in a crop 32 pixels high: the sources have to lie along it, where each of the six in the middle meets another
    // speck; the two at each end are weaker and have room outward
    let specks: Vec<(f32, f32, f32)> = (0..10).map(|i| (150.0 + 28.0 * i as f32, 240.0, if (2..8).contains(&i) { 1.0 } else { 0.6 })).collect();
    let (mut s, id, dir) = session_with("cap-sources", scan_depths(&specks, false));
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.crop.geometry.rect = lightcraft_geom::Rect::new(0.0, 224.0 / H as f64, 1.0, 256.0 / H as f64);
    s.set_develop(id, d, "crop").unwrap();
    let plan = super::super::cmd::film_defects::plan(&mut s, &json!({"pxPerMm": 125}), "spot.findFilmDefects").unwrap();
    let found = super::super::cmd::film_defects::run_capped(&plan, &std::sync::atomic::AtomicBool::new(false), &|_, _| {}, 1).unwrap();
    assert!(found.unsourced > 4, "{} of {} without a source, {:?}", found.unsourced, found.findings, found.skipped);
    assert_eq!(found.spots.len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A scratch that crosses the edge of the area is healed only inside it.
#[test]
fn a_stroke_is_clipped_to_the_area() {
    let (mut s, id, dir) = session_with("clip", scan_of(&[], true));
    let r = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250, "area": {"x0": 0.5, "y0": 0.0, "x1": 1.0, "y1": 1.0}})).unwrap();
    assert!(r["added"].as_u64().unwrap() >= 1, "{r}");
    let points: Vec<_> = s.develop_of(id).unwrap().spots.iter().flat_map(|sp| sp.points.clone()).collect();
    assert!(points.iter().all(|p| p.x >= 0.5), "every point is inside the area: {points:?}");
    // (the scratch ends at x = 400 of 640)
    assert!(points.iter().any(|p| p.x > 0.6), "the part inside is healed: {points:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A scratch healed for part of its length is found again, and the rest of it gets spots from the edge
/// of the healed part on, wherever that edge lies in the strokes it is cut into.
#[test]
fn the_uncovered_end_of_a_healed_scratch_is_found() {
    let at = |t: f32| (SCRATCH[0].0 + (SCRATCH[1].0 - SCRATCH[0].0) * t, SCRATCH[0].1 + (SCRATCH[1].1 - SCRATCH[0].1) * t);
    let length = f64::from((SCRATCH[1].0 - SCRATCH[0].0).hypot(SCRATCH[1].1 - SCRATCH[0].1));
    let png = scan_of(&[], true);
    for end in [60, 65, 70, 75, 80, 85] {
        let (mut s, id, dir) = session_with("part", png.clone());
        let mut d = (*s.develop_of(id).unwrap()).clone();
        let mut healed = spot_at(0.0, 0.0);
        healed.points = (0..=end).map(|k| at(k as f32 / 100.0)).flat_map(|(x, y)| spot_at(x, y).points).collect();
        // where the healed part ends, along the scratch
        let edge = f64::from(end) / 100.0 + healed.size * W as f64 / length;
        d.spots.push(healed);
        s.set_develop(id, d, "spot").unwrap();
        s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250})).unwrap();
        let d = s.develop_of(id).unwrap();
        let along = |p: &lightcraft_geom::Point| (p.x * W as f64 - f64::from(SCRATCH[0].0)) / f64::from(SCRATCH[1].0 - SCRATCH[0].0);
        let added: Vec<f64> = d.spots[1..].iter().flat_map(|sp| sp.points.iter().map(along)).collect();
        let (first, last) = added.iter().fold((f64::INFINITY, 0.0f64), |(lo, hi), t| (lo.min(*t), hi.max(*t)));
        assert!((first - edge).abs() < 0.03 && last > 0.95, "healed up to {edge}: the new spots cover {first} to {last}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A scratch that crosses an area narrower than the gap between two of its points is healed there.
#[test]
fn a_stroke_across_a_very_narrow_area_leaves_a_dot_in_it() {
    let (mut s, id, dir) = session_with("strip", scan_of(&[], true));
    // an area between two neighboring scan coordinates holds no point a dot could have (searched first, while no spot covers the place)
    let between = json!({"pxPerMm": 250, "add": false, "area": {"x0": 0.500000015625, "y0": 0.0, "x1": 0.500000021875, "y1": 1.0}});
    assert_eq!(s.execute("spot.findFilmDefects", &between).unwrap()["spots"].as_array().unwrap().len(), 0);
    let (x0, x1) = (0.5001, 0.50013);
    s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250, "area": {"x0": x0, "y0": 0.0, "x1": x1, "y1": 1.0}})).unwrap();
    let points: Vec<_> = s.develop_of(id).unwrap().spots.iter().flat_map(|sp| sp.points.clone()).collect();
    assert!(!points.is_empty() && points.iter().all(|p| p.x >= x0 && p.x <= x1), "{points:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `area: "crop"` searches the crop as it is shown, which lies in the frame rotated by the straighten
/// angle, and not the same rectangle of the unrotated photo.
#[test]
fn the_crop_area_follows_the_straighten_angle() {
    let (angle, rect) = (30.0f64, [0.7, 0.4, 0.9, 0.6]);
    // the crop's corners in the photo: the rotated frame turned back about the center
    let back = lightcraft_geom::Affine::rotate_about(-angle.to_radians(), lightcraft_geom::Point::new(W as f64 / 2.0, H as f64 / 2.0));
    let at = |x: f64, y: f64| back.apply(lightcraft_geom::Point::new(x * W as f64, y * H as f64));
    let quad = [at(rect[0], rect[1]), at(rect[2], rect[1]), at(rect[2], rect[3]), at(rect[0], rect[3])];
    let in_quad = |x: f64, y: f64| {
        let side = |a: lightcraft_geom::Point, b: lightcraft_geom::Point| (b.x - a.x) * (y - a.y) - (b.y - a.y) * (x - a.x);
        let signs: Vec<bool> = (0..4).map(|i| side(quad[i], quad[(i + 1) % 4]) > 0.0).collect();
        signs.iter().all(|v| *v == signs[0])
    };
    let in_rect = |x: f64, y: f64| x >= rect[0] * W as f64 && x <= rect[2] * W as f64 && y >= rect[1] * H as f64 && y <= rect[3] * H as f64;
    // a speck in the crop and outside the same rectangle of the photo, and one the other way round
    let a = at((rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0);
    let b = (0.5 * (rect[0] + rect[2]) * W as f64, 0.5 * (rect[1] + rect[3]) * H as f64);
    assert!(in_quad(a.x, a.y) && !in_rect(a.x, a.y) && in_rect(b.0, b.1) && !in_quad(b.0, b.1), "{a:?} {b:?}");
    let specks = [(a.x as f32, a.y as f32), (b.0 as f32, b.1 as f32)];
    let (mut s, id, dir) = session_with("crop-area", scan_of(&specks, false));
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.crop.geometry.rect = lightcraft_geom::Rect::new(rect[0], rect[1], rect[2], rect[3]);
    d.crop.geometry.angle = angle;
    s.set_develop(id, d, "crop").unwrap();
    let found = |s: &mut Session, area: serde_json::Value, x: f64, y: f64| {
        let r = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250, "add": false, "area": area})).unwrap();
        r["spots"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| (v["x"].as_f64().unwrap() - x / W as f64).abs() < 0.01 && (v["y"].as_f64().unwrap() - y / H as f64).abs() < 0.01)
    };
    assert!(found(&mut s, json!("crop"), a.x, a.y), "the speck in the crop");
    assert!(!found(&mut s, json!("crop"), b.0, b.1), "the speck outside the crop");
    // the rectangle of the unrotated photo is the other way round
    assert!(!found(&mut s, json!(rect), a.x, a.y) && found(&mut s, json!(rect), b.0, b.1));
    // without a crop the whole scan is searched
    let (mut whole, _id, dir2) = session_with("crop-whole", scan_of(&specks, false));
    let n = |s: &mut Session, p: serde_json::Value| s.execute("spot.findFilmDefects", &p).unwrap()["spots"].as_array().unwrap().len();
    assert_eq!(n(&mut whole, json!({"pxPerMm": 250, "add": false, "area": "crop"})), 2);
    assert!(s.execute("spot.findFilmDefects", &json!({"area": "frame"})).is_err());
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

/// Specks just inside the edges of a straightened crop take their sources from inside it: the render
/// holds nothing past the crop, so a source there would repeat the pixels of its edge.
#[test]
fn a_source_stays_inside_the_crop() {
    use lightcraft_pipeline::{geometry::Frame, spots};
    let (angle, rect) = (8.0f64, [0.2, 0.2, 0.8, 0.8]);
    let back = lightcraft_geom::Affine::rotate_about(-angle.to_radians(), lightcraft_geom::Point::new(W as f64 / 2.0, H as f64 / 2.0));
    let (x0, y0, x1, y1) = (rect[0] * W as f64 + 12.0, rect[1] * H as f64 + 12.0, rect[2] * W as f64 - 12.0, rect[3] * H as f64 - 12.0);
    let along = |a: f64, b: f64, k: u32| a + (b - a) * f64::from(k) / 4.0;
    let edges = (1..4).flat_map(|k| [(along(x0, x1, k), y0), (along(x0, x1, k), y1), (x0, along(y0, y1, k)), (x1, along(y0, y1, k))]);
    let specks: Vec<(f32, f32)> = edges.map(|(x, y)| back.apply(lightcraft_geom::Point::new(x, y))).map(|p| (p.x as f32, p.y as f32)).collect();
    let (mut s, id, dir) = session_with("crop-source", scan_of(&specks, false));
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.crop.geometry.rect = lightcraft_geom::Rect::new(rect[0], rect[1], rect[2], rect[3]);
    d.crop.geometry.angle = angle;
    s.set_develop(id, d, "crop").unwrap();
    let r = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250, "area": "crop"})).unwrap();
    assert_eq!(r["added"], specks.len(), "every speck has a source inside the crop: {r}");
    let d = s.develop_of(id).unwrap();
    let frame = Frame::new(W, H, &d, true);
    let (w, h) = frame.fit(W, H);
    for spot in &d.spots {
        let l = spots::layout(spot, &frame, w, h, frame.px_per_long(w)).expect("a spot in the crop");
        let ((cx, cy), (dx, dy)) = (l.pts[0], l.offset.unwrap());
        for (x, y) in (l.by..l.by + l.bh).flat_map(|y| (l.bx..l.bx + l.bw).map(move |x| (x as f32 + 0.5, y as f32 + 0.5))) {
            if (x - cx).hypot(y - cy) < l.r {
                let (sx, sy) = (x + dx, y + dy);
                assert!(sx >= 0.0 && sy >= 0.0 && sx <= w as f32 && sy <= h as f32, "({x}, {y}) of {w} x {h} reads ({sx}, {sy})");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A run is refused while an interaction is open on the photo: its spots would be a preview that
/// Cancel drops and End commits under the interaction's label.
#[test]
fn find_film_defects_is_refused_during_an_interaction() {
    let (mut s, id, dir) = session("interaction");
    s.begin_interaction("Exposure").unwrap();
    let (serial, before, steps) = (s.interaction_serial(), s.develop_of(id).unwrap(), s.undo.len());
    let e = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250})).expect_err("refused");
    assert!(e.to_string().contains("being adjusted"), "{e}");
    assert!(s.interaction_serial() == serial && serial.is_some(), "the interaction is still open");
    assert_eq!((*s.develop_of(id).unwrap()).clone(), (*before).clone());
    assert!(s.develop_of(id).unwrap().spots.is_empty());
    assert_eq!(s.undo.len(), steps);
    // a report that adds nothing is not refused, and the run goes through once the interaction ends
    assert!(s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250, "add": false})).is_ok());
    s.end_interaction().unwrap();
    assert!(s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250})).unwrap()["added"].as_u64().unwrap() >= 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// With a warp that compresses the picture along an axis, a spot reaches further on the scan: a source near the edge does
/// not read the empty canvas past it.
#[test]
fn a_source_stays_on_the_scan_under_a_warp() {
    use lightcraft_pipeline::{geometry::Frame, spots};
    let along = |i: usize| 40.0 + 60.0 * i as f32;
    let sides = (0..7).flat_map(|i| [(25.0 + 5.0 * i as f32, along(i)), (W as f32 - 25.0 - 5.0 * i as f32, along(i))]);
    let ends = (2..9).flat_map(|i| [(along(i), 20.0 + 4.0 * i as f32), (along(i), H as f32 - 20.0 - 4.0 * i as f32)]);
    let specks: Vec<(f32, f32)> = sides.chain(ends).collect();
    let (mut s, id, dir) = session_with("warp-edge", scan_of(&specks, false));
    for aspect in [100.0, -100.0] {
        let mut d = (*s.develop_of(id).unwrap()).clone();
        d.geometry.aspect = aspect;
        d.spots.clear();
        s.set_develop(id, d, "aspect").unwrap();
        s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250})).unwrap();
        let d = s.develop_of(id).unwrap();
        assert!(d.spots.len() > 5, "{aspect}: {} spots", d.spots.len());
        let frame = Frame::new(W, H, &d, false);
        let warp = frame.warp.as_ref().expect("aspect warps");
        for l in d.spots.iter().filter_map(|spot| spots::layout(spot, &frame, W, H, frame.px_per_long(W))) {
            let ((x, y), (dx, dy)) = (l.pts[0], l.offset.unwrap());
            for a in (0..32).map(|k| k as f32 / 32.0 * std::f32::consts::TAU) {
                let p = lightcraft_geom::Point::new(f64::from(x + dx + l.r * a.cos()), f64::from(y + dy + l.r * a.sin()));
                let q = warp.to_source(p, 1);
                let on = q.x >= -0.5 && q.y >= -0.5 && q.x <= W as f64 + 0.5 && q.y <= H as f64 + 0.5;
                assert!(on, "{aspect}: the source of ({x}, {y}) reads ({}, {})", q.x, q.y);
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A source is read as it was before every spot, so one on a place healed by hand would bring the mark back: another place
/// goes first.
#[test]
fn a_source_avoids_what_an_existing_spot_heals() {
    let (mut s, id, dir) = session_with("healed-source", scan_of(&[(320.0, 240.0)], false));
    let mut source = || {
        let plan = super::super::cmd::film_defects::plan(&mut s, &json!({"pxPerMm": 250}), "spot.findFilmDefects").unwrap();
        let found = super::super::cmd::film_defects::run(&plan, &std::sync::atomic::AtomicBool::new(false), &|_, _| {}).unwrap();
        assert_eq!(found.spots.len(), 1);
        let sp = &found.spots[0];
        let at = ((sp.points[0].x + sp.source.x) * W as f64, (sp.points[0].y + sp.source.y) * H as f64);
        // a spot over that place, for the next run
        let mut d = (*s.develop_of(id).unwrap()).clone();
        d.spots.push(lightcraft_develop::Spot { size: 0.005, ..spot_at(at.0 as f32, at.1 as f32) });
        s.set_develop(id, d, "spot").unwrap();
        (at, sp.size * W as f64)
    };
    let (first, _) = source();
    let (second, radius) = source();
    let apart = (first.0 - second.0).hypot(first.1 - second.1);
    assert!(apart >= radius + 0.005 * W as f64, "{first:?} {second:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A small area does not cut a long line of the scene into something as short as a scratch.
#[test]
fn a_wire_that_crosses_a_small_area_is_left_alone() {
    let (mut s, _id, dir) = session_with("wire", scan_of(&[], true));
    // (at this resolution the line is longer than 2 mm, in a direction scratches do not run)
    let mut run =
        |area: serde_json::Value| s.execute("spot.findFilmDefects", &json!({"pxPerMm": 100, "sensitivity": 75, "add": false, "area": area})).unwrap();
    let small = json!({"x0": 0.47, "y0": 0.46, "x1": 0.55, "y1": 0.54});
    for r in [run(json!(null)), run(small)] {
        assert!(r["skipped"]["line"].as_u64().unwrap() > 0 && r["spots"].as_array().unwrap().is_empty(), "{r}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A search that is stopped answers so and adds nothing.
#[test]
fn a_stopped_search_reports_it() {
    let (mut s, _id, dir) = session("stopped");
    let plan = super::super::cmd::film_defects::plan(&mut s, &json!({"pxPerMm": 250}), "spot.findFilmDefects").unwrap();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let at_the_last_tile = |done: usize, total: usize| stop.store(done == total, std::sync::atomic::Ordering::Relaxed);
    let r = super::super::cmd::film_defects::run(&plan, &stop, &at_the_last_tile);
    assert_eq!(r.err().as_deref(), Some("cancelled"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A count of a reply, as a number (`None`: missing or not a count; a missing key is not read as zero).
fn count(r: &serde_json::Value, key: &str) -> Option<u64> {
    r.get(key)?.as_u64()
}

/// Every successful Find Film Defects and Find Dust reply has `added` and `overLimit`: one that only reports, one that
/// finds nothing and one that adds (#2556).
#[test]
fn every_reply_counts_what_was_added_and_left_over_the_limit() {
    let (mut s, _id, dir) = session_of("reply-shape-clean", false);
    for (cmd, p) in [
        ("spot.findFilmDefects", json!({"pxPerMm": 250})),
        ("spot.findFilmDefects", json!({"pxPerMm": 250, "add": false})),
        ("spot.findDust", json!({"add": false})),
    ] {
        let r = s.execute(cmd, &p).unwrap();
        assert_eq!((count(&r, "added"), count(&r, "overLimit")), (Some(0), Some(0)), "{cmd} {p}: {r}");
    }
    let _ = std::fs::remove_dir_all(&dir);
    // (a flat grey photo: no dust to find)
    let flat = lightcraft_raster::Rgba8 { width: W, height: H, data: vec![[128, 128, 128, 255]; W * H] };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&flat), &Default::default()).unwrap();
    let (mut s, _id, dir) = session_with("reply-shape-flat", png);
    let r = s.execute("spot.findDust", &json!({})).unwrap();
    assert!(r["spots"].as_array().is_some_and(Vec::is_empty), "{r}");
    assert_eq!((count(&r, "added"), count(&r, "overLimit")), (Some(0), Some(0)), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
    let (mut s, _id, dir) = session("reply-shape");
    let r = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250, "add": false})).unwrap();
    assert!(!r["spots"].as_array().unwrap().is_empty(), "{r}");
    assert_eq!((count(&r, "added"), count(&r, "overLimit")), (Some(0), Some(0)), "{r}");
    let r = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250})).unwrap();
    assert!(count(&r, "added").is_some_and(|n| n > 0) && count(&r, "overLimit") == Some(0), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A saved spot that a tighter crop puts past the spot area limit renders nothing, so it covers nothing: the speck under
/// it is found again (not a duplicate) and, as no spot would render there either, counted over the limit (#2556).
#[test]
fn a_spot_past_the_area_limit_does_not_cover_a_finding() {
    let speck = (150.0, 330.0);
    let (mut s, id, dir) = session_with("past-limit", scan_of(&[speck], false));
    let mut d = (*s.develop_of(id).unwrap()).clone();
    // the speck's own spot comes last; before it, spots beside it (clear of it) whose boxes each cover the crop below
    let beside = lightcraft_develop::Spot { size: 0.08, ..spot_at(200.0, 300.0) };
    d.spots = vec![beside; 100];
    d.spots.push(spot_at(speck.0, speck.1));
    s.set_develop(id, d.clone(), "spots").unwrap();
    let r = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250})).unwrap();
    assert_eq!((count(&r, "added"), r["skipped"]["duplicate"].as_u64()), (Some(0), Some(1)), "uncropped, all render: {r}");
    // a crop tight about the speck: the spots beside it cover the most area that renders before its own
    d.crop.geometry = lightcraft_geom::CropGeometry { rect: lightcraft_geom::Rect::new(0.15, 0.6, 0.35, 0.8), angle: 0.0 };
    s.set_develop(id, d.clone(), "crop").unwrap();
    assert!(s.spots_rendered(id, &d).0 < 100, "the speck's spot is left out: {:?}", s.spots_rendered(id, &d));
    let r = s.execute("spot.findFilmDefects", &json!({"pxPerMm": 250, "area": "crop"})).unwrap();
    assert_eq!(r["skipped"]["duplicate"].as_u64(), Some(0), "{r}");
    assert!(count(&r, "overLimit").is_some_and(|n| n > 0) && count(&r, "added") == Some(0), "{r}");
    assert_eq!(s.develop_of(id).unwrap().spots.len(), d.spots.len(), "nothing that would not render is added");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Adding a run's findings sums the photo's existing spots once for the spot area limit, then adds each finding's own
/// area: not the whole list again for every finding, as a long list made the app stall (#2556).
#[test]
fn adding_findings_sums_the_existing_spots_once() {
    let (mut s, id, dir) = session("budget-once");
    let mut d = (*s.develop_of(id).unwrap()).clone();
    // a long list in a corner, clear of the defects, that all renders
    let listed = 2000;
    d.spots = vec![spot_at(20.0, 20.0); listed];
    s.set_develop(id, d, "spots").unwrap();
    let plan = super::super::cmd::film_defects::plan(&mut s, &json!({"pxPerMm": 250}), "spot.findFilmDefects").unwrap();
    assert_eq!(plan.rendered_spots, listed);
    let found = super::super::cmd::film_defects::run(&plan, &std::sync::atomic::AtomicBool::new(false), &|_, _| {}).unwrap();
    let before = lightcraft_develop::area_evaluations();
    let r = super::super::cmd::film_defects::apply(&mut s, &plan, found).unwrap();
    let evaluated = lightcraft_develop::area_evaluations() - before;
    let added = count(&r, "added").unwrap();
    assert!(added >= 3 && count(&r, "overLimit") == Some(0), "{r}");
    assert!(evaluated < 2 * listed as u64, "{evaluated} spot areas evaluated to add {added} spots after {listed}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A long finding takes several spots, and at the spot area limit they are added all or none: a scratch is not healed
/// in part. A smaller finding after it that fits is still added (#2556).
#[test]
fn a_long_finding_is_added_whole_or_not_at_all() {
    use super::super::cmd::film_defects::{Planned, apply, plan, run};
    let (mut s, id, dir) = session("whole-finding");
    let piece = |x: f64, finding: usize| Planned {
        points: vec![lightcraft_geom::Point::new(x, 0.5)],
        size: 0.05,
        source: lightcraft_geom::Point::new(0.0, 0.1),
        finding,
    };
    // a scratch in three pieces, then a speck
    let pieces = vec![piece(0.30, 0), piece(0.35, 0), piece(0.40, 0), piece(0.8, 1)];
    let mut d = (*s.develop_of(id).unwrap()).clone();
    let view = s.spot_view(id, &d);
    let one = lightcraft_develop::Spot {
        points: pieces[0].points.clone(),
        size: 0.05,
        feather: 30.0,
        opacity: 100.0,
        source_offset: Some(pieces[0].source),
        ..Default::default()
    }
    .area_in(&view);
    // spots in a corner (clear of the findings) up to where two pieces fit and three don't
    let filler = lightcraft_develop::Spot { size: 0.002, ..spot_at(20.0, 20.0) };
    let mut total = 0.0;
    d.spots.clear();
    while total + filler.area_in(&view) + 2.5 * one <= lightcraft_develop::MAX_SPOT_AREA {
        total += filler.area_in(&view);
        d.spots.push(filler.clone());
    }
    let room = lightcraft_develop::MAX_SPOT_AREA - total;
    assert!(room >= 2.0 * one && room < 3.0 * one, "room for two pieces, not three: {room} {one}");
    let listed = d.spots.len();
    s.set_develop(id, d, "spots").unwrap();
    let p = plan(&mut s, &json!({"pxPerMm": 250}), "spot.findFilmDefects").unwrap();
    let mut found = run(&p, &std::sync::atomic::AtomicBool::new(false), &|_, _| {}).unwrap();
    found.spots = pieces;
    let r = apply(&mut s, &p, found).unwrap();
    let now = s.develop_of(id).unwrap().spots.clone();
    assert_eq!(now.len(), listed + 1, "the speck alone is added, none of the scratch: {r}");
    assert!((now[listed].points[0].x - 0.8).abs() < 1e-9, "{:?}", now[listed].points);
    assert_eq!((count(&r, "added"), count(&r, "overLimit")), (Some(1), Some(3)), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The spots a run looks up (to leave out findings they cover, and to keep sources off what they were put on) are
/// indexed once, each point of a point-heavy stroke too, whatever part of them renders: those that render apart from
/// the rest, not twice (#2556).
#[test]
fn a_run_indexes_each_spot_point_once() {
    use crate::cmd::film_defects::SpotDiscs;
    use lightcraft_geom::Point;
    let stroke = |y: f64, n: usize| lightcraft_develop::Spot {
        points: (0..n).map(|i| Point::new(i as f64 / n as f64, y)).collect(),
        size: 0.01,
        ..Default::default()
    };
    let spots = vec![stroke(0.2, 5000), stroke(0.5, 3000), lightcraft_develop::Spot { opacity: 0.0, ..stroke(0.7, 100) }, stroke(0.9, 2000)];
    let at = |n: Point| ((n.x * 1000.0) as f32, (n.y * 1000.0) as f32);
    for rendered in [0, 1, 2, 4, 9] {
        let d = SpotDiscs::new(&spots, rendered, at, 1000.0);
        // (a spot that heals nothing is not indexed)
        assert_eq!(d.rendering.len() + d.rest.len(), 10_000, "every point once ({rendered} render)");
        let first: usize = spots.iter().take(rendered).filter(|s| s.opacity > 0.0).map(|s| s.points.len()).sum();
        assert_eq!(d.rendering.len(), first, "only the spots that render cover a finding ({rendered} render)");
        // a point of the last spot: covered only when it renders, near a spot always
        assert_eq!(d.rendering.any_within(at(Point::new(0.5, 0.9)), 0.0), rendered >= 4);
        assert!(d.any_within(at(Point::new(0.5, 0.9)), 0.0));
        assert!(!d.any_within(at(Point::new(0.5, 0.7)), 0.0), "an empty spot heals nothing");
    }
}
