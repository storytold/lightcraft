//! A profile's colour table in renders ([`crate::color_table`]): it applies where a `.cube` LUT
//! does, in its own space, at the Amount (blended in that space and clamped to its range).

use std::sync::Arc;

use lightcraft_color::{Mat3, PROPHOTO, REC2020, SRGB};
use lightcraft_develop::DevelopSettings;
use lightcraft_raster::Rgb32f;

use crate::color_table::decode::encode::table;
use crate::color_table::{self, TableTransfer};
use crate::{DeepSamples, OutputDepth, OutputSpace, RenderRequest, SourceInfo};

/// Tail fields: sRGB primaries and curve, clip, Amount 0–200 %.
const SRGB_TAIL: (u32, u32, u32, f64, f64) = (0, 1, 0, 0.0, 2.0);
/// ProPhoto primaries, gamma 1.8, clip, Amount 0–200 %.
const PROPHOTO_TAIL: (u32, u32, u32, f64, f64) = (2, 2, 0, 0.0, 2.0);

thread_local! {
    /// What this test's renders resolve imported profiles with (each test runs on its own thread).
    static PROFILES: std::cell::RefCell<crate::imported::ImportedProfiles> = Default::default();
}

/// The source info of this test's renders: its imported profiles.
fn info() -> SourceInfo {
    SourceInfo { profiles: PROFILES.with(|p| p.borrow().clone()), ..Default::default() }
}

/// Give profile `id` colour table `text` in this test's renders.
fn register(id: &str, text: &str) {
    let table = color_table::decode(text).unwrap();
    PROFILES.with(|p| p.borrow_mut().set(id, crate::imported::Registration { table: Some(table), ..Default::default() }));
}

fn unregister(id: &str) {
    PROFILES.with(|p| p.borrow_mut().remove(id));
}

fn swap_rg(c: [f64; 3]) -> [f64; 3] {
    [c[1], c[0], c[2]]
}

/// A flat 16 × 8 photo.
fn source() -> Arc<Rgb32f> {
    Arc::new(Rgb32f::from_fn(16, 8, |_, _| [0.16, 0.11, 0.07]))
}

/// The linear sRGB colour of the photo rendered with `id` as its profile at `amount`.
fn render(id: &str, amount: f64) -> [f64; 3] {
    render_in(id, amount, OutputSpace::Srgb)
}

fn render_in(id: &str, amount: f64, space: OutputSpace) -> [f64; 3] {
    render_of(&source(), id, amount, space)
}

fn render_of(source: &Arc<Rgb32f>, id: &str, amount: f64, space: OutputSpace) -> [f64; 3] {
    let mut s = DevelopSettings::default();
    s.profile.id = id.into();
    s.profile.amount = amount;
    let mut req = RenderRequest::fit(16, 8);
    req.depth = OutputDepth::F32Linear;
    req.space = space;
    let r = crate::render(source, &info(), &s, &req);
    let Some(DeepSamples::F32(v)) = r.deep.map(|d| d.samples) else { panic!("no float render") };
    // the middle pixel
    let i = (4 * 16 + 8) * 3;
    [v[i], v[i + 1], v[i + 2]].map(f64::from)
}

fn enc(c: [f64; 3]) -> [f64; 3] {
    c.map(|v| TableTransfer::Srgb.encode(v))
}
fn dec(c: [f64; 3]) -> [f64; 3] {
    c.map(|v| TableTransfer::Srgb.decode(v))
}

fn close(a: [f64; 3], b: [f64; 3], tol: f64) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= tol)
}

fn with_table<T>(id: &str, text: &str, f: impl FnOnce() -> T) -> T {
    register(id, text);
    let out = f();
    unregister(id);
    out
}

#[test]
fn a_table_that_swaps_red_and_green_applies_at_the_amount_in_its_space() {
    let id = "lut:test-table-swap";
    let plain = render(id, 100.0);
    assert!(plain[0] > plain[1] + 0.05, "a colour whose swap shows: {plain:?}");
    with_table(id, &table(17, swap_rg, SRGB_TAIL), || {
        let e = enc(plain);
        let full = render(id, 100.0);
        assert!(close(full, dec(swap_rg(e)), 2e-3), "100 %: {full:?} vs {plain:?}");
        // halfway between input and output in the table's encoding, not in linear light
        let half = render(id, 50.0);
        let want = dec(std::array::from_fn(|i| e[i] + (swap_rg(e)[i] - e[i]) * 0.5));
        assert!(close(half, want, 2e-3), "50 %: {half:?} vs {want:?}");
        assert!(!close(half, std::array::from_fn(|i| (plain[i] + full[i]) / 2.0), 2e-3), "not a linear-light blend: {half:?}");
        assert!(close(render(id, 0.0), plain, 1e-6), "0 %");
        // a .cube LUT under the same id wins (nothing else changes for `.cube` profiles)
        let lut = crate::lut::Lut3d::parse_cube("LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n").unwrap();
        let table = color_table::decode(&table(17, swap_rg, SRGB_TAIL)).ok();
        PROFILES.with(|p| p.borrow_mut().set(id, crate::imported::Registration { lut: Some(lut), table, ..Default::default() }));
        let cube = render(id, 100.0);
        assert!(close(cube, plain, 2e-3), "{cube:?}");
    });
}

/// Give profile `id` a `.cube` LUT of `f` in this test's renders.
fn register_cube(id: &str, f: impl Fn([f64; 3]) -> [f64; 3]) {
    register_lut(id, cube_of(33, [0.0, 1.0], f));
}

/// A `.cube` LUT of `n` points per axis over the domain `lo`–`hi` (on every channel), `f` of each point's position in
/// 0–1 along its axes (not of the colour it stands for).
fn cube_of(n: usize, [lo, hi]: [f32; 2], f: impl Fn([f64; 3]) -> [f64; 3]) -> crate::lut::Lut3d {
    let at = |i: usize| i as f64 / (n - 1) as f64;
    let data = (0..n * n * n).map(|i| f([at(i % n), at(i / n % n), at(i / (n * n))]).map(|v| v as f32)).collect();
    crate::lut::Lut3d { size: n, data, domain_min: [lo; 3], domain_max: [hi; 3], title: None }
}

fn register_lut(id: &str, lut: crate::lut::Lut3d) {
    PROFILES.with(|p| p.borrow_mut().set(id, crate::imported::Registration { lut: Some(lut), ..Default::default() }));
}

/// The output spaces with a wider gamut, as they are named and as colour spaces.
const WIDER: [(OutputSpace, lightcraft_color::RgbSpace); 2] =
    [(OutputSpace::DisplayP3, lightcraft_color::DISPLAY_P3), (OutputSpace::AdobeRgb, lightcraft_color::ADOBE_RGB)];

/// Issue #7331: the same `.cube` LUT was read as one for whatever space the render was for.
#[test]
fn a_cube_lut_gives_one_look_in_every_output_space() {
    let id = "lut:test-cube-spaces";
    let green = Arc::new(Rgb32f::from_fn(16, 8, |_, _| [0.12, 0.25, 0.06]));
    for source in [source(), green] {
        let plain = render_of(&source, id, 100.0, OutputSpace::Srgb);
        register_cube(id, |c| c.map(|x| x * x * (3.0 - 2.0 * x)));
        for amount in [50.0, 100.0] {
            let srgb = render_of(&source, id, amount, OutputSpace::Srgb);
            assert!(!close(srgb, plain, 1e-2), "the LUT shows: {srgb:?}");
            for (space, rgb) in WIDER {
                let out = rgb.to_space(&SRGB).apply(render_of(&source, id, amount, space));
                assert!(close(enc(out), enc(srgb), 4e-3), "{space:?} at {amount}: {:?} vs {:?}", enc(out), enc(srgb));
            }
        }
        unregister(id);
    }
}

/// An Amount above 100 can take a colour past white: an sRGB export cuts it there, and the other spaces' have to show
/// the same colour, not the red their gamut still has room for.
#[test]
fn a_cube_lut_at_a_high_amount_clips_as_in_srgb() {
    let id = "lut:test-cube-clips";
    let grey = Arc::new(Rgb32f::from_fn(16, 8, |_, _| [0.2, 0.2, 0.2]));
    let red = |c: [f64; 3]| [(c[0] + 0.3).min(1.0), c[1], c[2]];
    register_cube(id, red);
    let srgb = render_of(&grey, id, 200.0, OutputSpace::Srgb);
    assert!(srgb[0] == 1.0 && srgb[1] < 0.5, "red is cut in sRGB: {srgb:?}");
    for (space, rgb) in WIDER {
        let out = rgb.to_space(&SRGB).apply(render_of(&grey, id, 200.0, space));
        assert!(close(enc(out), enc(srgb), 4e-3), "{space:?}: {:?} vs {:?}", enc(out), enc(srgb));
    }
    unregister(id);
}

/// A colour only the wider space holds is neither cut to sRGB by a LUT that changes nothing, nor left with a tint by
/// one that takes the colour out.
#[test]
fn a_cube_lut_goes_on_outside_srgb() {
    let id = "lut:test-cube-wide";
    let wide = Arc::new(Rgb32f::from_fn(16, 8, |_, _| [0.05, 0.4, 0.04]));
    for (space, rgb) in WIDER {
        let plain = render_of(&wide, id, 100.0, space);
        assert!(rgb.to_space(&SRGB).apply(plain).iter().any(|v| *v < -0.02), "{space:?}: outside sRGB: {plain:?}");
        register_cube(id, |c| c);
        let same = render_of(&wide, id, 100.0, space);
        assert!(close(enc(same), enc(plain), 4e-3), "{space:?}: {same:?} vs {plain:?}");
        register_cube(id, |c| [(c[0] + c[1] + c[2]) / 3.0; 3]);
        let (grey, srgb) = (render_of(&wide, id, 100.0, space), render_of(&wide, id, 100.0, OutputSpace::Srgb));
        assert!(close(enc(grey), [enc(grey)[1]; 3], 4e-3), "{space:?}: {grey:?}");
        assert!(close(enc(grey), enc(srgb), 0.02), "{space:?}: as bright as in sRGB: {:?} vs {:?}", enc(grey), enc(srgb));
        unregister(id);
    }
}

/// Grain takes a white past 1, and below full Amount part of that shows above what the LUT makes of white. A bake
/// looked up at the colour cut to 0–1 lost it, so the grain of a P3 export was cut flat where an sRGB one's was not.
#[test]
fn grain_past_white_shows_through_a_cube_lut_as_in_srgb() {
    let id = "lut:test-cube-grain";
    let white = Arc::new(Rgb32f::from_fn(64, 64, |_, _| [4.0; 3]));
    register_cube(id, |c| c.map(|v| v * 0.6));
    let of = |space, amount| {
        let mut s = DevelopSettings::default();
        s.profile.id = id.into();
        s.profile.amount = amount;
        s.grain.amount = 100.0;
        // (its grain reaches white itself)
        s.process = lightcraft_develop::Process::V6.version();
        let mut req = RenderRequest::fit(64, 64);
        req.depth = OutputDepth::F32Linear;
        req.space = space;
        let Some(DeepSamples::F32(v)) = crate::render(&white, &info(), &s, &req).deep.map(|d| d.samples) else { panic!("no float render") };
        v.into_iter().map(|v| TableTransfer::Srgb.encode(f64::from(v))).collect::<Vec<_>>()
    };
    for amount in [50.0, 0.05] {
        // (a neutral colour has the same encoded values in both)
        let (srgb, p3) = (of(OutputSpace::Srgb, amount), of(OutputSpace::DisplayP3, amount));
        let past = srgb.iter().fold(0.0, |a: f64, b| a.max(*b)) - (1.0 - 0.4 * amount / 100.0);
        assert!(past > 1e-4, "at {amount} the grain goes past what the LUT makes of white: {past}");
        assert!(p3.iter().all(|v| v.is_finite()), "at {amount}");
        let off = srgb.iter().zip(&p3).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
        assert!(off < past / 4.0, "at {amount} off by {off}, of {past}");
    }
    unregister(id);
}

/// A LUT that changes nothing keeps a dark colour outside sRGB, however little chroma the sRGB colour it is looked up
/// at has (a dark ProPhoto blue's has next to none: the whole outside part was dropped), and one that takes the colour
/// out leaves no tint.
#[test]
fn a_cube_lut_keeps_a_dark_colour_outside_srgb_whatever_chroma_its_srgb_colour_has() {
    let space = color_table::ContinueSpace::new(&OutputSpace::ProPhoto.from_working(), 1.0, true);
    let identity = cube_of(33, [0.0, 1.0], |c| c);
    let grey = cube_of(33, [0.0, 1.0], |c| [(c[0] + c[1] + c[2]) / 3.0; 3]);
    let dark = 1.0 / 64.0;
    for e in [[0.0, 0.0, dark], [0.0, dark, 0.0], [dark, 0.0, 0.0], [0.0, 0.002, dark]] {
        let e = e.map(|v| v as f32);
        for k in [0.5, 1.0, 2.0] {
            let out = space.apply(&identity, k, e).map(f64::from);
            assert!(close(out, e.map(f64::from), 1e-4), "identity at {k}: {out:?} for {e:?}");
        }
        let out = space.apply(&grey, 1.0, e).map(f64::from);
        assert!(close(out, [out[1]; 3], 1e-3), "black and white: {out:?} for {e:?}");
    }
}

/// A LUT whose steps are narrower than the bake's grid is looked up as it is, in sRGB: a neutral patch between two of
/// the grid's points gets the white such a LUT gives it in every output space (a bake took the grid's black below it
/// for most of it).
#[test]
fn a_cube_lut_with_a_narrow_domain_keeps_its_step_in_every_output_space() {
    let id = "lut:test-cube-narrow";
    let mut tried = 0;
    for level in [0.05f32, 0.06, 0.07, 0.08, 0.09, 0.1, 0.12, 0.14, 0.16, 0.18, 0.2] {
        let grey = Arc::new(Rgb32f::from_fn(16, 8, |_, _| [level; 3]));
        let plain = enc(render_of(&grey, id, 100.0, OutputSpace::Srgb))[0];
        // (well inside a cell of the grid's 64: its black below, the step's end above that)
        if !(0.3..0.7).contains(&(plain * 64.0).fract()) {
            continue;
        }
        tried += 1;
        let lo = plain as f32 - 0.0015;
        register_lut(id, cube_of(2, [lo, lo + 0.001], |c| c));
        let srgb = render_of(&grey, id, 100.0, OutputSpace::Srgb);
        assert!(close(enc(srgb), [1.0; 3], 4e-3), "the step gives white in sRGB: {srgb:?}");
        for (space, rgb) in WIDER {
            let out = rgb.to_space(&SRGB).apply(render_of(&grey, id, 100.0, space));
            assert!(close(enc(out), enc(srgb), 4e-3), "{space:?}: {:?} vs {:?}", enc(out), enc(srgb));
        }
        unregister(id);
    }
    assert!(tried > 0, "a grey that falls inside a cell");
}

/// A LUT's step can lie off the bake's grid though its cells are no narrower: bounds halfway between grid points, one
/// grid cell apart. A bake smeared that step, and one on the grid's points too for a colour other than grey, whose sRGB
/// values fall between them.
#[test]
fn a_cube_lut_with_a_step_the_grid_cannot_hold_is_the_same_in_every_output_space() {
    let id = "lut:test-cube-off-grid";
    let same = |source: &Arc<Rgb32f>, what: &str| {
        let srgb = render_of(source, id, 100.0, OutputSpace::Srgb);
        for (space, rgb) in WIDER {
            let out = rgb.to_space(&SRGB).apply(render_of(source, id, 100.0, space));
            assert!(close(enc(out), enc(srgb), 4e-3), "{what}, {space:?}: {:?} vs {:?}", enc(out), enc(srgb));
        }
    };
    let mut tried = 0;
    for level in [0.05f32, 0.06, 0.07, 0.08, 0.09, 0.1, 0.12, 0.14, 0.16, 0.18, 0.2] {
        let grey = Arc::new(Rgb32f::from_fn(16, 8, |_, _| [level; 3]));
        let at = enc(render_of(&grey, id, 100.0, OutputSpace::Srgb))[0] * 64.0;
        if !(0.3..0.7).contains(&at.fract()) {
            continue;
        }
        tried += 1;
        let cell = at.floor() as f32;
        register_lut(id, cube_of(2, [(cell + 0.5) / 64.0, (cell + 1.5) / 64.0], |c| c));
        same(&grey, "bounds halfway between grid points");
        unregister(id);
    }
    assert!(tried > 0, "a grey that falls inside a cell");

    // (every point of this one is a point of the grid: only how steep its step in red is tells)
    let colour = Arc::new(Rgb32f::from_fn(16, 8, |_, _| [0.2, 0.08, 0.04]));
    let cell = (enc(render_of(&colour, id, 100.0, OutputSpace::Srgb))[0] * 64.0).floor();
    register_lut(id, cube_of(65, [0.0, 1.0], |c| [if c[0] * 64.0 > cell + 0.5 { 1.0 } else { 0.0 }, c[1], c[2]]));
    same(&colour, "a step between two grid points");
    unregister(id);
}

/// Above Amount 100 a LUT that goes past white is cut there, with the grain: taken off after the cut, the grain past
/// white showed grey in P3 where an sRGB export has white.
#[test]
fn grain_past_white_is_cut_with_a_cube_lut_at_a_high_amount_as_in_srgb() {
    let id = "lut:test-cube-grain-high";
    let white = Arc::new(Rgb32f::from_fn(64, 64, |_, _| [4.0; 3]));
    register_cube(id, |_| [1.05; 3]);
    let of = |space| {
        let mut s = DevelopSettings::default();
        s.profile.id = id.into();
        s.profile.amount = 200.0;
        s.grain.amount = 100.0;
        s.process = lightcraft_develop::Process::V6.version();
        let mut req = RenderRequest::fit(64, 64);
        req.depth = OutputDepth::F32Linear;
        req.space = space;
        let Some(DeepSamples::F32(v)) = crate::render(&white, &info(), &s, &req).deep.map(|d| d.samples) else { panic!("no float render") };
        v.into_iter().map(|v| TableTransfer::Srgb.encode(f64::from(v))).collect::<Vec<_>>()
    };
    let (srgb, p3) = (of(OutputSpace::Srgb), of(OutputSpace::DisplayP3));
    assert!(srgb.iter().all(|v| *v > 0.999), "white in sRGB");
    let off = srgb.iter().zip(&p3).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
    assert!(off < 1e-3, "off by {off}");
    unregister(id);
}

/// At an Amount of next to nothing a LUT with samples past 1 still shows as much as in sRGB: its bake had the Amount
/// in it, and the render blended it a second time.
#[test]
fn a_cube_lut_at_next_to_no_amount_shows_as_much_in_every_output_space() {
    let id = "lut:test-cube-tiny";
    let plain = render_of(&source(), id, 100.0, OutputSpace::Srgb);
    let lut = crate::lut::Lut3d { size: 2, data: vec![[65535.0; 3]; 8], domain_min: [0.0; 3], domain_max: [1.0; 3], title: None };
    register_lut(id, lut);
    let srgb = render_of(&source(), id, 0.00008, OutputSpace::Srgb);
    assert!(enc(srgb)[0] > enc(plain)[0] + 0.02, "the LUT shows in sRGB: {srgb:?} vs {plain:?}");
    for (space, rgb) in WIDER {
        let out = rgb.to_space(&SRGB).apply(render_of(&source(), id, 0.00008, space));
        assert!(close(enc(out), enc(srgb), 4e-3), "{space:?}: {:?} vs {:?}", enc(out), enc(srgb));
    }
    unregister(id);
}

/// The cache charges a `.cube` LUT its key keeps alive for all it has allocated, a title and spare room in its samples
/// included: one past the budget isn't kept, and with its profile gone nothing holds it.
#[test]
fn the_cache_charges_a_cube_lut_for_all_it_keeps_allocated() {
    let to_out = OutputSpace::DisplayP3.from_working();
    let mut spare = Vec::with_capacity(color_table::CACHE_BUDGET / std::mem::size_of::<[f32; 3]>() + 8);
    spare.extend([[0.5f32; 3]; 8]);
    for (title, data) in [(Some("x".repeat(color_table::CACHE_BUDGET)), vec![[0.5f32; 3]; 8]), (None, spare)] {
        let lut = Arc::new(crate::lut::Lut3d { size: 2, data, domain_min: [0.0; 3], domain_max: [1.0; 3], title });
        let held = Arc::downgrade(&lut);
        let table = color_table::ColorTable::of_cube(lut, true);
        assert!(table.bake_cube(&to_out, 0.5).is_some());
        drop(table);
        assert!(held.upgrade().is_none(), "the cache keeps the LUT of a removed profile alive");
        assert!(color_table::cache_retained() <= color_table::CACHE_BUDGET);
    }
}

/// A `.cube` LUT baked at an Amount is kept as the render uses it (its values rewritten for the Amount), under that
/// output matrix and Amount: the next render with them neither bakes nor rewrites it.
#[test]
fn a_cube_luts_final_bake_is_cached_per_matrix_and_amount() {
    let table = color_table::ColorTable::of_cube(Arc::new(cube_of(17, [0.0, 1.0], |c| c.map(|v| v * v))), true);
    let to_out = OutputSpace::DisplayP3.from_working();
    let before = color_table::computing::count();
    let (first, k) = table.bake_cube(&to_out, 0.5).unwrap();
    let (again, k_again) = table.bake_cube(&to_out, 0.5).unwrap();
    assert!(Arc::ptr_eq(&first, &again) && k == 0.5 && k_again == 0.5, "the same LUT, to blend at the Amount");
    assert_eq!(color_table::computing::count() - before, 1, "baked once");
    let (other, _) = table.bake_cube(&to_out, 0.25).unwrap();
    assert!(!Arc::ptr_eq(&first, &other), "another Amount, another LUT");
    assert_eq!(color_table::computing::count() - before, 2);
}

#[test]
fn a_black_and_white_table_makes_red_green_and_blue_equal() {
    let id = "lut:test-table-bw";
    let bw = |c: [f64; 3]| [(c[0] + c[1] + c[2]) / 3.0; 3];
    with_table(id, &table(17, bw, SRGB_TAIL), || {
        let out = render(id, 100.0);
        assert!((out[0] - out[1]).abs() < 1e-3 && (out[1] - out[2]).abs() < 1e-3, "{out:?}");
        assert!(out[0] > 0.01, "{out:?}");
    });
}

/// Linear sRGB → the table's encoding (ProPhoto, D50 by Bradford, gamma 1.8) → the table at `k` →
/// back: what the render should give, worked out with the colour library's matrices.
fn through_prophoto(plain: [f64; 3], f: impl Fn([f64; 3]) -> [f64; 3], k: f64) -> [f64; 3] {
    let to: Mat3 = REC2020.to_space(&PROPHOTO).mul(&SRGB.to_space(&REC2020));
    let back: Mat3 = to.inverse().unwrap();
    let e = to.apply(plain).map(|v| TableTransfer::Gamma18.encode(v));
    let o = f(e);
    let m: [f64; 3] = std::array::from_fn(|i| (e[i] + (o[i] - e[i]) * k).clamp(0.0, 1.0));
    back.apply(m.map(|v| TableTransfer::Gamma18.decode(v)))
}

#[test]
fn the_tables_space_decides_what_the_same_numbers_do() {
    let (a, b) = ("lut:test-table-srgb", "lut:test-table-prophoto");
    let plain = render(a, 100.0);
    register(a, &table(17, swap_rg, SRGB_TAIL));
    register(b, &table(17, swap_rg, PROPHOTO_TAIL));
    let (in_srgb, in_prophoto, half) = (render(a, 100.0), render(b, 100.0), render(b, 50.0));
    unregister(a);
    unregister(b);
    assert!(close(in_srgb, dec(swap_rg(enc(plain))), 2e-3), "{in_srgb:?}");
    let want = through_prophoto(plain, swap_rg, 1.0);
    assert!(want.iter().all(|v| (0.0..=1.0).contains(v)), "a colour sRGB holds after the swap: {want:?}");
    assert!(close(in_prophoto, want, 3e-3), "{in_prophoto:?} vs {want:?}");
    assert!(close(half, through_prophoto(plain, swap_rg, 0.5), 3e-3), "{half:?}");
    assert!(!close(in_srgb, in_prophoto, 0.01), "{in_srgb:?} {in_prophoto:?}");
}

#[test]
fn the_amount_is_held_to_the_tables_range_and_an_export_space_is_honoured() {
    let id = "lut:test-table-range";
    let plain = render(id, 100.0);
    // locked at 100 %: every Amount renders the full table
    with_table(id, &table(9, swap_rg, (0, 1, 0, 1.0, 1.0)), || {
        let full = render(id, 100.0);
        assert!(close(full, dec(swap_rg(enc(plain))), 2e-3), "{full:?}");
        assert!(close(render(id, 0.0), full, 1e-6));
        assert!(close(render(id, 200.0), full, 1e-6));
    });
    // a wide export space: the same table, the same colour (within the encodings' precision)
    let plain_p3 = render_in(id, 100.0, OutputSpace::DisplayP3);
    let srgb_to_p3 = SRGB.to_space(&lightcraft_color::DISPLAY_P3);
    assert!(close(plain_p3, srgb_to_p3.apply(plain), 2e-3), "{plain_p3:?}");
    with_table(id, &table(17, swap_rg, SRGB_TAIL), || {
        let p3 = render_in(id, 100.0, OutputSpace::DisplayP3);
        let want = srgb_to_p3.apply(dec(swap_rg(enc(plain))));
        assert!(close(p3, want, 3e-3), "{p3:?} vs {want:?}");
    });
}

#[test]
fn extend_carries_colours_outside_the_table_space_over() {
    use color_table::Gamut;
    let t = color_table::decode(&table(9, |c| c, (0, 1, 1, 0.0, 2.0))).unwrap();
    assert_eq!(t.gamut, Gamut::Extend);
    // an identity table leaves a colour outside 0–1 as it is
    let out = t.apply_encoded([-0.2, 0.5, 1.3], 1.0);
    assert!(close(out, [-0.2, 0.5, 1.3], 1e-4), "{out:?}");
    let clip = color_table::decode(&table(9, |c| c, (0, 1, 0, 0.0, 2.0))).unwrap();
    let out = clip.apply_encoded([-0.2, 0.5, 1.3], 1.0);
    assert!(close(out, [0.0, 0.5, 1.0], 1e-4), "{out:?}");
    // a swap with extend: the table moves the clamped colour, the overshoot stays on its channel
    let swap = color_table::decode(&table(9, swap_rg, (0, 1, 1, 0.0, 2.0))).unwrap();
    let out = swap.apply_encoded([1.2, 0.25, 0.5], 1.0);
    assert!(close(out, [0.25 + 0.2, 1.0, 0.5], 1e-4), "{out:?}");
    let half = swap.apply_encoded([1.2, 0.25, 0.5], 0.5);
    assert!(close(half, [1.2 + (0.45 - 1.2) * 0.5, 0.625, 0.5], 1e-4), "{half:?}");
}

#[test]
fn amount_fraction_is_within_the_slider_and_the_tables_range() {
    let mut t = color_table::decode(&table(2, |c| c, (0, 1, 0, 0.5, 1.5))).unwrap();
    let [lo, hi] = t.amount;
    let k = |a: f64| t.amount_fraction(a);
    // always within the table's range, whatever the slider says
    for a in [0.0, 1.0, 40.0, 100.0, 150.0, 180.0, 200.0, -50.0, 900.0, f64::NAN, f64::INFINITY] {
        let f = k(a);
        assert!(f.is_finite() && (lo..=hi).contains(&f), "{a}: {f}");
    }
    // inside the range it follows the slider (percent / 100), outside it holds at the nearer end
    for a in [60.0, 100.0, 140.0] {
        assert!((k(a) - a / 100.0).abs() < 1e-12, "{a}: {}", k(a));
    }
    assert!(k(10.0) == k(lo * 100.0) && k(190.0) == k(hi * 100.0), "held at the ends");
    // it never goes down as the slider goes up
    let steps: Vec<f64> = (0..=40).map(|i| k(f64::from(i) * 5.0)).collect();
    assert!(steps.windows(2).all(|w| w[0] <= w[1]), "{steps:?}");
    // a value that isn't a number applies the table as at 100 %, within its range
    assert_eq!(k(f64::NAN), k(100.0));
    t.amount = [0.0, 9.0];
    assert!(t.amount_fraction(500.0) <= 2.0, "never past the slider's 200 %");
    assert!(t.amount_fraction(500.0) >= t.amount_fraction(150.0));
}

/// The middle pixel of a bright flat photo rendered in HDR (float output, values above SDR white
/// kept) with `id` as its profile at 100 %.
fn render_hdr(id: &str) -> [f64; 3] {
    render_hdr_of([0.9, 0.85, 0.8], id, OutputSpace::Srgb)
}

fn render_hdr_of(colour: [f32; 3], id: &str, space: OutputSpace) -> [f64; 3] {
    render_hdr_at(colour, id, 100.0, space)
}

fn render_hdr_at(colour: [f32; 3], id: &str, amount: f64, space: OutputSpace) -> [f64; 3] {
    let mut s = DevelopSettings::default();
    s.profile.id = id.into();
    s.profile.amount = amount;
    s.hdr.enabled = true;
    s.hdr.max_ev = 3.0;
    s.light.exposure = 2.0;
    let mut req = RenderRequest::fit(16, 8);
    req.depth = OutputDepth::F32Hdr;
    req.space = space;
    let src = Arc::new(Rgb32f::from_fn(16, 8, |_, _| colour));
    let r = crate::render(&src, &info(), &s, &req);
    let Some(DeepSamples::F32(v)) = r.deep.map(|d| d.samples) else { panic!("no float render") };
    let i = (4 * 16 + 8) * 3;
    [v[i], v[i + 1], v[i + 2]].map(f64::from)
}

/// In HDR the part of a colour above SDR white is carried past a `.cube` LUT, and past a table
/// that extends its space; a table that clips to its space gives its own result there too, so the
/// colour stays within it.
#[test]
fn in_hdr_a_clipping_table_clips_and_an_extending_one_carries_the_overshoot() {
    let plain = render_hdr("lut:test-table-hdr-none");
    assert!(plain.iter().all(|v| *v > 1.05), "a colour above SDR white: {plain:?}");
    let grey = |_: [f64; 3]| [0.5; 3];
    let clip = with_table("lut:test-table-hdr-clip", &table(9, grey, (0, 1, 0, 0.0, 2.0)), || render_hdr("lut:test-table-hdr-clip"));
    assert!(close(clip, dec([0.5; 3]), 0.02), "a clipping table: its result, nothing carried over: {clip:?}");
    let extend = with_table("lut:test-table-hdr-extend", &table(9, grey, (0, 1, 1, 0.0, 2.0)), || render_hdr("lut:test-table-hdr-extend"));
    assert!(extend.iter().all(|v| *v > dec([0.5; 3])[0] + 0.2), "an extending table carries the overshoot: {extend:?}");
}

/// The part of a highlight above SDR white was carried past a `.cube` LUT in the output's own space, so one the LUT
/// colours had another colour in each.
#[test]
fn in_hdr_a_cube_lut_gives_a_highlight_one_colour_in_every_output_space() {
    let id = "lut:test-cube-hdr-spaces";
    let plain = render_hdr_of([0.5; 3], id, OutputSpace::Srgb);
    assert!(plain.iter().all(|v| *v > 1.05), "a neutral above SDR white: {plain:?}");
    register_cube(id, |c| [c[0] * 0.5, c[1], c[2]]);
    let srgb = render_hdr_of([0.5; 3], id, OutputSpace::Srgb);
    assert!(srgb[0] < srgb[1] - 0.3, "the LUT shows: {srgb:?}");
    for (space, rgb) in WIDER {
        let out = rgb.to_space(&SRGB).apply(render_hdr_of([0.5; 3], id, space));
        assert!(close(enc(out), enc(srgb), 4e-3), "{space:?}: {:?} vs {:?}", enc(out), enc(srgb));
    }
    // at 200 % a LUT that takes most of the red out drives it below black: an sRGB export cuts it there, and the other
    // spaces' have to show that colour, not the other primaries' reading of a negative red
    register_cube(id, |c| [c[0] * 0.2, c[1], c[2]]);
    let srgb = render_hdr_at([0.5; 3], id, 200.0, OutputSpace::Srgb);
    assert!(srgb[0] < 1e-3 && srgb[1] > 1.05, "red is below black before the cut: {srgb:?}");
    for (space, rgb) in WIDER {
        let out = rgb.to_space(&SRGB).apply(render_hdr_at([0.5; 3], id, 200.0, space));
        assert!(close(enc(out), enc(srgb), 4e-3), "{space:?} at 200 %: {:?} vs {:?}", enc(out), enc(srgb));
    }
    unregister(id);
}

/// [`a_cube_lut_goes_on_outside_srgb`] in HDR.
#[test]
fn in_hdr_a_cube_lut_goes_on_outside_srgb() {
    let id = "lut:test-cube-hdr-wide";
    let wide = [0.02, 0.35, 0.01];
    for (space, rgb) in WIDER {
        let plain = render_hdr_of(wide, id, space);
        let outside = rgb.to_space(&SRGB).apply(plain);
        assert!(outside.iter().any(|v| *v < -0.02) && plain[1] > 1.05, "{space:?}: outside sRGB, above SDR white: {plain:?}");
        register_cube(id, |c| c);
        let same = render_hdr_of(wide, id, space);
        assert!(close(enc(same), enc(plain), 4e-3), "{space:?}: {same:?} vs {plain:?}");
        // (below SDR white: nothing of the colour is carried over)
        register_cube(id, |c| [(c[0] + c[1] + c[2]) / 3.0; 3]);
        let dim = wide.map(|v| v * 0.15);
        let (grey, srgb) = (render_hdr_of(dim, id, space), render_hdr_of(dim, id, OutputSpace::Srgb));
        assert!(close(enc(grey), [enc(grey)[1]; 3], 4e-3), "{space:?}: {grey:?}");
        assert!(close(enc(grey), enc(srgb), 0.02), "{space:?}: as bright as in sRGB: {:?} vs {:?}", enc(grey), enc(srgb));
        unregister(id);
    }
}

/// Grain takes black below 0, and a LUT that lifts black shows it: in HDR too it is the same in every output space.
#[test]
fn in_hdr_grain_below_black_shows_through_a_cube_lut_as_in_srgb() {
    let id = "lut:test-cube-hdr-grain";
    register_cube(id, |c| c.map(|v| 0.2 + 0.8 * v));
    let black = Arc::new(Rgb32f::from_fn(64, 64, |_, _| [0.0; 3]));
    let of = |space| {
        let mut s = DevelopSettings::default();
        s.profile.id = id.into();
        s.grain.amount = 100.0;
        s.process = lightcraft_develop::Process::V6.version();
        s.hdr.enabled = true;
        let mut req = RenderRequest::fit(64, 64);
        req.depth = OutputDepth::F32Hdr;
        req.space = space;
        let Some(DeepSamples::F32(v)) = crate::render(&black, &info(), &s, &req).deep.map(|d| d.samples) else { panic!("no float render") };
        v.into_iter().map(|v| TableTransfer::Srgb.encode(f64::from(v))).collect::<Vec<_>>()
    };
    let (srgb, p3) = (of(OutputSpace::Srgb), of(OutputSpace::DisplayP3));
    let below = 0.2 - srgb.iter().fold(1.0, |a: f64, b| a.min(*b));
    assert!(below > 1e-3, "the grain goes below what the LUT makes of black: {below}");
    let off = srgb.iter().zip(&p3).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
    assert!(off < below / 4.0, "off by {off}, of {below}");
    unregister(id);
}

/// Bakes of one table from many rayon tasks at once (a small pool, so a worker that waits on its
/// own nested work steals another bake) all finish: nothing waits on a lock held across the work.
#[test]
fn bakes_from_many_pool_tasks_at_once_finish() {
    use rayon::prelude::*;
    let t = Arc::new(color_table::decode(&table(33, swap_rg, SRGB_TAIL)).unwrap());
    let to_out = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = t.clone();
    std::thread::spawn(move || {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap();
        pool.install(|| {
            (0..16).into_par_iter().for_each(|i| {
                let _ = worker.bake(&to_out, 0.1 + f64::from(i) * 0.05, 1.0);
            })
        });
        let _ = tx.send(());
    });
    assert!(rx.recv_timeout(std::time::Duration::from_secs(120)).is_ok(), "the bakes deadlocked");
}

/// A bake already made is served while another bake of the same table is being computed: the work isn't done
/// under the cache's lock. Checked from inside the computation (no timing): while this thread computes a new bake,
/// another thread asks for one already made and must get it before the computation goes on. Were the lock held
/// across the work, that thread would wait for the work to finish and the check would see no answer.
#[test]
fn a_cached_bake_doesnt_wait_for_another_being_computed() {
    let t = Arc::new(color_table::decode(&table(17, swap_rg, SRGB_TAIL)).unwrap());
    let id = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let made = t.bake(&id, 0.5, 1.0).unwrap();
    let answered = Arc::new(std::sync::Mutex::new(None));
    let (other, seen) = (t.clone(), answered.clone());
    color_table::computing::on_next(move || {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(other.bake(&id, 0.5, 1.0));
        });
        // (a bound for a broken build only: the answer needs no work, and comes at once when the lock is free)
        *seen.lock().unwrap() = Some(rx.recv_timeout(std::time::Duration::from_secs(60)).ok().flatten());
    });
    let e = 0.03f32;
    assert!(t.bake(&[[1.0 - e, e, 0.0], [0.0, 1.0 - e, e], [e, 0.0, 1.0 - e]], 0.7, 1.0).is_some());
    let got = answered.lock().unwrap().take().expect("the bake computed");
    let got = got.expect("the made bake was served while the other was computed");
    // (the same bake, served from the cache: equal values alone would also pass for a bake computed again)
    assert!(Arc::ptr_eq(&got, &made), "the bake made before, not one computed again");
}

/// Decoded tables and their bakes share one cache bounded by bytes: baking many tables in many output spaces never
/// holds more than the budget, the table used least recently is pushed out first, and one pushed out is decoded again
/// when it is needed, to the same values.
#[test]
fn the_table_cache_stays_within_its_budget() {
    let tables: Vec<color_table::ColorTable> =
        (0..12).map(|i| color_table::decode(&table(48, |c| [c[1], c[0], c[2] * (0.5 + f64::from(i) * 0.04)], SRGB_TAIL)).unwrap()).collect();
    let first = tables[0].lut().unwrap();
    assert!(tables[0].is_decoded());
    for (i, t) in tables.iter().enumerate().skip(1) {
        let e = 0.002 * (i as f32 + 1.0);
        for k in [0.3, 0.6, 1.0] {
            assert!(t.bake(&[[1.0 - e, e, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], k, 1.0).is_some());
            let (bytes, _) = color_table::cache_usage();
            assert!(bytes <= color_table::CACHE_BUDGET, "{bytes} bytes held");
        }
    }
    assert!(!tables[0].is_decoded(), "the table used least recently left the cache");
    let again = tables[0].lut().unwrap();
    assert!(!Arc::ptr_eq(&again, &first), "decoded afresh");
    assert_eq!(again.data, first.data, "to the same values");
}

/// What a test finds in the table cache never depends on other tests running at the same time: another test (on its
/// own thread) that fills the cache past its budget pushes none of this test's tables out. Before, every test shared
/// the process's one cache, and the cache tests' checks of what is decoded could fail with two test threads.
#[test]
fn another_tests_cache_use_never_pushes_this_tests_tables_out() {
    let mine = color_table::decode(&table(17, swap_rg, SRGB_TAIL)).unwrap();
    assert!(mine.lut().is_some() && mine.is_decoded());
    std::thread::spawn(|| {
        for i in 0..12 {
            let t = color_table::decode(&table(48, |c| [c[1], c[0], c[2] * (0.4 + f64::from(i) * 0.03)], SRGB_TAIL)).unwrap();
            for k in [0.3, 0.6, 1.0] {
                assert!(t.bake(&[[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], k, 1.0).is_some());
            }
        }
    })
    .join()
    .unwrap();
    assert!(mine.is_decoded(), "this test's table is still decoded");
}

/// A profile made for SDR only (`crs:SupportsHighDynamicRange="False"`) never clips an HDR
/// render's headroom away, even through a table that clips to its space: the table shapes the
/// range up to SDR white (the colour changes from the untreated render's) and the part above is
/// carried over.
#[test]
fn an_sdr_only_profile_keeps_the_hdr_headroom() {
    let id = "lut:test-table-hdr-sdr-only";
    let grey = |_: [f64; 3]| [0.5; 3];
    let table = color_table::decode(&table(9, grey, (0, 1, 0, 0.0, 2.0))).unwrap();
    PROFILES.with(|p| p.borrow_mut().set(id, crate::imported::Registration { table: Some(table), sdr_only: true, ..Default::default() }));
    let out = render_hdr(id);
    unregister(id);
    // (the untreated render is above SDR white too: the table must also be seen to change the colour, not only to
    // leave headroom, which a render that skipped it would)
    let plain = render_hdr("lut:test-table-hdr-sdr-only-none");
    assert!(out.iter().all(|v| *v > 1.05), "the headroom stays: {out:?}");
    assert!(out.iter().zip(plain).all(|(o, p)| p - o > 0.5), "the grey table changes the colour: {out:?} vs {plain:?}");
}

/// The shared cache keys a table by its whole text, never by a digest of it: two tables whose digests collide (as a
/// text crafted against a weak hash could make them) still get their own values and bakes.
#[test]
fn tables_whose_digests_collide_keep_their_own_values() {
    color_table::computing::force_digest(Some(7));
    let a = color_table::decode(&table(5, swap_rg, SRGB_TAIL));
    let b = color_table::decode(&table(5, |c| c, SRGB_TAIL));
    color_table::computing::force_digest(None);
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a.fingerprint(), b.fingerprint(), "the test needs their digests to collide");
    let c = [0.2, 0.7, 0.4];
    assert!(!close(a.apply_encoded(c, 1.0), b.apply_encoded(c, 1.0), 0.05), "each its own values");
    let id = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    assert_ne!(a.bake(&id, 1.0, 1.0).unwrap().data, b.bake(&id, 1.0, 1.0).unwrap().data, "and its own bake");
}

/// In HDR a table that clips to its space clips only what that space can't hold: a colour above
/// the output's SDR white that is inside the table's space keeps its headroom. The render's LUT
/// step ([`crate::finish::lut_hdr`] over the table's bake) matches the table evaluated directly in
/// its own space, for an output and a table in different spaces. Clamping to the output's 0–1
/// before the table (as the bake over 0–1 did) gives red 1.0 for an sRGB red of 1.2 that a
/// Rec. 2020 table holds.
#[test]
fn an_hdr_colour_inside_a_clipping_tables_space_keeps_its_headroom() {
    // (output space, table primaries and curve, what the table does in its encoding)
    let cases: [(OutputSpace, (u32, u32), fn([f64; 3]) -> [f64; 3]); 3] = [
        (OutputSpace::Srgb, (4, 1), |c| c),
        (OutputSpace::Srgb, (4, 4), |c| [c[0] * 0.9, c[1], c[2] * 0.95]),
        (OutputSpace::DisplayP3, (2, 2), |c| [c[0], c[1] * 0.92, c[2]]),
    ];
    let peak = 8.0f32;
    for (space, (primaries, transfer), f) in cases {
        let t = color_table::decode(&table(33, f, (primaries, transfer, 0, 0.0, 2.0))).unwrap();
        let to_out = space.from_working();
        let out = Mat3(to_out.map(|r| r.map(f64::from)));
        let into_table = REC2020.to_space(&t.primaries.space()).mul(&out.inverse().unwrap());
        let back = out.mul(&t.primaries.space().to_space(&REC2020));
        let lut = t.bake(&to_out, 1.0, peak).unwrap();
        // the table applied where it is defined: the output colour taken to the table's encoding
        let direct = |e: [f64; 3]| {
            let te = into_table.apply(dec(e)).map(|v| t.transfer.encode(v));
            let r = t.apply_encoded(te, 1.0).map(|v| t.transfer.decode(v));
            enc(back.apply(r))
        };
        for e in [[1.2, 0.4, 0.3], [1.2, 0.0, 0.0], [1.1, 0.9, 0.2], [1.6, 1.6, 1.6], [0.5, 0.4, 0.3]] {
            let got = crate::finish::lut_hdr(&lut, 1.0, e.map(|v| v as f32), Some(&t.clip_space(&to_out)), knee(&lut)).map(f64::from);
            let want = direct(e);
            assert!(close(got, want, 0.01), "{space:?} table {primaries}/{transfer}, {e:?}: {got:?}, directly {want:?}");
        }
        // a colour outside the table's space (a linear output red of 3: past what the table's space reaches in the
        // output, so outside the bake's domain) is clipped where the table clips it, in its own space, never held to
        // the bake's domain channel by channel in the output space first (which gave another colour: Rec. 2020
        // green 0.115 for the 0.207 the table sees)
        for lin in [[3.0, 0.0, 0.0], [0.0, 4.0, 0.2], [2.5, -0.3, 0.1]] {
            let e = enc(lin);
            assert!((0..3).any(|c| e[c] as f32 > lut.domain_max[c] || (e[c] as f32) < lut.domain_min[c]), "{space:?} {lin:?}: outside the domain");
            let got = crate::finish::lut_hdr(&lut, 1.0, e.map(|v| v as f32), Some(&t.clip_space(&to_out)), knee(&lut)).map(f64::from);
            let want = direct(e);
            // (on the table's cube, where the grid past SDR white and below 0 is coarser: the bound of the colours with
            // negative components below)
            assert!(close(got, want, 0.02), "{space:?} table {primaries}/{transfer}, out of its space {lin:?}: {got:?}, directly {want:?}");
        }
        // an sRGB red of 1.2 is inside these tables' spaces: it keeps headroom
        let red = crate::finish::lut_hdr(&lut, 1.0, [1.2, 0.4, 0.3], Some(&t.clip_space(&to_out)), knee(&lut));
        assert!(red[0] > 1.05, "{space:?} table {primaries}/{transfer}: {red:?}");
    }
    // an SDR render (top 1) and a table in the output's own space bake over 0–1 as before
    let t = color_table::decode(&table(9, |c| c, (4, 1, 0, 0.0, 2.0))).unwrap();
    assert_eq!(t.bake(&OutputSpace::Srgb.from_working(), 1.0, 1.0).unwrap().domain_max, [1.0; 3]);
    let srgb = color_table::decode(&table(9, |c| c, (0, 1, 0, 0.0, 2.0))).unwrap();
    let d = srgb.domain(&OutputSpace::Srgb.from_working(), peak);
    assert!(d.iter().all(|v| (v - 1.0).abs() < 1e-4), "{d:?}");
    // an extending table keeps its 0–1 bake and carries the rest over
    let ext = color_table::decode(&table(9, |c| c, (4, 1, 1, 0.0, 2.0))).unwrap();
    assert_eq!(ext.domain(&OutputSpace::Srgb.from_working(), peak), [1.0; 3]);
}

/// The cache's budget counts the table text each entry keeps alive: tables padded with whitespace (which reading
/// skips) to 16 MiB each, more of them than the budget holds, never keep more than the budget in texts and values.
#[test]
fn the_table_cache_counts_the_text_its_keys_keep() {
    let pad = " ".repeat(16 << 20);
    for i in 0..8 {
        let text = format!("{}{pad}", table(5, |c| [c[0], c[1], c[2] * (0.3 + f64::from(i) * 0.05)], SRGB_TAIL));
        let t = color_table::decode(&text).unwrap();
        drop(text);
        assert!(t.lut().is_some());
        let held = color_table::cache_retained();
        assert!(held <= color_table::CACHE_BUDGET, "{held} bytes held after {} tables", i + 1);
    }
}

/// A colour in SDR range renders the same in an HDR render as in an SDR one through a table that clips to a wider
/// space than the output's: the HDR bake reaches past SDR white with the SDR bake's grid up to it (before, it spread
/// the same number of points over its whole reach, so the same colour was interpolated on a coarser grid in HDR).
#[test]
fn an_in_range_colour_renders_the_same_in_sdr_and_hdr() {
    let curved = |c: [f64; 3]| [c[0].powf(1.7), (0.8 * c[1] + 0.2 * c[2]).sqrt(), c[2] * (0.5 + 0.5 * c[0])];
    let t = color_table::decode(&table(33, curved, (4, 1, 0, 0.0, 2.0))).unwrap();
    let to_out = OutputSpace::Srgb.from_working();
    let sdr = t.bake(&to_out, 1.0, 1.0).unwrap();
    let hdr = t.bake(&to_out, 1.0, 8.0).unwrap();
    assert!(hdr.domain_max.iter().any(|d| *d > 1.0), "a bake past SDR white: {:?}", hdr.domain_max);
    let mut worst = 0f32;
    // colours between the grid's points, where interpolation on another grid would differ
    for i in 0..512u32 {
        let e = [(i % 8) as f32 / 7.3 + 0.013, (i / 8 % 8) as f32 / 7.7 + 0.021, (i / 64) as f32 / 7.9 + 0.007].map(|v| v.min(1.0));
        let in_sdr = sdr.apply(e);
        let in_hdr = crate::finish::lut_hdr(&hdr, 1.0, e, Some(&t.clip_space(&to_out)), knee(&hdr));
        for c in 0..3 {
            worst = worst.max((in_sdr[c] - in_hdr[c]).abs());
        }
    }
    assert!(worst < 1e-4, "an in-range colour differs by {worst} between the SDR and HDR renders");
    // and past SDR white the bake still reaches as far as before
    assert_eq!(hdr.domain_max, t.domain(&to_out, 8.0));
}

/// A render into a display's space bakes the profile's colour table once, for the display: the parameters built for
/// the output space and then turned to the display's no longer bake it for the output space first (a bake per Amount
/// is the costly part of an Amount drag; before, a display render made two, one thrown away).
#[test]
fn a_display_render_bakes_its_table_once() {
    let id = "lut:test-table-display-once";
    // (a table of this test's own: no other test's bake of it is in the shared cache)
    let text = table(17, |c| [c[0] * 0.83, c[1], c[2] * 0.91 + 0.02], (4, 1, 0, 0.0, 2.0));
    with_table(id, &text, || {
        let mut s = DevelopSettings::default();
        s.profile.id = id.into();
        s.profile.amount = 61.0;
        let mut req = RenderRequest::fit(16, 8);
        req.display = crate::DisplaySpace::of(OutputSpace::DisplayP3, 7);
        let before = color_table::computing::count();
        let _ = crate::render(&source(), &info(), &s, &req);
        assert_eq!(color_table::computing::count() - before, 1, "one bake, for the display");
    });
}

/// A bake takes its powers over whole batches of grid points (`color_table::batch`) instead of with the platform's
/// `powf` one point at a time: its values are those of the per-point bake within an `f32`'s last bit (or `f64` noise
/// next to 0), for every
/// table curve, a table that clips or extends, SDR and HDR bakes and Amounts within and past full strength.
#[test]
fn a_bake_is_the_per_point_bake() {
    let curved = |c: [f64; 3]| [c[0].powf(1.4), (0.75 * c[1] + 0.25 * c[2]).sqrt(), c[2] * (0.55 + 0.45 * c[0])];
    // (primaries, curve, gamut): every curve with Rec. 2020 primaries, ProPhoto with gamma 1.8, an extending table
    let kinds = [(4, 1, 0), (4, 2, 0), (4, 3, 0), (4, 4, 0), (2, 2, 0), (4, 4, 1)];
    // (within the last bit, or, next to 0 where the matrix back cancels, within `f64` noise)
    let near = |a: f32, b: f32| (a.signum() == b.signum() && a.to_bits().abs_diff(b.to_bits()) <= 1) || (a - b).abs() <= 1e-12;
    for (primaries, transfer, gamut) in kinds {
        let t = color_table::decode(&table(9, curved, (primaries, transfer, gamut, 0.0, 2.0))).unwrap();
        for space in [OutputSpace::Srgb, OutputSpace::DisplayP3] {
            let to_out = space.from_working();
            for top in [1.0f32, 8.0] {
                for k in [0.0, 0.45, 1.7] {
                    let got = t.bake(&to_out, k, top).unwrap();
                    let want = t.bake_per_point(&to_out, k, top).unwrap();
                    assert_eq!((got.size, got.domain_max), (want.size, want.domain_max));
                    for (i, (g, w)) in got.data.iter().zip(&want.data).enumerate() {
                        assert!(
                            (0..3).all(|c| near(g[c], w[c])),
                            "{primaries}/{transfer}/{gamut} {space:?} top {top} Amount {k}, point {i}: {g:?}, per point {w:?}"
                        );
                    }
                }
            }
        }
    }
}

/// How long baking a table that clips to a wider space than the output takes per Amount, SDR and HDR, for a 32- and
/// a 64-point table: one Amount change, and a drag of ten Amount steps one after another
/// (`cargo test -p lightcraft-pipeline --release -- --ignored --nocapture bake_timing`).
#[test]
#[ignore]
fn bake_timing() {
    let curved = |c: [f64; 3]| [c[0].powf(1.3), (0.7 * c[1] + 0.3 * c[2]).sqrt(), c[2] * (0.6 + 0.4 * c[0])];
    let to_out = OutputSpace::Srgb.from_working();
    let ms = |s: std::time::Instant| s.elapsed().as_secs_f64() * 1e3;
    for size in [32, 64] {
        let t = color_table::decode(&table(size, curved, (4, 1, 0, 0.0, 2.0))).unwrap();
        for (label, top) in [("SDR", 1.0f32), ("HDR", 8.0)] {
            // (the Amount-independent part once, as the first render with the table makes it)
            let _ = t.bake(&to_out, 0.999, top);
            let mut one: Vec<f64> = (0..15)
                .map(|i| {
                    let start = std::time::Instant::now();
                    let _ = t.bake(&to_out, 0.3 + f64::from(i) * 0.01, top);
                    ms(start)
                })
                .collect();
            one.sort_by(f64::total_cmp);
            let mut drags: Vec<f64> = (0..5)
                .map(|d| {
                    let start = std::time::Instant::now();
                    for step in 0..10 {
                        let _ = t.bake(&to_out, 0.6 + f64::from(d) * 0.1 + f64::from(step) * 0.005, top);
                    }
                    ms(start)
                })
                .collect();
            drags.sort_by(f64::total_cmp);
            println!(
                "{size}-point {label}: one Amount change median {:.1} ms (min {:.1}); 10-step drag median {:.1} ms ({:.1} ms a step)",
                one[one.len() / 2],
                one[0],
                drags[drags.len() / 2],
                drags[drags.len() / 2] / 10.0
            );
        }
    }
}

/// In HDR a table that clips to its space is applied to every colour that space holds as it is, never clamped in the
/// output space first: a colour of a wider space than the output's has negative output components (a saturated Rec.
/// 2020 colour in sRGB), and the bake reaches as far below 0 as the table's space does
/// ([`color_table::ColorTable::domain_below`]). The render's LUT step matches the table evaluated directly for such
/// colours, above SDR white or not. Before, the bake started at 0 and the colour's negative components were clamped
/// to 0 before the table saw them.
#[test]
fn an_hdr_colour_with_negative_output_components_inside_a_clipping_tables_space_is_not_clamped() {
    let cases: [(OutputSpace, (u32, u32), fn([f64; 3]) -> [f64; 3]); 3] = [
        (OutputSpace::Srgb, (4, 1), |c| c),
        (OutputSpace::Srgb, (4, 4), |c| [c[0] * 0.9, c[1], c[2] * 0.95]),
        (OutputSpace::DisplayP3, (2, 2), |c| [c[0], c[1] * 0.92, c[2]]),
    ];
    let peak = 8.0f32;
    for (space, (primaries, transfer), f) in cases {
        let t = color_table::decode(&table(33, f, (primaries, transfer, 0, 0.0, 2.0))).unwrap();
        let to_out = space.from_working();
        let out = Mat3(to_out.map(|r| r.map(f64::from)));
        let into_table = REC2020.to_space(&t.primaries.space()).mul(&out.inverse().unwrap());
        let back = out.mul(&t.primaries.space().to_space(&REC2020));
        let lut = t.bake(&to_out, 1.0, peak).unwrap();
        assert!(lut.domain_min.iter().any(|v| *v < 0.0), "{space:?}: the bake reaches below 0: {:?}", lut.domain_min);
        let direct = |e: [f64; 3]| {
            let te = into_table.apply(dec(e)).map(|v| t.transfer.encode(v));
            let r = t.apply_encoded(te, 1.0).map(|v| t.transfer.decode(v));
            enc(back.apply(r))
        };
        let mut checked = 0;
        for i in 0..4000u32 {
            let h = |s: u32| f64::from((i.wrapping_mul(2_654_435_761).wrapping_add(s.wrapping_mul(40_503))) % 10_007) / 10_006.0;
            // a colour well inside the table's space (its encoding), as the output has it
            let te = [h(1), h(2), h(3)].map(|v| 0.05 + 0.9 * v);
            let e = enc(back.apply(te.map(|v| t.transfer.decode(v))));
            if !e.iter().any(|v| *v < -0.05) {
                continue;
            }
            checked += 1;
            let got = crate::finish::lut_hdr(&lut, 1.0, e.map(|v| v as f32), Some(&t.clip_space(&to_out)), knee(&lut)).map(f64::from);
            let want = direct(e);
            assert!(close(got, want, 0.02), "{space:?} table {primaries}/{transfer}, {e:?}: {got:?}, directly {want:?}");
        }
        assert!(checked > 100, "{space:?}: {checked} colours with negative output components");
    }
}

/// Where a bake's grid reaches 0 and SDR white, as the render works it out ([`color_table::hdr_knees`]).
fn knee(l: &crate::lut::Lut3d) -> (u32, u32) {
    let (k0, k1) = color_table::hdr_knees(l.size, &l.domain_min, &l.domain_max);
    (k0 as u32, k1 as u32)
}

/// An HDR bake's grid above SDR white is sized to how far the table's space reaches past it, at the SDR grid's
/// spacing ([`color_table::hdr_cells_above`]): a colour above SDR white renders as close to the table evaluated directly
/// as a colour in SDR range does on the SDR grid (within `ABOVE_TOLERANCE`, encoded), and the grid has no more points
/// than one with half as many cells again beyond the SDR range as within it (as bakes were before: a Rec. 2020 table
/// in sRGB reaches a quarter of SDR white past it, and those 32 cells spaced it twice as finely as the SDR grid; the
/// cells below 0, for the colours of the table's space the output has negative components for, share them).
#[test]
fn colours_above_white_render_as_closely_as_colours_below() {
    const ABOVE_TOLERANCE: f64 = 0.01;
    let curved = |c: [f64; 3]| [c[0].powf(1.3), (0.7 * c[1] + 0.3 * c[2]).sqrt(), c[2] * (0.6 + 0.4 * c[0])];
    for (size, (primaries, transfer), space) in
        [(64, (4, 1), OutputSpace::Srgb), (33, (4, 4), OutputSpace::Srgb), (33, (2, 2), OutputSpace::DisplayP3), (64, (4, 1), OutputSpace::DisplayP3)]
    {
        let t = color_table::decode(&table(size, curved, (primaries, transfer, 0, 0.0, 2.0))).unwrap();
        let to_out = space.from_working();
        let out = Mat3(to_out.map(|r| r.map(f64::from)));
        let into_table = REC2020.to_space(&t.primaries.space()).mul(&out.inverse().unwrap());
        let back = out.mul(&t.primaries.space().to_space(&REC2020));
        for k in [0.6, 1.0] {
            let direct = |e: [f64; 3]| {
                let te = into_table.apply(dec(e)).map(|v| t.transfer.encode(v));
                let r = t.apply_encoded(te, k).map(|v| t.transfer.decode(v));
                enc(back.apply(r))
            };
            let sdr = t.bake(&to_out, k, 1.0).unwrap();
            let hdr = t.bake(&to_out, k, 8.0).unwrap();
            let lower = size.clamp(33, 65) - 1;
            assert!(hdr.size <= lower + lower.div_ceil(2) + 1, "{size} {space:?}: {} points", hdr.size);
            let dom = hdr.domain_max;
            let (mut below, mut above) = (0f64, 0f64);
            for i in 0..6000u32 {
                let h = |s: u32| f64::from((i.wrapping_mul(2_654_435_761).wrapping_add(s.wrapping_mul(40_503))) % 10_007) / 10_006.0;
                let e = [h(1), h(2), h(3)];
                let worst = |got: [f32; 3], want: [f64; 3]| (0..3).map(|c| (f64::from(got[c]) - want[c]).abs()).fold(0.0, f64::max);
                below = below.max(worst(sdr.apply(e.map(|v| v as f32)), direct(e)));
                let e: [f64; 3] = std::array::from_fn(|c| e[c] * f64::from(dom[c]));
                if e.iter().any(|v| *v > 1.0) {
                    above =
                        above.max(worst(crate::finish::lut_hdr(&hdr, 1.0, e.map(|v| v as f32), Some(&t.clip_space(&to_out)), knee(&hdr)), direct(e)));
                }
            }
            eprintln!("{size} {primaries}/{transfer} {space:?} Amount {k}: {} points, below SDR white {below:.2e}, above {above:.2e}", hdr.size);
            assert!(above < ABOVE_TOLERANCE.max(below * 2.0), "{size} {space:?} Amount {k}: above SDR white {above}, below {below}");
        }
    }
}

/// A curve's input samples and a colour probe stop before the profile's LUT step, so they never decode or bake the
/// profile's colour table: no bake is computed for them, and the table isn't decoded. Before, both baked it (a decode
/// and a bake of a whole grid on a first use) for nothing.
#[test]
fn curve_samples_and_colour_probes_never_bake_the_table() {
    let id = "lut:test-table-no-bake-for-samples";
    // (a table of this test's own, in this test thread's cache)
    let text = table(17, |c| [c[0] * 0.87, c[1], c[2] * 0.93 + 0.01], (4, 1, 0, 0.0, 2.0));
    with_table(id, &text, || {
        let mut s = DevelopSettings::default();
        s.profile.id = id.into();
        s.profile.amount = 70.0;
        let before = color_table::computing::count();
        let r = crate::curve_input::render(&source(), &info(), &s, &RenderRequest::fit(16, 8), None, crate::curve_input::CurveInput::Master);
        assert!(r.is_ok());
        let probe = crate::colorops::sample(&source(), &info(), &s, lightcraft_geom::Point::new(0.5, 0.5), crate::colorops::ColorInput::Mixer);
        assert!(probe.is_ok());
        assert_eq!(color_table::computing::count() - before, 0, "no bake for the samples");
        let table = info().profiles.table(id).unwrap();
        assert!(!table.is_decoded(), "nor a decode");
        // a render does bake it
        let _ = crate::render(&source(), &info(), &s, &RenderRequest::fit(16, 8));
        assert_eq!(color_table::computing::count() - before, 1);
    });
}

/// In HDR, an extending colour table carries the excess outside 0–1 in its own encoding instead of
/// the output encoding: highlights match direct evaluation in the table's space and curve across
/// primaries, transfer curves, output spaces, and Amounts, while SDR and `sdr_only` tables keep
/// their baked 0–1 behaviour.
#[test]
fn an_hdr_extend_table_carries_excess_in_its_own_encoding() {
    let scale_r = |c: [f64; 3]| [c[0] * 0.5, c[1], c[2]];
    let cases: [(OutputSpace, (u32, u32)); 4] =
        [(OutputSpace::Srgb, (0, 2)), (OutputSpace::Srgb, (2, 2)), (OutputSpace::Srgb, (4, 4)), (OutputSpace::DisplayP3, (0, 3))];
    for (space, (primaries, transfer)) in cases {
        let t = color_table::decode(&table(9, scale_r, (primaries, transfer, 1, 0.0, 2.0))).unwrap();
        let lut = t.lut().unwrap();
        let to_out = space.from_working();
        let out = Mat3(to_out.map(|r| r.map(f64::from)));
        let into_table = REC2020.to_space(&t.primaries.space()).mul(&out.inverse().unwrap());
        let back = out.mul(&t.primaries.space().to_space(&REC2020));
        let ext = color_table::ExtendSpace { space: t.clip_space(&to_out), transfer: t.transfer };
        for k in [0.5f32, 1.0, 1.6] {
            let direct = |e: [f64; 3]| {
                let te = into_table.apply(dec(e)).map(|v| t.transfer.encode(v));
                let r = t.apply_encoded(te, f64::from(k)).map(|v| t.transfer.decode(v));
                enc(back.apply(r))
            };
            for e in [[2.0, 0.5, 0.5], [1.6, 1.2, 0.8], [0.4, 1.8, 0.3], [1.5, -0.1, 0.4]] {
                let got = ext.apply(&lut, k, e.map(|v| v as f32)).map(f64::from);
                let want = direct(e);
                assert!(close(got, want, 1e-3), "{space:?} table {primaries}/{transfer} k={k} {e:?}: {got:?}, directly {want:?}");
            }
        }
        // Adding excess in sRGB output encoding instead of Gamma 1.8 shifts highlights noticeably.
        if primaries == 0 && transfer == 2 {
            let e = [2.0f64, 0.5, 0.5];
            let got = ext.apply(&lut, 1.0, e.map(|v| v as f32)).map(f64::from);
            let baked = t.bake(&to_out, 1.0, 1.0).unwrap();
            let old = crate::finish::lut_hdr(&baked, 1.0, e.map(|v| v as f32), None, knee(&baked)).map(f64::from);
            assert!((got[0] - old[0]).abs() > 0.05, "expected table vs output encoding difference: got {got:?}, old {old:?}");
        }
    }

    // A non-finite channel keeps no excess and never turns the others into NaN: every output channel stays finite.
    let t = color_table::decode(&table(9, scale_r, (0, 2, 1, 0.0, 2.0))).unwrap();
    let lut = t.lut().unwrap();
    let ext = color_table::ExtendSpace { space: t.clip_space(&OutputSpace::Srgb.from_working()), transfer: t.transfer };
    for bad in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
        for k in [0.5f32, 1.0] {
            let got = ext.apply(&lut, k, [bad, 0.5, 0.5]);
            assert!(got.iter().all(|v| v.is_finite()), "k={k} {bad}: {got:?}");
            let got = ext.apply(&lut, k, [2.0, bad, 0.5]);
            assert!(got.iter().all(|v| v.is_finite()), "k={k} {bad}: {got:?}");
        }
    }

    // End-to-end HDR render matches direct evaluation in the table's encoding, and stays distinct
    // from SDR-only headroom carryover (which keeps the baked 0–1 table).
    let id_ext = "lut:test-table-hdr-extend-gamma18";
    let id_sdr = "lut:test-table-hdr-extend-gamma18-sdr-only";
    let text = table(9, scale_r, (0, 2, 1, 0.0, 2.0));
    let plain = render_hdr("lut:test-table-hdr-extend-gamma18-plain");
    let t = color_table::decode(&text).unwrap();
    let got = with_table(id_ext, &text, || render_hdr(id_ext));
    let want_t = t.apply_encoded(plain.map(|v| t.transfer.encode(v)), 1.0);
    let want = want_t.map(|v| t.transfer.decode(v));
    assert!(close(got, want, 0.01), "end-to-end HDR Extend: got {got:?}, want {want:?}");

    PROFILES.with(|p| p.borrow_mut().set(id_sdr, crate::imported::Registration { table: Some(t), sdr_only: true, ..Default::default() }));
    let sdr_only_out = render_hdr(id_sdr);
    unregister(id_sdr);
    assert!(sdr_only_out.iter().all(|v| *v > 0.5), "sdr_only Extend keeps headroom: {sdr_only_out:?}");
    let srgb_e = enc(plain);
    let baked = color_table::decode(&text).unwrap().bake(&OutputSpace::Srgb.from_working(), 1.0, 1.0).unwrap();
    let sdr_only_want = dec(crate::finish::lut_hdr(&baked, 1.0, srgb_e.map(|v| v as f32), None, knee(&baked)).map(f64::from));
    assert!(close(sdr_only_out, sdr_only_want, 0.01), "sdr_only keeps baked carryover: got {sdr_only_out:?}, want {sdr_only_want:?}");
}
