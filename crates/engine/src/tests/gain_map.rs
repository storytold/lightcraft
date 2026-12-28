//! HDR photos stored as an SDR picture with a gain map (Ultra HDR / ISO 21496-1 JPEG): import, HDR
//! editing, export and Photo Merge (issue #6784). Every fixture is made here, in code.

use lightcraft_catalog::PhotoId;
use lightcraft_codecs::gainmap::{self, GainImage, GainMapMeta, ISO_URN};
use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples};
use lightcraft_raster::Rgb32f;
use serde_json::json;

use super::TestDir;
use crate::Session;
use crate::export::{ExportOptions, export_photo};

/// The gain of the map's brightest code, in stops.
const STOPS: f32 = 2.3;
const SIZE: (usize, usize) = (64, 32);

fn meta() -> GainMapMeta {
    GainMapMeta { alternate_headroom: STOPS, max: [STOPS; 3], base_offset: [0.0; 3], alternate_offset: [0.0; 3], ..GainMapMeta::default() }
}

/// A gain map JPEG: `base` (sRGB codes) with a half-size, one-channel map of `gain`.
fn gain_map_jpeg(base: &[u8], (w, h): (usize, usize), gain: impl Fn(usize, usize) -> u8, exif: Option<&[u8]>) -> Vec<u8> {
    let (gw, gh) = (w / 2, h / 2);
    let gain = GainImage { width: gw, height: gh, channels: 1, data: (0..gw * gh).map(|i| gain(i % gw, i / gw)).collect() };
    let base = EncodeImage::new(w as u32, h as u32, 3, Samples::U8(base));
    gainmap::encode_jpeg(&base, &gain, &meta(), 95, ChromaSubsampling::S444, &EncodeMeta { exif, ..EncodeMeta::default() }).unwrap()
}

/// The issue's picture: flat grey, its right half lit up by the gain map.
fn half_lit(exif: Option<&[u8]>) -> Vec<u8> {
    let base = vec![188u8; SIZE.0 * SIZE.1 * 3];
    gain_map_jpeg(&base, SIZE, |x, _| if x < SIZE.0 / 4 { 0 } else { 255 }, exif)
}

fn import(s: &mut Session, dir: &TestDir, name: &str, bytes: &[u8]) -> PhotoId {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    let r = s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    PhotoId(r["imported"][0].as_u64().unwrap_or_else(|| panic!("{name} was not imported: {r}")))
}

/// The photo exported in linear light (1 = SDR white), with HDR editing on or off.
fn exported(s: &mut Session, id: PhotoId, hdr: bool) -> Rgb32f {
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("develop.hdr", &json!({"enabled": hdr})).unwrap();
    let options = ExportOptions::from_json(&json!({"longEdge": 0, "format": "tiff", "bitDepth": 32, "hdr": true}));
    let e = export_photo(s, id, &options, 1).unwrap();
    lightcraft_codecs::decode(&e.bytes, Default::default()).unwrap().into_working()
}

/// The mean green of the middle of each half: left and right, or top and bottom.
fn halves(img: &Rgb32f, stacked: bool) -> (f32, f32) {
    let mean = |cx: usize, cy: usize| {
        let r = (img.width.min(img.height) / 8).max(1);
        let px: Vec<f32> =
            (cy - r..cy + r).flat_map(|y| (cx - r..cx + r).map(move |x| (x, y))).map(|(x, y)| img.data[y * img.width + x][1]).collect();
        px.iter().sum::<f32>() / px.len() as f32
    };
    let (w, h) = (img.width, img.height);
    if stacked { (mean(w / 2, h / 4), mean(w / 2, h * 3 / 4)) } else { (mean(w / 4, h / 2), mean(w * 3 / 4, h / 2)) }
}

fn close(a: f32, b: f32) -> bool {
    (a / b - 1.0).abs() < 0.05
}

/// Issue #6784: the two halves have one SDR value and gains of 0 and 2.3 stops.
#[test]
fn hdr_editing_lights_up_an_imported_gain_map_and_sdr_stays_as_it_was() {
    let dir = TestDir::new("gain-map");
    let mut s = Session::new().with_fs();
    let id = import(&mut s, &dir, "lit.jpg", &half_lit(None));
    let sdr = halves(&exported(&mut s, id, false), false);
    let hdr = halves(&exported(&mut s, id, true), false);
    eprintln!("SDR {:.0} / {:.0} nits, HDR {:.0} / {:.0} nits", sdr.0 * 203.0, sdr.1 * 203.0, hdr.0 * 203.0, hdr.1 * 203.0);
    assert!(close(sdr.0, sdr.1), "SDR shows the base alone: {sdr:?}");
    assert!(close(hdr.0, sdr.0), "no gain, no change: {hdr:?} vs {sdr:?}");
    // (the tone map rolls the highlight off a little on its way to the headroom limit)
    let stops = (hdr.1 / hdr.0).log2();
    assert!(stops > STOPS - 0.5 && stops < STOPS + 0.1, "the lit half is {stops} stops brighter: {hdr:?}");
    assert!(hdr.1 > 1.0, "brighter than SDR white: {hdr:?}");
}

/// The map is stored as the pixels are, so it turns with the EXIF orientation.
#[test]
fn a_gain_map_turns_with_the_photo() {
    // a TIFF structure with one entry: Orientation = 6 (the stored left edge is the upright top)
    let exif = [b'M', b'M', 0, 42, 0, 0, 0, 8, 0, 1, 0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0, 0, 0, 0, 0];
    let dir = TestDir::new("gain-map-turned");
    let mut s = Session::new().with_fs();
    let id = import(&mut s, &dir, "turned.jpg", &half_lit(Some(&exif)));
    let img = exported(&mut s, id, true);
    assert_eq!((img.width, img.height), (SIZE.1, SIZE.0));
    let (top, bottom) = halves(&img, true);
    assert!(bottom > top * 2.0, "{top} above {bottom}");
}

/// `bytes` with every `from` after `start` overwritten by `to`, which is as long.
fn patched(bytes: &[u8], start: usize, from: &[u8], to: &[u8]) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let mut out = bytes.to_vec();
    let at: Vec<usize> = (start..bytes.len() - from.len()).filter(|&i| bytes[i..].starts_with(from)).collect();
    assert!(!at.is_empty(), "{} is not in the fixture", String::from_utf8_lossy(from));
    for i in at {
        out[i..i + to.len()].copy_from_slice(to);
    }
    out
}

/// A gain map no reader can use costs the photo nothing but its highlights: it imports, and HDR
/// editing shows the SDR base.
#[test]
fn an_unusable_gain_map_leaves_the_sdr_base() {
    let good = half_lit(None);
    let start = (2..good.len()).find(|&i| good[i..].starts_with(&[0xff, 0xd8, 0xff])).unwrap();
    // (the ISO metadata is read before the XMP, so an edit of the XMP needs it gone)
    let no_iso = patched(&good, start, ISO_URN, &vec![b'x'; ISO_URN.len()]);
    let xmp = |from: &str, to: &str| patched(&no_iso, start, from.as_bytes(), to.as_bytes());
    let sof = (start..good.len()).find(|&i| good[i..].starts_with(&[0xff, 0xc0])).unwrap();
    let sized = |w: u16, h: u16| {
        let mut b = good.clone();
        b[sof + 5..sof + 7].copy_from_slice(&h.to_be_bytes());
        b[sof + 7..sof + 9].copy_from_slice(&w.to_be_bytes());
        b
    };
    let files = [
        ("cut-in-its-headers", good[..start + 40].to_vec()),
        ("cut-before-it", good[..start].to_vec()),
        ("absurdly-large", sized(u16::MAX, u16::MAX)),
        ("larger-than-the-photo", sized(256, 128)),
        ("another-shape", sized(8, 16)),
        ("empty", sized(0, 0)),
        ("no-metadata", xmp("hdrgm:", "nogmn:")),
        ("nan-gain", xmp("GainMapMax=\"2.3\"", "GainMapMax=\"NaN\"")),
        ("negative-range", xmp("GainMapMax=\"2.3\"", "GainMapMax=\"-.5\"")),
        ("endless-gain", xmp("GainMapMax=\"2.3\"", "GainMapMax=\"9e9\"")),
        ("zero-gamma", xmp("Gamma=\"1\"", "Gamma=\"0\"")),
        ("endless-offset", xmp("OffsetHDR=\"0\"", "OffsetHDR=\"9\"")),
    ];
    let dir = TestDir::new("gain-map-bad");
    let mut s = Session::new().with_fs();
    // the same file with its metadata moved to XMP alone still works, so the edits below are what break it
    let id = import(&mut s, &dir, "xmp-only.jpg", &no_iso);
    let (left, right) = halves(&exported(&mut s, id, true), false);
    assert!(right > left * 2.0, "XMP metadata alone: {left} beside {right}");
    for (name, bytes) in files {
        let id = import(&mut s, &dir, &format!("{name}.jpg"), &bytes);
        let (left, right) = halves(&exported(&mut s, id, true), false);
        assert!(close(left, right), "{name}: {left} beside {right}");
    }
}

/// Issue #6784: a panorama of gain map photos keeps the light above SDR white in the merged DNG.
#[test]
fn a_panorama_keeps_the_highlights_of_its_gain_maps() {
    let dir = TestDir::new("gain-map-pano");
    let views = lightcraft_merge::synth::pano_views(320, 240, 280.0, &[-15.0, 15.0]).unwrap();
    let mut s = Session::new().with_fs();
    let mut peak = |lit: bool| {
        let ids: Vec<u64> = views
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let codes: Vec<u8> = v.to_srgb8().data.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
                // the brighter the picture, the more the map adds
                let gain = |x: usize, y: usize| if lit { codes[(y * 2 * v.width + x * 2) * 3 + 1] } else { 0 };
                import(&mut s, &dir, &format!("{lit}-{i}.jpg"), &gain_map_jpeg(&codes, (v.width, v.height), gain, None)).0
            })
            .collect();
        let r = s.execute("merge.panorama", &json!({"ids": ids, "autoSettings": false})).unwrap();
        let raw = lightcraft_raw::decode(&std::fs::read(r["path"].as_str().unwrap()).unwrap()).unwrap();
        let img = raw.develop(lightcraft_raw::Method::Ahd).unwrap();
        let max = img.data.iter().flat_map(|p| p.iter().copied()).fold(0.0f32, f32::max);
        max * (raw.color.baseline_exposure as f32).exp2()
    };
    let (plain, lit) = (peak(false), peak(true));
    eprintln!("panorama peak {plain:.2} without gain, {lit:.2} with");
    assert!(plain < 1.2, "an SDR panorama stays near white: {plain}");
    assert!(lit > plain * 2.0, "the gain is in the DNG: {lit} vs {plain}");
}
