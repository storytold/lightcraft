// Camera colour matrices fitted to our own photographs of a ColorChecker Classic (post-November-2014 formulation),
// for cameras with no published spectral sensitivities. Kept by hand: each row's capture, fit and checks are in
// clean-room/crw/10-chart-calibration.md (scripts local-only). Reference colours: X-Rite's published L*a*b* (D50) for
// the chart, as packaged by colour-science (BSD-3-Clause). No number comes from Adobe or from a GPL raw decoder.
use super::Camera;
use lightcraft_color::Mat3;

#[rustfmt::skip]
pub(super) const CAMERAS: &[Camera] = &[
    // Canon EOS D60 (CRW), the maintainer's body, ISO 100. Matrix 1: one ~2,900 K tungsten bulb, 11 frames, filed as
    // Standard Illuminant A; matrix 2: direct afternoon sun, ~4,850 K, 20 frames, filed as D50 (both temperatures from
    // the camera's own white-balance presets). Fitted on chromaticity with neutral held at D50 (the sunlit chart was
    // unevenly lit): CIEDE2000 mean 2.42 / 1.70 on the 24 patches, 2.74 / 1.97 leaving each patch out.
    Camera {
        make: "Canon",
        model: "EOS D60",
        illuminant: [17, 23],
        color_matrix: [Mat3([[0.950961, -0.345297, 0.112165], [-0.545579, 1.400621, 0.558365], [-0.123107, 0.222004, 1.026236]]), Mat3([[0.609694, -0.127035, -0.045387], [-0.461201, 1.16644, 0.337283], [-0.115992, 0.229363, 0.791647]])],
        forward_matrix: [Mat3([[0.763921, 0.183562, 0.016813], [0.268545, 0.944022, -0.212567], [0.100742, -0.431647, 1.15601]]), Mat3([[0.757277, 0.190573, 0.016446], [0.291782, 1.009128, -0.300909], [0.026419, -0.264451, 1.063137]])],
    },
    // Sony DSC-RX1RM3 (ARW), fitted from our ColorChecker Classic photograph (RX100769.ARW, ~5134 K daylight)
    // against X-Rite's published D50 L*a*b* values.
    Camera {
        make: "Sony",
        model: "DSC-RX1RM3",
        illuminant: [23, 23],
        color_matrix: [Mat3([[0.197442, -0.063822, -0.0171], [-0.108009, 0.307967, 0.064303], [-0.01672, 0.035753, 0.15488]]), Mat3([[0.197442, -0.063822, -0.0171], [-0.108009, 0.307967, 0.064303], [-0.01672, 0.035753, 0.15488]])],
        forward_matrix: [Mat3([[0.640397, 0.305618, 0.018281], [0.217246, 0.972312, -0.189558], [0.017039, -0.203911, 1.011977]]), Mat3([[0.640397, 0.305618, 0.018281], [0.217246, 0.972312, -0.189558], [0.017039, -0.203911, 1.011977]])],
    },
];
