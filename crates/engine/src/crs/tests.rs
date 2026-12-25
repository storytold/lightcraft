use super::registry::{ADOBE_CRS_FIELDS, MAPPED_CRS_FIELDS, METADATA_SKIPPED_CRS_FIELDS, REPORTED_CRS_FIELDS};
use super::*;
use lightcraft_develop::{DevelopSettings, Upright, VignetteStyle, WbMode, apply_partial};

/// A hand-written sidecar in attribute form (as many tools write it).
const SIDECAR: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
    crs:Version="99.0" crs:ProcessVersion="11.0" crs:WhiteBalance="Custom" crs:Temperature="5150" crs:Tint="+12"
    crs:Exposure2012="+0.65" crs:Contrast2012="-14" crs:Highlights2012="-58" crs:Shadows2012="+41"
    crs:Whites2012="+9" crs:Blacks2012="-17" crs:Texture="+6" crs:Clarity2012="+11" crs:Dehaze="+4"
    crs:Vibrance="+19" crs:Saturation="-3" crs:HueAdjustmentOrange="-7" crs:SaturationAdjustmentBlue="-22"
    crs:LuminanceAdjustmentAqua="+13" crs:ParametricShadows="+5" crs:ParametricHighlights="-8"
    crs:ParametricMidtoneSplit="55" crs:CurveRefineSaturation="40" crs:SplitToningShadowHue="210" crs:SplitToningShadowSaturation="14"
    crs:SplitToningHighlightHue="40" crs:SplitToningHighlightSaturation="9" crs:SplitToningBalance="+20"
    crs:ColorGradeMidtoneHue="120" crs:ColorGradeMidtoneSat="6" crs:ColorGradeBlending="70"
    crs:Sharpness="55" crs:SharpenRadius="+1.2" crs:SharpenDetail="30" crs:SharpenEdgeMasking="12"
    crs:LuminanceSmoothing="18" crs:ColorNoiseReduction="25" crs:PostCropVignetteAmount="-21"
    crs:PostCropVignetteStyle="2" crs:GrainAmount="15" crs:GrainSize="30" crs:GrainFrequency="60"
    crs:PerspectiveUpright="2" crs:PerspectiveVertical="-10" crs:AutoLateralCA="1" crs:ConvertToGrayscale="False"
    crs:ShadowTint="-7" crs:RedHue="+12" crs:RedSaturation="+20" crs:GreenHue="-5" crs:GreenSaturation="+3"
    crs:BlueHue="-15" crs:BlueSaturation="+25"
    crs:HasCrop="True" crs:CropTop="0.1" crs:CropLeft="0.05" crs:CropBottom="0.9" crs:CropRight="0.8" crs:CropAngle="1.5">
   <crs:ToneCurvePV2012>
    <rdf:Seq><rdf:li>0, 0</rdf:li><rdf:li>64, 52</rdf:li><rdf:li>192, 205</rdf:li><rdf:li>255, 255</rdf:li></rdf:Seq>
   </crs:ToneCurvePV2012>
   <crs:ToneCurvePV2012Red>
    <rdf:Seq><rdf:li>0, 0</rdf:li><rdf:li>255, 255</rdf:li></rdf:Seq>
   </crs:ToneCurvePV2012Red>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>"#;

fn props(x: &str) -> Props {
    lightcraft_meta::parse_xmp(x).unwrap().properties
}

// The registry and its field decisions live in `super::registry`, beside `NON_ADJUSTMENT`;
// the tests below check that classification against the mapping and the docs.

/// Fields the report deliberately leaves out at any value (`to_partial_report`'s `quiet`):
/// panel switches and names that change nothing by themselves. The value-conditional fields
/// report away from their default and live in the reported list with a note.
fn quietly_ignored(f: &str) -> bool {
    f.starts_with("Enable")
        || f.starts_with("ToneCurveName")
        || matches!(f, "AutoBrightness" | "AutoContrast" | "AutoExposure" | "AutoShadows" | "AutoTone" | "AutoGrayscaleMix")
}

/// Every Adobe field must have a decision: read, skipped as metadata, ignored as packet
/// bookkeeping, quietly skipped, or reported with a reason. A field in none of them falls
/// through the import (#4435).
#[test]
fn every_adobe_crs_field_gets_a_decision() {
    let unclassified: Vec<&str> = ADOBE_CRS_FIELDS
        .iter()
        .copied()
        .filter(|f| {
            !MAPPED_CRS_FIELDS.contains(f)
                && !METADATA_SKIPPED_CRS_FIELDS.contains(f)
                && !REPORTED_CRS_FIELDS.contains(f)
                && !NON_ADJUSTMENT.contains(&format!("crs:{f}").as_str())
                && !quietly_ignored(f)
        })
        .collect();
    assert!(
        unclassified.is_empty(),
        "no import decision yet: map it, ignore it as bookkeeping, or report it ({}) {unclassified:?}",
        unclassified.len()
    );
}

/// The reported list is not just intent: every field of it reaches the import's report, since
/// the mapping reads none of them (#4435).
#[test]
fn every_reported_crs_field_reaches_the_report() {
    for &f in REPORTED_CRS_FIELDS {
        let x = format!(
            r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:{f}="1"/>"#
        );
        let (_, report) = to_partial_report(&props(&x), None, Target::Any, 1.5);
        assert!(report.iter().any(|r| r == f), "{f} should reach the report, got {report:?}");
    }
}

/// One field, one content decision (applied, skipped as metadata, or reported - never two of
/// them), every listed name a real registry field, and a reported field never bookkeeping (#4435).
#[test]
fn the_classification_lists_are_consistent() {
    let decisions = |f: &str| {
        [MAPPED_CRS_FIELDS.contains(&f), METADATA_SKIPPED_CRS_FIELDS.contains(&f), REPORTED_CRS_FIELDS.contains(&f)]
            .into_iter()
            .filter(|present| *present)
            .count()
    };
    for &f in ADOBE_CRS_FIELDS {
        assert!(decisions(f) <= 1, "{f} carries more than one content decision");
    }
    for f in MAPPED_CRS_FIELDS.iter().chain(METADATA_SKIPPED_CRS_FIELDS).chain(REPORTED_CRS_FIELDS) {
        assert!(ADOBE_CRS_FIELDS.contains(f), "{f} is not in the Adobe registry");
        if REPORTED_CRS_FIELDS.contains(f) {
            assert!(!NON_ADJUSTMENT.contains(&format!("crs:{f}").as_str()), "{f} is reported but listed as bookkeeping");
        }
    }
    for k in NON_ADJUSTMENT {
        assert!(ADOBE_CRS_FIELDS.contains(&k.trim_start_matches("crs:")), "{k} is not in the Adobe registry");
    }
}

/// The conditional fields report only away from their default: at it, `quiet` keeps them out of
/// the report; anywhere else they are real gaps (#4435).
#[test]
fn conditional_fields_report_away_from_their_default() {
    let at = |name: &str, value: &str| {
        let x = format!(
            r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:{name}="{value}"/>"#
        );
        to_partial_report(&props(&x), None, Target::Any, 1.5).1
    };
    // the lens-profile strength trio at 100 % is the profile's own bookkeeping (Lightroom
    // writes DistortionScale at 100 on every sidecar of a real set); any other strength is a
    // correction LightCraft does not carry over
    for scale in ["LensProfileDistortionScale", "LensProfileVignettingScale", "LensProfileChromaticAberrationScale"] {
        assert!(at(scale, "100").is_empty(), "{scale} at its default is quiet");
        assert_eq!(at(scale, "60"), [scale], "{scale} away from its default is reported");
    }
    // an empty Point Colors set is the profile's own bookkeeping; a used slot is a real gap
    assert!(at("PointColors", "-1.000000, -1.000000, -1.000000, -1.000000").is_empty());
    assert_eq!(at("PointColors", "0.5, 0.2, 0.1, 10, 0, 0, 0, 0"), ["PointColors"]);
}

/// The grouped notations `docs/xmp-interop.md` writes instead of every field name on its own,
/// expanded here so the drift guard sees through them.
const DOC_GROUPS: &[(&str, &[&str])] = &[
    (
        "HueAdjustment<Band>",
        &[
            "HueAdjustmentRed",
            "HueAdjustmentOrange",
            "HueAdjustmentYellow",
            "HueAdjustmentGreen",
            "HueAdjustmentAqua",
            "HueAdjustmentBlue",
            "HueAdjustmentPurple",
            "HueAdjustmentMagenta",
        ],
    ),
    (
        "SaturationAdjustment<Band>",
        &[
            "SaturationAdjustmentRed",
            "SaturationAdjustmentOrange",
            "SaturationAdjustmentYellow",
            "SaturationAdjustmentGreen",
            "SaturationAdjustmentAqua",
            "SaturationAdjustmentBlue",
            "SaturationAdjustmentPurple",
            "SaturationAdjustmentMagenta",
        ],
    ),
    (
        "LuminanceAdjustment<Band>",
        &[
            "LuminanceAdjustmentRed",
            "LuminanceAdjustmentOrange",
            "LuminanceAdjustmentYellow",
            "LuminanceAdjustmentGreen",
            "LuminanceAdjustmentAqua",
            "LuminanceAdjustmentBlue",
            "LuminanceAdjustmentPurple",
            "LuminanceAdjustmentMagenta",
        ],
    ),
    (
        "GrayMixer<Band>",
        &[
            "GrayMixerRed",
            "GrayMixerOrange",
            "GrayMixerYellow",
            "GrayMixerGreen",
            "GrayMixerAqua",
            "GrayMixerBlue",
            "GrayMixerPurple",
            "GrayMixerMagenta",
        ],
    ),
    ("ToneCurvePV2012Red/Green/Blue", &["ToneCurvePV2012Red", "ToneCurvePV2012Green", "ToneCurvePV2012Blue"]),
    ("SplitToningShadowHue/Saturation", &["SplitToningShadowHue", "SplitToningShadowSaturation"]),
    ("SplitToningHighlightHue/Saturation", &["SplitToningHighlightHue", "SplitToningHighlightSaturation"]),
    ("ColorGradeMidtoneHue/Sat/Lum", &["ColorGradeMidtoneHue", "ColorGradeMidtoneSat", "ColorGradeMidtoneLum"]),
    ("ColorGradeGlobalHue/Sat/Lum", &["ColorGradeGlobalHue", "ColorGradeGlobalSat", "ColorGradeGlobalLum"]),
    (
        "PostCropVignetteAmount/Midpoint/Roundness/Feather/HighlightContrast",
        &[
            "PostCropVignetteAmount",
            "PostCropVignetteMidpoint",
            "PostCropVignetteRoundness",
            "PostCropVignetteFeather",
            "PostCropVignetteHighlightContrast",
        ],
    ),
    (
        "DefringePurple/GreenAmount/HueLo/HueHi",
        &["DefringePurpleAmount", "DefringeGreenAmount", "DefringePurpleHueLo", "DefringePurpleHueHi", "DefringeGreenHueLo", "DefringeGreenHueHi"],
    ),
    ("RedHue/Saturation", &["RedHue", "RedSaturation"]),
    ("GreenHue/Saturation", &["GreenHue", "GreenSaturation"]),
    ("BlueHue/Saturation", &["BlueHue", "BlueSaturation"]),
    ("CropLeft/Top/Right/Bottom", &["CropLeft", "CropTop", "CropRight", "CropBottom"]),
    (
        "PerspectiveVertical/Horizontal/Rotate/Scale/Aspect/X/Y",
        &[
            "PerspectiveVertical",
            "PerspectiveHorizontal",
            "PerspectiveRotate",
            "PerspectiveScale",
            "PerspectiveAspect",
            "PerspectiveX",
            "PerspectiveY",
        ],
    ),
];

/// The mapped list follows `docs/xmp-interop.md`: a mapping without a doc row is a review miss.
#[test]
fn every_mapped_crs_field_is_documented() {
    let docs = include_str!("../../../../docs/xmp-interop.md");
    let missing: Vec<&str> = MAPPED_CRS_FIELDS
        .iter()
        .copied()
        .filter(|f| {
            !docs.contains(&format!("`{f}`"))
                && !docs.contains(&format!("`crs:{f}`"))
                && !DOC_GROUPS.iter().any(|(form, fields)| docs.contains(&format!("`{form}`")) && fields.contains(f))
        })
        .collect();
    assert!(missing.is_empty(), "mapped fields missing from docs/xmp-interop.md: {missing:?}");
}

#[test]
fn deferred_numbers_are_dropped_before_mapping() {
    // Synthetic values: exercise direct sliders, legacy arithmetic, enum conversion, relative
    // white balance and curve normalization, all before catalog-only sentinel stripping.
    for sentinel in ["-999999", "-999999.0", "-9.99999e5", "-999999/1"] {
        let x = format!(
            r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
                xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
                crs:Exposure="{sentinel}" crs:Contrast="{sentinel}" crs:IncrementalTemperature="{sentinel}"
                crs:PerspectiveUpright="{sentinel}" crs:PostCropVignetteStyle="{sentinel}" crs:Sharpness="{sentinel}"
                crs:Vibrance="-20">
                <crs:ToneCurvePV2012><rdf:Seq><rdf:li>0, 0</rdf:li><rdf:li>255, {sentinel}</rdf:li></rdf:Seq></crs:ToneCurvePV2012>
            </rdf:Description>"#
        );
        let (partial, skipped) = to_partial_report(&props(&x), None, Target::Rendered, 1.5);
        assert_eq!(partial, json!({"color": {"vibrance": -20.0}}), "{sentinel}");
        assert_eq!(
            skipped,
            ["Contrast", "Exposure", "IncrementalTemperature", "PerspectiveUpright", "PostCropVignetteStyle", "Sharpness", "ToneCurvePV2012"]
        );
    }
    // Modern fields and absolute white balance must also preserve existing settings.
    let x = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
        xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="-999999" crs:Temperature="-999999" crs:Tint="-999999"/>"#;
    assert_eq!(to_partial(&props(x), Target::RawAbsolute), json!({}));
    let legacy = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
        xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Contrast="-999999" crs:HighlightRecovery="-999999" crs:Saturation="-10"/>"#;
    assert_eq!(to_partial(&props(legacy), Target::Any), json!({"color": {"saturation": -10.0}}));
}

#[test]
fn identity_crop_without_has_crop_is_read() {
    let x = r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description
        xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
        crs:CropLeft="0" crs:CropTop="0" crs:CropRight="1" crs:CropBottom="1" crs:CropAngle="0"/></rdf:RDF>"#;
    let (partial, skipped) = to_partial_report(&props(x), None, Target::RawAbsolute, 1.5);
    assert!(skipped.is_empty(), "{skipped:?}");
    let s = apply_partial(&DevelopSettings::default(), &partial, 1.0);
    assert_eq!(s.crop.geometry, lightcraft_geom::CropGeometry::default());
    // merged over a photo that has a crop, it states none, so the photo keeps its crop
    let cropped = apply_partial(&DevelopSettings::default(), &to_partial(&props(SIDECAR), Target::RawAbsolute), 1.0);
    assert_ne!(cropped.crop.geometry, lightcraft_geom::CropGeometry::default());
    assert_eq!(apply_partial(&cropped, &partial, 1.0).crop.geometry, cropped.crop.geometry);
}

#[test]
fn missing_crop_edges_are_the_frame_edges() {
    // Sidecars follow the catalog rule: an edge left out is the frame's own edge.
    for (missing, expected) in [
        ("CropLeft", (0.0, 0.1, 0.8, 0.9)),
        ("CropTop", (0.05, 0.0, 0.8, 0.9)),
        ("CropRight", (0.05, 0.1, 1.0, 0.9)),
        ("CropBottom", (0.05, 0.1, 0.8, 1.0)),
    ] {
        for has_crop in [false, true] {
            let mut p = props(SIDECAR);
            p.remove(&format!("crs:{missing}"));
            if !has_crop {
                p.remove("crs:HasCrop");
            }
            let (partial, skipped) = to_partial_report(&p, None, Target::RawAbsolute, 1.5);
            let c = apply_partial(&DevelopSettings::default(), &partial, 1.0).crop.geometry;
            assert_eq!((c.rect.x0, c.rect.y0, c.rect.x1, c.rect.y1), expected, "{missing}, {has_crop}");
            assert_eq!(c.angle, 1.5, "{missing}, {has_crop}");
            assert!(!skipped.iter().any(|k| k.starts_with("Crop")), "{missing}, {has_crop}: {skipped:?}");
        }
    }
}

#[test]
fn has_crop_false_clears_even_nontrivial_crop_fields() {
    let existing = apply_partial(&DevelopSettings::default(), &to_partial(&props(SIDECAR), Target::RawAbsolute), 1.0);
    for x in [
        SIDECAR.replace("HasCrop=\"True\"", "HasCrop=\"False\""),
        SIDECAR.replace("HasCrop=\"True\"", "HasCrop=\"False\"").replace("CropLeft=\"0.05\"", "CropLeft=\"invalid\""),
    ] {
        let partial = to_partial(&props(&x), Target::RawAbsolute);
        assert_eq!(apply_partial(&existing, &partial, 1.0).crop.geometry, lightcraft_geom::CropGeometry::default());
    }
}

#[test]
fn nontrivial_crop_without_has_crop_is_imported() {
    let x = SIDECAR.replace("crs:HasCrop=\"True\"", "");
    let (partial, skipped) = to_partial_report(&props(&x), None, Target::RawAbsolute, 1.5);
    let s = apply_partial(&DevelopSettings::for_raw(5000.0, 0.0), &partial, 1.0);
    let c = s.crop.geometry;
    assert_eq!((c.rect.x0, c.rect.y0, c.rect.x1, c.rect.y1, c.angle), (0.05, 0.1, 0.8, 0.9, 1.5));
    assert!(!skipped.iter().any(|k| k.starts_with("Crop")), "{skipped:?}");
}

#[test]
fn empty_crop_field_preserves_existing_crop() {
    for value in ["", "NaN", "inf", "invalid"] {
        for has_crop in [false, true] {
            assert_invalid_crop_preserves_existing("CropLeft", value, has_crop);
        }
    }
}

#[test]
fn deferred_crop_angle_without_has_crop_preserves_existing_crop() {
    assert_invalid_crop_preserves_existing("CropAngle", "-999999", false);
}

#[test]
fn deferred_crop_angle_with_has_crop_preserves_existing_crop() {
    assert_invalid_crop_preserves_existing("CropAngle", "-999999", true);
}

fn assert_invalid_crop_preserves_existing(field: &str, value: &str, has_crop: bool) {
    let x = format!(
        r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
        xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:{field}="{value}" {}/>"#,
        if has_crop { r#"crs:HasCrop="True""# } else { "" }
    );
    let existing = apply_partial(&DevelopSettings::default(), &to_partial(&props(SIDECAR), Target::RawAbsolute), 1.0);
    // A valid companion field must not make an invalid crop safe to apply either.
    for extra in ["", r#"crs:CropBottom="0.9""#] {
        let p = props(&x.replace("/>", &format!("{extra}/>")));
        let (partial, skipped) = to_partial_report(&p, None, Target::RawAbsolute, 1.5);
        let merged = apply_partial(&existing, &partial, 1.0);
        assert_eq!(merged.crop.geometry, existing.crop.geometry, "{partial}");
        assert!(partial.get("crop").is_none(), "{partial}");
        let mut expected = vec![field];
        if !extra.is_empty() {
            expected.push("CropBottom");
        }
        expected.sort_unstable();
        assert_eq!(skipped, expected);
    }
}

#[test]
fn maps_common_fields() {
    let p = props(SIDECAR);
    let partial = to_partial(&p, Target::RawAbsolute);
    let s = apply_partial(&DevelopSettings::for_raw(5000.0, 0.0), &partial, 1.0);
    assert!(has_adjustments(&p));
    assert_common_tone_fields(&s);
    assert_common_color_fields(&s);
    assert_common_detail_fields(&s);
    assert_common_geometry_fields(&s);
}

fn assert_common_tone_fields(s: &DevelopSettings) {
    assert_eq!(s.wb.mode, WbMode::Custom);
    assert_eq!((s.wb.temp, s.wb.tint), (5150.0, 12.0));
    assert_eq!(s.light.exposure, 0.65);
    assert_eq!((s.light.contrast, s.light.highlights, s.light.shadows, s.light.whites, s.light.blacks), (-14.0, -58.0, 41.0, 9.0, -17.0));
    assert_eq!((s.effects.texture, s.effects.clarity, s.effects.dehaze), (6.0, 11.0, 4.0));
    assert_eq!((s.color.vibrance, s.color.saturation), (19.0, -3.0));
    assert_eq!(s.mixer.orange.hue, -7.0);
    assert_eq!(s.mixer.blue.sat, -22.0);
    assert_eq!(s.mixer.aqua.lum, 13.0);
    assert_eq!((s.curve.shadows, s.curve.highlights, s.curve.split_mid), (5.0, -8.0, 55.0));
    assert_eq!(s.curve.master.len(), 4);
    assert_eq!(s.curve.refine_saturation, 40.0);
    assert!((s.curve.master[1].x - 64.0 / 255.0).abs() < 1e-9 && (s.curve.master[1].y - 52.0 / 255.0).abs() < 1e-9);
    assert!(s.curve.red.is_empty(), "identity channel curve maps to no curve");
}

fn assert_common_color_fields(s: &DevelopSettings) {
    assert_eq!((s.grading.shadows.hue, s.grading.shadows.sat), (210.0, 14.0));
    assert_eq!((s.grading.highlights.hue, s.grading.highlights.sat), (40.0, 9.0));
    assert_eq!((s.grading.midtones.hue, s.grading.midtones.sat), (120.0, 6.0));
    assert_eq!((s.grading.balance, s.grading.blending), (20.0, 70.0));
}

fn assert_common_detail_fields(s: &DevelopSettings) {
    assert_eq!((s.detail.sharpen_amount, s.detail.sharpen_radius, s.detail.sharpen_detail, s.detail.sharpen_masking), (55.0, 1.2, 30.0, 12.0));
    assert_eq!((s.detail.nr_luminance, s.detail.nr_color), (18.0, 25.0));
    assert_eq!(s.vignette.amount, -21.0);
    assert_eq!(s.vignette.style, VignetteStyle::ColorPriority);
    assert_eq!((s.grain.amount, s.grain.size, s.grain.roughness), (15.0, 30.0, 60.0));
}

fn assert_common_geometry_fields(s: &DevelopSettings) {
    assert_eq!(s.geometry.upright, Upright::Level);
    assert_eq!(s.geometry.vertical, -10.0);
    assert!(s.optics.remove_ca);
    assert_eq!(s.treatment, lightcraft_develop::Treatment::Color);
    let cal = s.calibration;
    assert_eq!(
        (cal.shadows_tint, cal.red_hue, cal.red_sat, cal.green_hue, cal.green_sat, cal.blue_hue, cal.blue_sat),
        (-7.0, 12.0, 20.0, -5.0, 3.0, -15.0, 25.0)
    );
    let c = s.crop.geometry;
    assert_eq!((c.rect.x0, c.rect.y0, c.rect.x1, c.rect.y1, c.angle), (0.05, 0.1, 0.8, 0.9, 1.5));
}

/// A two-point curve on the diagonal is no curve only when it runs from corner to corner.
#[test]
fn a_straight_curve_is_kept_when_its_ends_are_moved_in() {
    let read = |a: &str, b: &str| {
        let items = vec![a.to_string(), b.to_string()];
        curve(&Props::from([("crs:ToneCurvePV2012".into(), items)]), "crs:ToneCurvePV2012").unwrap()
    };
    assert_eq!(read("0, 0", "255, 255"), json!([]), "corner to corner is no curve");
    assert_eq!(read("255, 255", "0, 0"), json!([]), "in either order");
    assert_eq!(read("255, 255", "255, 255"), json!([]), "points the spline merges draw the identity");
    assert_eq!(read("51, 51", "204, 204"), json!([{"x": 0.2, "y": 0.2}, {"x": 0.8, "y": 0.8}]));
}

/// A sidecar curve with a `NaN` or `inf` point (Rust's `parse` reads both) is not a curve:
/// it is left out, rather than stored with a point the curve editor can't place.
#[test]
fn curves_with_non_finite_points_are_left_out() {
    for bad in ["NaN, 0", "64, inf", "-inf, 3"] {
        let x = SIDECAR.replace("<rdf:li>64, 52</rdf:li>", &format!("<rdf:li>{bad}</rdf:li>"));
        let partial = to_partial(&props(&x), Target::RawAbsolute);
        let s = apply_partial(&DevelopSettings::for_raw(5000.0, 0.0), &partial, 1.0);
        assert!(s.curve.master.is_empty(), "{bad}: {:?}", s.curve.master);
        assert!(s.curve.master.iter().all(|p| p.x.is_finite() && p.y.is_finite()));
    }
}

#[test]
fn only_present_fields_are_in_the_partial() {
    let x = r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description
            xmlns:c="http://ns.adobe.com/camera-raw-settings/1.0/" c:Vibrance="+30" c:GrainAmount="10"/></rdf:RDF>"#;
    let partial = to_partial(&props(x), Target::Any);
    assert_eq!(partial, json!({"color": {"vibrance": 30.0}, "grain": {"amount": 10.0}}));
}

#[test]
fn hdr_edit_mode_turns_hdr_editing_on_or_off() {
    let x = |v: &str| {
        format!(
            r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description
                xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:HDREditMode="{v}" crs:Exposure2012="+1.5"/></rdf:RDF>"#
        )
    };
    let on = apply_partial(&DevelopSettings::default(), &to_partial(&props(&x("1")), Target::RawAbsolute), 1.0);
    assert!(on.hdr.enabled);
    assert_eq!(on.light.exposure, 1.5);
    assert_eq!(on.hdr.max_ev, lightcraft_develop::Hdr::DEFAULT_MAX_EV, "the rest of the HDR settings keep their defaults");
    let true_form = apply_partial(&DevelopSettings::default(), &to_partial(&props(&x("True")), Target::RawAbsolute), 1.0);
    assert!(true_form.hdr.enabled);
    let mut hdr = DevelopSettings::default();
    hdr.hdr.enabled = true;
    assert!(!apply_partial(&hdr, &to_partial(&props(&x("0")), Target::RawAbsolute), 1.0).hdr.enabled, "0 turns it off");
    // without the field nothing about HDR changes
    let plain = r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description
            xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="+1.5"/></rdf:RDF>"#;
    assert!(to_partial(&props(plain), Target::RawAbsolute).get("hdr").is_none());
}

#[test]
fn element_form_bw_and_incremental_wb() {
    let x = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/">
            <crs:ConvertToGrayscale>True</crs:ConvertToGrayscale>
            <crs:GrayMixerBlue>-35</crs:GrayMixerBlue>
            <crs:IncrementalTemperature>25</crs:IncrementalTemperature>
            <crs:IncrementalTint>-6</crs:IncrementalTint>
            <crs:Temperature>4800</crs:Temperature>
          </rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let p = props(x);
    let rendered = apply_partial(&DevelopSettings::default(), &to_partial(&p, Target::Rendered), 1.0);
    assert_eq!(rendered.treatment, lightcraft_develop::Treatment::Bw);
    assert_eq!(rendered.bw_mix.blue, -35.0);
    assert!((rendered.wb.temp - rel_to_kelvin(25.0)).abs() < 1e-6 && rendered.wb.temp > 6500.0);
    assert_eq!(rendered.wb.tint, -6.0);
    let raw = apply_partial(&DevelopSettings::default(), &to_partial(&p, Target::RawAbsolute), 1.0);
    assert_eq!(raw.wb.temp, 4800.0);
}

#[test]
fn incremental_temperature_minus_15_gives_5000k() {
    // One incremental step is 100 K, so -15 from 6500 K is 5000 K.
    let x = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
             crs:IncrementalTemperature="-15"/>"#;
    let rendered = apply_partial(&DevelopSettings::default(), &to_partial(&props(x), Target::Rendered), 1.0);
    assert!((rendered.wb.temp - 5000.0).abs() < 50.0, "{}", rendered.wb.temp);
}

#[test]
fn named_wb_and_already_applied() {
    let x = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
             crs:WhiteBalance="Daylight" crs:Temperature="5500" crs:Tint="10" crs:AlreadyApplied="True"/>"#;
    let p = props(x);
    assert_eq!(to_partial(&p, Target::RawAbsolute), json!({"wb": {"mode": "daylight"}}));
    assert!(!has_adjustments(&p));
    let bookkeeping = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
             xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Version="1" crs:HasSettings="True"/>"#;
    assert!(!has_adjustments(&props(bookkeeping)));
}

#[test]
fn custom_kelvin_on_relative_wb_raws_shifts_from_the_as_shot_white() {
    // Issue #510: a Sony ARW edited in Lightroom to Custom 3578 K / −5 next to an as-shot white
    // of 3650 K / −2 (written for this test from the numbers in the issue).
    let x = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
             crs:WhiteBalance="Custom" crs:Temperature="3578" crs:Tint="-5" crs:AsShotTemperature="3650" crs:AsShotTint="-2"/>"#;
    let p = props(x);
    let rel = to_partial(&p, Target::RawRelative);
    // 3650 → 3578 K is +5.5 mired: the same shift from 6500 K lands near 6275 K on our scale
    let t = rel["wb"]["temp"].as_f64().unwrap();
    assert!((t - 6275.0).abs() < 5.0, "{t}");
    assert_eq!(rel["wb"]["tint"], -3.0);
    assert_eq!(rel["wb"]["mode"], "custom");
    // a rendered file without `Incremental*` fields shifts the same way; a raw with a measured
    // illuminant (and a preset) keeps the Kelvin value
    assert_eq!(to_partial(&p, Target::Rendered)["wb"]["temp"], rel["wb"]["temp"]);
    assert_eq!(to_partial(&p, Target::RawAbsolute)["wb"]["temp"], 3578.0);
    assert_eq!(to_partial(&p, Target::Any)["wb"]["temp"], 3578.0);
    // Kelvin read as Kelvin says so, so it stays Kelvin on a raw with that scale; a shift does not
    assert_eq!(to_partial(&p, Target::RawAbsolute)["wb"]["scale"], "kelvin");
    assert_eq!(to_partial(&p, Target::Any)["wb"]["scale"], "kelvin");
    assert!(rel["wb"].get("scale").is_none() && to_partial(&p, Target::Rendered)["wb"].get("scale").is_none());
    // the as-shot fields are a reference, not an adjustment: nothing to report
    assert!(to_partial_report(&p, None, Target::RawRelative, 1.5).1.is_empty());
    // no tint next to the as-shot tint: the custom tint is taken as the shift itself
    let no_tint = props(&x.replace(r#" crs:AsShotTint="-2""#, ""));
    assert_eq!(to_partial(&no_tint, Target::RawRelative)["wb"]["tint"], -5.0);
}

#[test]
fn custom_kelvin_without_an_as_shot_reference_stays_as_shot_and_is_reported() {
    // The same edit from a Lightroom catalog, which keeps no as-shot white for Custom photos:
    // 3578 K read on the relative scale would be a large blue shift (issue #510)
    let x = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
             crs:WhiteBalance="Custom" crs:Temperature="3578" crs:Tint="-5" crs:Exposure2012="+0.3"/>"#;
    let p = props(x);
    let (partial, unmapped) = to_partial_report(&p, None, Target::RawRelative, 1.5);
    assert_eq!(partial["wb"], json!({"mode": "asShot"}));
    assert_eq!(partial["light"]["exposure"], 0.3);
    assert_eq!(unmapped.len(), 1, "{unmapped:?}");
    assert!(unmapped[0].starts_with("Temperature, Tint"), "{unmapped:?}");
    // a raw with a measured illuminant and a rendered file read it as before, and report nothing
    assert_eq!(to_partial(&p, Target::RawAbsolute)["wb"]["temp"], 3578.0);
    assert_eq!(to_partial(&p, Target::Rendered)["wb"]["temp"], 3578.0);
    assert!(to_partial_report(&p, None, Target::RawAbsolute, 1.5).1.is_empty());
    // an unusable reference (zero) counts as none
    let zero = props(&x.replace(r#" crs:Tint="-5""#, r#" crs:Tint="-5" crs:AsShotTemperature="0""#));
    assert_eq!(to_partial(&zero, Target::RawRelative)["wb"], json!({"mode": "asShot"}));
}

#[test]
fn target_follows_the_file() {
    use lightcraft_catalog::MediaKind;
    assert_eq!(Target::for_file(MediaKind::Raw, "ARW", false, ""), Target::RawRelative);
    assert_eq!(Target::for_file(MediaKind::Raw, "nef", false, "NIKON CORPORATION NIKON D7500"), Target::RawRelative);
    // Lightroom's `fileFormat` name for proprietary raws
    assert_eq!(Target::for_file(MediaKind::Raw, "RAW", false, "SONY DSC-R1"), Target::RawRelative);
    assert_eq!(Target::for_file(MediaKind::Raw, "SR2", false, "SONY DSC-R1"), Target::RawRelative);
    assert_eq!(Target::for_file(MediaKind::Raw, "DNG", false, ""), Target::RawAbsolute);
    // a raw shown from its embedded preview develops like a rendered file
    assert_eq!(Target::for_file(MediaKind::Raw, "ARW", true, "SONY ILCE-7M3"), Target::Rendered);
    assert_eq!(Target::for_file(MediaKind::Image, "JPG", false, "SONY ILCE-7M3"), Target::Rendered);
    // a camera with measured matrices edits in Kelvin (issue #730), under any of its names
    assert_eq!(Target::for_file(MediaKind::Raw, "ARW", false, "SONY ILCE-7M3"), Target::RawAbsolute);
    assert_eq!(Target::for_file(MediaKind::Raw, "RAW", false, "ILCE-7M3"), Target::RawAbsolute);
    assert_eq!(Target::for_file(MediaKind::Raw, "NEF", false, "NIKON CORPORATION NIKON D850"), Target::RawAbsolute);
    assert_eq!(Target::for_file(MediaKind::Raw, "CR2", false, "Canon Canon EOS 5D Mark III"), Target::RawAbsolute);
    let mut p =
        lightcraft_catalog::Photo::new(lightcraft_catalog::PhotoId(1), lightcraft_catalog::Source::Demo { scene: 0 }, "a.arw", "ARW", 1, 1, "");
    p.kind = MediaKind::Raw;
    assert_eq!(Target::for_photo(&p), Target::RawRelative);
    p.meta.camera = "SONY ILCE-7M3".into();
    assert_eq!(Target::for_photo(&p), Target::RawAbsolute);
}

/// Lightroom writes `crs:Temperature` as Kelvin for a raw whose camera LightCraft has matrices for: the value
/// is read as written, marked Kelvin, and the as-shot reference is not needed (issue #730); the same packet on
/// a raw without matrices still takes the #510 shift.
#[test]
fn kelvin_is_direct_on_raws_whose_camera_has_matrices() {
    use lightcraft_catalog::MediaKind;
    let x = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
             crs:WhiteBalance="Custom" crs:Temperature="4650" crs:Tint="+3" crs:AsShotTemperature="5400" crs:AsShotTint="-1"/>"#;
    let p = props(x);
    let a7m3 = Target::for_file(MediaKind::Raw, "ARW", false, "SONY ILCE-7M3");
    assert_eq!(to_partial(&p, a7m3)["wb"], json!({"mode": "custom", "temp": 4650.0, "tint": 3.0, "scale": "kelvin"}));
    let r1 = Target::for_file(MediaKind::Raw, "SR2", false, "SONY DSC-R1");
    let shifted = to_partial(&p, r1);
    assert!(shifted["wb"]["temp"].as_f64().is_some_and(|t| t > 5000.0 && t < 6500.0), "{shifted}");
    assert_eq!(shifted["wb"]["tint"], 4.0);
    assert!(shifted["wb"].get("scale").is_none());
    // without the reference the Kelvin camera still reads it, the other stays As Shot
    let bare = props(&x.replace(r#" crs:AsShotTemperature="5400" crs:AsShotTint="-1""#, ""));
    assert_eq!(to_partial(&bare, a7m3)["wb"]["temp"], 4650.0);
    assert_eq!(to_partial(&bare, r1)["wb"], json!({"mode": "asShot"}));
    // a named preset carries no numbers either way
    let daylight = props(&x.replace(r#"crs:WhiteBalance="Custom""#, r#"crs:WhiteBalance="Daylight""#));
    assert_eq!(to_partial(&daylight, a7m3)["wb"], json!({"mode": "daylight"}));
}

#[test]
fn xmp_preset_with_name_and_group() {
    // Written for this test: a minimal preset-shaped packet with localized name/group.
    let x = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
             crs:PresetType="Normal" crs:UUID="0123ABCD" crs:Contrast2012="+25" crs:SupportsAmount="True">
            <crs:Name><rdf:Alt><rdf:li xml:lang="x-default">Punchy Test</rdf:li></rdf:Alt></crs:Name>
            <crs:Group><rdf:Alt><rdf:li xml:lang="x-default">My Looks</rdf:li></rdf:Alt></crs:Group>
          </rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let p = preset_from_xmp(x, "file").unwrap();
    assert_eq!((p.name.as_str(), p.group.as_str(), p.id.as_str()), ("Punchy Test", "My Looks", "user.xmp.0123abcd"));
    assert_eq!(p.settings, json!({"light": {"contrast": 25.0}}));
    assert!(!p.builtin);
    assert!(preset_from_xmp("<x/>", "f").is_none());
}

/// A preset packet (written for this test) with the bookkeeping fields Lightroom presets carry.
fn preset_packet(extra_attrs: &str, extra_elems: &str) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
             crs:PresetType="Normal" crs:Cluster="" crs:UUID="0123ABCD" crs:SupportsAmount2="True" crs:SupportsAmount="True"
             crs:RequiresRGBTables="False" crs:Contrast2012="+25" crs:LensProfileEnable="0" crs:OverrideLookVignette="False"
             crs:CropConstrainToWarp="0" crs:AsShotTemperature="5500" crs:AsShotTint="10" {extra_attrs}>
            <crs:SortName><rdf:Alt><rdf:li xml:lang="x-default"/></rdf:Alt></crs:SortName>
            <crs:Description><rdf:Alt><rdf:li xml:lang="x-default"/></rdf:Alt></crs:Description>
            {extra_elems}
          </rdf:Description></rdf:RDF></x:xmpmeta>"#
    )
}

#[test]
fn channel_curves_need_the_master_and_all_channel_curves() {
    // Lightroom applies red / green / blue curves only when the master and all three are present
    let seq = |name: &str, pts: &str| format!("<crs:{name}><rdf:Seq>{pts}</rdf:Seq></crs:{name}>");
    let identity = "<rdf:li>0, 0</rdf:li><rdf:li>255, 255</rdf:li>";
    let bent = "<rdf:li>0, 0</rdf:li><rdf:li>64, 40</rdf:li><rdf:li>255, 255</rdf:li>";
    let packet = |curves: &[String]| {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:ToneCurveName2012="Custom">{}
          </rdf:Description></rdf:RDF></x:xmpmeta>"#,
            curves.concat()
        )
    };
    let partial = |curves: &[String]| to_partial(&props(&packet(curves)), Target::RawAbsolute);
    let (master, red, green, blue) = (
        seq("ToneCurvePV2012", identity),
        seq("ToneCurvePV2012Red", identity),
        seq("ToneCurvePV2012Green", bent),
        seq("ToneCurvePV2012Blue", identity),
    );
    // a channel curve alone, or with the master but without its two siblings: ignored
    let alone = partial(std::slice::from_ref(&green));
    assert!(alone.pointer("/curve/green").is_none(), "{alone}");
    let master_and_green = partial(&[master.clone(), green.clone()]);
    assert!(master_and_green.pointer("/curve/green").is_none() && master_and_green.pointer("/curve/master").is_some(), "{master_and_green}");
    // all four: read
    let all = partial(&[master, red, green, blue]);
    assert!(["/curve/master", "/curve/red", "/curve/green", "/curve/blue"].iter().all(|p| all.pointer(p).is_some()), "{all}");
}

/// A `ToneCurvePV2012` read from a sidecar renders as Lightroom Classic draws it: a cubic spline
/// through the points, rising past them where they ask for it and cut off at black and white.
#[test]
fn an_imported_point_curve_is_interpolated_like_lightroom_does() {
    use lightcraft_pipeline::{RenderRequest, SourceInfo, render};
    // points of our own, in levels as a sidecar writes them
    let points = [(0, 0), (64, 128), (128, 240), (160, 32), (255, 255)];
    let li: String = points.iter().map(|(x, y)| format!("<rdf:li>{x}, {y}</rdf:li>")).collect();
    let packet = format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:ToneCurveName2012="Custom">
          <crs:ToneCurvePV2012><rdf:Seq>{li}</rdf:Seq></crs:ToneCurvePV2012>
          </rdf:Description></rdf:RDF></x:xmpmeta>"#
    );
    let s = apply_partial(&DevelopSettings::default(), &to_partial(&props(&packet), Target::Any), 1.0);
    assert_eq!(s.curve.master.len(), points.len());
    // every 8-bit level in, the level out
    let src = lightcraft_raster::Rgb32f::from_fn(256, 1, |x, _| [lightcraft_color::transfer::srgb_to_linear(x as f32 / 255.0); 3]);
    let out: Vec<i32> = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(256, 1)).image.data.iter().map(|p| p[1] as i32).collect();
    assert_eq!(out.len(), 256);
    // it passes through the points ...
    for (x, y) in points {
        assert!((out[x] - y).abs() <= 1, "level {x}: {} instead of {y}", out[x]);
    }
    // ... swings past them, up to white between (64, 128) and (128, 240), where a monotone curve stays below 240 ...
    assert!(out[100..=122].iter().all(|&v| v == 255), "{:?}", &out[64..=128]);
    // ... and is cut off at black where it would dip below 0 between (160, 32) and (255, 255)
    assert!(out[168..=205].iter().all(|&v| v == 0), "{:?}", &out[160..=215]);
}

/// An older-process packet (written for this test, as old DNGs, sidecars and catalogs carry it) of
/// a photo nobody edited: its sliders and raw sharpening at their old defaults and its curve named
/// as the old default one. `extra`: more attributes.
fn old_process_packet(curve_name: &str, sharpness: &str, extra: &str) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
             crs:Exposure="0.00" crs:HighlightRecovery="0" crs:FillLight="0" crs:Shadows="5" crs:Brightness="+50"
             crs:Contrast="+25" crs:Sharpness="{sharpness}" crs:ToneCurveName="{curve_name}" {extra}>
            <crs:ToneCurve><rdf:Seq><rdf:li>0, 0</rdf:li><rdf:li>70, 58</rdf:li><rdf:li>180, 190</rdf:li><rdf:li>255, 255</rdf:li></rdf:Seq></crs:ToneCurve>
          </rdf:Description></rdf:RDF></x:xmpmeta>"#
    )
}

/// An untouched raw from an older process version keeps the look it is imported with (so it isn't
/// taken for an edited one, whose thumbnails need the whole raw decoded); what was changed there
/// still comes in, and so does a sharpening of 25 where it isn't that version's raw default.
#[test]
fn the_older_process_defaults_are_no_edit() {
    let raw = DevelopSettings::for_raw(5000.0, 0.0);
    let read = |base: &DevelopSettings, packet: String, target| apply_partial(base, &to_partial(&props(&packet), target), 1.0);
    let untouched = old_process_packet("Medium Contrast", "25", "");
    assert_eq!(read(&raw, untouched.clone(), Target::RawAbsolute), raw, "an untouched older-process raw is unchanged");
    assert_eq!(read(&raw, untouched, Target::RawRelative), raw);
    for changed in ["Custom", "Strong Contrast"] {
        assert!(!read(&raw, old_process_packet(changed, "25", ""), Target::RawAbsolute).curve.master.is_empty(), "{changed}: the curve is read");
    }
    let sharpening = |packet: String, base: &DevelopSettings, target| read(base, packet, target).detail.sharpen_amount;
    assert_eq!(sharpening(old_process_packet("Medium Contrast", "50", ""), &raw, Target::RawAbsolute), 50.0, "a changed amount is read");
    let current = old_process_packet("Medium Contrast", "25", r#"crs:ProcessVersion="11.0" crs:Contrast2012="0""#);
    assert_eq!(sharpening(current, &raw, Target::RawAbsolute), 25.0, "25 under the 2012 process is a choice");
    let sparse = old_process_packet("Medium Contrast", "25", r#"crs:ProcessVersion="11.0""#);
    assert_eq!(sharpening(sparse, &raw, Target::RawAbsolute), 25.0, "an explicit 2012 process version decides");
    let older = old_process_packet("Medium Contrast", "25", r#"crs:ProcessVersion="5.7""#);
    assert_eq!(sharpening(older, &raw, Target::RawAbsolute), raw.detail.sharpen_amount, "and so does an older one");
    let rendered = DevelopSettings::default();
    assert_eq!(sharpening(old_process_packet("Medium Contrast", "25", ""), &rendered, Target::Rendered), 25.0, "a rendered file's old default was 0");
    // a rendered file's old default curve was Linear, and a preset sets what it names
    for target in [Target::Rendered, Target::Any] {
        assert!(
            !read(&rendered, old_process_packet("Medium Contrast", "25", ""), target).curve.master.is_empty(),
            "{target:?}: the curve is a choice"
        );
    }
}

/// A packet with both Light slider sets, as newer Lightroom versions store them on every photo.
fn both_slider_sets(process: &str, older: &str, current: &str) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" {process} {older} {current}/>
          </rdf:RDF></x:xmpmeta>"#
    )
}

/// Lightroom renders a photo with the Light sliders of its process version and ignores the other
/// set, which newer versions store too: on an older-process photo the `…2012` ones at 0, on a
/// photo moved to the 2012 process the older ones it had before (#5088). Without a process
/// version, the `…2012` fields' presence decides.
#[test]
fn the_process_version_decides_which_light_sliders_are_read() {
    let older = r#"crs:Exposure="+0.45" crs:Contrast="+28" crs:HighlightRecovery="58" crs:FillLight="49" crs:Shadows="7" crs:Brightness="+60" crs:Clarity="+20""#;
    let zeros = r#"crs:Exposure2012="0" crs:Contrast2012="0" crs:Highlights2012="0" crs:Shadows2012="0" crs:Whites2012="0" crs:Blacks2012="0" crs:Clarity2012="0""#;
    let current = r#"crs:Exposure2012="-0.60" crs:Contrast2012="+25" crs:Highlights2012="0" crs:Shadows2012="0" crs:Whites2012="-26" crs:Blacks2012="-1" crs:Clarity2012="0""#;
    let light = |packet: String| {
        let p = to_partial(&props(&packet), Target::RawAbsolute);
        let at = |path: &str| p.pointer(path).and_then(serde_json::Value::as_f64);
        (at("/light/exposure"), at("/light/shadows"), at("/light/whites"), at("/effects/clarity"))
    };
    let edited_older = light(both_slider_sets(r#"crs:ProcessVersion="5.7""#, older, zeros));
    assert_eq!(edited_older.0, Some(0.45), "an older process reads its own sliders, not the 2012 zeros: {edited_older:?}");
    assert_eq!(edited_older.1, Some(49.0), "Fill Light");
    assert!(edited_older.2.is_some_and(|w| w > 0.0), "Brightness");
    assert_eq!(edited_older.3, Some(20.0), "Clarity");
    let ignored = unmapped(&both_slider_sets(r#"crs:ProcessVersion="5.7""#, older, zeros));
    assert!(ignored.is_empty(), "the set Lightroom ignores is no gap: {ignored:?}");
    let moved = light(both_slider_sets(r#"crs:ProcessVersion="15.4""#, older, current));
    assert_eq!(moved, (Some(-0.6), Some(0.0), Some(-26.0), Some(0.0)), "a 2012 photo ignores the older sliders it kept");
    assert_eq!(light(both_slider_sets("", older, "")).0, Some(0.45), "no process version and no 2012 fields: older");
    assert_eq!(light(both_slider_sets("", older, current)).0, Some(-0.6), "no process version, 2012 fields: 2012");
}

fn unmapped(x: &str) -> Vec<String> {
    to_partial_report(&props(x), None, Target::Any, 1.5).1
}

#[test]
fn preset_bookkeeping_is_not_reported_but_real_gaps_are() {
    let empty_points = "<crs:PointColors><rdf:Seq><rdf:li>-1.000000, -1.000000, -1.000000, -1.000000</rdf:li></rdf:Seq></crs:PointColors>";
    assert_eq!(unmapped(&preset_packet(r#"crs:HDREditMode="0""#, empty_points)), Vec::<String>::new());
    // a used Point Color slot and an unknown adjustment still are (an HDR edit is carried over)
    let used_points = "<crs:PointColors><rdf:Seq><rdf:li>0.5, 0.2, 0.1, 10, 0, 0, 0, 0</rdf:li></rdf:Seq></crs:PointColors>";
    let got = unmapped(&preset_packet(r#"crs:HDREditMode="1" crs:FutureSlider="12""#, used_points));
    assert_eq!(got, ["FutureSlider", "PointColors"]);
}

#[test]
fn lightroom_profile_bookkeeping_is_not_reported() {
    // what Lightroom Classic writes next to every raw's edit: none of it changes the rendering
    let bookkeeping = r#"crs:CompatibleVersion="268435456" crs:CameraProfileDigest="0A1B" crs:LensProfileDigest="2C3D"
            crs:LensProfileName="Sony FE 24-70mm" crs:LensProfileFilename="x.lcp" crs:LensProfileIsEmbedded="False"
            crs:LensProfileSetup="LensDefaults" crs:LensProfileDistortionScale="100" crs:LensProfileVignettingScale="100"
            crs:CropConstrainToUnitSquare="1""#;
    let look = r#"<crs:Look rdf:parseType="Resource"><crs:Name>Vivid</crs:Name></crs:Look>"#;
    assert_eq!(unmapped(&preset_packet(bookkeeping, "")), Vec::<String>::new());
    assert_eq!(unmapped(&preset_packet(bookkeeping, look)), ["Look"], "the Look is a real gap");
    // a lens profile's strength away from 100 % is an adjustment we don't carry over
    let scaled = preset_packet(r#"crs:LensProfileDistortionScale="60""#, "");
    assert_eq!(unmapped(&scaled), ["LensProfileDistortionScale"]);
}

/// Only outright digests of LightCraft's own state are non-rendering: a dropped local
/// correction changes the render whatever its component is named (#3050).
#[test]
fn only_outright_digests_are_non_rendering() {
    assert!(non_rendering("AutoToneDigest"));
    // Lightroom writes these beside their digests: checksums too, just not suffix-shaped
    assert!(non_rendering("AutoToneDigestNoSat"));
    assert!(non_rendering("InputDigestVersion"));
    assert!(!non_rendering("ColorVariance"), "the Variance slider is an adjustment");
    assert!(!non_rendering("Spot: FutureDigest"), "a dropped spot changes the render");
    assert!(!non_rendering("Mask: FutureDigest"), "so does a dropped mask");
}

#[test]
fn disabled_lens_profile_switch_keeps_embedded_corrections() {
    // Lightroom applies a file's built-in lens corrections regardless of its profile switch,
    // and ours are only those: a preset's `LensProfileEnable=0` must not turn them off
    let p = props(&preset_packet("", ""));
    let mut d = DevelopSettings::default();
    d.optics.lens_profile = true;
    assert!(apply_partial(&d, &to_partial(&p, Target::Any), 1.0).optics.lens_profile);
    let on = props(&preset_packet("", "").replace(r#"crs:LensProfileEnable="0""#, r#"crs:LensProfileEnable="1""#));
    assert!(apply_partial(&DevelopSettings::default(), &to_partial(&on, Target::Any), 1.0).optics.lens_profile);
}

/// [`mapped_paths`] names every develop setting [`to_partial`] writes, and each one it names is a
/// develop setting a packet can write: a mapping added without its path would leave that setting at
/// a stale value where a packet is the whole of a photo's settings (a Lightroom catalog's develop
/// text), and a path named but never written would be reset to its default with nothing to restore it.
#[test]
fn mapped_paths_name_every_setting_the_mapping_writes() {
    let value = |k: &str| -> Vec<String> {
        match k {
            _ if k.starts_with("ToneCurve") => vec!["0, 0".into(), "128, 140".into(), "255, 255".into()],
            "HasCrop" | "HDREditMode" | "ConvertToGrayscale" | "LensProfileEnable" | "AutoLateralCA" => vec!["True".into()],
            "WhiteBalance" => vec!["Custom".into()],
            "CropLeft" | "CropTop" => vec!["0.1".into()],
            "CropRight" | "CropBottom" => vec!["0.9".into()],
            "Temperature" | "AsShotTemperature" => vec!["5000".into()],
            "PostCropVignetteStyle" | "PerspectiveUpright" => vec!["1".into()],
            _ => vec!["10".into()],
        }
    };
    let full: Props = MAPPED_CRS_FIELDS.iter().map(|&k| (format!("crs:{k}"), value(k))).collect();
    let old: Props = full.iter().filter(|(k, _)| !k.contains("2012")).map(|(k, v)| (k.clone(), v.clone())).collect();
    let paths = mapped_paths();
    // the paths a value of `v` sits at: a named path (an object of its own, like crop.geometry) or a leaf
    fn written(v: &Value, at: &str, paths: &BTreeSet<String>, out: &mut Vec<String>) {
        match v {
            _ if paths.contains(at) => out.push(at.to_string()),
            Value::Object(m) => m.iter().for_each(|(k, v)| written(v, &if at.is_empty() { k.clone() } else { format!("{at}.{k}") }, paths, out)),
            _ => out.push(at.to_string()),
        }
    }
    let (mut seen, mut merged) = (BTreeSet::new(), Vec::new());
    for props in [&full, &old] {
        for target in [Target::Any, Target::Rendered, Target::RawAbsolute, Target::RawRelative] {
            let partial = to_partial(props, target);
            let mut at = Vec::new();
            written(&partial, "", paths, &mut at);
            let unnamed: Vec<_> = at.iter().filter(|p| !paths.contains(*p)).collect();
            assert!(unnamed.is_empty(), "{target:?}: written but not in mapped_paths: {unnamed:?}");
            seen.extend(at);
            merged.push(DevelopSettings::default().merged(&partial).unwrap().to_json());
        }
    }
    // each named path is written by some packet, and is a develop setting (it is in the settings a
    // packet writing it makes: settings at their default can leave a section out, like `hdr`)
    for p in paths {
        assert!(seen.contains(p), "{p} is in mapped_paths but no packet writes it");
        let pointer = format!("/{}", p.replace('.', "/"));
        assert!(merged.iter().any(|m| m.pointer(&pointer).is_some()), "{p} is not a develop setting");
    }
}
