//! The shifted colour the Point Color field, strip and patch show.
use super::*;

#[test]
fn the_shifted_colour_follows_each_shift_from_the_sample() {
    let sample = PointColor { lum: 0.5, chroma: 0.1, hue: 30.0, ..PointColor::default() };
    let [l, c, h] = shifted(&sample);
    assert!((l - sample.lum).abs() < 1e-4 && (c - sample.chroma).abs() < 1e-4 && (h - sample.hue).abs() < 1e-3, "no shift, no change");
    for sign in [-1.0, 1.0] {
        let shift = 50.0 * sign;
        let hue = shifted(&PointColor { hue_shift: shift, ..sample });
        assert!((hue[2] - h) * sign > 0.0, "hue moves with its shift: {hue:?}");
        let sat = shifted(&PointColor { sat_shift: shift, ..sample });
        assert!((sat[1] - c) * sign > 0.0, "chroma moves with saturation: {sat:?}");
        let lum = shifted(&PointColor { lum_shift: shift, ..sample });
        assert!((lum[0] - l) * sign > 0.0, "lightness moves with luminance: {lum:?}");
    }
}
