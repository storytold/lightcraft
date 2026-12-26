use super::*;
use crate::lens_metadata::{SonyCopy, SonySetting};

/// An A7C II lossless Large Bayer header: CA table on, distortion resolved by the alternate record's shared warp.
fn header() -> RawInfo {
    serde_json::from_str(include_str!("../../../../docs/raw/sony-a7c-ii-24-50-lossless-header.json")).unwrap()
}

fn sony(info: &mut RawInfo) -> &mut SonyLensCorrections {
    info.lens_metadata.sony.as_mut().unwrap()
}

#[test]
fn the_files_own_curves_correct_any_lens_whatever_the_camera_menu() {
    let raw = header();
    let table = raw.lens_metadata.sony.as_ref().unwrap().chromatic_aberration.table.value.unwrap();
    let auto = SonyCa::from_info(&raw).expect("the file's own CA table");
    assert_eq!(auto.curves, table);
    // a lens no measurement covers, and the camera's CA menu Off: the same map
    let mut other = raw.clone();
    other.metadata.lens_model = Some("FE 24mm F2.8 G".into());
    other.metadata.focal_length = Some(24.0);
    sony(&mut other).chromatic_aberration.setting.value = Some(SonySetting { value: 0, meaning: SonySettingMeaning::Off });
    other.lens_metadata.sony_camera_settings.as_mut().unwrap().chromatic_aberration = crate::lens_metadata::SonyCameraSetting::Off;
    assert_eq!(SonyCa::from_info(&other).unwrap().curves, table);
    // and a body no measurement covers
    other.metadata.model = Some("ILCE-7M9".into());
    assert_eq!(SonyCa::from_info(&other).unwrap().curves, table);
}

#[test]
fn unreadable_records_and_frames_are_left_to_the_lens_database() {
    let base = header();
    let refused = |change: &dyn Fn(&mut RawInfo)| {
        let mut info = base.clone();
        change(&mut info);
        SonyCa::from_info(&info).is_none()
    };
    assert!(refused(&|i| sony(i).chromatic_aberration.setting.value = Some(SonySetting { value: 255, meaning: SonySettingMeaning::Unavailable })));
    assert!(refused(&|i| sony(i).chromatic_aberration.table.value = Some([[0; 16]; 2])), "empty table");
    assert!(refused(&|i| sony(i).chromatic_aberration.table.copies_agree = Some(false)));
    assert!(refused(&|i| sony(i).chromatic_aberration.table.sr2 = SonyCopy::Absent));
    assert!(refused(&|i| sony(i).chromatic_aberration.table.value.as_mut().unwrap()[0][3] = 5000), "out of range");
    assert!(
        refused(&|i| {
            let ca = &mut sony(i).chromatic_aberration;
            ca.samples_per_channel = Some(11);
            ca.table.value.as_mut().unwrap()[0][14] = 1;
        }),
        "padding read as knots"
    );
    assert!(refused(&|i| sony(i).chromatic_aberration.samples_per_channel = Some(11)), "knot count differs from distortion");
    // an aspect crop inside the optical reference: the table addresses the reference, so it still applies
    assert!(!refused(&|i| sony(i).geometry.native_3_2 = false));
    assert!(refused(&|i| sony(i).geometry.storage_width *= 2), "in-camera crop mode");
    assert!(
        refused(&|i| {
            let g = &mut sony(i).geometry;
            g.reference.width = g.image_crop.width * 3 / 4;
        }),
        "the crop leaves the reference"
    );
    assert!(refused(&|i| i.opcodes.list3.clear()), "a recorded distortion the file does not resolve");
    // no distortion recorded at all (many bodies write none with the menu Off): the lens database supplies it,
    // following the green plane, and the file's CA still applies
    assert!(!refused(&|i| {
        i.opcodes.list3.clear();
        sony(i).distortion.table.value = Some([0; 16]);
        sony(i).extended_distortion = None;
    }));
    let per_colour = vec![[1.002, 0.01, 0.0, 0.0, 0.0, 0.0], [1.0, 0.01, 0.0, 0.0, 0.0, 0.0], [0.998, 0.01, 0.0, 0.0, 0.0, 0.0]];
    assert!(
        refused(&|i| i.opcodes.list3 = vec![crate::Opcode::WarpRectilinear { planes: per_colour.clone(), center: [0.5; 2] }]),
        "a per-colour warp already moves red and blue"
    );
    // three identical planes are one shared warp
    assert!(!refused(
        &|i| i.opcodes.list3 = vec![crate::Opcode::WarpRectilinear { planes: vec![[1.0, 0.01, 0.0, 0.0, 0.0, 0.0]; 3], center: [0.5; 2] }]
    ));
    assert!(refused(&|i| sony(i).extended_distortion.as_mut().unwrap().status = SonyLensStatus::NotValidatedMode), "unread alternate record");
    // the distortion warp can come from the camera-off fallback too
    let mut fallback = base.clone();
    fallback.opcodes.fallback_warp = fallback.opcodes.list3.pop();
    assert!(SonyCa::from_info(&fallback).is_some());
    // an alternate record outside the measured frames (a 16-shot pixel-shift composite) that the general rule
    // converted: its warp resolves distortion; one that could not be read does not
    sony(&mut fallback).extended_distortion.as_mut().unwrap().status = SonyLensStatus::NotValidatedMode;
    assert!(SonyCa::from_info(&fallback).is_some());
    sony(&mut fallback).extended_distortion.as_mut().unwrap().status = SonyLensStatus::Rejected;
    assert!(SonyCa::from_info(&fallback).is_none());
}

#[test]
fn red_and_blue_move_outward_by_the_table_and_green_stays() {
    let (w, h) = (64, 48);
    let crop = Rect::new(0, 0, w, h);
    let mut curves = [[0; 16]; 2];
    curves[0] = [20_000; 16].map(|v: i32| v as i16);
    let ca = SonyCa { width: w, height: h, cfa: Cfa::bayer("RGGB"), crop, optical_reference: None, knots: 16, curves };
    // a red sample at the right edge reads from farther out by the relative shift 20000 / 2^21 of its offset
    let (sx, sy) = ca.source_at(63.0, 23.5, 0);
    assert!((sx - (63.0 + 31.5 * 20_000.0 / 2_097_152.0)).abs() < 1e-9 && (sy - 23.5).abs() < 1e-9);
    assert_eq!(ca.source_at(10.0, 10.0, 1), (10.0, 10.0), "a zero blue curve leaves blue");
    let ramp: Vec<f32> = (0..w * h).map(|i| (i % w) as f32 / w as f32).collect();
    let mut n = Normalized { width: w, height: h, cpp: 1, data: ramp.clone(), cfa: Cfa::bayer("RGGB") };
    let mask = ca.apply_masked(&mut n, 0.9).unwrap();
    for (i, (&before, &after)) in ramp.iter().zip(&n.data).enumerate() {
        let (x, y) = (i % w, i / w);
        match (x % 2, y % 2) {
            (0, 0) if (36..=58).contains(&x) => assert!(after > before, "red at ({x},{y}) samples outward"),
            (0, 0) => {}
            _ => assert_eq!(after, before, "green and blue unchanged"),
        }
    }
    assert_eq!(mask.len(), w * h);
    assert!(ca.apply_masked(&mut n, f32::NAN).is_err());
    let mut wrong = Normalized { width: w + 2, height: h, cpp: 1, data: vec![0.0; (w + 2) * h], cfa: Cfa::bayer("RGGB") };
    assert!(ca.apply(&mut wrong).is_err());
}

/// An untagged 16:9 crop whose recorded reference is the crop itself (the A7 II) is placed on the 3:2 sensor frame
/// of its width, centred on it, when the stored frame holds that sensor; other untagged crops stay refused.
#[test]
fn an_untagged_16_9_crop_takes_the_full_frame_reference() {
    let mut info = header();
    let crop = Rect::new(12, 373, 7008, 3942);
    let g = &mut sony(&mut info).geometry;
    (g.image_crop, g.reference, g.native_3_2) = (crop, crop, false);
    info.crop = crop;
    assert_eq!(optical_reference(&sony(&mut info).geometry), Rect::new(12, 8, 7008, 4672));
    assert_eq!(SonyCa::refusal(&info), None);
    assert!(SonyCa::from_info(&info).is_some());
    // a 1:1 crop records nothing that places it
    let square = Rect::new(1180, 8, 4672, 4672);
    let g = &mut sony(&mut info).geometry;
    (g.image_crop, g.reference) = (square, square);
    info.crop = square;
    assert_eq!(optical_reference(&sony(&mut info).geometry), square);
    assert!(SonyCa::refusal(&info).is_some());
}
