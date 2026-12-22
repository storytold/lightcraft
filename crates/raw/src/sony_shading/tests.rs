use super::*;
use crate::Rect;
use crate::lens_metadata::{LensMetadata, SonyCopy, SonySetting};

/// An α1 II full-frame ARW2 header carrying one of the wall captures' lens records (0: menu Off, 1: menu Auto).
fn capture(record: usize) -> RawInfo {
    let fixture: serde_json::Value = serde_json::from_str(include_str!("../../../../docs/raw/sony-combined-wall-2026-11.json")).unwrap();
    let mut info: RawInfo = serde_json::from_str(include_str!("../../../../docs/raw/sony-a7c-ii-24-50-lossless-header.json")).unwrap();
    info.lens_metadata = serde_json::from_value::<LensMetadata>(fixture["records"][record]["lens_metadata"].clone()).unwrap();
    info.metadata.model = Some("ILCE-1M2".into());
    (info.width, info.height) = (8672, 5784);
    info.active_area = Rect::new(0, 0, 8672, 5784);
    info.crop = Rect::new(12, 12, 8640, 5760);
    info
}

fn corner_gain(info: &RawInfo) -> Option<f64> {
    SonyShading::from_info(info).map(|s| s.gain(1.0))
}

#[test]
fn shading_off_takes_the_tables_whole_curve() {
    let off = SonyShading::from_info(&capture(0)).expect("the file's own shading table");
    assert!((off.gain(0.0) - 1.0).abs() < 0.01);
    // the knots run to the crop's corner: there the gain is the last knot's, 1 / (1 − 12640 / 16384), less the
    // camera's small Off field
    let last = 1.0 / (1.0 - 12640.0 / 16384.0) / (66509.0 / 65536.0);
    assert!((off.gain(1.0) / last - 1.0).abs() < 0.08, "{} vs {last}", off.gain(1.0));
    // smooth and never decreasing toward the corner
    let samples: Vec<f64> = (0..=20).map(|i| off.gain(i as f64 / 20.0)).collect();
    assert!(samples.windows(2).all(|pair| pair[1] >= pair[0]));
}

#[test]
fn shading_auto_adds_only_what_the_camera_left() {
    let off = corner_gain(&capture(0)).unwrap();
    let auto = corner_gain(&capture(1)).expect("the table outruns the capture gain at the edge");
    // the Auto capture already carries a gain of 3.55 at the last knot: what remains is the table's 4.38 over it
    assert!(auto > 1.0 && auto < off * 0.4, "{auto} vs Off {off}");
    // a Low capture applies part of it: its remainder lies between
    let mut low = capture(1);
    let gains = &mut low.lens_metadata.sony_capture_gains.as_mut().unwrap().gains_q16;
    for g in gains.iter_mut().flatten() {
        *g = 65536 + (*g - 65536) / 2;
    }
    let low = corner_gain(&low).unwrap();
    assert!(low > auto && low < off, "{low} between {auto} and {off}");
}

#[test]
fn unreadable_records_are_left_to_the_lens_database() {
    let base = capture(0);
    let refuse = |change: &dyn Fn(&mut RawInfo)| {
        let mut info = base.clone();
        change(&mut info);
        SonyShading::from_info(&info)
    };
    fn shading(info: &mut RawInfo) -> &mut crate::lens_metadata::SonyComponent<[i16; 16]> {
        &mut info.lens_metadata.sony.as_mut().unwrap().shading
    }
    assert!(refuse(&|i| shading(i).setting.value = Some(SonySetting { value: 511, meaning: SonySettingMeaning::Unavailable })).is_none());
    assert!(refuse(&|i| shading(i).table.value = Some([0; 16])).is_none());
    assert!(refuse(&|i| shading(i).table.value.as_mut().unwrap()[9] = 100).is_none(), "not monotonic");
    assert!(refuse(&|i| shading(i).table.copies_agree = Some(false)).is_none());
    assert!(refuse(&|i| shading(i).table.sr2 = SonyCopy::Absent).is_none(), "copies not both read");
    assert!(refuse(&|i| i.lens_metadata.sony.as_mut().unwrap().geometry.reference.height = 4860).is_none(), "16:9 reference");
    assert!(refuse(&|i| i.crop = Rect::new(4000, 12, 5000, 5760)).is_none(), "crop leaves the reference");
    // the camera applied a gain the file does not record: nothing can be known to remain
    assert!(
        refuse(&|i| {
            i.lens_metadata.sony_capture_gains = None;
            i.lens_metadata.sony_camera_settings.as_mut().unwrap().shading = SonyCameraSetting::Auto;
        })
        .is_none()
    );
    // with the menu Off and no record, the whole table remains
    assert!(refuse(&|i| i.lens_metadata.sony_capture_gains = None).is_some());
}

#[test]
fn the_field_is_placed_on_the_optical_reference() {
    // the crop is the reference: centred, its corner at r 1
    let full = SonyShading::from_info(&capture(0)).unwrap();
    assert_eq!((full.centre(), full.corner()), ([0.0; 2], 1.0));
    // 4:3 inside the 3:2 reference: the same centre, its corner inside the reference's
    let mut four_three = capture(0);
    four_three.crop = Rect::new(12 + 480, 12, 7680, 5760);
    let shading = SonyShading::from_info(&four_three).expect("a 4:3 crop of a 3:2 reference");
    assert_eq!(shading.knots(), full.knots());
    assert_eq!(shading.centre(), [0.0; 2]);
    assert!((shading.corner() - 8640f64.hypot(5760.0) / 7680f64.hypot(5760.0)).abs() < 1e-12);
    // an offset crop moves the centre: a crop starting 480 px right of the reference's sees it 480 / 7680 to the left
    let mut offset = capture(0);
    offset.crop = Rect::new(12 + 960, 12, 7680, 5760);
    assert!((SonyShading::from_info(&offset).unwrap().centre()[0] + 480.0 / 7680.0).abs() < 1e-12);
}

#[test]
fn an_untagged_16_9_crop_takes_its_part_of_the_full_frame_field() {
    // the α1 II frame with a 16:9 crop recorded as its own reference, as the A7 II writes it
    let mut info = capture(0);
    let crop = Rect::new(12, 12 + 450, 8640, 4860);
    let g = &mut info.lens_metadata.sony.as_mut().unwrap().geometry;
    (g.image_crop, g.reference) = (crop, crop);
    info.crop = crop;
    let shading = SonyShading::from_info(&info).expect("placed on the 3:2 frame");
    assert!(shading.centre().iter().all(|c| c.abs() < 1e-12));
    assert!((shading.corner() - 8640f64.hypot(5760.0) / 8640f64.hypot(4860.0)).abs() < 1e-12);
}

/// A long lens's table is flat to mid-frame and then steepens sharply (α1 II, FE 70-200mm F4 Macro G II with a 1.4×
/// teleconverter at 280mm, Shading Off). A polynomial fit could not follow that knee and dropped the correction; the
/// interpolated table follows it, never overshoots, and never decreases outward.
#[test]
fn a_late_steep_falloff_is_followed_without_overshoot() {
    let mut info = capture(0);
    let table = [0, 0, 0, 16, 32, 80, 352, 848, 1328, 1808, 2320, 2832, 3376, 4176, 5136, 7136];
    info.lens_metadata.sony.as_mut().unwrap().shading.table.value = Some(table);
    info.lens_metadata.sony_capture_gains = None;
    let shading = SonyShading::from_info(&info).expect("the table's whole curve remains");
    let gain = |w: i16| 1.0 / (1.0 - f64::from(w) / 16384.0);
    for (k, &w) in table.iter().enumerate() {
        assert!((shading.gain(k as f64 / 15.0) / gain(w) - 1.0).abs() < 1e-9, "knot {k}");
    }
    let samples: Vec<f64> = (0..=300).map(|i| shading.gain(i as f64 / 300.0)).collect();
    assert!(samples.windows(2).all(|p| p[1] >= p[0] - 1e-12), "never decreasing");
    assert!(samples.iter().all(|&g| (1.0..=gain(7136) + 1e-9).contains(&g)), "never beyond the table");
}
