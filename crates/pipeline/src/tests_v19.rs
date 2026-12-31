//! Processes V18 and V19 as LightCraft 0.23.0 shipped them (#7576). Tools of the same series that were merged after that
//! release start at V22: photos edited in 0.23.0 must not change.

use lightcraft_develop::{DevelopSettings, Process, Wheel};
use lightcraft_raster::Rgb32f;

use crate::{DeepSamples, OutputDepth, RenderRequest, SourceInfo, render};

type Edit = (&'static str, fn(&mut DevelopSettings));

const EDITS: [Edit; 5] = [
    ("Color Mixer", |s| (s.mixer.orange.sat, s.mixer.blue.hue, s.mixer.green.lum) = (-60.0, -40.0, 70.0)),
    ("Color Grading", |s| {
        s.grading.shadows = Wheel { hue: 220.0, sat: 40.0, lum: 0.0 };
        s.grading.highlights = Wheel { hue: 45.0, sat: 30.0, lum: -10.0 };
        s.grading.global = Wheel { hue: 120.0, sat: 20.0, lum: 10.0 };
    }),
    ("Highlights", |s| s.light.highlights = -70.0),
    ("Shadows", |s| s.light.shadows = 60.0),
    ("Color Mixer with a curve and Saturation", |s| {
        s.mixer.green.hue = 30.0;
        s.mixer.red.lum = -20.0;
        s.curve.lights = 40.0;
        s.color.saturation = 16.0;
    }),
];

/// Six pixels of a small chart, eight hues in four brightnesses, rendered with `edit` as a raw on `process`.
fn samples(process: Process, edit: fn(&mut DevelopSettings), info: &SourceInfo) -> Vec<[u16; 3]> {
    const HUES: [[f32; 3]; 8] =
        [[1.6, 0.6, 0.5], [1.5, 0.9, 0.4], [1.2, 1.1, 0.3], [0.5, 1.4, 0.5], [0.4, 1.2, 1.2], [0.4, 0.7, 1.7], [1.0, 0.5, 1.6], [1.0, 1.0, 1.0]];
    let src = Rgb32f::from_fn(128, 64, |x, y| HUES[x / 16].map(|c| c * [0.02, 0.09, 0.3, 0.9][y / 16]));
    let mut s = DevelopSettings { process: process.version(), ..Default::default() };
    edit(&mut s);
    let req = RenderRequest { depth: OutputDepth::U16, ..RenderRequest::fit(128, 64) };
    let Some(DeepSamples::U16(v)) = render(&src, info, &s, &req).deep.map(|d| d.samples) else { panic!("16-bit samples") };
    [(8, 40), (24, 24), (56, 40), (72, 8), (88, 40), (120, 56)].map(|(x, y)| std::array::from_fn(|k| v[(y * 128 + x) * 3 + k])).to_vec()
}

/// What 0.23.0 rendered: the samples of each of [`EDITS`], captured at the tag v0.23.0. V18 and V19 differ only with noise
/// reduction.
#[rustfmt::skip]
const AS_IN_0_23: [[[u16; 3]; 6]; 5] = [
    [[55767, 27383, 27212], [26603, 22368, 19381], [14305, 53775, 32280], [0, 12095, 11698], [6015, 34847, 49707], [58854, 58854, 58854]],
    [[56660, 27980, 23872], [31042, 21941, 13686], [2516, 46673, 20886], [0, 12753, 14390], [14731, 34856, 49668], [60396, 59035, 52928]],
    [[49540, 24133, 23979], [30918, 20663, 12919], [0, 38875, 21504], [0, 12070, 11674], [13231, 31038, 47162], [43502, 43502, 43502]],
    [[55767, 27383, 27212], [31248, 20895, 13077], [0, 45997, 25713], [0, 13856, 13414], [14517, 33684, 51040], [58854, 58854, 58854]],
    [[65445, 25128, 25910], [35780, 21955, 10406], [0, 53346, 36564], [0, 12481, 12114], [3855, 38199, 62249], [63690, 63692, 63696]],
];

#[test]
fn an_edit_from_0_23_renders_as_it_did_there() {
    // (a source marked for the default base curve keeps its own tone too)
    for default_tone in [None, Some(0.0)] {
        let info = SourceInfo { raw: true, default_tone, ..Default::default() };
        for process in [Process::V18, Process::V19] {
            for ((name, edit), expected) in EDITS.into_iter().zip(&AS_IN_0_23) {
                let got = samples(process, edit, &info);
                // a quarter of an 8-bit step, for the platform's `powf` and `exp`
                let worst = got.iter().zip(expected).flat_map(|(g, w)| (0..3).map(move |k| g[k].abs_diff(w[k]))).max();
                assert!(worst <= Some(64), "{process:?} {name}, default curve {default_tone:?}: {worst:?}\n{got:?}");
            }
        }
        for (name, edit) in EDITS {
            assert_ne!(samples(Process::V22, edit, &info), samples(Process::V19, edit, &info), "{name}: V22 has the newer tools");
        }
    }
}
