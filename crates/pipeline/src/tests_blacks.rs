//! Process V31 (#1371): global Blacks on a raw moves the shadows in even steps, with the raw's own camera curve, the
//! fitted default curve or the generic curve; V1 to V30 keep their Blacks.

use lightcraft_develop::{DevelopSettings, Process, ProcessVersion, controls};
use lightcraft_raster::Rgb32f;

use crate::{DeepSamples, OutputDepth, RenderRequest, SourceInfo, render};

/// 480 × 320: luminance rising over 12 stops left to right (up to about 2.2 stops over grey at
/// `gain` 1), four colour bands, thin bright and dark lines, a few clipped highlights; `gain`
/// scales it.
pub(crate) fn scene(gain: f32) -> Rgb32f {
    Rgb32f::from_fn(480, 320, |x, y| {
        let v = 0.0002 * 1.0175f32.powi(x as i32);
        let c = match y / 80 {
            0 => [v, v, v],
            1 => [v * 1.3, v * 0.8, v * 0.4],
            2 => [v * 0.35, v * 0.9, v * 1.4],
            _ => [v * 0.9, v * 0.3, v * 1.1],
        };
        let c = if x % 16 == 7 {
            c.map(|k| k * 2.5)
        } else if y % 16 == 11 {
            c.map(|k| k * 0.35)
        } else if x > 440 && y % 40 < 3 {
            [4.0, 4.0, 4.0]
        } else {
            c
        };
        c.map(|k| k * gain)
    })
}

/// A raw on the generic curve: no camera look, no profile.
pub(crate) fn raw() -> SourceInfo {
    SourceInfo { raw: true, as_shot_temp: 5200.0, as_shot_tint: 4.0, ..Default::default() }
}

/// A raw with a tone fitted to its camera JPEG.
pub(crate) fn camera_look() -> SourceInfo {
    let knots = std::array::from_fn(|i| {
        let x = 0.004 * 1.18f32.powi(i as i32);
        [x, 1.0 - (-2.0 * x).exp()]
    });
    let curve = crate::tone::CameraTone::new(knots).unwrap().with_chroma([1.3, 1.2, 1.1, 1.0, 0.9, 0.7, 0.5, 0.4]).unwrap();
    SourceInfo { camera_tone: Some(curve), ..raw() }
}

/// A raw through a camera profile without a tone curve of its own: from V22 the fitted default curve
/// ([`crate::default_tone`]).
pub(crate) fn default_curve() -> SourceInfo {
    SourceInfo { default_tone: Some(0.0), ..raw() }
}

pub(crate) fn settings(process: Process, edits: &[(&str, f64)]) -> DevelopSettings {
    let mut s = DevelopSettings { process: process.version(), ..DevelopSettings::for_raw(5200.0, 4.0) };
    for (id, v) in edits {
        controls::set(&mut s, id, *v);
    }
    s
}

/// 8-bit Rec. 709 luma of every pixel of a render of `src`.
fn luma(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> Vec<f32> {
    let img = render(src, info, s, &RenderRequest::fit(480, 480)).image;
    img.data.iter().map(|p| 0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32).collect()
}

/// The 16-bit samples of a render of `src`.
pub(crate) fn deep(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> Vec<u16> {
    let req = RenderRequest { depth: OutputDepth::U16, ..RenderRequest::fit(480, 480) };
    match render(src, info, s, &req).deep.map(|d| d.samples) {
        Some(DeepSamples::U16(v)) => v,
        _ => panic!("16-bit samples"),
    }
}

/// Follow the same shadow pixels throughout the sweep. Including already black
/// pixels would hide a stalled response, and reselecting would change the sample.
#[test]
fn v31_blacks_move_raw_shadows_evenly() {
    let src = scene(1.0);
    for info in [raw(), camera_look(), default_curve()] {
        let at = |process, b| luma(&src, &info, &settings(process, &[("light.blacks", b)]));
        let base = at(Process::V30, 0.0);
        assert_eq!(base, at(Process::V31, 0.0));
        let band: Vec<_> = (0..base.len()).filter(|&i| (24.0..56.0).contains(&base[i])).collect();
        let sweep = |process| {
            let mut clipped = 0;
            [-100., -75., -50., -25., 0., 25., 50., 75., 100.].map(|b| {
                let edited = at(process, b);
                if process == Process::V31 && b <= 0.0 {
                    let zeros = edited.iter().filter(|&&y| y == 0.0).count();
                    if b > -100.0 {
                        assert!(zeros < clipped, "clipping stalled at {b}: {zeros} vs {clipped}");
                    }
                    clipped = zeros;
                }
                band.iter().map(|&i| edited[i]).sum::<f32>() / band.len() as f32
            })
        };
        let old = sweep(Process::V30);
        let new = sweep(Process::V31);
        let name = (info.camera_tone.is_some(), info.default_tone.is_some());
        eprintln!("(camera, default curve) = {name:?}: V30 {old:.2?}, V31 {new:.2?}");
        let steps: Vec<_> = new.windows(2).map(|w| w[1] - w[0]).collect();
        let mean = (new[8] - new[0]) / 8.0;
        assert!(mean > 5.0 && steps.iter().all(|&d| (0.5 * mean..1.5 * mean).contains(&d)), "{name:?}: {steps:?}");
    }
}

pub(super) fn gradient(adjust: lightcraft_develop::LocalAdjustments) -> lightcraft_develop::Mask {
    lightcraft_develop::Mask {
        components: vec![lightcraft_develop::MaskComponent {
            name: None,
            op: lightcraft_develop::MaskOp::Add,
            invert: false,
            shape: lightcraft_develop::MaskShape::Linear { start: lightcraft_geom::Point::new(0.2, 0.0), end: lightcraft_geom::Point::new(0.8, 1.0) },
        }],
        adjust,
        ..Default::default()
    }
}

/// V31 changes global Blacks on raws only: masked Blacks, the ProRAW chain and rendered images render as on
/// V30, while global Blacks on a raw outside the ProRAW chain does change.
#[test]
fn v31_keeps_local_proraw_and_display_blacks() {
    let src = scene(1.0);
    for info in [camera_look(), raw(), default_curve(), crate::tests_proraw::proraw_info(), SourceInfo::default()] {
        let even = info.raw && info.proraw.is_none();
        let at = |p: Process, s: &DevelopSettings| deep(&src, &info, &DevelopSettings { process: p.version(), ..s.clone() });
        for amount in [-50., 50.] {
            let mut s = settings(Process::V30, &[("light.blacks", amount)]);
            let edited = at(Process::V30, &s);
            assert_ne!(edited, at(Process::V30, &settings(Process::V30, &[])), "{amount}");
            assert_eq!(at(Process::V31, &s) != edited, even, "global Blacks {amount}");
            if even {
                s.light.blacks = 0.0;
                s.masks = vec![gradient(lightcraft_develop::LocalAdjustments { blacks: amount, ..Default::default() })];
                let masked = at(Process::V30, &s);
                assert_ne!(masked, at(Process::V30, &settings(Process::V30, &[])), "masked {amount}");
                assert_eq!(at(Process::V31, &s), masked, "masked Blacks {amount}");
            }
        }
    }
}

/// From V50 Blacks below 0 moves the black point of a rendered image: it darkens all the way down the slider, crushes a
/// large share of the frame to black at -100 where V48 barely does, and leaves white on white.
#[test]
fn v50_blacks_move_the_black_point_of_rendered_images() {
    let src = scene(1.0);
    let at = |process, b| luma(&src, &SourceInfo::default(), &settings(process, &[("light.blacks", b)]));
    let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len() as f32;
    let black = |v: &[f32]| v.iter().filter(|&&y| y == 0.0).count();

    let sweep = [0., -25., -50., -75., -100.].map(|b| at(Process::V50, b));
    let means = sweep.each_ref().map(|v| mean(v));
    assert!(means.windows(2).all(|w| w[1] < w[0]), "{means:?}");

    let (neutral, full, old) = (&sweep[0], &sweep[4], at(Process::V48, -100.0));
    let gained = black(full).saturating_sub(black(neutral));
    assert!(gained > neutral.len() / 4, "V50 gained {gained} black pixels");
    let old_gained = black(&old).saturating_sub(black(neutral));
    assert!(old_gained < gained / 4, "V48 gained {old_gained}, V50 {gained}");

    // inside a clipped highlight
    let white = 480 + 460;
    assert!(full[white] >= neutral[white] - 0.5 && full[white] > 254.0, "white {} vs {}", full[white], neutral[white]);
}

/// V50's rendered-source Blacks keeps hue: a dark orange gets darker and stays orange. Per channel its green reaches
/// black while red is still well above it, which turns it red.
#[test]
fn v50_blacks_keep_the_hue_of_dark_orange() {
    // sRGB (134, 70, 1) in the linear Rec.2020 working space, hue about 31°
    let to_working = lightcraft_color::SRGB.to_space(&lightcraft_color::REC2020);
    let orange = to_working.apply_f32([134u8, 70, 1].map(|v| lightcraft_color::transfer::srgb_to_linear(f32::from(v) / 255.0)));
    let src = Rgb32f::filled(32, 32, orange);
    // hue (degrees, for a colour with red largest and blue smallest) and Rec. 709 luma of the patch's mean
    let at = |blacks| {
        let mut s = DevelopSettings { process: Process::V50.version(), ..Default::default() };
        controls::set(&mut s, "light.blacks", blacks);
        let img = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(32, 32)).image;
        let [r, g, b] = std::array::from_fn(|k| img.data.iter().map(|p| f32::from(p[k])).sum::<f32>() / img.data.len() as f32);
        assert!(r > g && g >= b, "{blacks}: {r} {g} {b}");
        (60.0 * (g - b) / (r - b), 0.2126 * r + 0.7152 * g + 0.0722 * b)
    };
    let (neutral, full) = (at(0.0), at(-100.0));
    assert!((full.0 - neutral.0).abs() < 8.0, "hue {} -> {}", neutral.0, full.0);
    assert!(full.1 < 0.8 * neutral.1, "luma {} -> {}", neutral.1, full.1);
}

/// V50 changes only Blacks below 0 on rendered images: Blacks above 0, Contrast, masked Blacks and every raw render as
/// on V49.
#[test]
fn v50_keeps_every_other_blacks_and_contrast() {
    let src = scene(1.0);
    let at = |info: &SourceInfo, v: ProcessVersion, s: &DevelopSettings| deep(&src, info, &DevelopSettings { process: v, ..s.clone() });
    let same = |info: &SourceInfo, s: &DevelopSettings| at(info, Process::V49.version(), s) == at(info, Process::V50.version(), s);
    let rendered = SourceInfo::default();

    let darker = settings(Process::V49, &[("light.blacks", -50.0), ("light.contrast", 20.0)]);
    assert!(!same(&rendered, &darker));

    assert!(same(&rendered, &settings(Process::V49, &[("light.blacks", 50.0), ("light.contrast", 20.0)])), "Blacks +50");
    assert!(same(&rendered, &settings(Process::V49, &[("light.contrast", 20.0)])), "Contrast alone");
    let mut masked = settings(Process::V49, &[]);
    masked.masks = vec![gradient(lightcraft_develop::LocalAdjustments { blacks: -50.0, ..Default::default() })];
    assert!(same(&rendered, &masked), "masked Blacks");
    for info in [raw(), camera_look(), default_curve(), crate::tests_proraw::proraw_info()] {
        for blacks in [-50.0, 50.0] {
            assert!(same(&info, &settings(Process::V49, &[("light.blacks", blacks), ("light.contrast", 20.0)])), "raw Blacks {blacks}");
        }
    }
}

/// 16-bit samples of renders with global Blacks (and Contrast) set, on every kind of raw and a rendered image, for
/// processes up to V30.
fn locked_samples() -> Vec<[u16; 3]> {
    const AT: [(usize, usize); 6] = [(20, 20), (60, 100), (110, 180), (180, 260), (263, 210), (400, 60)];
    let src = scene(1.0);
    let mut out = Vec::new();
    for info in [raw(), camera_look(), default_curve(), crate::tests_proraw::proraw_info(), SourceInfo::default()] {
        for process in [Process::V4, Process::V17, Process::V18, Process::V24, Process::V26, Process::V28, Process::V30] {
            for blacks in [-60.0, 40.0] {
                let v = deep(&src, &info, &settings(process, &[("light.blacks", blacks), ("light.contrast", 20.0)]));
                for (x, y) in AT {
                    let i = (y * 480 + x) * 3;
                    out.push([v[i], v[i + 1], v[i + 2]]);
                }
            }
        }
    }
    out
}

/// V1 to V30 render global Blacks exactly as main did before the even Blacks (V1 to V24 samples captured at
/// d40eeca51, V28's at 325a11d72, V30's at ef072e5f9; V26's, which bounds white balance only at extreme tint,
/// match V24's here; V18's on the default curve are the generic curve's again, as in 0.23.0, #7576), a saved 25 renders as V24, a saved 27 as V26 and a saved 29 as V28, and V31 takes the even
/// Blacks.
#[test]
fn processes_before_v31_keep_their_blacks() {
    let got = locked_samples();
    assert_eq!(got.len(), LOCKED.len(), "{got:?}");
    let worst = got.iter().zip(&LOCKED).flat_map(|(g, w)| (0..3).map(move |k| g[k].abs_diff(w[k]))).max().unwrap_or(0);
    // exact on Linux x86_64, where the samples were captured. The 2 elsewhere is an allowance for the
    // platform's `powf` / `exp2` / `log2`, not a measured bound: if only another platform fails, compare
    // its samples with main's on that platform before suspecting the render
    let tolerance = if cfg!(all(target_os = "linux", target_arch = "x86_64")) { 0 } else { 2 };
    assert!(worst <= tolerance, "worst difference {worst} 16-bit steps\n{got:?}");
    let src = scene(1.0);
    for info in [raw(), camera_look(), default_curve()] {
        let at = |v: ProcessVersion| {
            let mut s = settings(Process::V24, &[("light.blacks", -60.0), ("light.contrast", 20.0)]);
            s.process = v;
            deep(&src, &info, &s)
        };
        assert_eq!(at(ProcessVersion(25)), at(Process::V24.version()), "a saved 25 renders as V24");
        assert_eq!(at(ProcessVersion(27)), at(Process::V26.version()), "a saved 27 renders as V26");
        assert_eq!(at(ProcessVersion(29)), at(Process::V28.version()), "a saved 29 renders as V28");
        assert_ne!(at(Process::V31.version()), at(Process::V30.version()));
    }
}

#[rustfmt::skip]
const LOCKED: [[u16; 3]; 420] = [
    [1, 1, 1], [4, 2, 1], [0, 7, 10], [32, 6, 31], [0, 10648, 13262], [33221, 33221, 33221],
    [7403, 7403, 7403], [10621, 6563, 3775], [0, 8542, 10770], [13144, 4527, 12836], [0, 18040, 22010], [34949, 34949, 34949],
    [1, 1, 1], [4, 2, 1], [0, 7, 10], [32, 6, 31], [0, 10648, 13262], [33221, 33221, 33221],
    [7403, 7403, 7403], [10625, 6561, 3768], [0, 8542, 10770], [13143, 4528, 12835], [0, 18040, 22010], [34949, 34949, 34949],
    [1, 1, 1], [4, 2, 1], [0, 7, 10], [32, 6, 31], [0, 10648, 13262], [33221, 33221, 33221],
    [7403, 7403, 7403], [10625, 6561, 3768], [0, 8542, 10770], [13143, 4528, 12835], [0, 18040, 22010], [34949, 34949, 34949],
    [1, 1, 1], [4, 2, 1], [0, 7, 10], [32, 6, 31], [0, 10648, 13262], [33221, 33221, 33221],
    [7403, 7403, 7403], [10625, 6561, 3768], [0, 8542, 10770], [13143, 4528, 12835], [0, 18040, 22010], [34949, 34949, 34949],
    [1, 1, 1], [4, 2, 1], [0, 7, 10], [32, 6, 31], [0, 10648, 13262], [33221, 33221, 33221],
    [7403, 7403, 7403], [10625, 6561, 3768], [0, 8542, 10770], [13143, 4528, 12835], [0, 18040, 22010], [34949, 34949, 34949],
    [1, 1, 1], [4, 2, 1], [0, 7, 10], [32, 6, 31], [0, 10648, 13262], [33221, 33221, 33221],
    [7403, 7403, 7403], [10625, 6561, 3768], [0, 8542, 10770], [13143, 4528, 12835], [0, 18040, 22010], [34949, 34949, 34949],
    [1, 1, 1], [4, 2, 1], [0, 7, 10], [32, 6, 31], [0, 10648, 13262], [33221, 33221, 33221],
    [7403, 7403, 7403], [10625, 6561, 3768], [0, 8542, 10770], [13143, 4528, 12835], [0, 18040, 22010], [34949, 34949, 34949],
    [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 15531, 20211], [40542, 40542, 40542],
    [629, 629, 629], [2294, 858, 235], [0, 2725, 3931], [8824, 1356, 8563], [0, 23805, 29158], [43958, 43958, 43958],
    [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 15531, 20211], [40542, 40542, 40542],
    [629, 629, 629], [2296, 857, 234], [0, 2725, 3931], [8823, 1356, 8563], [0, 23805, 29158], [43958, 43958, 43958],
    [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 15531, 20211], [40542, 40542, 40542],
    [629, 629, 629], [2296, 857, 234], [0, 2725, 3931], [8823, 1356, 8563], [0, 23805, 29158], [43958, 43958, 43958],
    [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 15531, 20211], [40542, 40542, 40542],
    [629, 629, 629], [2296, 857, 234], [0, 2725, 3931], [8823, 1356, 8563], [0, 23805, 29158], [43958, 43958, 43958],
    [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 15531, 20211], [40542, 40542, 40542],
    [629, 629, 629], [2296, 857, 234], [0, 2725, 3931], [8823, 1356, 8563], [0, 23805, 29158], [43958, 43958, 43958],
    [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 15531, 20211], [40542, 40542, 40542],
    [629, 629, 629], [2296, 857, 234], [0, 2725, 3931], [8823, 1356, 8563], [0, 23805, 29158], [43958, 43958, 43958],
    [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 15531, 20211], [40542, 40542, 40542],
    [629, 629, 629], [2296, 857, 234], [0, 2725, 3931], [8823, 1356, 8563], [0, 23805, 29158], [43958, 43958, 43958],
    [1, 1, 1], [4, 2, 1], [0, 7, 10], [32, 6, 31], [0, 10648, 13262], [33221, 33221, 33221],
    [7403, 7403, 7403], [10621, 6563, 3775], [0, 8542, 10770], [13144, 4527, 12836], [0, 18040, 22010], [34949, 34949, 34949],
    [1, 1, 1], [4, 2, 1], [0, 7, 10], [32, 6, 31], [0, 10648, 13262], [33221, 33221, 33221],
    [7403, 7403, 7403], [10625, 6561, 3768], [0, 8542, 10770], [13143, 4528, 12835], [0, 18040, 22010], [34949, 34949, 34949],
    [1, 1, 1], [4, 2, 1], [0, 7, 10], [32, 6, 31], [0, 10648, 13262], [33221, 33221, 33221],
    [7403, 7403, 7403], [10625, 6561, 3768], [0, 8542, 10770], [13143, 4528, 12835], [0, 18040, 22010], [34949, 34949, 34949],
    [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 11726, 15769], [46609, 46609, 46609],
    [25, 25, 25], [25, 25, 25], [25, 25, 25], [1843, 0, 1742], [0, 20507, 25221], [49022, 49022, 49022],
    [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 11726, 15769], [46609, 46609, 46609],
    [25, 25, 25], [25, 25, 25], [25, 25, 25], [1843, 0, 1742], [0, 20507, 25221], [49022, 49022, 49022],
    [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 11726, 15769], [46609, 46609, 46609],
    [25, 25, 25], [25, 25, 25], [25, 25, 25], [1843, 0, 1742], [0, 20507, 25221], [49022, 49022, 49022],
    [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 11726, 15769], [46609, 46609, 46609],
    [25, 25, 25], [25, 25, 25], [25, 25, 25], [1843, 0, 1742], [0, 20507, 25221], [49022, 49022, 49022],
    [0, 0, 0], [0, 0, 0], [0, 533, 1605], [8734, 0, 8505], [0, 24665, 30507], [42864, 42864, 42864],
    [6194, 6194, 6194], [10901, 6800, 4132], [0, 11090, 13804], [20078, 7953, 19583], [0, 31563, 38179], [45896, 45896, 45896],
    [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 23392, 28344], [43425, 43425, 43425],
    [0, 0, 0], [0, 0, 0], [0, 3177, 4421], [12970, 0, 12599], [14057, 28622, 33255], [44853, 44853, 44853],
    [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 23392, 28344], [43425, 43425, 43425],
    [0, 0, 0], [0, 0, 0], [0, 3177, 4421], [12970, 0, 12599], [14057, 28622, 33255], [44853, 44853, 44853],
    [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 23392, 28344], [43425, 43425, 43425],
    [0, 0, 0], [0, 0, 0], [0, 3177, 4421], [12970, 0, 12599], [14057, 28622, 33255], [44853, 44853, 44853],
    [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 23392, 28344], [43425, 43425, 43425],
    [0, 0, 0], [0, 0, 0], [0, 3177, 4421], [12970, 0, 12599], [14057, 28622, 33255], [44853, 44853, 44853],
    [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 23392, 28344], [43425, 43425, 43425],
    [0, 0, 0], [0, 0, 0], [0, 3177, 4421], [12970, 0, 12599], [14057, 28622, 33255], [44853, 44853, 44853],
    [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 23392, 28344], [43425, 43425, 43425],
    [0, 0, 0], [0, 0, 0], [0, 3177, 4421], [12970, 0, 12599], [14057, 28622, 33255], [44853, 44853, 44853],
    [149, 149, 149], [502, 224, 104], [0, 696, 1043], [3063, 545, 2940], [0, 14658, 18007], [33741, 33741, 33741],
    [203, 203, 203], [684, 305, 141], [0, 946, 1416], [3948, 736, 3809], [0, 15888, 19463], [33741, 33741, 33741],
    [149, 149, 149], [502, 224, 104], [0, 696, 1043], [3062, 546, 2940], [0, 14658, 18007], [33741, 33741, 33741],
    [203, 203, 203], [684, 305, 141], [0, 946, 1416], [3947, 736, 3809], [0, 15888, 19463], [33741, 33741, 33741],
    [149, 149, 149], [502, 224, 104], [0, 696, 1043], [3062, 546, 2940], [0, 14658, 18007], [33741, 33741, 33741],
    [203, 203, 203], [684, 305, 141], [0, 946, 1416], [3947, 736, 3809], [0, 15888, 19463], [33741, 33741, 33741],
    [149, 149, 149], [502, 224, 104], [0, 696, 1043], [3062, 546, 2940], [0, 14658, 18007], [33741, 33741, 33741],
    [203, 203, 203], [684, 305, 141], [0, 946, 1416], [3947, 736, 3809], [0, 15888, 19463], [33741, 33741, 33741],
    [149, 149, 149], [502, 224, 104], [0, 696, 1043], [3062, 546, 2940], [0, 14658, 18007], [33741, 33741, 33741],
    [203, 203, 203], [684, 305, 141], [0, 946, 1416], [3947, 736, 3809], [0, 15888, 19463], [33741, 33741, 33741],
    [149, 149, 149], [502, 224, 104], [0, 696, 1043], [3062, 546, 2940], [0, 14658, 18007], [33741, 33741, 33741],
    [203, 203, 203], [684, 305, 141], [0, 946, 1416], [3947, 736, 3809], [0, 15888, 19463], [33741, 33741, 33741],
    [149, 149, 149], [502, 224, 104], [0, 696, 1043], [3062, 546, 2940], [0, 14658, 18007], [33741, 33741, 33741],
    [203, 203, 203], [684, 305, 141], [0, 946, 1416], [3947, 736, 3809], [0, 15888, 19463], [33741, 33741, 33741],
];
