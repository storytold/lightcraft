use lightcraft_meta::{MergeRules, Metadata, extract, merge_xmp, parse_iptc, parse_xmp, read_exif, read_recipe_file, recipe_from_bytes, write_xmp};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig { cases: 1500, .. ProptestConfig::default() })]

    /// Random bytes behind each container's magic: reading them yields whatever can be read and
    /// never panics. RAF, JPEG and both TIFF byte orders are included, and the recipe reader sees them.
    #[test]
    fn random_containers_never_panic(mut data in proptest::collection::vec(any::<u8>(), 0..600), kind in 0usize..8) {
        let heads: [&[u8]; 8] = [
            b"\xff\xd8\xff\xe1",
            b"\x89PNG\r\n\x1a\n",
            b"RIFF\0\0\0\0WEBP",
            b"II*\0",
            b"MM\0*",
            b"\0\0\0\x18ftypcrx ",
            b"\0\0\0\x18ftypheic",
            b"FUJIFILMCCD-RAW ",
        ];
        let h = heads[kind];
        if data.len() >= h.len() {
            data[..h.len()].copy_from_slice(h);
        }
        let _ = extract(&data);
        let _ = read_exif(&data);
        let _ = parse_iptc(&data);
        let _ = recipe_from_bytes(&data);
    }

    #[test]
    fn random_text_xmp_never_panics(s in ".{0,400}") {
        let _ = parse_xmp(&s);
    }

    /// Merging into arbitrary (also damaged) packets never panics, and a merge that succeeds
    /// reads back with the written values.
    #[test]
    fn merge_never_panics(cut in 0usize..900, junk in ".{0,20}", rating in 0i8..=5) {
        let base = write_xmp(&Metadata { title: Some("t".into()), rating: Some(1), ..Default::default() }, Some("{}"));
        let mut s: String = base.chars().take(cut).collect();
        s.push_str(&junk);
        s.extend(base.chars().skip(cut));
        let fresh = write_xmp(&Metadata { rating: Some(rating), ..Default::default() }, Some("{\"x\":1}"));
        let rules = MergeRules { owned: &["xmp:Rating", "dc:title", "lc:*"], owned_if_present: &[] };
        if let Ok(out) = merge_xmp(&s, &fresh, rules) {
            let d = parse_xmp(&out).unwrap();
            prop_assert_eq!(d.metadata.rating, Some(rating));
            prop_assert_eq!(d.lc_settings.as_deref(), Some("{\"x\":1}"));
        }
    }

    #[test]
    fn user_text_roundtrips(title in "[a-zA-Z0-9 &<>\"'éü€;|/\\\\]{1,40}", kw in proptest::collection::vec("[a-zA-Z0-9 &<>\"'|]{1,12}", 0..5), rating in -1i8..=5) {
        let title = title.trim().to_string();
        prop_assume!(!title.is_empty());
        let kw: Vec<String> = kw.into_iter().map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).collect();
        let m = Metadata { title: Some(title.clone()), keywords: kw.clone(), rating: Some(rating), ..Default::default() };
        let d = parse_xmp(&write_xmp(&m, Some(&title))).unwrap();
        prop_assert_eq!(d.metadata.title, Some(title.clone()));
        prop_assert_eq!(d.metadata.keywords, kw);
        prop_assert_eq!(d.metadata.rating, Some(rating));
        prop_assert_eq!(d.lc_settings, Some(title));
    }
}

/// Every prefix of a small RAF, JPEG and TIFF, plus declared lengths that run past the buffer.
/// The recipe reader and the container readers must return, not panic.
#[test]
fn truncated_and_hostile_raf_jpeg_and_tiff_never_panic() {
    let jpeg = vec![0xff, 0xd8, 0xff, 0xe1, 0x00, 0x08, b'E', b'x', b'i', b'f', 0xff, 0xd9];
    let mut hostile_jpeg = vec![0xff, 0xd8, 0xff, 0xe1, 0xff, 0xff];
    hostile_jpeg.extend(std::iter::repeat_n(0, 16));

    let mut raf = b"FUJIFILMCCD-RAW ".to_vec();
    raf.resize(92, 0);
    let mut hostile_raf = raf.clone();
    hostile_raf[84..88].copy_from_slice(&u32::MAX.to_be_bytes());
    hostile_raf[88..92].copy_from_slice(&u32::MAX.to_be_bytes());
    let mut short_raf = raf.clone();
    short_raf[84..88].copy_from_slice(&92u32.to_be_bytes());
    short_raf[88..92].copy_from_slice(&50_000u32.to_be_bytes());

    let mut tiff_le = b"II*\0".to_vec();
    tiff_le.extend_from_slice(&u32::MAX.to_le_bytes());
    let mut tiff_be = b"MM\0*".to_vec();
    tiff_be.extend_from_slice(&u32::MAX.to_be_bytes());
    let mut tiff_short = b"II*\0".to_vec();
    tiff_short.extend_from_slice(&8u32.to_le_bytes());
    tiff_short.extend_from_slice(&1u16.to_le_bytes());

    let samples = [jpeg, hostile_jpeg, raf, hostile_raf, short_raf, tiff_le, tiff_be, tiff_short];
    let dir = std::env::temp_dir().join(format!("lc-fuji-sweep-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    for (i, bytes) in samples.iter().enumerate() {
        for end in 0..=bytes.len() {
            let slice = &bytes[..end];
            let _ = extract(slice);
            let _ = read_exif(slice);
            let _ = recipe_from_bytes(slice);
        }
        let path = dir.join(format!("{i}.bin"));
        std::fs::write(&path, bytes).expect("temp file");
        let _ = read_recipe_file(&path);
        if let Some(prefix) = bytes.get(..4) {
            std::fs::write(&path, prefix).expect("truncated temp file");
            let _ = read_recipe_file(&path);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
