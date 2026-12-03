//! Canon's stated white level against where the sensor saturates, end to end (issue #2053): a CR3 whose `ColorData`
//! states an EOS RP's 14558 while its light runs on, linearly, up to a pile-up at 16383. Highlight reconstruction
//! rebuilds everything at the white level as clipped, so with the stated level a bright sky crossing 14558 turned
//! into a hard-edged pale band. The decoder raises the white level to the pile-up instead (`docs/cr3.md` → White
//! level).

use lightcraft_raw::{Method, RawImage, decode, highlight, probe_info};

/// A maker-note TIFF whose `ColorData` (version 64, as an EOS RP writes) states `black` and `white` and an as-shot
/// white balance of red x2, blue x1.5.
fn maker_note(black: u16, white: u16) -> Vec<u8> {
    let mut words = vec![0u16; 662];
    words[0] = 64;
    words[105..109].copy_from_slice(&[2048, 1024, 1024, 1536]);
    words[383..387].fill(black);
    words[661] = white;
    let ifd = craft_tiff::IfdBuilder::new().with(0x4001, craft_tiff::Value::Short(words));
    craft_tiff::TiffWriter::new(craft_tiff::ByteOrder::Little, false).write(&[ifd]).unwrap()
}

/// Light brightening from black at the left edge to past saturation at the right, the same on every row.
fn ramp(x: usize) -> u16 {
    (512.0 + (18000.0 - 512.0) * x as f32 / 127.0).min(16383.0) as u16
}

/// How bright each column renders: developed, its clipped highlights rebuilt as the engine does (clipped from 0.99 of
/// the white level), with the baseline exposure; the mean of the column's green.
fn column_light(raw: &RawImage) -> Vec<f32> {
    let mut img = raw.develop(Method::Bilinear).unwrap();
    highlight::reconstruct(&mut img, raw.wb_multipliers.unwrap(), 0.99);
    let gain = 2f32.powf(raw.color.baseline_exposure as f32);
    (0..img.width).map(|x| (0..img.height).map(|y| img.data[y * img.width + x][1]).sum::<f32>() / img.height as f32 * gain).collect()
}

#[test]
fn light_past_the_stated_white_level_renders_without_a_step() {
    let file = crate::crx_properties::lossless_cr3_with_maker_note((128, 32), |x, _| ramp(x), &maker_note(512, 14558));
    let raw = decode(&file).unwrap();
    assert!(raw.white_at(0) > 16000.0, "the white level is raised to the pile-up: {}", raw.white_at(0));
    assert!(raw.color.white_extension_ev > 0.0);
    assert_eq!(probe_info(&file).unwrap(), raw.info(), "info() leaves out the raise the header probe can't see");
    // the same image at the stated level, as decoded before the raise
    let mut stated = raw.clone();
    stated.white = vec![14558.0];
    stated.color.baseline_exposure -= raw.color.white_extension_ev;
    stated.color.white_extension_ev = 0.0;
    let (before, after) = (column_light(&stated), column_light(&raw));
    let crossing = (0..128).find(|&x| f32::from(ramp(x)) > 14558.0).unwrap();
    let saturated = (0..128).find(|&x| ramp(x) == 16383).unwrap();
    for x in 2..crossing - 2 {
        assert!((after[x] - before[x]).abs() <= 1e-4 * before[x], "under the stated level nothing changes: x {x}, {} {}", before[x], after[x]);
    }
    // from just under the stated level to just under the pile-up (rebuilt there, where the sensor really clipped),
    // the render steps from column to column as the ramp does under the stated level
    let steady = after[crossing - 5] - after[crossing - 6];
    let steps = |light: &[f32]| (crossing - 3..saturated - 3).map(|x| light[x + 1] - light[x]).fold(0.0f32, f32::max);
    assert!(steps(&after) < 1.5 * steady, "no step: {:?}", &after[crossing - 3..saturated - 2]);
    assert!(steps(&before) > 10.0 * steady, "the stated level drew one: {:?}", &before[crossing - 3..saturated - 2]);
}
