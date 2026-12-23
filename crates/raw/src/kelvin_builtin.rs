//! Built-in white-balance presets for cameras whose raws carry neither colour matrices nor a preset table, feeding
//! the Kelvin scale of [`crate::kelvin_presets`].
//!
//! Nikon NEFs store only the as-shot multipliers (`WB_RBLevels`) and, in the maker note, the colour temperature the
//! camera states for the white-balance setting it shot with (`ColorTemperatureAuto`, `0x004f`: tag name from the
//! ExifTool Nikon tag documentation, read with exiftool run as a black-box tool on the files). A body's points are
//! the as-shot multipliers of its own photos shot at one preset each, placed at the temperature the camera itself
//! wrote for that preset. Presets off the daylight locus (fluorescent, flash) and shots with a fine-tune shift are
//! left out.
//!
//! Sources: own photos of each body listed (a reporter's samples, never committed), the camera's own stated
//! temperatures, and the ExifTool Nikon tag-name documentation (prose). The D90 is the exception to the camera's own
//! temperatures: it writes no `ColorTemperatureAuto`, so its points sit at the nominal temperatures of the white-balance
//! table in its user manual (fine-tune 0). The Z fc likewise writes none, so its points sit at the nominal temperatures
//! of the white-balance table in its reference guide, with the Kelvin shot at its own 5500 K, and so does the Z 6. No
//! matrices or third-party data.
use crate::kelvin_presets::KelvinPresets;

/// One body: its make's first word, its Exif model without the make, and five (Kelvin, R/G, B/G) points.
struct Builtin {
    make: &'static str,
    model: &'static str,
    points: [(f32, f32, f32); 5],
}

const BUILTINS: &[Builtin] = &[
    // Nikon Z5II (issue emmertex/lightcraft-classic#157): Incandescent 3000 K, Direct sunlight 5210 K, the Kelvin
    // setting at 5500 K, Cloudy 5990 K, Shade 8000 K (the temperatures the camera writes in `ColorTemperatureAuto`).
    // Natural Auto (the camera wrote 5030 K) reads back at 5036 K; Flash (5410 K nominal) at about 6500 K.
    Builtin {
        make: "NIKON",
        model: "Z5_2",
        points: [
            (3000.0, 1.138_671_9, 2.083_984_4),
            (5210.0, 1.726_562_5, 1.335_937_5),
            (5500.0, 1.771_484_4, 1.281_25),
            (5990.0, 1.839_843_8, 1.212_890_6),
            (8000.0, 2.097_656_3, 1.089_843_8),
        ],
    },
    // Nikon D90 (issue #5185): Incandescent 3000 K, the Kelvin setting at 5000 K, Direct sunlight 5200 K, Cloudy 6000 K,
    // Shade 8000 K (nominal temperatures from the D90 user manual, fine-tune 0; the D90 writes no `ColorTemperatureAuto`).
    Builtin {
        make: "NIKON",
        model: "D90",
        points: [
            (3000.0, 1.179_687_5, 2.097_656_3),
            (5000.0, 1.761_718_8, 1.347_656_3),
            (5200.0, 1.800_781_3, 1.308_593_8),
            (6000.0, 1.917_968_8, 1.187_5),
            (8000.0, 2.183_593_8, 1.062_5),
        ],
    },
    // Nikon Z fc (issue #4585): one scene, one preset each (_EFF6749-6756, no fine-tune). The Z fc writes no
    // `ColorTemperatureAuto` for its presets, so they sit at the nominal temperatures of the white-balance table in its
    // reference guide, the Kelvin setting at its own 5500 K.
    Builtin {
        make: "NIKON",
        model: "Z fc",
        points: [
            (3000.0, 1.226_562_5, 2.257_812_5), // Incandescent
            (5200.0, 1.882_812_5, 1.435_546_9), // Direct sunlight
            (5500.0, 1.935_546_9, 1.378_906_3), // Kelvin 5500 K
            (6000.0, 2.015_625, 1.304_687_5),   // Cloudy
            (8000.0, 2.318_359_4, 1.171_875),   // Shade
        ],
    },
    // Nikon Z 6 (issue #6349): one shot per preset, lens capped (fine-tune 0). The Z 6 writes no `ColorTemperatureAuto`
    // for its presets, so they sit at the nominal temperatures of the white-balance table in its reference guide, the
    // Kelvin setting at its own 5500 K. Its multipliers match the Z5II's preset for preset.
    Builtin {
        make: "NIKON",
        model: "Z 6",
        points: [
            (3000.0, 1.138_671_9, 2.083_984_4), // Incandescent
            (5200.0, 1.726_562_5, 1.335_937_5), // Direct sunlight
            (5500.0, 1.771_484_4, 1.281_25),    // Kelvin 5500 K
            (6000.0, 1.839_843_8, 1.212_890_6), // Cloudy
            (8000.0, 2.097_656_3, 1.089_843_8), // Shade
        ],
    },
];

fn find_builtin(make: Option<&str>, model: &str) -> Option<&'static Builtin> {
    let model = model.trim();
    BUILTINS.iter().find(|b| {
        let n = b.make.len();
        let bare = match (model.get(..n), model.get(n..)) {
            (Some(prefix), Some(rest)) if prefix.eq_ignore_ascii_case(b.make) => rest.trim_start(),
            _ => model,
        };
        make.is_none_or(|m| m.split_whitespace().next().is_some_and(|w| w.eq_ignore_ascii_case(b.make))) && bare.eq_ignore_ascii_case(b.model)
    })
}

/// Whether this Exif make and model has built-in presets.
pub fn covers(make: Option<&str>, model: &str) -> bool {
    find_builtin(make, model).is_some()
}

/// The built-in presets of this Exif make and model, if any.
pub fn find(make: Option<&str>, model: &str) -> Option<KelvinPresets> {
    let b = find_builtin(make, model)?;
    KelvinPresets::new(b.points.map(|(k, r, b)| (k, [r, 1.0, b])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_makes_a_curve() {
        for b in BUILTINS {
            assert!(find(Some(b.make), b.model).is_some(), "{} {}", b.make, b.model);
        }
    }

    #[test]
    fn z5ii_reads_its_own_shots_near_the_camera_temperatures() {
        let p = find(Some("NIKON CORPORATION"), "NIKON Z5_2").unwrap();
        // Natural Auto, not on the curve: the camera wrote 5030 K for it
        let (t, tint) = p.temp_tint([1.695_312_5, 1.0, 1.373_046_9]).unwrap();
        assert!((1e6 / t - 1e6 / 5030.0).abs() < 10.0 && tint.abs() < 5.0, "{t} {tint}");
        // Flash (nominally 5410 K) sits near the curve on the daylight side
        let (t, tint) = p.temp_tint([1.916_015_6, 1.0, 1.164_062_5]).unwrap();
        assert!((5000.0..7500.0).contains(&t) && tint.abs() < 10.0, "{t} {tint}");
        // the 5990 K Kelvin shot with a green-magenta fine-tune shift: daylight, clearly tinted
        let (t, tint) = p.temp_tint([1.531_25, 1.0, 1.074_218_8]).unwrap();
        assert!((4000.0..7500.0).contains(&t) && tint.abs() > 20.0, "{t} {tint}");
    }

    #[test]
    fn d90_builtin_reads_its_nominal_temperatures() {
        assert!(covers(Some("NIKON CORPORATION"), "NIKON D90"), "NIKON D90");
        let found = find(Some("NIKON CORPORATION"), "NIKON D90");
        assert!(found.is_some(), "NIKON D90");
        let p = found.unwrap();
        let b = find_builtin(Some("NIKON CORPORATION"), "NIKON D90").unwrap();
        for &(k, r, blue) in &b.points {
            let (t, tint) = p.temp_tint([r, 1.0, blue]).unwrap();
            assert!((t - k as f64).abs() < 1.0 && tint.abs() < 1.0, "{k}: {t} {tint}");
        }
        assert!(covers(None, "D90") && covers(Some("Nikon"), "nikon d90"));
    }

    #[test]
    fn d90_builtin_reads_held_out_shots_in_range() {
        let p = find(Some("NIKON CORPORATION"), "NIKON D90").unwrap();
        // Flash (nominal 5400 K, not in the table) sits between Cloudy and Shade
        let (t, _) = p.temp_tint([1.976_562_5, 1.0, 1.152_343_75]).unwrap();
        assert!((6000.0..=8000.0).contains(&t), "{t}");
        // Auto in a tungsten-lit room reads at or below Incandescent
        let (t, _) = p.temp_tint([1.089_843_75, 1.0, 2.148_437_5]).unwrap();
        assert!(t <= 3000.0, "{t}");
    }

    #[test]
    fn z_fc_builtin_covers_and_reads_5000k_shot() {
        assert!(covers(Some("NIKON CORPORATION"), "NIKON Z fc") && covers(None, "Z fc"));
        let p = find(Some("NIKON CORPORATION"), "NIKON Z fc").unwrap();
        // the recorded Z fc shot at the 5000 K the camera wrote for it
        let (t, tint) = p.temp_tint([1.863_281_25, 1.0, 1.496_093_75]).unwrap();
        assert!((1e6 / t - 1e6 / 5000.0).abs() < 10.0 && tint.abs() < 5.0, "{t} {tint}");
    }

    #[test]
    fn z_fc_builtin_covers_and_reads_5000k_shot_review_regression_1() {
        assert!(covers(Some("NIKON CORPORATION"), "NIKON Z fc") && covers(None, "Z fc"));
        let p = find(Some("NIKON CORPORATION"), "NIKON Z fc").unwrap();
        // the recorded Z fc shot at the 5000 K the camera wrote for it
        let (t, tint) = p.temp_tint([1.863_281_25, 1.0, 1.496_093_75]).unwrap();
        assert!((1e6 / t - 1e6 / 5000.0).abs() < 10.0 && tint.abs() < 5.0, "{t} {tint}");
    }

    #[test]
    fn z_fc_builtin_reads_natural_light_auto_shot_in_range() {
        let p = find(Some("NIKON CORPORATION"), "NIKON Z fc").unwrap();
        // Natural light auto (the camera wrote 5550 K, _EFF6750), not on the curve: daylight with a slight tint
        let (t, tint) = p.temp_tint([2.003_906_3, 1.0, 1.412_109_4]).unwrap();
        assert!((1e6 / t - 1e6 / 5550.0).abs() < 15.0 && tint.abs() < 15.0, "{t} {tint}");
    }

    #[test]
    fn z_fc_builtin_covers_and_reads_its_table_points() {
        let p = find(Some("NIKON CORPORATION"), "NIKON Z fc").unwrap();
        let b = find_builtin(Some("NIKON CORPORATION"), "NIKON Z fc").unwrap();
        for &(k, r, blue) in &b.points {
            let (t, tint) = p.temp_tint([r, 1.0, blue]).unwrap();
            assert!((t - k as f64).abs() < 1.0 && tint.abs() < 1.0, "{k}: {t} {tint}");
        }
    }

    #[test]
    fn z_6_builtin_reads_5000k_shot_and_leaves_z_6ii_out() {
        assert!(covers(Some("NIKON CORPORATION"), "NIKON Z 6") && !covers(Some("NIKON CORPORATION"), "NIKON Z 6_2"));
        let p = find(Some("NIKON CORPORATION"), "NIKON Z 6").unwrap();
        // a Z 6 shot at the Kelvin setting 5000 K (fine-tune 0), not one of the table's points
        let (t, tint) = p.temp_tint([1.691_406_25, 1.0, 1.378_906_25]).unwrap();
        assert!((1e6 / t - 1e6 / 5000.0).abs() < 10.0 && tint.abs() < 5.0, "{t} {tint}");
    }

    #[test]
    fn matching() {
        assert!(covers(Some("NIKON CORPORATION"), "NIKON Z5_2") && covers(None, "Z5_2") && covers(Some("Nikon"), "nikon z5_2"));
        assert!(!covers(Some("NIKON CORPORATION"), "NIKON Z5") && !covers(Some("SONY"), "Z5_2") && !covers(None, "") && !covers(None, "NIK"));
    }
}
