use super::*;
use serde_json::json;

/// A photo's files, as [`Placer::place`] takes them.
fn made(files: Exported) -> super::place::Made {
    super::place::Made::Files(files, super::record::MadeFrom { hash: lightcraft_preview::Hash128(0), proxy: false })
}

fn test_image() -> Rgba8 {
    let mut img = Rgba8::new(96, 64);
    for (i, p) in img.data.iter_mut().enumerate() {
        let (x, y) = (i % 96, i / 96);
        *p = [(x * 2) as u8, (y * 3) as u8, ((x * y) % 255) as u8, 255];
    }
    img
}

#[test]
fn export_subfolders_keep_literal_components_and_sanitize_expanded_values() {
    let mut photo = crate::rename::sample_photo();
    photo.meta.title = "Client/Proof".into();
    let literal = ExportOptions::from_json(&json!({"subfolder": ".archive/{draft}"}));
    assert_eq!(literal.subfolder_for(&photo, 1, None, None), ".archive/{draft}");

    let mixed = ExportOptions::from_json(&json!({"subfolder": ".archive/{draft}/{TITLE}/{N:02}"}));
    assert_eq!(mixed.subfolder_for(&photo, 7, None, None), ".archive/{draft}/Client-Proof/07");

    let date = ExportOptions::from_json(&json!({"subfolder": "Exports/{date:%Y/%m}/{N:02}"}));
    assert_eq!(date.subfolder_for(&photo, 7, None, None), "Exports/2026-01/07");

    let braces = ExportOptions::from_json(&json!({"subfolder": "{date:%Y{Q}}/{DATE:%m{M}}"}));
    assert_eq!(braces.subfolder_for(&photo, 1, None, None), "2026{Q}/01{M}");
    let nested = ExportOptions::from_json(&json!({"subfolder": "{date:%Y{{Q}}}"}));
    assert_eq!(nested.subfolder_for(&photo, 1, None, None), "2026{{Q}}");

    let unclosed = ExportOptions::from_json(&json!({"subfolder": ".archive{draft/{date:%Y}"}));
    assert_eq!(unclosed.subfolder_for(&photo, 1, None, None), ".archive{draft/2026");

    let adjacent = ExportOptions::from_json(&json!({"subfolder": ".archive{draft{date:%Y}"}));
    assert_eq!(adjacent.subfolder_for(&photo, 1, None, None), ".archive{draft2026");
}

#[test]
fn export_subfolder_literal_text_keeps_its_folder_rules_beside_tokens() {
    let mut photo = crate::rename::sample_photo();
    photo.meta.title = "A:B".into();
    let o = ExportOptions::from_json(&json!({"subfolder": "Client: {album}*/{title}"}));
    assert_eq!(o.subfolder_for(&photo, 1, Some("Vacation"), None), "Client_ Vacation*/A-B");
}

#[test]
fn export_subfolder_metadata_makes_portable_levels() {
    let mut photo = crate::rename::sample_photo();
    let o = ExportOptions::from_json(&json!({"subfolder": ".archive/{title}/Proofs"}));
    for (title, expected) in
        [("CON", "CON_"), ("con.notes", "con_.notes"), ("LPT¹", "LPT¹_"), (".hidden", "hidden"), (" Trip. ", "Trip"), ("...and then", "and then")]
    {
        photo.meta.title = title.into();
        assert_eq!(o.subfolder_for(&photo, 1, None, None), format!(".archive/{expected}/Proofs"));
    }
    photo.meta.title = ".proofs".into();
    let literal = ExportOptions::from_json(&json!({"subfolder": ".archive-{date:%Y}/{title}"}));
    assert_eq!(literal.subfolder_for(&photo, 1, None, None), ".archive-2026/proofs");
    photo.meta.title = "ON".into();
    let combined = ExportOptions::from_json(&json!({"subfolder": "C{title}.notes"}));
    assert_eq!(combined.subfolder_for(&photo, 1, None, None), "CON_.notes");
    photo.meta.title = "..".into();
    assert_eq!(o.subfolder_for(&photo, 1, None, None), ".archive/Proofs");
}

#[test]
fn export_subfolder_limits_the_whole_level_at_a_character_boundary() {
    let mut photo = crate::rename::sample_photo();
    photo.meta.title = "é".repeat(100);
    let o = ExportOptions::from_json(&json!({"subfolder": "AB{title}{title}/Next"}));
    let folder = o.subfolder_for(&photo, 1, None, None);
    let first = folder.strip_suffix("/Next").unwrap();
    assert!(first.len() <= 255 && first.len() + 'é'.len_utf8() > 255);
    assert!(format!("AB{0}{0}", photo.meta.title).starts_with(first));
    photo.meta.title = format!("aux.{}", "a".repeat(300));
    let device = ExportOptions::from_json(&json!({"subfolder": "{title}"})).subfolder_for(&photo, 1, None, None);
    assert!(device.starts_with("aux_.") && device.len() <= 255);
    photo.meta.title = format!("{}.next", "a".repeat(254));
    let truncated = ExportOptions::from_json(&json!({"subfolder": "{title}/Next"})).subfolder_for(&photo, 1, None, None);
    let first = truncated.strip_suffix("/Next").unwrap();
    assert!(first.len() <= 255 && !first.ends_with('.'));
}

#[test]
fn export_subfolder_distinguishes_export_clock_and_photo_date() {
    let photo = crate::rename::sample_photo();
    let now = chrono::NaiveDate::from_ymd_opt(2027, 12, 31).unwrap().and_hms_opt(23, 59, 59);
    let o = ExportOptions::from_json(&json!({"subfolder": "{date}_{hour}/{date:%Y%m%d}"}));
    assert_eq!(o.subfolder_for(&photo, 1, None, now), "20271231_2359/20260114");
    let broken = ExportOptions::from_json(&json!({"subfolder": "{date:%Y/{title}"}));
    assert_eq!(broken.subfolder_for(&photo, 1, None, now), "{date_%Y/Harbour");
}

#[test]
fn export_subfolder_expansion_shares_one_byte_budget_across_levels() {
    let mut photo = crate::rename::sample_photo();
    let budget = craft_naming::MAX_EXPANDED_BYTES;
    photo.meta.title = "é".repeat(60);
    let level = photo.meta.title.repeat(2);
    let repeats = budget / (level.len() + 1) + 2;
    let options = ExportOptions::from_json(&json!({"subfolder": "start/".to_owned() + &"{title}{title}/".repeat(repeats) + "tail"}));
    let folder = options.subfolder_for(&photo, 1, None, None);
    assert!(folder.starts_with(&format!("start/{level}/")));
    assert!(folder.len() <= budget && folder.len() + 'é'.len_utf8() >= budget);
    assert!(folder.split('/').skip(1).all(|part| level.starts_with(part)));
    assert!(!folder.contains("tail"));
}

#[test]
fn export_subfolder_creator_token_uses_the_creator_override() {
    let mut photo = crate::rename::sample_photo();
    photo.meta.creator = "Catalog Ann".into();
    let plain = ExportOptions::from_json(&json!({"subfolder": "{creator}/{date:%Y}"}));
    assert_eq!(plain.subfolder_for(&photo, 1, None, None), "Catalog Ann/2026");
    let over = ExportOptions { rights: Some(Box::new(RightsOverride { creator: Some("Studio|X".into()), ..Default::default() })), ..plain };
    assert_eq!(over.subfolder_for(&photo, 1, None, None), "Studio-X/2026");
}

/// Issue #1670: removing a redundant alpha channel preserves samples and metadata.
#[test]
fn opaque_eight_bit_exports_are_rgb() {
    let img = test_image();
    let metadata = Metadata { copyright: Some("Synthetic export test".into()), ..Default::default() };
    for format in [ExportFormat::Png, ExportFormat::Tiff, ExportFormat::Webp] {
        for compression in [TiffCompression::None, TiffCompression::Lzw, TiffCompression::Deflate, TiffCompression::PackBits] {
            let options = ExportOptions { format, tiff_compression: compression, ..Default::default() };
            let bytes = encode_with_metadata(&img, &options, Some(&metadata)).unwrap();
            let decoded = lightcraft_codecs::decode(&bytes, Default::default()).unwrap();
            assert!(!decoded.has_alpha, "{format:?}/{compression:?} must be RGB");
            assert_eq!((decoded.width, decoded.height, decoded.bit_depth), (96, 64, 8));
            assert_eq!(decoded.to_srgb8().data, img.data, "{format:?}/{compression:?} pixels");
            assert_eq!(decoded.icc.as_deref(), Some(icc::write_named(NamedSpace::Srgb).as_slice()));
            assert!(decoded.xmp.as_deref().unwrap_or_default().contains("Synthetic export test"));
            if format == ExportFormat::Png {
                assert_eq!(bytes[25], 2, "PNG IHDR declares RGB");
            }
            if format != ExportFormat::Tiff {
                break;
            }
        }
    }
}

/// A TIFF export of a Samsung photo comes back as an ordinary image at every compression (PackBits has the number of a
/// Samsung raw coding), with the caption and copyright its ASCII fields can't hold.
#[test]
fn a_tiff_export_of_a_samsung_photo_is_not_a_raw() {
    let img = test_image();
    let metadata =
        Metadata {
            make: Some("SAMSUNG".into()), caption: Some("é".into()), copyright: Some("© Test".into()), iso: Some(400), ..Default::default()
        };
    for compression in [TiffCompression::None, TiffCompression::Lzw, TiffCompression::Deflate, TiffCompression::PackBits] {
        let options = ExportOptions { format: ExportFormat::Tiff, tiff_compression: compression, ..Default::default() };
        let bytes = encode_with_metadata(&img, &options, Some(&metadata)).unwrap();
        let info = crate::files::probe_bytes("a.tif", &bytes).unwrap();
        assert_eq!((info.kind, info.width, info.height), (lightcraft_catalog::MediaKind::Image, 96, 64), "{compression:?}");
        assert_eq!(lightcraft_codecs::decode(&bytes, Default::default()).unwrap().to_srgb8().data, img.data, "{compression:?}");
        let back = lightcraft_meta::extract(&bytes);
        assert_eq!((&back.make, &back.caption, &back.copyright), (&metadata.make, &metadata.caption, &metadata.copyright), "{compression:?}");
    }
}

#[test]
fn eight_bit_exports_preserve_real_alpha() {
    let mut img = test_image();
    img.data[0][3] = 128;
    for format in [ExportFormat::Png, ExportFormat::Tiff, ExportFormat::Webp] {
        let bytes = encode_image(&img, &ExportOptions { format, ..Default::default() }).unwrap();
        let decoded = lightcraft_codecs::decode(&bytes, Default::default()).unwrap();
        assert!(decoded.has_alpha, "{format:?} must retain real alpha");
        assert_eq!(decoded.to_srgb8().data, img.data, "{format:?} samples");
    }
}

/// Issue #2976: on a transparent area of an export that keeps alpha, the watermark composites
/// over it and raises the alpha, so it shows; opaque pixels blend as before.
#[test]
fn watermark_shows_over_transparency() {
    let wm = Watermark { text: "LC".into(), size: 0.3, opacity: 1.0, shadow: false, color: [255, 255, 255], ..Default::default() };
    let mut clear = Rgba8::from_fn(200, 100, |_, _| [0, 0, 0, 0]);
    draw_watermark(&mut clear, &wm);
    let marked: Vec<&[u8; 4]> = clear.data.iter().filter(|p| p[3] > 0).collect();
    assert!(!marked.is_empty(), "the mark raises the alpha");
    assert!(marked.iter().all(|p| p[0] == 255 && p[1] == 255 && p[2] == 255), "in its own colour, not faded towards black");
    assert!(marked.iter().any(|p| p[3] == 255));
    let mut opaque = Rgba8::from_fn(200, 100, |_, _| [0, 0, 0, 255]);
    draw_watermark(&mut opaque, &wm);
    assert!(opaque.data.iter().all(|p| p[3] == 255));
    let lit = |i: &Rgba8| i.data.iter().filter(|p| p[0] > 128).count();
    assert!(lit(&opaque) > 0);
    // straight-alpha deep images: the plane is raised the same way
    let mut deep = DeepImage { width: 200, height: 100, space: OutputSpace::Srgb, samples: DeepSamples::U16(vec![0; 200 * 100 * 3]) };
    let mut alpha = Plane::new(200, 100);
    draw_watermark_deep_over(&mut deep, Some(&mut alpha), &wm);
    assert!(alpha.data.iter().any(|&a| a > 0.99) && alpha.data.contains(&0.0));
}

#[test]
fn formats_have_magic() {
    let img = test_image();
    for (f, magic) in
        [(ExportFormat::Jpeg, &b"\xFF\xD8"[..]), (ExportFormat::Png, b"\x89PNG"), (ExportFormat::Tiff, b"II"), (ExportFormat::Webp, b"RIFF")]
    {
        let b = encode_image(&img, &ExportOptions { format: f, ..Default::default() }).unwrap();
        assert!(b.starts_with(magic), "{f:?}");
    }
}

#[test]
fn size_limit_respected() {
    let img = test_image();
    let full = encode_image(&img, &ExportOptions { quality: 100, ..Default::default() }).unwrap();
    let kb = (full.len() / 1024 / 2).max(2) as u32;
    let b = encode_image(&img, &ExportOptions { quality: 100, limit_kb: Some(kb), ..Default::default() }).unwrap();
    assert!(b.len() <= kb as usize * 1024);
}

/// The quantisation tables of a JPEG: what its quality sets, whatever the pixels.
fn quant_tables(jpeg: &[u8]) -> Vec<u8> {
    let (mut i, mut tables) = (2, Vec::new());
    while jpeg[i] == 0xFF && jpeg[i + 1] != 0xDA {
        let len = usize::from(u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]));
        if jpeg[i + 1] == 0xDB {
            tables.extend_from_slice(&jpeg[i + 4..i + 2 + len]);
        }
        i += 2 + len;
    }
    assert!(!tables.is_empty(), "no quantisation tables");
    tables
}

// Issue #3033: a size limit can cut the quality far below the requested one, so each file says
// what it settled on; without a limit the file is written at the requested quality and says nothing
#[test]
fn a_size_limit_reports_the_quality_it_settled_on() {
    let mut s = crate::Session::with_demo();
    let ids: Vec<_> = s.visible().iter().copied().take(1).collect();
    let limited = ExportOptions::from_json(&json!({"format": "jpeg", "quality": 90, "limitKb": 8, "width": 512}));
    let (files, written, _) = lanes_batch(&mut s, &ids, &limited, 1, true, usize::MAX);
    let files = files.unwrap();
    let q = files[0]["quality"].as_u64().unwrap_or_else(|| panic!("no quality: {files:?}"));
    assert!((1..90).contains(&q), "{files:?}");
    assert!(files[0]["bytes"].as_u64().unwrap() <= 8 * 1024, "{files:?}");
    // the number is the file's: it has the tables that quality writes (not the same bytes: a GPU
    // render may differ from a CPU one by an LSB, see `shape`)
    let at_q = encode_image(&test_image(), &ExportOptions { quality: q as u8, ..Default::default() }).unwrap();
    assert_eq!(quant_tables(&written[0].1), quant_tables(&at_q), "reported quality {q}");
    let plain = ExportOptions::from_json(&json!({"format": "jpeg", "quality": 90, "width": 512}));
    let (files, _, _) = lanes_batch(&mut s, &ids, &plain, 1, true, usize::MAX);
    assert!(files.unwrap()[0].get("quality").is_none());
}

#[test]
fn a_size_limit_is_tight_below_half_a_bit_per_pixel() {
    assert!(size_limit_is_tight(1024, 5152 * 7728), "1 MB over 40 MP is about 0.2 bits per pixel");
    assert!(!size_limit_is_tight(1024, 1365 * 2048), "about 3 bits per pixel");
    assert!(!size_limit_is_tight(200, 1365 * 2048), "0.6 bits per pixel: a smooth demo scene fits at quality 87");
    assert!(!size_limit_is_tight(1024, 0));
}

#[test]
fn hdr_jpeg_size_limit_respected() {
    let img = Rgba8::from_fn(256, 192, |x, y| {
        let n = (x as u32).wrapping_mul(73856093) ^ (y as u32).wrapping_mul(19349663);
        [n as u8, (n >> 8) as u8, (n >> 16) as u8, 255]
    });
    let hdr = DeepImage {
        width: img.width,
        height: img.height,
        space: OutputSpace::Srgb,
        samples: DeepSamples::F32(img.data.iter().flat_map(|p| p[..3].iter().map(|v| lightcraft_color::transfer::decode_srgb8(*v) * 4.0)).collect()),
    };
    let opts = ExportOptions { hdr: true, quality: 100, limit_kb: Some(u32::MAX), ..Default::default() };
    let full = encode_gain_map_jpeg(&img, &hdr, &opts, None).unwrap();
    let kb = (full.len() / 2048) as u32;
    let (limited, q) = encoding::encode_gain_map_with_quality(&img, None, &hdr, &ExportOptions { limit_kb: Some(kb), ..opts.clone() }, None).unwrap();
    assert!(limited.len() <= kb as usize * 1024, "{} bytes exceeds {kb} KB", limited.len());
    assert!(q.is_some_and(|q| q < 100), "the limit lowered the quality: {q:?}");
    let decoded = lightcraft_codecs::gainmap::read_jpeg(&limited).unwrap();
    assert!(decoded.meta.alternate_headroom > 1.0, "the gain map must survive size limiting");
    let impossible = encode_gain_map_jpeg(&img, &hdr, &ExportOptions { limit_kb: Some(1), ..opts }, None);
    assert!(impossible.is_err_and(|e| e.contains("cannot fit within 1 KB")));
}

#[test]
fn clipboard_watermark_survives_removal_of_the_graphic_during_rendering() {
    let path = std::env::temp_dir().join(format!("lc-copy-mark-{}.png", std::process::id()));
    let bytes = lightcraft_codecs::encode_png(&EncodeImage::rgba8(&test_image()), &EncodeMeta::default()).unwrap();
    std::io::Write::write_all(&mut std::fs::File::create_new(&path).unwrap(), &bytes).unwrap();
    let wm = Watermark { image: path.to_string_lossy().into(), opacity: 1.0, rotation: 90, ..Default::default() };
    let logo = watermark_logo(&wm.image).unwrap();
    let photo = test_image();
    let mut expected = photo.clone();
    draw_watermark(&mut expected, &wm);
    std::fs::remove_file(path).unwrap();
    assert!(photo.data != expected.data);
    let options = ExportOptions { watermark: Some(wm), ..Default::default() };
    let mut copy = photo;
    encoding::finish_8bit_in_place(&mut copy, &options, Some(&logo));
    assert!(copy.data == expected.data, "the validated logo must still be on the clipboard image");
}

#[test]
fn graphic_watermark_honours_exif_orientation() {
    let dir = std::env::temp_dir().join(format!("lc-wm-orientation-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let logo = Rgba8::from_fn(40, 20, |x, _| if x < 20 { [255, 0, 0, 255] } else { [0, 0, 255, 255] });
    for orientation in [2, 6] {
        let meta = Metadata { orientation: Some(lightcraft_geom::Orientation::from_exif(orientation)), ..Default::default() };
        let exif = lightcraft_meta::write_exif(&meta);
        let bytes = lightcraft_codecs::encode_jpeg(
            &EncodeImage::rgba8(&logo),
            100,
            ChromaSubsampling::S444,
            &EncodeMeta { exif: Some(&exif), ..Default::default() },
        )
        .unwrap();
        let path = dir.join(format!("oriented-{orientation}.jpg"));
        std::fs::write(&path, bytes).unwrap();
        let wm = Watermark {
            image: path.to_string_lossy().into(),
            image_width: if orientation == 6 { 0.25 } else { 0.5 },
            opacity: 1.0,
            inset_x: 0.0,
            inset_y: 0.0,
            ..Default::default()
        };
        let mut img = Rgba8::from_fn(80, 80, |_, _| [0, 0, 0, 255]);
        draw_watermark(&mut img, &wm);
        if orientation == 6 {
            assert!(img.get(70, 45)[0] > 240 && img.get(70, 75)[2] > 240, "EXIF 6: red above blue");
        } else {
            assert!(img.get(45, 70)[2] > 240 && img.get(75, 70)[0] > 240, "EXIF 2: blue left of red");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn graphic_watermark_keeps_aspect_when_fitted_and_rotated() {
    let dir = std::env::temp_dir().join(format!("lc-wm-aspect-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tall.png");
    let logo = Rgba8::from_fn(40, 160, |_, _| [255, 0, 0, 255]);
    std::fs::write(&path, lightcraft_codecs::encode_png(&EncodeImage::rgba8(&logo), &EncodeMeta::default()).unwrap()).unwrap();
    for (rotation, expected) in [(0, (20, 80)), (90, (120, 30)), (180, (20, 80)), (270, (120, 30))] {
        let wm = Watermark {
            image: path.to_string_lossy().into(),
            image_width: 0.5,
            opacity: 1.0,
            inset_x: 0.0,
            inset_y: 0.0,
            rotation,
            ..Default::default()
        };
        let mut img = Rgba8::from_fn(120, 80, |_, _| [0, 0, 0, 255]);
        draw_watermark(&mut img, &wm);
        let lit: Vec<_> = img.data.iter().enumerate().filter(|(_, p)| p[0] > 200).map(|(i, _)| (i % 120, i / 120)).collect();
        let bounds = (
            lit.iter().map(|p| p.0).max().unwrap() - lit.iter().map(|p| p.0).min().unwrap() + 1,
            lit.iter().map(|p| p.1).max().unwrap() - lit.iter().map(|p| p.1).min().unwrap() + 1,
        );
        assert_eq!(bounds, expected, "{rotation} degrees: fitting must preserve the logo's aspect ratio");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn graphic_watermark_fit_preserves_anchor_insets() {
    let dir = std::env::temp_dir().join(format!("lc-wm-insets-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tall.png");
    let logo = Rgba8::from_fn(40, 160, |_, _| [255, 0, 0, 255]);
    std::fs::write(&path, lightcraft_codecs::encode_png(&EncodeImage::rgba8(&logo), &EncodeMeta::default()).unwrap()).unwrap();
    use Anchor::*;
    for (anchor, rotation, expected) in [
        (BottomRight, 90, (0, 44, 111, 71)),
        (TopLeft, 270, (8, 8, 119, 35)),
        (Right, 90, (0, 26, 111, 53)),
        (BottomRight, 0, (94, 0, 111, 71)),
        (TopLeft, 180, (8, 8, 25, 79)),
        (Bottom, 0, (51, 0, 68, 71)),
        // Centered axes ignore their inset rather than shrinking the image unnecessarily.
        (Center, 90, (0, 25, 119, 54)),
        (Top, 90, (0, 8, 119, 37)),
    ] {
        let wm = Watermark {
            image: path.to_string_lossy().into(),
            image_width: 0.5,
            opacity: 1.0,
            inset_x: 0.1,
            inset_y: 0.1,
            rotation,
            anchor,
            ..Default::default()
        };
        let mut img = Rgba8::from_fn(120, 80, |_, _| [0, 0, 0, 255]);
        draw_watermark(&mut img, &wm);
        let lit: Vec<_> = img.data.iter().enumerate().filter(|(_, p)| p[0] > 200).map(|(i, _)| (i % 120, i / 120)).collect();
        let bounds = (
            lit.iter().map(|p| p.0).min().unwrap(),
            lit.iter().map(|p| p.1).min().unwrap(),
            lit.iter().map(|p| p.0).max().unwrap(),
            lit.iter().map(|p| p.1).max().unwrap(),
        );
        assert_eq!(bounds, expected, "{anchor:?}, {rotation} degrees");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn sharpen_increases_edge_contrast() {
    let mut img = Rgba8::new(8, 8);
    for (i, p) in img.data.iter_mut().enumerate() {
        let v = if i % 8 < 4 { 80 } else { 170 };
        *p = [v, v, v, 255];
    }
    output_sharpen(&mut img, SharpenFor::Matte, SharpenAmount::High);
    assert!(img.data[3][0] < 80 && img.data[4][0] > 170);
}

/// Output sharpening's pixels for every target and amount, pinned (its separable passes run row-parallel, which must not
/// change a bit), on 8- and 16-bit images; with no target the image is left as it is.
#[test]
fn sharpened_pixels_are_pinned() {
    let fnv = |b: &[u8]| b.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &x| (h ^ u64::from(x)).wrapping_mul(0x100_0000_01b3));
    let mut got = Vec::new();
    for target in [SharpenFor::Screen, SharpenFor::Matte, SharpenFor::Glossy] {
        for amount in [SharpenAmount::Low, SharpenAmount::High] {
            let mut img = test_image();
            output_sharpen(&mut img, target, amount);
            got.push(fnv(img.data.as_flattened()));
        }
        let src = test_image();
        let samples = src.data.iter().flat_map(|p| [p[0], p[1], p[2]].map(|v| u16::from(v) * 257)).collect();
        let mut deep = DeepImage { width: src.width, height: src.height, samples: DeepSamples::U16(samples), space: OutputSpace::Srgb };
        output_sharpen_deep(&mut deep, target, SharpenAmount::Standard);
        let DeepSamples::U16(v) = &deep.samples else { panic!("expected U16 samples") };
        got.push(fnv(&v.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>()));
    }
    assert_eq!(got, SHARPENED, "{got:#x?}");
    let mut img = test_image();
    output_sharpen(&mut img, SharpenFor::None, SharpenAmount::High);
    assert_eq!(img, test_image());
}
const SHARPENED: [u64; 9] = [
    0x1a04_82d5_edaa_37c8,
    0xcb78_18b7_938e_beda,
    0x0490_bb9e_2b64_3d00,
    0x1662_0293_b8a2_2538,
    0xa3f7_7957_1af3_1b39,
    0x30b0_919c_7c6a_705b,
    0x27ef_4e5b_42e6_d1ed,
    0x1dc3_3b96_b2f9_c1b6,
    0xdab7_1280_a47a_ffeb,
];

/// Output sharpening (#2970): each step crisper than the one before, Screen / Standard roughly a
/// typical web export's, and no wide light or dark rim along a strong edge (overshoot stays
/// within a tenth of the edge's contrast). Colour is left alone: a grey edge stays grey.
#[test]
fn sharpen_steps_are_crisper_without_halos() {
    let edge = || {
        let mut img = Rgba8::new(32, 8);
        for (i, p) in img.data.iter_mut().enumerate() {
            let v = if i % 32 < 16 { 40 } else { 220 };
            *p = [v, v, v, 255];
        }
        img
    };
    let mut last = 0u8;
    for amount in [SharpenAmount::Low, SharpenAmount::Standard, SharpenAmount::High] {
        let mut img = edge();
        output_sharpen(&mut img, SharpenFor::Screen, amount);
        let (dark, light) = (img.data[15], img.data[16]);
        let spread = (40 - dark[0]).max(light[0] - 220);
        assert!(spread >= last && spread > 0, "{amount:?}: {dark:?} {light:?}");
        assert!(dark[0] >= 40 - 18 && light[0] <= 220 + 18, "{amount:?}: {dark:?} {light:?}");
        assert!(dark[0] == dark[1] && dark[1] == dark[2] && light[0] == light[2], "grey stays grey");
        assert_eq!(img.data[0][0], 40, "{amount:?}: flat areas untouched");
        last = spread;
    }
    let mut none = edge();
    output_sharpen(&mut none, SharpenFor::None, SharpenAmount::High);
    assert_eq!(none.data, edge().data);
}

/// Output sharpening of a float image with NaN and infinite samples does not panic (#2970 review):
/// they are sharpened as black and every result is finite.
#[test]
fn sharpen_deep_survives_non_finite_samples() {
    let (nan, inf) = (f32::NAN, f32::INFINITY);
    let mut samples = vec![0.5f32; 27];
    samples[..9].copy_from_slice(&[nan, nan, nan, inf, inf, inf, -inf, nan, inf]);
    samples[12] = nan;
    samples[20] = inf;
    for target in [SharpenFor::Screen, SharpenFor::Glossy, SharpenFor::Matte] {
        let mut img = DeepImage { width: 3, height: 3, space: OutputSpace::Srgb, samples: DeepSamples::F32(samples.clone()) };
        output_sharpen_deep(&mut img, target, SharpenAmount::High);
        let DeepSamples::F32(out) = &img.samples else { panic!("expected F32 samples") };
        assert!(out.iter().all(|v| v.is_finite() && *v >= 0.0), "{target:?}: {out:?}");
    }
    let mut all_nan = DeepImage { width: 3, height: 3, space: OutputSpace::Srgb, samples: DeepSamples::F32(vec![nan; 27]) };
    output_sharpen_deep(&mut all_nan, SharpenFor::Screen, SharpenAmount::Standard);
}

/// Output sharpening works in place, a band of rows at a time: every pixel is bit for bit what filtering whole planes
/// gives, for images that end around a band's edge or are smaller than a band or the filter, and for non-finite samples.
#[test]
fn banded_sharpening_matches_whole_image_sharpening() {
    let band = encoding::SHARPEN_BAND;
    for h in [3, 4, 7, band - 1, band, band + 1, band + 2, band + 3, band + 4, 2 * band + 1] {
        assert_sharpens_like_whole_image(3, h, SharpenFor::Matte, SharpenAmount::High);
    }
    for target in [SharpenFor::Screen, SharpenFor::Glossy, SharpenFor::Matte] {
        for amount in [SharpenAmount::Low, SharpenAmount::Standard, SharpenAmount::High] {
            assert_sharpens_like_whole_image(8, band + 3, target, amount);
        }
    }
}

/// Noise in each sample type (the float one with samples out of range and non-finite ones), sharpened both ways.
fn assert_sharpens_like_whole_image(w: usize, h: usize, target: SharpenFor, amount: SharpenAmount) {
    let mut seed = 1u32;
    let mut noise = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let whole = |src: Vec<[f32; 3]>| unsharp_whole(w, h, &src, target, amount).unwrap().into_flattened();
    let deep = |samples: DeepSamples| {
        let mut img = DeepImage { width: w, height: h, space: OutputSpace::Srgb, samples };
        output_sharpen_deep(&mut img, target, amount);
        img.samples
    };
    let case = format!("{w} x {h}, {target:?}, {amount:?}");

    let mut img = Rgba8 { width: w, height: h, data: (0..w * h).map(|_| noise().to_le_bytes()).collect() };
    let mut want = img.clone();
    let sharp = whole(img.data.iter().map(|p| [p[0] as f32, p[1] as f32, p[2] as f32]).collect());
    for (p, v) in want.data.iter_mut().zip(sharp.as_chunks::<3>().0) {
        for c in 0..3 {
            p[c] = v[c].round().clamp(0.0, 255.0) as u8;
        }
    }
    output_sharpen(&mut img, target, amount);
    assert!(img == want, "8-bit, {case}");

    let v: Vec<u16> = (0..w * h * 3).map(|_| noise() as u16).collect();
    let sharp = whole(v.as_chunks::<3>().0.iter().map(|p| p.map(|x| x as f32)).collect());
    let want: Vec<u16> = sharp.iter().map(|s| s.round().clamp(0.0, 65535.0) as u16).collect();
    let DeepSamples::U16(got) = deep(DeepSamples::U16(v)) else { panic!("expected U16 samples") };
    assert!(got == want, "16-bit, {case}");

    let v: Vec<f32> = (0..w * h * 3)
        .map(|_| match noise() % 64 {
            0 => f32::NAN,
            1 => f32::INFINITY,
            2 => f32::NEG_INFINITY,
            _ => noise() as f32 / u32::MAX as f32 * 3.0 - 1.0,
        })
        .collect();
    let sharp = whole(v.as_chunks::<3>().0.iter().map(|p| p.map(|x| if x.is_finite() { x } else { 0.0 })).collect());
    let want: Vec<u32> = sharp.iter().map(|s| s.max(0.0).to_bits()).collect();
    let DeepSamples::F32(got) = deep(DeepSamples::F32(v)) else { panic!("expected F32 samples") };
    assert!(got.iter().map(|s| s.to_bits()).eq(want), "float, {case}");
}

/// The sharpened values of `src` (`w × h`) from filters over whole planes: the reference for the banded [`output_sharpen`].
fn unsharp_whole(w: usize, h: usize, src: &[[f32; 3]], target: SharpenFor, amount: SharpenAmount) -> Option<Vec<[f32; 3]>> {
    let (sigma, base) = match target {
        SharpenFor::None => return None,
        SharpenFor::Screen => (0.7f32, 0.65f32),
        SharpenFor::Glossy => (0.8, 0.85),
        SharpenFor::Matte => (1.0, 1.05),
    };
    let k = base
        * match amount {
            SharpenAmount::Low => 0.5,
            SharpenAmount::Standard => 1.0,
            SharpenAmount::High => 1.6,
        };
    if w < 3 || h < 3 {
        return None;
    }
    let luma: Vec<f32> = src.iter().map(|p| 0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2]).collect();
    let r = (3.0 * sigma).ceil() as isize;
    let taps: Vec<f32> = (-r..=r).map(|d| (-((d * d) as f32) / (2.0 * sigma * sigma)).exp()).collect();
    let norm: f32 = taps.iter().sum();
    let taps: Vec<f32> = taps.iter().map(|t| t / norm).collect();
    let gauss = |acc: f32, d: isize, v: f32| acc + v * taps[(d + r) as usize];
    let blur = separable(&separable(&luma, w, h, r, true, 0.0, gauss), w, h, r, false, 0.0, gauss);
    let lo = |acc: f32, _: isize, v: f32| acc.min(v);
    let hi = |acc: f32, _: isize, v: f32| acc.max(v);
    let lo = separable(&separable(&luma, w, h, 1, true, f32::INFINITY, lo), w, h, 1, false, f32::INFINITY, lo);
    let hi = separable(&separable(&luma, w, h, 1, true, f32::NEG_INFINITY, hi), w, h, 1, false, f32::NEG_INFINITY, hi);
    Some(
        src.iter()
            .enumerate()
            .map(|(i, p)| {
                let (y, margin) = (luma[i], (hi[i] - lo[i]) * encoding::SHARPEN_OVERSHOOT);
                // max/min rather than clamp: never panics, even on bounds a non-finite input left inverted or NaN.
                let sharp = (y + (y - blur[i]) * k).max(lo[i] - margin).min(hi[i] + margin);
                p.map(|v| v + sharp - y)
            })
            .collect(),
    )
}

/// One pass of a separable filter over a `w × h` plane: each value folds (`f(acc, offset, value)`,
/// from `init`) its neighbours up to `reach` away along a row (`horizontal`) or a column, edges repeated.
fn separable(inp: &[f32], w: usize, h: usize, reach: isize, horizontal: bool, init: f32, f: impl Fn(f32, isize, f32) -> f32 + Sync) -> Vec<f32> {
    let mut out = vec![0.0; inp.len()];
    lightcraft_raster::par_rows(&mut out, w, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            *o = (-reach..=reach).fold(init, |acc, d| {
                let i = if horizontal {
                    y * w + (x as isize + d).clamp(0, w as isize - 1) as usize
                } else {
                    (y as isize + d).clamp(0, h as isize - 1) as usize * w + x
                };
                f(acc, d, inp[i])
            });
        }
    });
    out
}

/// Exported files carry keywords as Lightroom Classic writes them: names flat in `dc:subject`
/// (with the keywords containing them), full paths in `lr:hierarchicalSubject`, and nothing of
/// a keyword left out of export. They used to carry the `a|b` paths in `dc:subject`.
#[test]
fn exported_keywords_follow_their_options() {
    use lightcraft_catalog::{Catalog, Op, Photo, PhotoId, Source, keywords::KeywordInfo};
    let mut c = Catalog::new();
    c.apply(Op::SetKeyword { path: "Places".into(), info: Some(KeywordInfo { include_on_export: false, ..KeywordInfo::default() }) }).unwrap();
    c.apply(Op::SetKeyword { path: "draft".into(), info: Some(KeywordInfo { include_on_export: false, ..KeywordInfo::default() }) }).unwrap();
    let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "jpeg", 10, 10, "2026-09-30T00:00:00");
    p.meta.keywords = vec!["Places|Lisbon".into(), "travel|Italy".into(), "draft".into()];
    let m = export_metadata(&p, &c, &ExportOptions::default()).unwrap();
    assert_eq!(m.keywords, ["Lisbon", "Italy", "travel"]);
    assert_eq!(m.hierarchical_keywords, ["Places|Lisbon", "travel|Italy"]);
    let jpg = encode_with_metadata(&test_image(), &ExportOptions::default(), Some(&m)).unwrap();
    let back = lightcraft_meta::extract(&jpg);
    assert_eq!((back.keywords, back.hierarchical_keywords), (m.keywords.clone(), m.hierarchical_keywords.clone()));
}

#[test]
fn metadata_policies() {
    use lightcraft_catalog::{Catalog, Photo, PhotoId, Source};
    let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "jpeg", 10, 10, "2026-09-30T00:00:00");
    p.meta.camera = "Synthetic X2".into();
    p.meta.copyright = "(c) Me".into();
    p.meta.copyright_status = lightcraft_catalog::CopyrightStatus::Copyrighted;
    p.meta.usage_terms = "Editorial use only".into();
    p.meta.copyright_url = "https://example.com/rights".into();
    p.meta.shutter = "1/250".into();
    p.meta.exposure_bias = Some(-0.5);
    p.meta.gps = Some((43.0, -110.0));
    (p.rating, p.label) = (4, Some(lightcraft_catalog::ColorLabel::Red));
    let all = export_metadata(&p, &Catalog::new(), &ExportOptions::default()).unwrap();
    assert_eq!(all.model.as_deref(), Some("Synthetic X2"));
    assert!((all.exposure_time.unwrap() - 0.004).abs() < 1e-9);
    // exposure compensation is a capture setting: it goes where the shutter time goes
    assert_eq!(all.exposure_bias, p.meta.exposure_bias.map(f64::from));
    assert!(all.gps.is_some());
    let o = ExportOptions { metadata: MetadataPolicy::AllExceptCamera, remove_location: true, ..Default::default() };
    let m = export_metadata(&p, &Catalog::new(), &o).unwrap();
    assert!(m.model.is_none() && m.gps.is_none() && m.copyright.is_some());
    assert!(m.exposure_time.is_none() && m.exposure_bias.is_none());
    // the color label goes where the stars go (issue #7714)
    assert!(m.rating.is_some() && m.label.is_some());
    let c = export_metadata(&p, &Catalog::new(), &ExportOptions { metadata: MetadataPolicy::Copyright, ..Default::default() }).unwrap();
    assert!(c.model.is_none() && c.gps.is_none() && c.copyright.as_deref() == Some("(c) Me"));
    assert!(c.exposure_bias.is_none() && c.rating.is_none() && c.label.is_none());
    // "copyright only" keeps all the copyright info: status, usage terms, info URL
    assert_eq!(
        (c.copyright_marked, c.usage_terms.as_deref(), c.copyright_url.as_deref()),
        (Some(true), Some("Editorial use only"), Some("https://example.com/rights"))
    );
    assert!(export_metadata(&p, &Catalog::new(), &ExportOptions { metadata: MetadataPolicy::None, ..Default::default() }).is_none());
    // embedded and readable back from the JPEG
    let jpg = encode_with_metadata(&test_image(), &ExportOptions::default(), Some(&all)).unwrap();
    let back = lightcraft_meta::extract(&jpg);
    assert_eq!(back.model.as_deref(), Some("Synthetic X2"));
    assert_eq!(back.copyright.as_deref(), Some("(c) Me"));
    assert_eq!((back.copyright_marked, back.usage_terms.as_deref()), (Some(true), Some("Editorial use only")));
    assert_eq!(back.copyright_url.as_deref(), Some("https://example.com/rights"));
    assert!(back.gps.is_some());
    assert_eq!(back.exposure_bias, all.exposure_bias);
    assert_eq!((back.rating, back.label.as_deref()), (Some(4), Some("Red")));
}

#[test]
fn rights_override_replaces_rights_in_the_file_only() {
    use lightcraft_catalog::{Catalog, CopyrightStatus, Photo, PhotoId, Source};
    let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "jpeg", 10, 10, "2026-09-30T00:00:00");
    p.meta.creator = "Ann Lee".into();
    p.meta.copyright = "(c) Me".into();
    p.meta.copyright_status = CopyrightStatus::Copyrighted;
    p.meta.usage_terms = "Editorial use only".into();
    p.meta.copyright_url = "https://example.com/rights".into();
    let before = p.meta.clone();
    let rights = RightsOverride {
        creator: Some("Studio X".into()),
        copyright_url: Some(String::new()),
        copyright_status: Some(CopyrightStatus::PublicDomain),
        ..Default::default()
    };
    for policy in [MetadataPolicy::Copyright, MetadataPolicy::All] {
        let o = ExportOptions { metadata: policy, rights: Some(Box::new(rights.clone())), ..Default::default() };
        let m = export_metadata(&p, &Catalog::new(), &o).unwrap();
        let jpg = encode_with_metadata(&test_image(), &o, Some(&m)).unwrap();
        let back = lightcraft_meta::extract(&jpg);
        assert_eq!(back.artist.as_deref(), Some("Studio X"));
        assert_eq!(back.copyright_url, None);
        assert_eq!(back.copyright_marked, Some(false));
        // fields the override leaves out keep the catalogue's values
        assert_eq!((back.copyright.as_deref(), back.usage_terms.as_deref()), (Some("(c) Me"), Some("Editorial use only")));
    }
    assert_eq!(p.meta, before, "the catalogue record is not changed");
    // no `metadata` to embed: nothing to override
    let none = ExportOptions { metadata: MetadataPolicy::None, rights: Some(Box::new(rights)), ..Default::default() };
    assert!(export_metadata(&p, &Catalog::new(), &none).is_none());
}

#[test]
fn rights_params_are_checked_and_round_trip() {
    let err = |v: serde_json::Value| ExportOptions::from_params(&v).unwrap_err().to_string();
    assert!(err(json!({"rights": {"creater": "x"}})).contains("creater"));
    assert!(err(json!({"rights": {"copyrightStatus": "maybe"}})).contains("copyrightStatus"));
    assert!(err(json!({"metadata": "none", "rights": {"creator": "x"}})).contains("no effect"));
    let o = ExportOptions::from_params(&json!({"rights": {"creator": "x", "copyrightStatus": "publicDomain"}})).unwrap();
    assert_eq!(o.rights.as_ref().and_then(|r| r.creator.as_deref()), Some("x"));
    // saved presets go through `to_json` / `from_json`
    assert_eq!(ExportOptions::from_json(&o.to_json()).rights, o.rights);
    assert_eq!(ExportOptions::from_json(&ExportOptions::default().to_json()).rights, None);
}

#[test]
fn legacy_watermark_text_keeps_braces_literal_after_a_preset_round_trip() {
    let text = "Proof {caption} · {filename}";
    let mut p = crate::rename::sample_photo();
    p.meta.caption = "Unpublished".into();
    for input in [json!(text), json!({"text": text}), json!({"text":text,"photoTags":null})] {
        let opts = ExportOptions::from_params(&json!({"watermark":input})).unwrap();
        let mut wm = ExportOptions::from_params(&opts.to_json()).unwrap().watermark.unwrap();
        wm.expand_text(&p, None);
        assert_eq!(wm.text, text);
    }
}

#[test]
fn watermark_rights_can_replace_visible_text_without_embedding_metadata() {
    let mut params = json!({
        "format":"png", "metadata":"none", "rights":{"creator":"Studio", "copyright":"© Studio"},
        "watermark":{"text":"{Creator} · {copyright}", "photoTags":true}
    });
    let opts = ExportOptions::from_params(&params).unwrap();
    let p = crate::rename::sample_photo();
    assert!(export_metadata(&p, &lightcraft_catalog::Catalog::new(), &opts).is_none());
    let mut wm = ExportOptions::from_params(&opts.to_json()).unwrap().watermark.unwrap();
    wm.expand_text(&p, opts.rights.as_deref());
    assert_eq!(wm.text, "Studio · © Studio");

    params["watermark"]["text"] = json!("{copyright}");
    assert!(ExportOptions::from_params(&params).is_err(), "creator is unused");
    params["rights"] = json!({"copyright":"© Studio"});
    params["watermark"]["image"] = json!("logo.png");
    assert!(ExportOptions::from_params(&params).is_err(), "graphics hide the text");
}

#[test]
fn export_watermark_expands_photo_text_once_and_respects_rights() {
    let mut p = crate::rename::sample_photo();
    p.meta.caption = "Dawn / {title}\nPier".into();
    p.meta.copyright = "Old notice".into();
    let rights = RightsOverride { copyright: Some("New © / Notice".into()), creator: Some(String::new()), ..Default::default() };
    let mut wm = Watermark {
        text: "{caption} | {title} | {date} | {copyright} | {creator} | {filename} | {file} | {unknown}".into(),
        photo_tags: true,
        ..Default::default()
    };
    wm.expand_text(&p, Some(&rights));
    // Braces in the resulting caption must never be treated as a second template.
    wm.expand_text(&p, Some(&rights));
    assert_eq!(wm.text, "Dawn / {title}\nPier | Harbour | 2026-01-14 | New © / Notice |  | IMG_0042 | IMG_0042.CR3 | {unknown}");
    let mut graphic = Watermark { image: "logo.png".into(), text: "{caption}".into(), photo_tags: true, ..Default::default() };
    graphic.expand_text(&p, None);
    assert_eq!(graphic.text, "{caption}", "the hidden text of a graphic watermark is left alone");
}

#[test]
fn batch_watermarks_render_each_caption_even_when_file_metadata_is_omitted() {
    let mut s = crate::Session::with_demo();
    let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
    let captions = ["Sunrise", "Pier"];
    for (id, caption) in ids.iter().zip(captions) {
        s.execute("photo.setMeta", &json!({"ids":[id.0], "caption":caption})).unwrap();
    }
    let options = |text| {
        ExportOptions::from_json(&json!({
            "format":"png", "width":192, "metadata":"none", "watermark":{"text":text, "photoTags":true, "size":0.14, "opacity":1.0}
        }))
    };
    let template = options("{caption}");
    let jobs = prepare_batch(&mut s, &ids, &template).unwrap();
    let pixels = |photo: Exported| lightcraft_codecs::decode_thumbnail(&photo.bytes, 512).unwrap().image.data;
    for (i, job) in jobs.into_iter().enumerate() {
        let id = job.photo;
        let rendered = pixels(job.run().unwrap());
        // Compare with both captions on the same photo. GPU and CPU renders may differ by an LSB.
        let mut difference = |caption| {
            let reference = pixels(export_photo(&mut s, id, &options(caption), i + 1).unwrap());
            rendered.iter().flatten().zip(reference.iter().flatten()).map(|(a, b)| u64::from(a.abs_diff(*b))).sum::<u64>()
        };
        assert!(difference(captions[i]) < difference(captions[1 - i]));
    }
    assert_eq!(template.watermark.unwrap().text, "{caption}", "exporting must keep the preset reusable");
}

#[test]
fn watermark_draws_in_the_anchored_corner_only() {
    let mut img = Rgba8::new(400, 300);
    for p in img.data.iter_mut() {
        *p = [0, 0, 0, 255];
    }
    let o = ExportOptions::from_json(&serde_json::json!({"watermark": {"text": "LightCraft", "size": 0.08, "opacity": 1.0, "shadow": false}}));
    let wm = o.watermark.clone().unwrap();
    draw_watermark(&mut img, &wm);
    let lit = |x0: usize, x1: usize, y0: usize, y1: usize| {
        (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y))).filter(|&(x, y)| img.get(x, y)[0] > 128).count()
    };
    assert!(lit(200, 400, 225, 300) > 100, "bottom-right has text");
    assert!(lit(0, 200, 0, 150) == 0, "top-left untouched");
    // string shorthand
    assert_eq!(ExportOptions::from_json(&serde_json::json!({"watermark": "© Me"})).watermark.unwrap().text, "© Me");
    assert!(ExportOptions::from_json(&serde_json::json!({"watermark": ""})).watermark.is_none());
}

/// Horizontal and vertical margins move a text watermark separately; settings saved with one
/// `inset` (before the two margins) read as both, and either new key overrides it.
#[test]
fn watermark_insets_are_horizontal_and_vertical() {
    // gaps between the drawn text and the right and bottom edges of a 400 × 300 image
    let gaps = |wm: &Watermark| {
        let mut img = Rgba8::new(400, 300);
        draw_watermark(&mut img, wm);
        let lit: Vec<(usize, usize)> = (0..300).flat_map(|y| (0..400).map(move |x| (x, y))).filter(|&(x, y)| img.get(x, y)[0] > 128).collect();
        let right = lit.iter().map(|p| p.0).max().unwrap();
        let bottom = lit.iter().map(|p| p.1).max().unwrap();
        (399 - right as i64, 299 - bottom as i64)
    };
    let base = Watermark { text: "LC".into(), size: 0.1, opacity: 1.0, shadow: false, inset_x: 0.0, inset_y: 0.0, ..Default::default() };
    let (r0, b0) = gaps(&base);
    // 0.2 and 0.1 of the 300 px short edge
    let (r1, b1) = gaps(&Watermark { inset_x: 0.2, ..base.clone() });
    assert!((r1 - r0 - 60).abs() <= 1 && (b1 - b0).abs() <= 1, "horizontal: {r0},{b0} → {r1},{b1}");
    let (r2, b2) = gaps(&Watermark { inset_y: 0.1, ..base.clone() });
    assert!((r2 - r0).abs() <= 1 && (b2 - b0 - 30).abs() <= 1, "vertical: {r0},{b0} → {r2},{b2}");
    // the old single margin
    let wm = |w: serde_json::Value| ExportOptions::from_json(&json!({"watermark": w})).watermark.unwrap();
    let old = wm(json!({"text": "LC", "inset": 0.1}));
    assert_eq!((old.inset_x, old.inset_y), (0.1, 0.1));
    let mixed = wm(json!({"text": "LC", "inset": 0.1, "insetY": 0.3}));
    assert_eq!((mixed.inset_x, mixed.inset_y), (0.1, 0.3));
    assert!(ExportOptions::from_params(&json!({"watermark": {"text": "LC", "inset": 0.1}})).is_ok());
    // saved and read back as the two margins
    let o = ExportOptions { watermark: Some(Watermark { inset_x: 0.05, inset_y: 0.15, ..base }), ..Default::default() };
    let saved = o.to_json();
    assert!(saved["watermark"].get("inset").is_none(), "{saved}");
    assert_eq!(ExportOptions::from_json(&saved).watermark.map(|w| (w.inset_x, w.inset_y)), Some((0.05, 0.15)));
}

/// A turned text watermark is placed by its turned box: taller than wide at 90° and 270°, the
/// same corner and insets, and an unknown angle draws it unturned.
#[test]
fn watermark_rotation_turns_the_text_in_its_corner() {
    let lit = |wm: &Watermark| {
        let mut img = Rgba8::new(400, 300);
        draw_watermark(&mut img, wm);
        let on: Vec<(usize, usize)> = (0..300).flat_map(|y| (0..400).map(move |x| (x, y))).filter(|&(x, y)| img.get(x, y)[0] > 128).collect();
        let (x0, x1) = (on.iter().map(|p| p.0).min().unwrap(), on.iter().map(|p| p.0).max().unwrap());
        let (y0, y1) = (on.iter().map(|p| p.1).min().unwrap(), on.iter().map(|p| p.1).max().unwrap());
        (x0, x1, y0, y1, img)
    };
    let base = Watermark { text: "LightCraft".into(), size: 0.08, opacity: 1.0, shadow: false, inset_x: 0.0, inset_y: 0.0, ..Default::default() };
    let (a0, a1, b0, b1, flat) = lit(&base);
    assert!(a1 - a0 > 2 * (b1 - b0), "unturned text is wide");
    for rotation in [90, 270] {
        let (x0, x1, y0, y1, _) = lit(&Watermark { rotation, ..base.clone() });
        assert!(y1 - y0 > 2 * (x1 - x0), "{rotation}°: tall");
        assert!(x1 >= 390 && y1 >= 290, "{rotation}°: still in the bottom-right corner ({x1}, {y1})");
        // 0.1 × 300 px further from the right edge
        let (_, moved, ..) = lit(&Watermark { rotation, inset_x: 0.1, ..base.clone() });
        assert!((x1 as i64 - moved as i64 - 30).abs() <= 1, "{rotation}°: {x1} → {moved}");
    }
    let (x0, x1, y0, y1, _) = lit(&Watermark { rotation: 180, ..base.clone() });
    assert!(((x1 - x0) as i64 - (a1 - a0) as i64).abs() <= 2 && ((y1 - y0) as i64 - (b1 - b0) as i64).abs() <= 2, "180°: same size");
    assert!(x1 >= 390 && y1 >= 290, "180°: same corner");
    let (.., odd) = lit(&Watermark { rotation: 45, ..base.clone() });
    assert_eq!(odd.data, flat.data, "an angle that isn't a quarter turn draws unturned");
    // saved and read back; older settings have none
    let o = ExportOptions { watermark: Some(Watermark { rotation: 270, ..base }), ..Default::default() };
    assert_eq!(ExportOptions::from_json(&o.to_json()).watermark.map(|w| w.rotation), Some(270));
    assert_eq!(ExportOptions::from_json(&json!({"watermark": {"text": "x"}})).watermark.map(|w| w.rotation), Some(0));
}

/// A preview keeps the export's 6 px minimum text size as a share of the photo: a watermark
/// clamped to 6 px in a 150 px export covers the same share of a 600 px preview.
#[test]
fn watermark_preview_scales_the_minimum_text_size() {
    let wm = Watermark { text: "LightCraft".into(), size: 0.01, opacity: 1.0, shadow: false, ..Default::default() };
    let rows = |img: &Rgba8| (0..img.height).filter(|&y| (0..img.width).any(|x| img.get(x, y)[0] > 64)).count() as f32;
    let mut export = Rgba8::new(200, 150);
    draw_watermark(&mut export, &wm);
    let mut preview = Rgba8::new(800, 600);
    draw_watermark_preview(&mut preview, &wm, 150);
    let mut unscaled = Rgba8::new(800, 600);
    draw_watermark(&mut unscaled, &wm);
    let (export_share, preview_share) = (rows(&export) / 150.0, rows(&preview) / 600.0);
    assert!((preview_share - export_share).abs() < 0.02, "export {export_share}, preview {preview_share}");
    assert!(rows(&unscaled) < rows(&preview) / 2.0, "the unscaled 6 px floor would draw it too small");
    // drawn at the export's own size, the preview is the export
    let mut same = Rgba8::new(200, 150);
    draw_watermark_preview(&mut same, &wm, 150);
    assert_eq!(same.data, export.data);
}

fn vertical_japanese() -> Watermark {
    let options = ExportOptions::from_json(&json!({"watermark": {"text": "日本語", "vertical": true, "size": 0.1, "shadow": false, "opacity": 1.0}}));
    options.watermark.unwrap()
}

#[test]
fn japanese_watermark_options_and_legacy_defaults() {
    let old = ExportOptions::from_json(&json!({"watermark": {"text": "日本語"}}));
    assert!(!old.watermark.unwrap().vertical);
    let wm = vertical_japanese();
    assert!(wm.vertical);
    let round: Watermark = serde_json::from_value(serde_json::to_value(&wm).unwrap()).unwrap();
    assert!(round.vertical);
}

/// Built without craft-fonts, a Japanese watermark still lays out and draws (Inter's
/// missing-glyph boxes), and Latin text is unaffected.
#[test]
fn watermarks_work_without_craft_fonts() {
    assert_eq!(watermark_fonts(&[]).len(), 1, "Inter only");
    for wm in [vertical_japanese(), Watermark { text: "LightCraft 日本語".into(), ..Watermark::default() }] {
        let mut covered = 0usize;
        watermark_coverage(400, 300, &wm, &[], 1.0, |_, _, k, _| covered += usize::from(k > 0.0));
        assert!(covered > 0, "{:?} draws something", wm.text);
    }
}

#[test]
fn biz_ud_vertical_watermarks_place_punctuation_at_the_top_right() {
    use ab_glyph::Font;
    let Some(entry) = crate::fonts::CRAFT_FONTS.iter().find(|f| f.family == "BIZ UDMincho") else {
        lightcraft_testkit::skip!(Fonts, "built without BIZ UDMincho from craft-fonts");
        return;
    };
    let font = ab_glyph::FontRef::try_from_slice(entry.bytes).unwrap();
    // BIZ UDMincho has no Unicode presentation-form characters: the old fallback drew 、。.
    assert_eq!(font.glyph_id('︑').0, 0);
    assert_eq!(font.glyph_id('︒').0, 0);
    let data = harfrust::Font::new(entry.bytes, 0).unwrap();
    for ch in ['、', '。'] {
        let glyph = watermark_cell_glyphs(&font, &data, &ch.to_string(), true, 100.0, 0.0, 0.0).unwrap().remove(0);
        assert_ne!(glyph.id, font.glyph_id(ch), "the font's vertical alternate for {ch}");
        let rect = font.outline_glyph(glyph).unwrap().px_bounds();
        assert!(rect.min.x > 50.0 && rect.max.y < 50.0, "{ch} in the upper right: {rect:?}");
    }
    let craft = Box::leak(
        vec![crate::fonts::CraftFont { family: entry.family, style: entry.style, scripts: entry.scripts, bytes: entry.bytes }].into_boxed_slice(),
    );
    let wm = Watermark {
        text: "、。".into(),
        vertical: true,
        size: 0.1,
        anchor: Anchor::TopLeft,
        inset_x: 0.0,
        inset_y: 0.0,
        shadow: false,
        opacity: 1.0,
        ..Default::default()
    };
    let mut pixels = Vec::new();
    watermark_coverage(400, 300, &wm, craft, 1.0, |x, y, k, _| {
        if k > 0.5 {
            pixels.push((x, y));
        }
    });
    assert!(!pixels.is_empty());
    for (x, y) in pixels {
        assert!(x > 15 && y % 30 < 15, "actual export coverage at the upper right of the 30 px cell: {x}, {y}");
    }
}

#[test]
fn vertical_watermarks_keep_combining_marks_in_one_cell() {
    let coverage = |text: &str, craft| {
        let wm = Watermark {
            text: text.into(),
            vertical: true,
            size: 0.1,
            anchor: Anchor::Center,
            inset_x: 0.0,
            inset_y: 0.0,
            shadow: false,
            opacity: 1.0,
            ..Default::default()
        };
        let mut pixels = vec![0.0f32; 400 * 300];
        watermark_coverage(400, 300, &wm, craft, 1.0, |x, y, k, _| pixels[y * 400 + x] = k);
        assert!(pixels.iter().any(|&k| k > 0.0));
        pixels
    };
    let compare = |a: &str, b: &str, craft| {
        let (a_pixels, b_pixels) = (coverage(a, craft), coverage(b, craft));
        let difference = a_pixels.iter().zip(&b_pixels).position(|(a, b)| a != b);
        assert!(difference.is_none(), "{a:?} vs {b:?}: first differing pixel {difference:?}");
    };
    for (composed, decomposed) in [("éA", "e\u{301}A"), ("Å\nA", "A\u{30a}\nA"), ("A\nB", "A\r\nB"), ("日A", "日\u{e0100}A")] {
        compare(composed, decomposed, &[]);
    }
    if crate::fonts::CRAFT_FONTS.iter().any(|f| f.family == "BIZ UDMincho") {
        for (composed, decomposed) in [("が日", "か\u{3099}日"), ("ぱ\n日", "は\u{309a}\n日")] {
            compare(composed, decomposed, crate::fonts::CRAFT_FONTS);
        }
    } else {
        lightcraft_testkit::skip!(Fonts, "Japanese comparisons: built without BIZ UDMincho from craft-fonts");
    }
}

#[test]
fn upright_watermark_cell_retains_multiple_glyphs() {
    use ab_glyph::{Font, ScaleFont};
    let font = ab_glyph::FontRef::try_from_slice(WATERMARK_FONT).unwrap();
    let data = harfrust::Font::new(WATERMARK_FONT, 0).unwrap();
    // There is no precomposed A with a combining long solidus overlay.
    let glyphs = watermark_cell_glyphs(&font, &data, "A\u{338}", false, 30.0, 0.0, 0.0).unwrap();
    assert_eq!(glyphs.len(), 2, "retain the base and the separately positioned combining glyph");
    let baseline = font.as_scaled(30.0).ascent();
    for glyph in glyphs {
        assert!((glyph.position.y - baseline).abs() < 1.0, "no extra vertical cell for the mark");
        assert!(font.outline_glyph(glyph).is_some(), "both glyphs have ink");
    }
}

#[test]
fn japanese_watermarks_support_vertical_columns() {
    use ab_glyph::Font;
    let fonts = watermark_fonts(crate::fonts::CRAFT_FONTS);
    if fonts.len() < 2 {
        lightcraft_testkit::skip!(Fonts, "built without CRAFT_FONTS_DIR, so there is no Japanese watermark face");
        return;
    }
    for c in "日本語の文字".chars() {
        assert!(fonts[1..].iter().any(|f| f.glyph_id(c).0 != 0), "a craft-fonts face has {c}");
    }
    let wm = vertical_japanese();
    let mut img = Rgba8::new(400, 300);
    img.data.fill([0, 0, 0, 255]);
    draw_watermark(&mut img, &wm);
    let lit: Vec<_> = (0..300).flat_map(|y| (0..400).map(move |x| (x, y))).filter(|&(x, y)| img.get(x, y)[0] > 64).collect();
    assert!(lit.len() > 100);
    let w = lit.iter().map(|p| p.0).max().unwrap() - lit.iter().map(|p| p.0).min().unwrap();
    let h = lit.iter().map(|p| p.1).max().unwrap() - lit.iter().map(|p| p.1).min().unwrap();
    assert!(h > w * 2, "vertical Japanese must extend down the column");
    let two = Watermark { text: "日\n本".into(), anchor: Anchor::TopLeft, inset_x: 0.0, inset_y: 0.0, ..wm };
    img.data.fill([0, 0, 0, 255]);
    draw_watermark(&mut img, &two);
    for (text, dx) in [("本", 0), ("日", 30)] {
        let mut single = Rgba8::new(400, 300);
        single.data.fill([0, 0, 0, 255]);
        draw_watermark(&mut single, &Watermark { text: text.into(), ..two.clone() });
        for y in 0..30 {
            for x in 0..30 {
                assert_eq!(img.get(x + dx, y), single.get(x, y), "newlines move columns left");
            }
        }
    }
}

#[test]
fn graphic_watermark_is_placed_scaled_and_blended() {
    let dir = std::env::temp_dir().join(format!("lc-wm-logo-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let logo_path = dir.join("logo.png");
    // 40×20: left half opaque red, right half fully transparent
    let logo = Rgba8::from_fn(40, 20, |x, _| if x < 20 { [255, 0, 0, 255] } else { [0, 255, 0, 0] });
    let png = lightcraft_codecs::encode_png(&EncodeImage::rgba8(&logo), &EncodeMeta::default()).unwrap();
    std::fs::write(&logo_path, png).unwrap();
    let mut img = Rgba8::new(400, 300);
    img.data.iter_mut().for_each(|p| *p = [0, 0, 0, 255]);
    let wm =
        Watermark { image: logo_path.to_string_lossy().into(), image_width: 0.25, opacity: 1.0, inset_x: 0.0, inset_y: 0.0, ..Default::default() };
    draw_watermark(&mut img, &wm);
    // 100 px wide × 50 px high in the bottom-right corner
    assert!(img.get(310, 280)[0] > 200, "opaque half: {:?}", img.get(310, 280));
    assert_eq!(img.get(390, 280), [0, 0, 0, 255], "transparent half leaves the photo");
    assert_eq!(img.get(310, 240), [0, 0, 0, 255], "above the logo");
    assert_eq!(img.get(10, 10), [0, 0, 0, 255]);
    // 30 px from the right edge and 15 px from the bottom: x 270..370, y 235..285
    let mut img = Rgba8::new(400, 300);
    img.data.iter_mut().for_each(|p| *p = [0, 0, 0, 255]);
    draw_watermark(&mut img, &Watermark { inset_x: 0.1, inset_y: 0.05, ..wm.clone() });
    assert!(img.get(272, 283)[0] > 200, "inside the moved logo: {:?}", img.get(272, 283));
    assert_eq!(img.get(267, 283), [0, 0, 0, 255], "left of the logo");
    assert_eq!(img.get(272, 288), [0, 0, 0, 255], "below the logo");
    // turned: 180° puts the opaque half on the right; 90° clockwise puts it on top of a 50 × 100 box
    let turned = |rotation: u16| {
        let mut img = Rgba8::new(400, 300);
        img.data.iter_mut().for_each(|p| *p = [0, 0, 0, 255]);
        draw_watermark(&mut img, &Watermark { rotation, ..wm.clone() });
        img
    };
    let half = turned(180);
    assert!(half.get(390, 280)[0] > 200 && half.get(310, 280) == [0, 0, 0, 255]);
    let quarter = turned(90);
    assert!(quarter.get(375, 220)[0] > 200, "top half of the turned logo: {:?}", quarter.get(375, 220));
    assert_eq!(quarter.get(375, 280), [0, 0, 0, 255], "its transparent half below");
    assert_eq!(quarter.get(340, 220), [0, 0, 0, 255], "left of the 50 px wide box");
    assert!(quarter.get(352, 202)[0] > 200 && quarter.get(398, 248)[0] > 200, "the whole box is covered");
    // three quarter turns: the opaque half at the bottom
    let three = turned(270);
    assert!(three.get(375, 280)[0] > 200 && three.get(375, 220) == [0, 0, 0, 255]);
    // an image-only watermark survives the params (no text needed)
    let o = ExportOptions::from_json(&json!({"watermark": {"image": logo_path.to_string_lossy(), "imageWidth": 0.1}}));
    assert_eq!(o.watermark.as_ref().map(|w| w.image_width), Some(0.1));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn naming_and_params() {
    let o = ExportOptions::from_json(&serde_json::json!({"format": "jpg", "quality": 150, "longEdge": 2048, "naming": "{name}-{seq}"}));
    assert_eq!(o.format, ExportFormat::Jpeg);
    assert_eq!(o.quality, 100);
    assert_eq!(o.resize, Some(Resize { dont_enlarge: true, height: 0, ..Resize::long_edge(2048) }));
    assert_eq!(o.file_name_for(&named("IMG/1.png"), 7), "IMG_1-007.jpg");
    assert_eq!(o.ppi, 240);
    let orig = ExportOptions { format: ExportFormat::Original, naming: "{name}-{seq}".into(), ..Default::default() };
    assert_eq!(orig.file_name_for(&named("DSC_1.NEF"), 2), "DSC_1-002.NEF");
    assert_eq!(orig.file_name_for(&named("noext"), 1), "noext-001");
    assert_eq!(ExportOptions { format: ExportFormat::Dng, ..Default::default() }.file_name_for(&named("a.cr2"), 1), "a.dng");
}

fn named(file_name: &str) -> lightcraft_catalog::Photo {
    use lightcraft_catalog::{Photo, PhotoId, Source};
    Photo::new(PhotoId(1), Source::Demo { scene: 0 }, file_name, "", 1, 1, "2026-01-01T00:00:00")
}

/// Export naming takes the same tokens as Rename Photos and import renaming.
#[test]
fn naming_uses_the_rename_tokens() {
    let mut p = named("DSC_0815.NEF");
    p.captured = Some("2026-09-30T14:05:09".into());
    p.meta.camera = "Model X/2".into();
    p.meta.title = "Harbour".into();
    p.rating = 5;
    let o = |naming: &str| ExportOptions { naming: naming.into(), start_number: 9, ..Default::default() };
    assert_eq!(o("{date:%Y-%m-%d}_{title}_{seq:2}").file_name_for(&p, 1), "2026-09-30_Harbour_09.jpg");
    assert_eq!(o("{camera}-{num}-{rating}").file_name_for(&p, 1), "Model X_2-0815-5.jpg", "path separators become _");
    assert_eq!(o("{name}-{seq}").file_name_for(&p, 3), "DSC_0815-011.jpg", "a bare {{seq}} keeps its 3 digits");
    assert_eq!(o("{ext}_{name}").file_name_for(&p, 1), "NEF_DSC_0815.jpg");
    // nothing left after expanding: the original name
    p.meta.title.clear();
    assert_eq!(o("{title}").file_name_for(&p, 1), "DSC_0815.jpg");
}

#[test]
fn params_round_trip() {
    let o = ExportOptions {
        format: ExportFormat::Tiff,
        quality: 70,
        resize: Some(Resize { mode: ResizeMode::Megapixels, value: 12.5, height: 0, dont_enlarge: false }),
        ppi: 300,
        limit_kb: Some(500),
        sharpen: SharpenFor::Glossy,
        naming: "{date}-{name}-{seq}".into(),
        start_number: 42,
        subfolder: "Client".into(),
        conflict: Conflict::Skip,
        tiff_compression: TiffCompression::Lzw,
        metadata: MetadataPolicy::Copyright,
        remove_location: true,
        watermark: Some(Watermark { text: "© LC".into(), ..Default::default() }),
        color_space: OutputSpace::ProPhoto,
        bit_depth: Some(16),
        ..Default::default()
    };
    assert_eq!(ExportOptions::from_json(&o.to_json()), o);
    let full = ExportOptions::default();
    assert_eq!(ExportOptions::from_json(&full.to_json()), full);
    assert!(ExportOptions::has_size_param(&full.to_json()), "full size is explicit");
    let mut p = named("IMG.png");
    p.captured = Some("2026-09-30T10:00:00".into());
    assert_eq!(o.file_name_for(&p, 2), "20260930-IMG-043.tif");
}

#[test]
fn resize_modes() {
    let size = |p: serde_json::Value, w: f64, h: f64| ExportOptions::from_json(&p).resize.map(|r| r.apply(w, h));
    // a 6000 × 4000 landscape and a 4000 × 6000 portrait
    assert_eq!(size(json!({"longEdge": 1500}), 6000.0, 4000.0), Some((1500, 1000)));
    assert_eq!(size(json!({"longEdge": 1500}), 4000.0, 6000.0), Some((1000, 1500)));
    assert_eq!(size(json!({"shortEdge": 1080}), 6000.0, 4000.0), Some((1620, 1080)));
    assert_eq!(size(json!({"width": 3000}), 4000.0, 6000.0), Some((3000, 4500)));
    assert_eq!(size(json!({"height": 1000}), 6000.0, 4000.0), Some((1500, 1000)));
    // W × H fits either orientation: the long edge gets the larger number
    assert_eq!(size(json!({"width": 1000, "height": 800}), 6000.0, 4000.0), Some((1000, 667)));
    assert_eq!(size(json!({"width": 1000, "height": 800}), 4000.0, 6000.0), Some((667, 1000)));
    assert_eq!(size(json!({"width": 1000, "height": 500}), 6000.0, 4000.0), Some((750, 500)));
    assert_eq!(size(json!({"width": 270, "height": 337, "fit": "dimensions"}), 480.0, 320.0), Some((337, 225)));
    // Width & Height (`fit: widthHeight`) binds each edge to its own number: W limits the width, H the height (#1620)
    assert_eq!(size(json!({"width": 270, "height": 337, "fit": "widthHeight"}), 480.0, 320.0), Some((270, 180)));
    assert_eq!(size(json!({"width": 270, "height": 337, "fit": "widthHeight"}), 320.0, 480.0), Some((225, 337)));
    assert_eq!(size(json!({"width": 240, "height": 300, "fit": "widthHeight"}), 480.0, 320.0), Some((240, 160)));
    // `fit` only matters with both numbers
    assert_eq!(size(json!({"width": 1000, "fit": "widthHeight"}), 6000.0, 4000.0), Some((1000, 667)));
    let (w, h) = size(json!({"megapixels": 6}), 6000.0, 4000.0).unwrap();
    assert!(((w * h) as f64 - 6e6).abs() < 6e6 * 0.002, "{w}×{h}");
    assert_eq!(size(json!({"percent": 25}), 6000.0, 4000.0), Some((1500, 1000)));
    // don't enlarge (default) vs enlarge
    assert_eq!(size(json!({"longEdge": 8000}), 6000.0, 4000.0), Some((6000, 4000)));
    assert_eq!(size(json!({"longEdge": 9000, "dontEnlarge": false}), 6000.0, 4000.0), Some((9000, 6000)));
    // full size / absent
    assert_eq!(size(json!({"longEdge": 0}), 6000.0, 4000.0), None);
    assert_eq!(size(json!({}), 6000.0, 4000.0), None);
    assert!(ExportOptions::has_size_param(&json!({"longEdge": 0})) && !ExportOptions::has_size_param(&json!({"quality": 3})));
    // the `resize` object form round-trips (what the dialog and prefs store)
    let r = Resize { mode: ResizeMode::ShortEdge, value: 720.0, height: 0, dont_enlarge: false };
    let back = ExportOptions::from_json(&ExportOptions::resize_json(Some(&r))).resize;
    assert_eq!(back, Some(r));
    let r = Resize { mode: ResizeMode::WidthHeight, value: 270.0, height: 337, dont_enlarge: true };
    assert_eq!(ExportOptions::from_json(&ExportOptions::resize_json(Some(&r))).resize, Some(r));
    assert_eq!(ExportOptions::from_json(&ExportOptions::resize_json(None)).resize, None);
    assert_eq!(ExportOptions::from_json(&json!({"ppi": 300})).ppi, 300);
    // never larger than the encoders' limit, never empty
    assert_eq!(size(json!({"percent": 10000, "dontEnlarge": false}), 6000.0, 4000.0), Some((27713, 18475)), "512 MP at most");
    assert_eq!(size(json!({"width": 70000, "dontEnlarge": false}), 60000.0, 100.0), Some((65535, 109)), "65535 px an edge");
    assert_eq!(size(json!({"width": 1}), 6000.0, 40.0).map(|s| s.1), Some(1));
}

/// Typing 20000 for 2000 (or percent 10000) with Don't Enlarge off asked for gigapixels: the
/// render's first plane alone (34 GB at 65535 × 43690) failed to allocate, which aborts the
/// process. An enlargement stops at 512 megapixels; full-size and smaller exports of photos
/// larger than that are untouched.
#[test]
fn enlargements_stop_at_512_megapixels() {
    let size = |p: serde_json::Value, w: f64, h: f64| ExportOptions::from_json(&p).resize.map(|r| r.apply(w, h)).unwrap();
    for p in [json!({"longEdge": 60000, "dontEnlarge": false}), json!({"megapixels": 5000}), json!({"percent": 10000, "dontEnlarge": false})] {
        let (w, h) = size(p.clone(), 6000.0, 4000.0);
        assert!((w * h) as f64 <= MAX_ENLARGED_PIXELS * 1.001, "{p}: {w}×{h}");
        assert!((w as f64 / h as f64 - 1.5).abs() < 0.001, "{p}: keeps the shape");
    }
    // below the ceiling an enlargement is as asked
    assert_eq!(size(json!({"longEdge": 12000, "dontEnlarge": false}), 6000.0, 4000.0), (12000, 8000));
    // a 600 MP panorama exports at full size, and smaller, as before; it is never enlarged
    assert_eq!(size(json!({"percent": 100, "dontEnlarge": false}), 30000.0, 20000.0), (30000, 20000));
    assert_eq!(size(json!({"percent": 50}), 30000.0, 20000.0), (15000, 10000));
    assert_eq!(size(json!({"percent": 200, "dontEnlarge": false}), 30000.0, 20000.0), (30000, 20000));
}

/// An enlarged export that needs more memory than the computer has is refused with a message,
/// before it starts; everything else goes ahead.
#[test]
fn enlarged_exports_must_fit_the_computers_memory() {
    let gb = 1usize << 30;
    let why = too_big_for_memory((27713, 18475), 24_000_000, 20 * gb, Some(16 * gb)).unwrap();
    assert!(why.contains("27713 × 18475") && why.contains("20 GB") && why.contains("16 GB") && why.contains("smaller size"), "{why}");
    assert_eq!(too_big_for_memory((27713, 18475), 24_000_000, 20 * gb, Some(32 * gb)), None, "fits");
    assert_eq!(too_big_for_memory((6000, 4000), 24_000_000, 20 * gb, Some(gb)), None, "full size is never refused");
    assert_eq!(too_big_for_memory((3000, 2000), 24_000_000, 20 * gb, Some(gb)), None, "nor a smaller export");
    assert_eq!(too_big_for_memory((27713, 18475), 24_000_000, 20 * gb, None), None, "unknown memory");
}

#[test]
fn resize_size_survives_the_render() {
    // the render fits the photo into the size `apply` gives; that must not cost a pixel (#1312)
    let cropped = |r: Resize, w: u32, h: u32, x1: f64| {
        let mut p = named("IMG.ARW");
        (p.width, p.height) = (w, h);
        std::sync::Arc::make_mut(&mut p.develop).crop.geometry.rect = lightcraft_geom::Rect::new(0.0, 0.0, x1, 1.0);
        let (bw, bh) = output_size(&p, &ExportOptions { resize: Some(r), ..Default::default() });
        lightcraft_pipeline::output_size(w as usize, h as usize, &p.develop, &lightcraft_pipeline::RenderRequest::fit(bw, bh))
    };
    let rendered = |r: Resize, w: u32, h: u32| cropped(r, w, h, 1.0);
    let mode = |mode: ResizeMode, value: f32, height: u32| Resize { mode, value, height, dont_enlarge: true };
    // a frame a hair narrower than 3:2 (a raw's default crop in floats) puts 1333 × 1.5 just under 1999.5
    let hair = 1.0 - 1e-9;
    assert_eq!(cropped(Resize::long_edge(2000), 6000, 4000, hair), (2000, 1333));
    assert_eq!(cropped(Resize::long_edge(2048), 6000, 4000, hair), (2048, 1365));
    assert_eq!(cropped(mode(ResizeMode::Width, 2000.0, 0), 6000, 4000, hair), (2000, 1333));
    assert_eq!(cropped(mode(ResizeMode::ShortEdge, 1333.0, 0), 6000, 4000, hair), (2000, 1333));
    assert_eq!(cropped(mode(ResizeMode::Height, 1333.0, 0), 6000, 4000, hair), (2000, 1333));
    assert_eq!(rendered(Resize::long_edge(2000), 4000, 6000), (1333, 2000));
    // 3:2, 4:3, 16:9, 1:1 and their portraits, every mode: the render keeps what `apply` says
    for (w, h) in [(6000u32, 4000u32), (6240, 4160), (4032, 3024), (5184, 3888), (3840, 2160), (6000, 3375), (4000, 4000)] {
        for (w, h) in [(w, h), (h, w)] {
            for value in [1000.0, 1080.0, 1333.0, 2000.0, 2048.0, 2500.0, 3000.0] {
                for r in [
                    Resize::long_edge(value as u32),
                    mode(ResizeMode::ShortEdge, value, 0),
                    mode(ResizeMode::Width, value, 0),
                    mode(ResizeMode::Height, value, 0),
                    mode(ResizeMode::Dimensions, value, 1365),
                    mode(ResizeMode::WidthHeight, value, 1365),
                    mode(ResizeMode::Megapixels, value / 1000.0, 0),
                    mode(ResizeMode::Percent, value / 100.0, 0),
                ] {
                    let want = r.apply(w.into(), h.into());
                    assert_eq!(rendered(r, w, h), want, "{r:?} on {w}×{h}");
                }
            }
        }
    }
}

/// A photo more than 65535 times as long as it is short (a 70000 × 1 strip) made `scale`
/// clamp with its lower bound above its upper one, which panics, in the export and in the
/// Export dialog's preview on the UI thread. The encoders' limit wins, the short edge keeps a
/// pixel.
#[test]
fn resize_survives_photos_too_long_for_the_encoders() {
    let modes = [
        json!({"longEdge": 2000}),
        json!({"shortEdge": 1}),
        json!({"width": 500, "height": 500}),
        json!({"megapixels": 1}),
        json!({"percent": 50}),
        json!({"percent": 1000, "dontEnlarge": false}),
    ];
    for p in modes {
        for (w, h) in [(70_000.0, 1.0), (1.0, 70_000.0), (1e9, 3.0), (65_536.0, 1.0)] {
            let r = ExportOptions::from_json(&p).resize.unwrap();
            let (ow, oh) = r.apply(w, h);
            assert!((1..=65_535).contains(&ow) && (1..=65_535).contains(&oh), "{p} on {w}×{h}: {ow}×{oh}");
            assert!(r.scale(w, h).is_finite());
        }
    }
    // (a short edge under a pixel would be scaled up to one, which the limit then caps)
    assert_eq!(Resize::long_edge(2000).apply(70_000.0, 1.0), (65_535, 1));
    assert_eq!(Resize::long_edge(2000).apply(1.0, 70_000.0), (1, 65_535));
}

/// A flat field of a saturated green inside Display P3 but outside sRGB, rendered into `space`.
fn p3_green(space: OutputSpace) -> Rgba8 {
    use lightcraft_color::{DISPLAY_P3, REC2020};
    let c = DISPLAY_P3.to_space(&REC2020).apply_f32([0.04, 0.45, 0.04]);
    let src = lightcraft_raster::Rgb32f::filled(16, 16, c);
    let req = lightcraft_pipeline::RenderRequest { space, ..lightcraft_pipeline::RenderRequest::fit(16, 16) };
    lightcraft_pipeline::render(&src, &Default::default(), &Default::default(), &req).image
}

/// Decode `bytes` and return the centre pixel in linear sRGB primaries (unclamped), plus the
/// recognised space of the embedded profile.
fn decoded_in_srgb(bytes: &[u8]) -> ([f32; 3], Option<NamedSpace>) {
    let d = lightcraft_codecs::decode(bytes, Default::default()).expect("decodes");
    let m = d.space.to_space(&lightcraft_color::SRGB);
    (m.apply_f32(d.image.get(8, 8)), d.space.named)
}

#[test]
fn p3_colour_survives_a_p3_export_and_is_clipped_in_srgb() {
    let o = |space| ExportOptions { format: ExportFormat::Png, color_space: space, ..Default::default() };
    let (p3, named) = decoded_in_srgb(&encode_image(&p3_green(OutputSpace::DisplayP3), &o(OutputSpace::DisplayP3)).unwrap());
    assert_eq!(named, Some(NamedSpace::DisplayP3));
    assert!(p3[0] < -0.03 || p3[2] < -0.03, "outside sRGB after a P3 round trip: {p3:?}");
    let (s, named) = decoded_in_srgb(&encode_image(&p3_green(OutputSpace::Srgb), &o(OutputSpace::Srgb)).unwrap());
    assert_eq!(named, Some(NamedSpace::Srgb));
    assert!(s.iter().all(|v| *v > -0.002), "{s:?}");
    // the green itself is about the same brightness either way
    assert!((p3[1] - s[1]).abs() < 0.15, "{p3:?} {s:?}");
}

#[test]
fn every_space_embeds_its_own_profile_and_round_trips() {
    let grey = {
        let src = lightcraft_raster::Rgb32f::filled(16, 16, [0.18; 3]);
        let base = lightcraft_pipeline::RenderRequest::fit(16, 16);
        move |space| {
            lightcraft_pipeline::render(&src, &Default::default(), &Default::default(), &lightcraft_pipeline::RenderRequest { space, ..base }).image
        }
    };
    let reference =
        decoded_in_srgb(&encode_image(&grey(OutputSpace::Srgb), &ExportOptions { format: ExportFormat::Tiff, ..Default::default() }).unwrap()).0;
    for space in OutputSpace::ALL {
        for format in [ExportFormat::Jpeg, ExportFormat::Png, ExportFormat::Tiff, ExportFormat::Webp] {
            let o = ExportOptions { format, color_space: space, ..Default::default() };
            let bytes = encode_image(&grey(space), &o).unwrap();
            let (px, named) = decoded_in_srgb(&bytes);
            assert_eq!(named, Some(named_space(space)), "{space:?} {format:?}");
            // a neutral grey decodes to the same linear value whatever the output space
            for c in 0..3 {
                assert!((px[c] - reference[c]).abs() < 0.01, "{space:?} {format:?}: {px:?} vs {reference:?}");
            }
        }
        let icc = icc::write_named(named_space(space));
        let info = icc::parse(&icc).expect("our profile parses");
        assert_eq!(info.named, Some(named_space(space)));
        assert!(info.description.as_deref().is_some_and(|d| !d.is_empty()));
    }
    let o = ExportOptions { format: ExportFormat::Avif, color_space: OutputSpace::ProPhoto, ..Default::default() };
    assert_eq!(o.effective_space(), OutputSpace::Srgb);
    let o = ExportOptions::from_json(&serde_json::json!({"colorSpace": "displayP3"}));
    assert_eq!(o.color_space, OutputSpace::DisplayP3);
    assert_eq!(ExportOptions::from_json(&serde_json::json!({"colorSpace": "Adobe RGB (1998) compatible"})).color_space, OutputSpace::AdobeRgb);
}

#[test]
fn srgb_watermark_colour_is_converted() {
    assert_eq!(srgb8_in(OutputSpace::Srgb, [10, 200, 30]), [10, 200, 30]);
    for s in OutputSpace::ALL {
        assert_eq!(srgb8_in(s, [255, 255, 255]), [255, 255, 255], "{s:?}");
        assert_eq!(srgb8_in(s, [0, 0, 0]), [0, 0, 0], "{s:?}");
    }
    let p3 = srgb8_in(OutputSpace::DisplayP3, [255, 0, 0]);
    assert!(p3[0] < 255 && p3[1] > 0, "{p3:?}");
}

/// A shallow horizontal grey ramp (few 8-bit levels), rendered at `depth`.
fn ramp(depth: OutputDepth, space: OutputSpace) -> lightcraft_pipeline::Rendered {
    let src = lightcraft_raster::Rgb32f::from_fn(1024, 4, |x, _| [0.10 + 0.03 * x as f32 / 1023.0; 3]);
    let req = lightcraft_pipeline::RenderRequest { depth, space, ..lightcraft_pipeline::RenderRequest::fit(1024, 4) };
    lightcraft_pipeline::render(&src, &Default::default(), &Default::default(), &req)
}

fn distinct_levels(bytes: &[u8]) -> (usize, lightcraft_codecs::Decoded) {
    let d = lightcraft_codecs::decode(bytes, Default::default()).expect("decodes");
    let mut v: Vec<u32> = (0..d.image.width).map(|x| d.image.get(x, 1)[1].to_bits()).collect();
    // sorted first: 8-bit output is dithered, so equal levels aren't all side by side
    v.sort_unstable();
    v.dedup();
    (v.len(), d)
}

/// A 16-bit render of a photo-like scene: smooth colour gradients plus sensor-like noise of
/// `noise` (linear, about 0.002 to 0.03 for clean to high-ISO raws), the case where the low
/// byte of every 16-bit sample is mostly noise.
fn noisy_render(noise: f32) -> lightcraft_pipeline::Rendered {
    let (w, h) = (512, 384);
    // a hash of the position and channel: the same noise every run
    let hash = |x: usize, y: usize, c: usize| {
        let mut z = (x as u64) << 32 ^ (y as u64) << 2 ^ c as u64 ^ 0x2882;
        z = (z ^ (z >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd);
        z = (z ^ (z >> 33)).wrapping_mul(0xc4ce_b9fe_1a85_ec53);
        (z ^ (z >> 33)) as f32 / u64::MAX as f32 - 0.5
    };
    let src = lightcraft_raster::Rgb32f::from_fn(w, h, |x, y| {
        let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
        let base = [0.05 + 0.4 * u, 0.1 + 0.3 * v, 0.2 + 0.2 * (u * v)];
        [0, 1, 2].map(|c| (base[c] + noise * hash(x, y, c)).max(0.0))
    });
    let req = lightcraft_pipeline::RenderRequest { depth: OutputDepth::U16, ..lightcraft_pipeline::RenderRequest::fit(w, h) };
    lightcraft_pipeline::render(&src, &Default::default(), &Default::default(), &req)
}

/// Issue #2882: a 16-bit TIFF with ZIP (the default) is never larger than the same render
/// uncompressed, from smooth to noisy. (LZW can be: it is printed, not checked, and the export
/// dialog says so when it is picked.)
#[test]
fn sixteen_bit_zip_tiff_is_never_larger_than_uncompressed() {
    assert_eq!(ExportOptions::default().tiff_compression, TiffCompression::Deflate, "ZIP is the default");
    for noise in [0.0, 0.002, 0.01, 0.03, 0.1] {
        let r = noisy_render(noise);
        assert!(matches!(r.deep.as_ref().unwrap().samples, DeepSamples::U16(_)));
        let size = |tiff_compression| {
            let o = ExportOptions { format: ExportFormat::Tiff, bit_depth: Some(16), tiff_compression, ..Default::default() };
            assert_eq!(o.effective_depth(), OutputDepth::U16);
            encode_rendered(&r, &o, None).unwrap().len()
        };
        let (none, zip, lzw) = (size(TiffCompression::None), size(TiffCompression::Deflate), size(TiffCompression::Lzw));
        eprintln!(
            "noise {noise}: none {none} B, ZIP {zip} B ({:+.1} %), LZW {lzw} B ({:+.1} %)",
            100.0 * (zip as f64 / none as f64 - 1.0),
            100.0 * (lzw as f64 / none as f64 - 1.0)
        );
        assert!(zip <= none, "noise {noise}: 16-bit ZIP {zip} B is larger than uncompressed {none} B");
    }
}

/// Issue #5068: PNG Best is smaller than Fast and decodes to the same pixels, at 8 and 16 bit.
#[test]
fn png_best_compression_is_smaller_with_identical_pixels() {
    assert_eq!(ExportOptions::default().png_compression, PngCompression::Fast, "Fast is the default");
    let pixels = |bytes: &[u8]| {
        let d = lightcraft_codecs::decode(bytes, Default::default()).expect("decodes");
        let v: Vec<u32> = (0..d.image.height)
            .flat_map(|y| (0..d.image.width).map(move |x| (x, y)))
            .flat_map(|(x, y)| d.image.get(x, y).iter().map(|c| c.to_bits()).collect::<Vec<_>>())
            .collect();
        (d.bit_depth, v)
    };
    let r = noisy_render(0.01);
    let opts = |bit_depth, png_compression| ExportOptions { format: ExportFormat::Png, bit_depth, png_compression, ..Default::default() };
    let eight = |c| encode_image(&r.image, &opts(Some(8), c)).unwrap();
    let sixteen = |c| {
        assert!(matches!(r.deep.as_ref().unwrap().samples, DeepSamples::U16(_)));
        encode_rendered(&r, &opts(Some(16), c), None).unwrap()
    };
    for (name, fast, best) in [
        ("8-bit", eight(PngCompression::Fast), eight(PngCompression::Best)),
        ("16-bit", sixteen(PngCompression::Fast), sixteen(PngCompression::Best)),
    ] {
        assert!(best.len() < fast.len(), "{name}: Best {} B is not smaller than Fast {} B", best.len(), fast.len());
        assert_eq!(pixels(&best), pixels(&fast), "{name}: compression must not change pixels");
    }
    let o = opts(None, PngCompression::Best);
    assert_eq!(ExportOptions::from_json(&o.to_json()).png_compression, PngCompression::Best, "presets keep the PNG compression");
}

#[test]
fn sixteen_bit_tiff_and_png_have_no_banding() {
    let tiff = |bit_depth| ExportOptions { format: ExportFormat::Tiff, bit_depth, ..Default::default() };
    assert_eq!(tiff(None).effective_depth(), OutputDepth::U16, "TIFF defaults to 16-bit");
    let r16 = ramp(OutputDepth::U16, OutputSpace::Srgb);
    assert!(matches!(r16.deep.as_ref().unwrap().samples, DeepSamples::U16(_)));
    let (levels16, d16) = distinct_levels(&encode_rendered(&r16, &tiff(None), None).unwrap());
    let r8 = ramp(OutputDepth::U8, OutputSpace::Srgb);
    let (levels8, _) = distinct_levels(&encode_rendered(&r8, &tiff(Some(8)), None).unwrap());
    eprintln!("gradient levels: 16-bit TIFF {levels16}, 8-bit TIFF {levels8}");
    assert!(levels8 < 40, "{levels8}");
    assert!(levels16 > 10 * levels8, "16-bit: {levels16} levels vs 8-bit: {levels8}");
    assert_eq!(d16.space.named, Some(NamedSpace::Srgb));
    // the 8-bit preview of a deep render matches the 8-bit render
    for (a, b) in r16.image.data.iter().zip(&r8.image.data) {
        assert!(a[1].abs_diff(b[1]) <= 1, "{a:?} {b:?}");
    }
    let png = ExportOptions { format: ExportFormat::Png, bit_depth: Some(16), color_space: OutputSpace::DisplayP3, ..Default::default() };
    let rp = ramp(OutputDepth::U16, OutputSpace::DisplayP3);
    let bytes = encode_rendered(&rp, &png, None).unwrap();
    assert_eq!(bytes[24], 16, "PNG IHDR bit depth");
    let (levels, d) = distinct_levels(&bytes);
    assert!(levels > 10 * levels8, "{levels}");
    assert_eq!(d.space.named, Some(NamedSpace::DisplayP3));
    // sharpening and watermarking work on deep images too
    let o =
        ExportOptions { sharpen: SharpenFor::Matte, watermark: Some(Watermark { text: "LC".into(), size: 0.5, ..Default::default() }), ..tiff(None) };
    assert!(encode_rendered(&r16, &o, None).is_ok());
}

#[test]
fn float_tiff_is_linear_with_a_linear_profile() {
    let o = ExportOptions { format: ExportFormat::Tiff, bit_depth: Some(32), color_space: OutputSpace::ProPhoto, ..Default::default() };
    assert_eq!(o.effective_depth(), OutputDepth::F32Linear);
    let rf = ramp(OutputDepth::F32Linear, OutputSpace::ProPhoto);
    let (levels, df) = distinct_levels(&encode_rendered(&rf, &o, None).unwrap());
    assert!(levels > 500, "{levels}");
    assert_eq!(df.space.named, Some(NamedSpace::ProPhoto));
    assert!(df.space.trc.as_ref().is_some_and(|t| t[0].is_linear()), "{:?}", df.space.trc);
    // decodes to the same light as the 16-bit gamma-encoded export
    let o16 = ExportOptions { bit_depth: Some(16), ..o.clone() };
    let (_, d16) = distinct_levels(&encode_rendered(&ramp(OutputDepth::U16, OutputSpace::ProPhoto), &o16, None).unwrap());
    for x in [0, 300, 700, 1023] {
        let (a, b) = (df.image.get(x, 1)[1], d16.image.get(x, 1)[1]);
        assert!((a - b).abs() < 2e-4, "{x}: {a} vs {b}");
    }
}

#[test]
fn prepared_deep_exports_keep_the_encoded_dimensions_and_depth() {
    let mut s = crate::Session::with_demo();
    let id = s.visible()[0];
    for bit_depth in [16, 32] {
        let opts = ExportOptions::from_json(&json!({"format": "tiff", "bitDepth": bit_depth, "width": 96}));
        let photo = s.catalog.photo(id).unwrap();
        let (w, h) = output_size(photo, &opts);
        let preview = s.render_export(id, w, h, opts.effective_space(), opts.effective_depth()).unwrap();
        let deep = preview.deep.expect("deep samples from an export render");
        assert_eq!(preview.image, deep.to_rgba8());
        assert_eq!(preview.histogram, lightcraft_raster::Histogram::of_srgb8(&preview.image));

        let prepared = prepare_export(&mut s, id, &opts, 1).unwrap();
        let gpu = lightcraft_gpu::available();
        if gpu {
            // A 96-pixel RGB row does not fit, so the export must use the CPU render.
            lightcraft_gpu::inject_fault(lightcraft_gpu::Fault::Limit(1 << 10));
        }
        let file = prepared.run().unwrap();
        if gpu {
            assert!(file.gpu_fallback.as_deref().is_some_and(|why| why.contains("limit")));
        }
        let decoded = lightcraft_codecs::decode(&file.bytes, Default::default()).unwrap();
        assert_eq!((file.width, file.height), (w, h));
        assert_eq!((decoded.image.width, decoded.image.height), (w, h));
        assert_eq!(decoded.bit_depth, bit_depth);
        assert!(decoded.image.data.iter().flatten().any(|&sample| sample > 0.0));
    }
}

#[test]
fn jxl_options() {
    assert_eq!(ExportFormat::parse("JPEG-XL"), Some(ExportFormat::Jxl));
    let o = ExportOptions::from_params(&json!({"format": "jxl", "jxlLossless": true, "jxlEffort": "fast", "jxlProgressive": true})).unwrap();
    assert_eq!((o.format, o.jxl_lossless, o.jxl_effort, o.jxl_progressive), (ExportFormat::Jxl, true, JxlEffort::Fast, true));
    assert_eq!(ExportOptions::from_json(&o.to_json()), o, "saved presets keep the JPEG XL settings");
    assert!(ExportOptions::from_params(&json!({"jxlEffort": "best"})).is_err());
    assert!(ExportOptions::from_params(&json!({"jxlLossless": "yes"})).is_err());
    let space = |lossless, color_space, hdr| {
        ExportOptions { format: ExportFormat::Jxl, jxl_lossless: lossless, color_space, hdr, ..Default::default() }.effective_space()
    };
    assert_eq!(space(false, OutputSpace::DisplayP3, false), OutputSpace::DisplayP3);
    assert_eq!(space(false, OutputSpace::ProPhoto, false), OutputSpace::Rec2020, "lossy has no ProPhoto enum");
    assert_eq!(space(true, OutputSpace::ProPhoto, false), OutputSpace::ProPhoto, "lossless keeps the profile");
    assert_eq!(space(true, OutputSpace::Srgb, true), OutputSpace::Rec2020);
    let o = ExportOptions { format: ExportFormat::Jxl, hdr: true, ..Default::default() };
    assert!(o.hdr_output());
    assert_eq!(o.effective_depth(), OutputDepth::F32Hdr);
    assert_eq!(ExportFormat::Jxl.extension(), "jxl");
}

#[test]
fn jxl_every_space_round_trips() {
    // wide-gamut green stays outside sRGB in P3, Rec. 2020 and (lossless) ProPhoto files
    for (lossless, space) in [
        (false, OutputSpace::Srgb),
        (false, OutputSpace::DisplayP3),
        (false, OutputSpace::Rec2020),
        (true, OutputSpace::DisplayP3),
        (true, OutputSpace::AdobeRgb),
        (true, OutputSpace::ProPhoto),
    ] {
        let o = ExportOptions { format: ExportFormat::Jxl, color_space: space, jxl_lossless: lossless, quality: 95, ..Default::default() };
        let png = ExportOptions { format: ExportFormat::Png, color_space: space, ..Default::default() };
        let img = p3_green(space);
        let bytes = encode_image(&img, &o).unwrap();
        assert_eq!(lightcraft_codecs::sniff(&bytes), Some(lightcraft_codecs::Format::Jxl));
        let (got, _) = decoded_in_srgb(&bytes);
        let (want, _) = decoded_in_srgb(&encode_image(&img, &png).unwrap());
        for c in 0..3 {
            assert!((got[c] - want[c]).abs() < 0.01, "{space:?} lossless={lossless}: {got:?} vs PNG {want:?}");
        }
        if space != OutputSpace::Srgb {
            assert!(got[0] < -0.03 || got[2] < -0.03, "{space:?}: outside sRGB after the round trip: {got:?}");
        }
    }
}

#[test]
fn jxl_sixteen_bit() {
    let o = ExportOptions {
        format: ExportFormat::Jxl,
        bit_depth: Some(16),
        jxl_lossless: true,
        color_space: OutputSpace::DisplayP3,
        ..Default::default()
    };
    assert_eq!(o.effective_depth(), OutputDepth::U16);
    let (levels8, _) = distinct_levels(
        &encode_rendered(&ramp(OutputDepth::U8, OutputSpace::DisplayP3), &ExportOptions { bit_depth: Some(8), ..o.clone() }, None).unwrap(),
    );
    let (levels, d) = distinct_levels(&encode_rendered(&ramp(OutputDepth::U16, OutputSpace::DisplayP3), &o, None).unwrap());
    assert_eq!(d.bit_depth, 16);
    assert!(levels > 10 * levels8, "{levels} vs {levels8}");
    // lossy 16-bit encodes too
    let lossy = ExportOptions { jxl_lossless: false, ..o };
    assert!(encode_rendered(&ramp(OutputDepth::U16, OutputSpace::DisplayP3), &lossy, None).is_ok());
}

#[test]
fn bit_depth_options_per_format() {
    let d = |format, bit_depth| ExportOptions { format, bit_depth, ..Default::default() }.effective_depth();
    assert_eq!(d(ExportFormat::Jpeg, Some(16)), OutputDepth::U8);
    assert_eq!(d(ExportFormat::Webp, None), OutputDepth::U8);
    assert_eq!(d(ExportFormat::Png, None), OutputDepth::U8);
    assert_eq!(d(ExportFormat::Png, Some(16)), OutputDepth::U16);
    assert_eq!(d(ExportFormat::Avif, Some(10)), OutputDepth::U16);
    assert_eq!(ExportOptions::from_json(&serde_json::json!({"bitDepth": 16})).bit_depth, Some(16));
    assert_eq!(ExportOptions::from_json(&serde_json::json!({"bitDepth": 12})).bit_depth, None);
    assert_eq!(d(ExportFormat::Jxl, Some(16)), OutputDepth::U16);
    assert_eq!(d(ExportFormat::Jxl, None), OutputDepth::U8);
    for f in [ExportFormat::Jpeg, ExportFormat::Png, ExportFormat::Tiff, ExportFormat::Webp, ExportFormat::Avif, ExportFormat::Jxl] {
        let first = ExportOptions::bit_depths(f)[0].0;
        let def = d(f, None);
        assert_eq!(d(f, Some(first)), def, "{f:?}: the first choice is the default");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn avif_ten_bit() {
    let o = ExportOptions { format: ExportFormat::Avif, bit_depth: Some(10), quality: 60, ..Default::default() };
    let r = ramp(OutputDepth::U16, OutputSpace::Srgb);
    match encode_rendered(&r, &o, None) {
        Ok(b) => assert_eq!(&b[4..8], b"ftyp"),
        Err(e) => assert!(e.contains("not available"), "{e}"),
    }
}

/// HEIC carries the colour space, the depth and the metadata asked for, in builds that have it; the others say so.
#[test]
fn heic_keeps_its_space_depth_and_metadata() {
    for (depth, bits) in [(None, 8), (Some(10), 10)] {
        let o = ExportOptions { format: ExportFormat::Heic, bit_depth: depth, color_space: OutputSpace::DisplayP3, ..Default::default() };
        let r = ramp(o.effective_depth(), o.effective_space());
        let meta = Metadata { title: Some("Ridge".into()), model: Some("X100".into()), ..Default::default() };
        let bytes = match encode_rendered(&r, &o, Some(&meta)) {
            Ok(bytes) => bytes,
            Err(e) => {
                assert!(!ExportFormat::Heic.available() && e.contains("not available"), "{e}");
                continue;
            }
        };
        assert_eq!(lightcraft_codecs::sniff(&bytes), Some(lightcraft_codecs::Format::Heif));
        let d = lightcraft_codecs::decode(&bytes, Default::default()).unwrap();
        assert_eq!((d.width, d.height, d.bit_depth), (1024, 4, bits));
        assert_eq!(icc::parse(d.icc.as_ref().unwrap()).unwrap().named, Some(named_space(OutputSpace::DisplayP3)));
        assert_eq!(lightcraft_meta::read_exif(d.exif.as_ref().unwrap()).model, meta.model);
        assert!(d.xmp.unwrap().contains("Ridge"));
    }
}

/// A size limit holds for HEIC as for JPEG: the file fits, at the quality the export reports.
#[test]
fn heic_fits_a_size_limit() {
    let noise = |x: usize, y: usize| (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)) as u8;
    let img = Rgba8::from_fn(512, 512, |x, y| [noise(x, y), noise(y, x), noise(x + y, x), 255]);
    let o = ExportOptions { format: ExportFormat::Heic, quality: 95, ..Default::default() };
    let Ok(free) = encode_image(&img, &o) else { return assert!(!ExportFormat::Heic.available()) };
    let kb = (free.len() / 2048) as u32;
    let fitted = encode_image(&img, &ExportOptions { limit_kb: Some(kb), ..o }).unwrap();
    assert!(fitted.len() <= kb as usize * 1024 && fitted.len() > free.len() / 8, "{} of {}, limit {kb} KB", fitted.len(), free.len());
}

/// A 10-bit HEIC takes the high-bit-depth path, which reports the quality the limit settled on like the 8-bit one.
#[test]
fn a_ten_bit_heic_reports_the_quality_of_its_size_limit() {
    if !ExportFormat::Heic.available() {
        return;
    }
    let r = noisy_render(0.02);
    let o = ExportOptions { format: ExportFormat::Heic, bit_depth: Some(10), quality: 100, ..Default::default() };
    let free = encode_rendered(&r, &o, None).unwrap();
    let limited = ExportOptions { limit_kb: Some((free.len() / 1024).max(2) as u32 - 1), ..o };
    let (bytes, quality) = super::encoding::encode_rendered_with_quality(&r, &limited, None).unwrap();
    assert!(bytes.len() < free.len() && quality.is_some_and(|q| q < 100), "{quality:?}");
}

/// A build without HEIC refuses it however it is named, when the params are read: before anything is loaded.
#[test]
fn heic_named_by_the_path_alone_is_refused_without_the_writer() {
    if ExportFormat::Heic.available() {
        return;
    }
    for path in ["out.heic", "out.HEIF"] {
        for fallback in [ExportFormat::Jpeg, ExportFormat::Png] {
            let err = ExportOptions::from_params_or(&serde_json::json!({"path": path}), fallback).unwrap_err().to_string();
            assert!(err.contains("not available"), "{path}: {err}");
        }
    }
}

/// Issue #181: a command about to export refuses what `from_json` would silently default —
/// unknown keys (naming the nearest known one) and values of the wrong kind or range.
#[test]
fn export_params_are_validated() {
    assert_invalid_export_params();
    assert_export_options_round_trip();
}

fn assert_invalid_export_params() {
    use serde_json::json;
    let err = |p: serde_json::Value| ExportOptions::from_params(&p).err().map(|e| e.to_string()).unwrap_or_default();
    let e = err(json!({"longEdgee": 400}));
    assert!(e.starts_with("invalid parameters for `app.export`: unknown parameter `longEdgee` (did you mean `longEdge`?)"), "{e}");
    assert!(err(json!({"qualty": 5})).contains("did you mean `quality`"));
    assert!(err(json!({"longEdge": "banana"})).contains("`longEdge` must be a number"));
    assert!(err(json!({"quality": 0})).contains("`quality` must be an integer 1..100"));
    assert!(err(json!({"quality": "5"})).contains("`quality` must be an integer"));
    assert!(err(json!({"quality": 92.5})).contains("`quality` must be an integer"));
    assert!(err(json!({"sharpen": "lots"})).contains("`sharpen` must be one of none|screen|matte|glossy"));
    assert!(err(json!({"format": "bmp"})).contains("`format` must be one of"));
    assert!(err(json!({"bitDepth": 12})).contains("`bitDepth` must be 8, 10, 16 or 32"));
    assert!(err(json!({"colorSpace": "cmyk"})).contains("`colorSpace` must be one of"));
    assert!(err(json!({"dontEnlarge": "no"})).contains("`dontEnlarge` must be true or false"));
    assert!(err(json!({"fit": "sideways"})).contains("`fit` must be one of dimensions|widthHeight"));
    assert!(err(json!({"resize": {"mode": "longEdge", "valeu": 10}})).contains("did you mean `value`"));
    assert!(err(json!({"resize": {"mode": "diagonal", "value": 10}})).contains("`resize`:"));
    assert!(err(json!({"ids": [1, "x"]})).contains("`ids` must be an array of photo ids"));
    assert!(err(json!("jpeg")).contains("params must be an object"));
    assert!(
        ExportOptions::validate("export.savePreset", &json!({"qualty": 5}))
            .unwrap_err()
            .to_string()
            .starts_with("invalid parameters for `export.savePreset`")
    );
}

fn assert_export_options_round_trip() {
    use serde_json::json;
    let err = |p: serde_json::Value| ExportOptions::from_params(&p).err().map(|e| e.to_string()).unwrap_or_default();
    // everything the presets, the dialog, Export with Previous and `render --opt` send passes
    for p in builtin_presets() {
        ExportOptions::from_params(&p.params).unwrap_or_else(|e| panic!("{}: {e}", p.name));
    }
    let full = ExportOptions {
        resize: Some(Resize::default()),
        limit_kb: Some(500),
        watermark: Some(Watermark { text: "©".into(), ..Default::default() }),
        format: ExportFormat::Png,
        bit_depth: Some(16),
        ..Default::default()
    };
    let mut j = full.to_json();
    for (k, v) in [
        ("dir", json!("/tmp/out")),
        ("background", json!(true)),
        ("preset", json!("x")),
        ("ids", json!([1, 2])),
        ("id", json!(1)),
        ("path", json!("a.jpg")),
    ] {
        j[k] = v;
    }
    assert_eq!(ExportOptions::from_params(&j).unwrap(), full);
    // Add to Apple Photos (issue #236): a switch and an album name; on only where Photos is
    assert!(err(json!({"addToPhotos": "yes"})).contains("`addToPhotos` must be true or false"));
    assert!(err(json!({"photosAlbum": 3})).contains("`photosAlbum` must be a string"));
    assert!(err(json!({"photosAlbum": "a\0b"})).contains("NUL"));
    assert!(err(json!({"photosAlbm": "x"})).contains("did you mean `photosAlbum`"));
    let album = ExportOptions { photos_album: "Trip “2026” \\ \"x\"".into(), ..Default::default() };
    assert_eq!(ExportOptions::from_params(&album.to_json()).unwrap(), album);
    let on = ExportOptions { add_to_photos: true, ..album };
    if cfg!(target_os = "macos") {
        assert_eq!(ExportOptions::from_params(&on.to_json()).unwrap(), on);
    } else {
        assert!(err(on.to_json()).contains("Apple Photos is only available on macOS"));
        // stored settings (a preset or Export with Previous made on a Mac) still read
        assert!(ExportOptions::from_json(&on.to_json()).add_to_photos);
    }
    assert_eq!(ExportOptions::from_json(&json!({"photosAlbum": "  Trip  "})).photos_album, "Trip");
    assert_eq!(ExportOptions::from_params(&ExportOptions::default().to_json()).unwrap(), ExportOptions::default());
    // null is "not given", as a dropped key is
    ExportOptions::from_params(&json!({"quality": 92, "longEdge": null, "watermark": null})).unwrap();
}

/// Issue #1952: a `bitDepth` the format doesn't have is refused (the Export dialog never offers
/// it), not written at the format's own depth; the error names the depths the format takes.
#[test]
fn bit_depth_must_suit_the_format() {
    use serde_json::json;
    let err = |p: serde_json::Value| ExportOptions::from_params(&p).err().map(|e| e.to_string()).unwrap_or_default();
    assert!(err(json!({"format": "jpeg", "bitDepth": 16})).contains("`bitDepth` must be 8 for jpeg"));
    assert!(err(json!({"format": "png", "bitDepth": 10})).contains("`bitDepth` must be 8 or 16 for png"));
    assert!(err(json!({"format": "tiff", "bitDepth": 10})).contains("`bitDepth` must be 8, 16 or 32 for tiff"));
    // no `format`: the one `path` names, else the default (JPEG)
    assert!(err(json!({"path": "/out/a.png", "bitDepth": 32})).contains("for png"));
    assert!(err(json!({"bitDepth": 16})).contains("for jpeg"));
    assert!(ExportOptions::from_params(&json!({"path": "/out/a.tif", "bitDepth": 32})).is_ok());
    // a path naming no format, or a `null` format, exports the default too
    assert!(err(json!({"path": "/out/output", "bitDepth": 10})).contains("for jpeg"));
    assert!(err(json!({"path": "/out/output.xyz", "bitDepth": 10})).contains("for jpeg"));
    assert!(err(json!({"format": null, "path": "/out/a.png", "bitDepth": 16})).contains("for jpeg"));
    // or the caller's own format for such a path, which is the one returned
    let png = |p: serde_json::Value| ExportOptions::from_params_or(&p, ExportFormat::Png);
    assert!(png(json!({"path": "/out/output", "bitDepth": 10})).unwrap_err().to_string().contains("for png"));
    assert_eq!(png(json!({"path": "/out/output.xyz", "bitDepth": 16})).unwrap().format, ExportFormat::Png);
    assert_eq!(png(json!({"path": "/out/a.tif", "bitDepth": 32})).unwrap().format, ExportFormat::Tiff);
    // stored settings (a preset, Export with Previous) lose such a depth instead of failing
    let stored = ExportOptions::known_keys_only(&json!({"format": "jpeg", "bitDepth": 16}));
    assert_eq!(stored.get("bitDepth"), None);
    assert_eq!(ExportOptions::known_keys_only(&json!({"format": "tiff", "bitDepth": 32}))["bitDepth"], 32);
    for f in [
        ExportFormat::Jpeg,
        ExportFormat::Png,
        ExportFormat::Tiff,
        ExportFormat::Psd,
        ExportFormat::Webp,
        ExportFormat::Avif,
        ExportFormat::Jxl,
        ExportFormat::Original,
        ExportFormat::Dng,
        ExportFormat::RenderedDng,
    ] {
        for &(b, _) in ExportOptions::bit_depths(f) {
            let o = ExportOptions { format: f, bit_depth: Some(b), ..Default::default() };
            assert_eq!(ExportOptions::from_params(&o.to_json()).ok(), Some(o), "{f:?} {b}");
        }
    }
}

/// Issue #956: `destinationMode` picks a specific folder (the default) or each photo's own
/// folder; it is checked like the other params and kept in presets and Export with Previous.
#[test]
fn destination_mode_param() {
    use serde_json::json;
    assert_eq!(ExportOptions::default().destination_mode, DestinationMode::SpecificFolder);
    for (v, want) in [
        ("sameAsOriginal", DestinationMode::SameAsOriginal),
        ("SameAsOriginal", DestinationMode::SameAsOriginal),
        ("specificFolder", DestinationMode::SpecificFolder),
    ] {
        assert_eq!(ExportOptions::from_params(&json!({"destinationMode": v})).unwrap().destination_mode, want, "{v}");
    }
    let e = ExportOptions::from_params(&json!({"destinationMode": "nextToIt"})).unwrap_err().to_string();
    assert!(e.contains("`destinationMode` must be one of specificFolder|sameAsOriginal"), "{e}");
    assert!(ExportOptions::from_params(&json!({"destinationMode": 1})).is_err());
    assert!(
        ExportOptions::from_params(&json!({"destinationMod": "sameAsOriginal"})).unwrap_err().to_string().contains("did you mean `destinationMode`")
    );
    // saved (a preset, `lastExport`) and read back
    let o = ExportOptions { destination_mode: DestinationMode::SameAsOriginal, subfolder: "Exports".into(), ..Default::default() };
    let j = o.to_json();
    assert_eq!(j["destinationMode"], "sameAsOriginal");
    assert_eq!(ExportOptions::from_params(&ExportOptions::known_keys_only(&j)).unwrap(), o);
}

/// A choice the validation accepts is the one exported: `metadata: "NONE"` passed the
/// case-insensitive check, then failed the exact-case read and fell back to `all`, so GPS and
/// camera data went out in a file meant to carry none. `sharpen`, `sharpenAmount` and
/// `conflict` had the same gap.
#[test]
fn accepted_choices_are_the_ones_exported() {
    use serde_json::json;
    let read = |k: &str, v: &str| ExportOptions::from_params(&json!({ k: v })).map_err(|e| e.to_string());
    let metadata = [
        ("all", MetadataPolicy::All),
        ("allExceptCamera", MetadataPolicy::AllExceptCamera),
        ("copyright", MetadataPolicy::Copyright),
        ("none", MetadataPolicy::None),
    ];
    for (name, want) in metadata {
        for v in [name.to_string(), name.to_ascii_uppercase(), name.to_ascii_lowercase()] {
            assert_eq!(read("metadata", &v).unwrap().metadata, want, "metadata: {v}");
        }
    }
    for (name, want) in [("none", SharpenFor::None), ("screen", SharpenFor::Screen), ("matte", SharpenFor::Matte), ("glossy", SharpenFor::Glossy)] {
        assert_eq!(read("sharpen", &name.to_ascii_uppercase()).unwrap().sharpen, want);
    }
    for (name, want) in [("low", SharpenAmount::Low), ("standard", SharpenAmount::Standard), ("high", SharpenAmount::High)] {
        assert_eq!(read("sharpenAmount", &name.to_ascii_uppercase()).unwrap().sharpen_amount, want);
    }
    for (name, want) in [("unique", Conflict::Unique), ("overwrite", Conflict::Overwrite), ("skip", Conflict::Skip)] {
        assert_eq!(read("conflict", &name.to_ascii_uppercase()).unwrap().conflict, want);
    }
    // an explicit value nothing reads as is an error, never the permissive default
    for v in ["", " none", "nothing", "all-except-camera"] {
        let e = read("metadata", v).unwrap_err();
        assert!(e.contains("`metadata` must be one of all|allExceptCamera|copyright|none"), "{v:?}: {e}");
    }
    assert!(read("sharpenAmount", "max").unwrap_err().contains("`sharpenAmount` must be one of low|standard|high"));
    assert!(read("conflict", "replace").unwrap_err().contains("`conflict` must be one of unique|overwrite|skip"));
    // absent (or null) keeps the defaults
    let d = ExportOptions::from_params(&json!({"metadata": null})).unwrap();
    assert_eq!(
        (d.metadata, d.sharpen, d.sharpen_amount, d.conflict),
        (MetadataPolicy::All, SharpenFor::None, SharpenAmount::Standard, Conflict::Unique)
    );
    // `removeLocation` stays independent of the policy's spelling
    let o = ExportOptions::from_params(&json!({"metadata": "AllExceptCamera", "removeLocation": true})).unwrap();
    assert_eq!((o.metadata, o.remove_location), (MetadataPolicy::AllExceptCamera, true));
    // stored settings (lenient `from_json`) read the same spellings
    assert_eq!(ExportOptions::from_json(&json!({"metadata": "None"})).metadata, MetadataPolicy::None);
    // and `to_json` still writes what the MCP schema lists
    let j = ExportOptions { metadata: MetadataPolicy::AllExceptCamera, conflict: Conflict::Skip, ..Default::default() }.to_json();
    assert_eq!((j["metadata"].as_str(), j["conflict"].as_str()), (Some("allExceptCamera"), Some("skip")));
}

/// Issue #183: the `watermark` object's keys, kinds and ranges are checked (and documented in
/// the `app.export` param string), instead of unknown keys passing and sizes clamping silently.
#[test]
fn watermark_params_are_validated() {
    use serde_json::json;
    let err = |w: serde_json::Value| ExportOptions::from_params(&json!({"watermark": w})).err().map(|e| e.to_string()).unwrap_or_default();
    assert!(err(json!(5)).contains(
        "`watermark` must be text or an object {text, photoTags, vertical, size, opacity, anchor, insetX, insetY, inset, rotation, color, shadow, image, imageWidth}"
    ));
    assert!(err(json!({"text": "x", "bogus": 1})).contains(
        "unknown watermark key `bogus` (one of text, photoTags, vertical, size, opacity, anchor, insetX, insetY, inset, rotation, color, shadow, image, imageWidth)"
    ));
    assert!(err(json!({"text": "x", "sizee": 0.1})).contains("did you mean `size`"));
    for size in [json!(3), json!(0.5001), json!(0), json!("big")] {
        let e = err(json!({"text": "x", "size": size}));
        assert!(e.contains("`watermark.size` must be a number 0.005..0.5 (fraction of the short edge)"), "{size}: {e}");
    }
    assert!(err(json!({"text": "x", "opacity": 1.5})).contains("`watermark.opacity` must be a number 0..1"));
    assert!(err(json!({"text": "x", "inset": -0.1})).contains("`watermark.inset` must be a number 0..0.4"));
    assert!(err(json!({"text": "x", "insetX": 0.5})).contains("`watermark.insetX` must be a number 0..0.4"));
    assert!(err(json!({"text": "x", "insetY": "far"})).contains("`watermark.insetY` must be a number 0..0.4"));
    for rotation in [json!(45), json!(-90), json!(360), json!("90"), json!(90.5)] {
        let e = err(json!({"text": "x", "rotation": rotation}));
        assert!(e.contains("`watermark.rotation` must be 0, 90, 180 or 270 (degrees clockwise)"), "{rotation}: {e}");
    }
    assert!(ExportOptions::from_params(&json!({"watermark": {"text": "x", "rotation": 270}})).is_ok());
    assert!(err(json!({"image": "logo.png", "imageWidth": 2})).contains("`watermark.imageWidth` must be a number 0.01..1"));
    assert!(err(json!({"text": "x", "anchor": "middle"})).contains("`watermark.anchor` must be one of"));
    assert!(err(json!({"text": "x", "color": [255, 255]})).contains("`watermark.color` must be [r, g, b]"));
    assert!(err(json!({"text": "x", "color": [255, 255, 256]})).contains("`watermark.color`"));
    assert!(err(json!({"text": "x", "vertical": "yes"})).contains("`watermark.vertical` must be true or false"));
    assert!(err(json!({"text": "{title}", "photoTags": "false"})).contains("`watermark.photoTags` must be true or false"));
    assert!(err(json!({"text": 7})).contains("`watermark.text` must be a string"));
    // the documented shapes pass and read as before
    let o = ExportOptions::from_params(&json!({"watermark": "© me"})).unwrap();
    assert_eq!(o.watermark.map(|w| w.text).as_deref(), Some("© me"));
    let w = json!({"text": "日本語", "vertical": true, "size": 0.1, "opacity": 0.5, "anchor": "topLeft", "inset": 0.05, "color": [0, 0, 0], "shadow": false, "image": "", "imageWidth": 0.3});
    let wm = ExportOptions::from_params(&json!({"watermark": w})).unwrap().watermark.unwrap();
    assert!((wm.size - 0.1).abs() < 1e-6 && wm.vertical && wm.anchor == Anchor::TopLeft && wm.color == [0, 0, 0] && !wm.shadow);
    assert_eq!(ExportOptions::from_params(&json!({"watermark": {"text": "x", "size": 0.5}})).unwrap().watermark.map(|w| w.size), Some(0.5));
    // the Export dialog's sliders (1–15 % size, 5–100 % opacity, 2–100 % width) stay inside the accepted ranges
    assert!(WATERMARK_SIZE_RANGE.0 <= 0.01 && WATERMARK_SIZE_RANGE.1 >= 0.15);
    assert!(WATERMARK_IMAGE_WIDTH_RANGE.0 <= 0.02 && WATERMARK_IMAGE_WIDTH_RANGE.1 >= 1.0);
}

/// A batch with `lanes` photos in flight into a fake folder `out` (nothing exists there):
/// results, writes (path, bytes) and progress calls; `progress` returns false at `cancel_at`.
#[allow(clippy::type_complexity)]
fn lanes_batch(
    s: &mut crate::Session,
    ids: &[lightcraft_catalog::PhotoId],
    o: &ExportOptions,
    lanes: usize,
    stop_on_error: bool,
    cancel_at: usize,
) -> (Result<Vec<serde_json::Value>, String>, Vec<(String, Vec<u8>)>, Vec<(usize, String)>) {
    let items = prepare_batch(s, ids, o).unwrap();
    let to = Destination { dir: "out".into(), exact: None };
    let mut written = Vec::new();
    let mut write = |p: &str, b: &[u8]| {
        written.push((p.to_string(), b.to_vec()));
        Ok(())
    };
    let mut seen = Vec::new();
    let mut progress = |i: usize, name: &str| {
        seen.push((i, name.to_string()));
        i < cancel_at
    };
    let files = run_batch_with(items, &mut Placer::new(o, &to, &mut write, Disk::with_exists(&|_| false), stop_on_error), &mut progress, lanes);
    (files, written, seen)
}

/// The files of a batch without their byte counts: a GPU render (when another test turns the
/// GPU off mid-run) may differ from a CPU one by an LSB, never in name, size or order.
fn shape(files: &[serde_json::Value]) -> Vec<serde_json::Value> {
    files.iter().map(|f| json!({"path": f["path"], "width": f["width"], "height": f["height"], "error": f["error"]})).collect()
}

/// Issue #675: a batch reports a render that fell back from the GPU to the CPU on that file's
/// entry (`gpuFallback`, the render's own reason) and says nothing on the others.
#[test]
fn a_batch_reports_a_gpu_fallback_on_the_file_it_hit() {
    if !lightcraft_gpu::available() {
        lightcraft_testkit::skip!(Gpu, "no GPU adapter ({})", lightcraft_gpu::unavailable_reason().unwrap_or_default());
        return;
    }
    let mut s = crate::Session::with_demo();
    let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 64}));
    // one lane: both photos render on this thread, and the fault hits the first render here
    lightcraft_gpu::inject_fault(lightcraft_gpu::Fault::Limit(1 << 10));
    let (files, _, _) = lanes_batch(&mut s, &ids, &o, 1, true, usize::MAX);
    let files = files.unwrap();
    assert_eq!(files.len(), 2, "{files:?}");
    let why: Vec<_> = files.iter().filter_map(|f| f.get("gpuFallback").and_then(serde_json::Value::as_str)).collect();
    assert_eq!(why.len(), 1, "exactly one file fell back: {files:?}");
    assert!(why[0].contains("limit"), "{files:?}");
    assert!(files[1].get("gpuFallback").is_none(), "the second render was fine: {files:?}");
    assert!(lightcraft_gpu::available(), "a limit is no device failure");
}

// Issue #496: photos rendered side by side give the same files, names, order and progress as
// Render to DNG: the rendered photo as a linear float DNG that reads back as the same picture
#[test]
fn rendered_dng_matches_the_rendered_tiff() {
    let mut s = crate::Session::with_demo();
    let id = s.visible()[0];
    let dng = export_photo(&mut s, id, &ExportOptions::from_json(&json!({"format": "rendereddng", "width": 64})), 1).unwrap();
    assert!(dng.file_name.ends_with(".dng"), "{}", dng.file_name);
    let png = export_photo(&mut s, id, &ExportOptions::from_json(&json!({"format": "png", "width": 64})), 1).unwrap();
    let raw = lightcraft_raw::decode(&dng.bytes).unwrap();
    assert_eq!((raw.width, raw.height, raw.cpp), (dng.width, dng.height, 3));
    assert!(raw.color.profile.tone_curve.is_some(), "identity tone curve keeps converters from adding one");
    let back = raw.develop(lightcraft_raw::Method::Bilinear).unwrap();
    let reference = lightcraft_codecs::decode_thumbnail(&png.bytes, 4096).unwrap().image;
    assert_eq!((reference.width, reference.height), (back.width, back.height));
    // mean brightness: the PNG holds 8-bit sRGB, the DNG linear sRGB
    let mean_dng: f32 = back.data.iter().map(|p| lightcraft_color::transfer::linear_to_srgb(p[1].min(1.0))).sum::<f32>() / back.data.len() as f32;
    let mean_tif: f32 = reference.data.iter().map(|p| p[1] as f32 / 255.0).sum::<f32>() / reference.data.len() as f32;
    assert!((mean_dng - mean_tif).abs() < 0.02, "{mean_dng} vs {mean_tif}");
}

// one at a time, and a cancel stops at the same photo
#[test]
fn side_by_side_batches_match_one_at_a_time() {
    let mut s = crate::Session::with_demo();
    let ids: Vec<_> = s.visible().iter().copied().take(5).collect();
    // one name for all: the Unique numbering follows the order the files are placed in
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 40, "naming": "same"}));
    let (files, written, seen) = lanes_batch(&mut s, &ids, &o, 1, true, usize::MAX);
    let files = files.unwrap();
    let paths: Vec<_> = written.iter().map(|(p, _)| p.clone()).collect();
    assert_eq!(paths, ["out/same.png", "out/same-2.png", "out/same-3.png", "out/same-4.png", "out/same-5.png"]);
    let heights: std::collections::HashSet<_> = files.iter().map(|f| f["height"].as_u64()).collect();
    assert!(heights.len() > 1, "photos of different shapes show the order: {files:?}");
    for lanes in [2, 3, 8] {
        let (f, w, sn) = lanes_batch(&mut s, &ids, &o, lanes, true, usize::MAX);
        assert_eq!(shape(&f.unwrap()), shape(&files), "{lanes} lanes");
        assert_eq!(w.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>(), paths, "{lanes} lanes");
        assert_eq!(sn, seen, "{lanes} lanes");
    }
    let (f, w, sn) = lanes_batch(&mut s, &ids, &o, 3, true, 2);
    assert_eq!(shape(&f.unwrap()), shape(&files[..2]));
    assert_eq!((w.len(), sn.len()), (2, 3), "photos past the cancel are never written");
}

// A panic in `progress` while lanes run must end the batch (the lanes stop waiting), not hang it
#[test]
fn a_panic_in_progress_does_not_hang_the_lanes() {
    let mut s = crate::Session::with_demo();
    let ids: Vec<_> = s.visible().iter().copied().take(5).collect();
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 40}));
    let items = prepare_batch(&mut s, &ids, &o).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let to = Destination { dir: "out".into(), exact: None };
        let mut write = |_: &str, _: &[u8]| Ok(());
        let mut calls = 0;
        let mut progress = |_: usize, _: &str| {
            calls += 1;
            assert!(calls < 2, "progress panics on its second call");
            true
        };
        let r = crate::guard::catch("test batch", || {
            run_batch_with(items, &mut Placer::new(&o, &to, &mut write, Disk::with_exists(&|_| false), true), &mut progress, 2)
        });
        tx.send(r.and_then(|r| r)).ok();
    });
    let r = rx.recv_timeout(std::time::Duration::from_secs(60));
    assert!(matches!(r, Ok(Err(_))), "the batch returns an error instead of hanging: {r:?}");
}

// A photo that fails is reported in its place while the others are exported; with
// stop_on_error the batch ends there and nothing after it is written
#[test]
fn side_by_side_batches_report_failures_in_order() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    let mut s = crate::Session::with_demo();
    let mut ids: Vec<_> = s.visible().iter().copied().take(3).collect();
    let gone = Photo::new(PhotoId(9_496), Source::File { path: "no/such/dir/gone.jpg".into() }, "gone.jpg", "JPEG", 600, 400, "2026-10-09T00:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(gone) }).unwrap();
    ids.insert(1, PhotoId(9_496));
    let o = ExportOptions::from_json(&json!({"format": "jpeg", "width": 40}));
    let (files, written, _) = lanes_batch(&mut s, &ids, &o, 3, false, usize::MAX);
    let files = files.unwrap();
    assert_eq!(files.len(), 4);
    assert_eq!((files[1]["photo"].as_u64(), files[1]["file"].as_str()), (Some(9_496), Some("gone.jpg")), "{files:?}");
    assert!(files[1]["error"].is_string());
    assert!([0, 2, 3].iter().all(|&i| files[i]["path"].is_string()), "{files:?}");
    assert_eq!(written.len(), 3);
    let one = lanes_batch(&mut s, &ids, &o, 1, false, usize::MAX).0.unwrap();
    assert_eq!(shape(&files), shape(&one));

    let (r, written, _) = lanes_batch(&mut s, &ids, &o, 3, true, usize::MAX);
    assert!(r.is_err());
    assert_eq!(written.len(), 1, "only the photo before the failure");
}

/// Issue #7462: a photo that has gone from the library (an undone import, say) fails on its own, and the rest of the
/// batch is exported under the names and numbers it would have had.
#[test]
fn a_photo_gone_from_the_library_does_not_stop_the_batch() {
    use lightcraft_catalog::PhotoId;
    let mut s = crate::Session::with_demo();
    let mut ids: Vec<_> = s.visible().iter().copied().take(3).collect();
    let gone = PhotoId(987_654);
    assert!(s.catalog.photo(gone).is_none());
    ids.insert(1, gone);
    let o = ExportOptions::from_json(&json!({"format": "jpeg", "width": 40, "naming": "{seq}"}));
    for lanes in [1, 3] {
        let (files, written, _) = lanes_batch(&mut s, &ids, &o, lanes, false, usize::MAX);
        let files = files.unwrap();
        assert_eq!((files.len(), files[1]["photo"].as_u64()), (4, Some(gone.0)), "{lanes} lanes: {files:?}");
        assert!(files[1]["error"].as_str().is_some_and(|e| e.contains("no longer in the library")), "{lanes} lanes: {files:?}");
        assert!([0, 2, 3].iter().all(|&i| files[i]["path"].is_string()), "{lanes} lanes: {files:?}");
        let names: Vec<_> = written.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(names, ["out/001.jpg", "out/003.jpg", "out/004.jpg"], "{lanes} lanes");
    }

    // exported next to the originals, it still says that the photo has gone, not that it has no folder
    let beside = ExportOptions { destination_mode: DestinationMode::SameAsOriginal, ..o.clone() };
    let files = lanes_batch(&mut s, &ids, &beside, 1, false, usize::MAX).0.unwrap();
    assert!(files[1]["error"].as_str().is_some_and(|e| e.contains("no longer in the library")), "{files:?}");

    // with none of them left there is nothing to export
    assert!(prepare_batch(&mut s, &[gone], &o).is_err());
}

/// Issue #2976: a file that can carry transparency, exported to a format that keeps it, has its
/// alpha planes counted; any other export weighs what it did.
#[test]
fn alpha_planes_are_counted_only_where_transparency_can_be_kept() {
    let dir = crate::tests_xmp::temp_dir("export-alpha-weight");
    let img = Rgba8::from_fn(120, 80, |x, y| [(x * 2) as u8, (y * 3) as u8, 90, 255]);
    let png = dir.join("logo.png");
    std::fs::write(&png, encode_image(&img, &ExportOptions { format: ExportFormat::Png, ..Default::default() }).unwrap()).unwrap();
    let jpg = dir.join("photo.jpg");
    std::fs::write(&jpg, encode_image(&img, &ExportOptions::default()).unwrap()).unwrap();
    let mut s = crate::Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [png.to_string_lossy(), jpg.to_string_lossy()]})).unwrap();
    let id_of = |s: &crate::Session, name: &str| s.catalog.photos().find(|p| p.file_name == name).unwrap().id;
    let (logo, photo) = (id_of(&s, "logo.png"), id_of(&s, "photo.jpg"));
    let weight = |s: &mut crate::Session, id, format| prepare_export(s, id, &ExportOptions { format, ..Default::default() }, 1).unwrap().weight;
    // the same output size in each format: the difference is the alpha planes alone
    let (logo_png, logo_tiff, logo_jpeg) =
        (weight(&mut s, logo, ExportFormat::Png), weight(&mut s, logo, ExportFormat::Tiff), weight(&mut s, logo, ExportFormat::Jpeg));
    assert!(logo_png > logo_jpeg, "a PNG exported as PNG counts its alpha: {logo_png} vs {logo_jpeg}");
    assert_eq!(logo_png, logo_tiff);
    let (photo_png, photo_jpeg) = (weight(&mut s, photo, ExportFormat::Png), weight(&mut s, photo, ExportFormat::Jpeg));
    assert_eq!(photo_png, photo_jpeg, "a JPEG source weighs the same in any format");
    assert!(can_carry_alpha("png") && can_carry_alpha("TIF") && !can_carry_alpha("JPG") && !can_carry_alpha("NEF"));
    // Photoshop files keep their merged transparency when decoded
    assert!(can_carry_alpha("PSD") && can_carry_alpha("psb"), "PSD and PSB can carry transparency");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn export_weights_follow_the_source_and_output_sizes() {
    use crate::media::SourceLevel;
    let mb = |b: usize| b >> 20;
    // a full-size 24 MP export (measured peak ~1.2 GB)
    assert_eq!(mb(render_weight(6000 * 4000, 6000, SourceLevel::Full, 6000 * 4000)), 1098);
    // 2048 px from the 2560 px preview (measured ~150 MB)
    assert_eq!(mb(render_weight(6000 * 4000, 6000, SourceLevel::Preview, 2048 * 1365)), 145);
    // a photo smaller than the preview level is its own source
    assert_eq!(render_weight(1000 * 500, 1000, SourceLevel::Preview, 0), 1000 * 500 * 12);
    assert_eq!(render_weight(0, 0, SourceLevel::Full, 0), 0);
    assert!(render_weight(usize::MAX, 1, SourceLevel::Full, usize::MAX) > 0, "no overflow");
}

/// A raw's linear Rec.2020 near black as decoding leaves it since it stopped clamping channels at zero: a flat dark
/// patch with sensor noise through a saturating camera matrix (a NIKON D780 profile's), so many channels are
/// negative, and a few strongly out-of-gamut pixels. `clamped` is the same frame as decoding left it before.
fn dark_frame_with_negative_channels(clamped: bool) -> lightcraft_raster::Rgb32f {
    let m = [[3.48f32, -2.41, -0.06], [-0.41, 1.57, -0.16], [0.32, -1.86, 2.58]];
    // ±0.004 of noise per channel, a hash of the position
    let noise = |x: usize, y: usize, c: usize| {
        let h = ((x * 7919 + y * 104_729 + c * 1_299_709) as u32).wrapping_mul(2_654_435_761);
        (h >> 8) as f32 / (1u32 << 24) as f32 * 0.008 - 0.004
    };
    lightcraft_raster::Rgb32f::from_fn(192, 128, |x, y| {
        let rgb = if (x * 3 + y) % 97 == 0 {
            [-0.05, 0.01, -0.02]
        } else {
            let cam: [f32; 3] = std::array::from_fn(|c| 0.002 + noise(x, y, c));
            std::array::from_fn(|i| m[i][0] * cam[0] + m[i][1] * cam[1] + m[i][2] * cam[2])
        };
        if clamped { rgb.map(|v: f32| v.max(0.0)) } else { rgb }
    })
}

/// Exports `src` pushed +4 EV at half its size, rendered as an export renders it (the options' depth and colour
/// space, a separate HDR render for a gain map JPEG) and written by the export's own encoders.
fn export_dark_frame(src: &lightcraft_raster::Rgb32f, o: &ExportOptions) -> Vec<u8> {
    let info = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
    let mut s = lightcraft_develop::DevelopSettings::default();
    s.light.exposure = 4.0;
    s.hdr.enabled = o.hdr;
    let render = |depth| {
        let req = lightcraft_pipeline::RenderRequest { depth, space: o.effective_space(), ..lightcraft_pipeline::RenderRequest::fit(96, 96) };
        lightcraft_pipeline::render(src, &info, &s, &req)
    };
    let r = render(o.effective_depth());
    if o.hdr_output() && o.format == ExportFormat::Jpeg {
        let hdr = render(OutputDepth::F32Hdr).deep.expect("an HDR render has float samples");
        encode_gain_map_jpeg(&r.image, &hdr, o, None).unwrap()
    } else {
        encode_rendered(&r, o, None).unwrap()
    }
}

/// Mean 8-bit sRGB of a decoded export.
fn mean_srgb8(d: &lightcraft_codecs::Decoded) -> [f64; 3] {
    let img = d.to_srgb8();
    let n = img.data.len().max(1) as f64;
    std::array::from_fn(|c| img.data.iter().map(|p| f64::from(p[c])).sum::<f64>() / n)
}

/// Negative channels from decoding reach the export encoders: a dark frame pushed +4 EV exports in every rendered
/// format, depth and HDR mode as a file that decodes to the right size with finite samples (AVIF, which LightCraft
/// can't decode, and the linear DNG are checked for their structure), and comes out less tinted than the same frame
/// with its channels clamped at decoding. (At full size the white-balance clamp before noise reduction still zeroes
/// them, #2598; the half-size export averages them first.)
#[test]
fn dark_frame_with_negative_channels_exports_in_every_format() {
    let src = dark_frame_with_negative_channels(false);
    assert!(src.data.iter().flatten().filter(|v| **v < 0.0).count() > src.data.len() / 4, "the source has few negatives");
    let cases = [
        (ExportFormat::Jpeg, None, false),
        (ExportFormat::Jpeg, None, true),
        (ExportFormat::Png, Some(8), false),
        (ExportFormat::Png, Some(16), false),
        (ExportFormat::Png, None, true),
        (ExportFormat::Tiff, Some(8), false),
        (ExportFormat::Tiff, Some(16), false),
        (ExportFormat::Tiff, Some(32), false),
        (ExportFormat::Tiff, Some(32), true),
        (ExportFormat::Psd, Some(8), false),
        (ExportFormat::Psd, Some(16), false),
        (ExportFormat::Webp, None, false),
        (ExportFormat::Avif, Some(8), false),
        (ExportFormat::Avif, Some(10), false),
        (ExportFormat::Avif, None, true),
        (ExportFormat::Jxl, Some(8), false),
        (ExportFormat::Jxl, Some(16), false),
        (ExportFormat::Jxl, None, true),
        (ExportFormat::RenderedDng, None, false),
        (ExportFormat::RenderedDng, None, true),
    ];
    for (format, bit_depth, hdr) in cases {
        let what = format!("{format:?}, {bit_depth:?} bits, HDR {hdr}");
        let bytes = export_dark_frame(&src, &ExportOptions { format, bit_depth, hdr, ..Default::default() });
        match format {
            ExportFormat::Avif => assert_eq!(bytes.get(4..8), Some(&b"ftyp"[..]), "{what}"),
            ExportFormat::RenderedDng => {
                let dng = lightcraft_raw::decode(&bytes).unwrap_or_else(|e| panic!("{what}: {e}"));
                assert_eq!((dng.width, dng.height), (96, 64), "{what}");
            }
            _ => {
                let d = lightcraft_codecs::decode(&bytes, Default::default()).unwrap_or_else(|e| panic!("{what}: {e}"));
                assert_eq!((d.width, d.height), (96, 64), "{what}");
                assert!(d.image.data.iter().flatten().all(|v| v.is_finite()), "{what}: non-finite samples");
                if format == ExportFormat::Jpeg && hdr {
                    let gm = lightcraft_codecs::gainmap::read_jpeg(&bytes).unwrap_or_else(|| panic!("{what}: no gain map"));
                    assert!(gm.meta.alternate_headroom.is_finite(), "{what}: gain map headroom");
                }
            }
        }
    }
    let jpeg = ExportOptions::default();
    let tint = |src| {
        let m = mean_srgb8(&lightcraft_codecs::decode(&export_dark_frame(src, &jpeg), Default::default()).unwrap());
        m.iter().copied().fold(f64::MIN, f64::max) - m.iter().copied().fold(f64::MAX, f64::min)
    };
    let (kept, clamped) = (tint(&src), tint(&dark_frame_with_negative_channels(true)));
    assert!(kept < clamped / 2.0, "kept negatives tint the export by {kept:.1} codes, clamped ones by {clamped:.1}");
}

/// A catalog's file name never adds a folder level through the empty-naming fallback or the original's extension.
#[test]
fn file_name_fallback_and_extension_are_one_path_component() {
    let empty = |format| ExportOptions { format, naming: "{title}".into(), ..Default::default() };
    for name in ["../../x.jpg", "..\\y.jpg", "a/b/c.jpg"] {
        let f = empty(ExportFormat::Jpeg).file_name_for(&named(name), 1);
        assert!(!f.contains(['/', '\\']), "{f}");
    }
    let f = empty(ExportFormat::Original).file_name_for(&named("x.a/../b"), 1);
    assert!(!f.contains(['/', '\\']), "{f}");
    assert_eq!(empty(ExportFormat::Jpeg).file_name_for(&named("IMG_1.jpg"), 1), "IMG_1.jpg");
}

/// A creator override also feeds the `{creator}` file-name token.
#[test]
fn rights_creator_override_feeds_the_creator_file_name_token() {
    let mut p = named("IMG_1.jpg");
    p.meta.creator = "Catalogue Person".into();
    let plain = ExportOptions { naming: "{creator}-{name}".into(), ..Default::default() };
    let over = ExportOptions { rights: Some(Box::new(RightsOverride { creator: Some("Studio X".into()), ..Default::default() })), ..plain.clone() };
    let (a, b) = (plain.file_name_for(&p, 1), over.file_name_for(&p, 1));
    assert!(b.starts_with("Studio X"), "{b}");
    assert_ne!(a, b);
}

/// A creator override holding characters Windows cannot put in a file name still gives a creatable name.
#[test]
fn creator_override_with_reserved_characters_gives_a_creatable_file_name() {
    let p = named("IMG_1.jpg");
    let o = ExportOptions {
        naming: "{creator}-{name}".into(),
        rights: Some(Box::new(RightsOverride { creator: Some("Studio|X?".into()), ..Default::default() })),
        ..Default::default()
    };
    let name = o.file_name_for(&p, 1);
    assert!(name.contains("Studio"), "{name}");
    assert!(!name.chars().any(|c| "<>:\"/\\|?*".contains(c) || c.is_control()), "{name}");
}

/// A creator override keeps its dots, like the catalogue creator does: "Dr." names the file the same either way.
#[test]
fn creator_override_keeps_its_dots_in_the_file_name() {
    let mut cat = named("IMG_1.jpg");
    cat.meta.creator = "Dr.".into();
    let plain = ExportOptions { naming: "{creator}-{name}".into(), ..Default::default() };
    let over = ExportOptions {
        naming: "{creator}-{name}".into(),
        rights: Some(Box::new(RightsOverride { creator: Some("Dr.".into()), ..Default::default() })),
        ..Default::default()
    };
    assert_eq!(over.file_name_for(&named("IMG_1.jpg"), 1), plain.file_name_for(&cat, 1));
}

/// A name made only of dots (a creator of `.` or `..` under `{creator}`) never becomes a hidden file: the original stem is used.
#[test]
fn a_dots_only_creator_does_not_make_a_hidden_file_name() {
    for format in [ExportFormat::Jpeg, ExportFormat::Original] {
        for dots in [".", "..", " . "] {
            let o = ExportOptions {
                format,
                naming: "{creator}".into(),
                rights: Some(Box::new(RightsOverride { creator: Some(dots.into()), ..Default::default() })),
                ..Default::default()
            };
            let name = o.file_name_for(&named("IMG_1.cr2"), 1);
            assert!(name.starts_with("IMG_1"), "{dots:?} gave {name}");
        }
    }
}

/// A name that starts with a dot (a title `...and then` or `.22 calibre` under `{title}`) never becomes a hidden
/// file: the leading dots are dropped, as Rename Photos and import naming drop them.
#[test]
fn a_name_starting_with_a_dot_does_not_make_a_hidden_file() {
    for format in [ExportFormat::Jpeg, ExportFormat::Original] {
        for title in ["...and then", ".22 calibre"] {
            let o = ExportOptions { format, naming: "{title}".into(), ..Default::default() };
            let mut p = named("IMG_1.cr2");
            p.meta.title = title.into();
            let name = o.file_name_for(&p, 1);
            assert!(!name.starts_with('.'), "{title:?} gave the hidden file name {name:?}");
            assert!(name.contains(title.trim_start_matches('.')), "{title:?} gave {name:?}");
        }
    }
}

/// A name Windows takes for a device (`CON`, `aux`, `LPT¹`, also before a further extension: `CON.notes.jpg` is
/// `CON` there) gets a `_` after it, as slideshow template names do: Windows can't create that file in any folder.
/// A title `.CON` came out as the hidden but creatable `.CON.jpg` before the leading dots were dropped.
#[test]
fn a_name_windows_takes_for_a_device_gets_an_underscore() {
    for (format, title, want) in [
        (ExportFormat::Jpeg, ".CON", "CON_.jpg"),
        (ExportFormat::Jpeg, "CON", "CON_.jpg"),
        (ExportFormat::Jpeg, "con.notes", "con_.notes.jpg"),
        (ExportFormat::Jpeg, "LPT\u{b9}", "LPT\u{b9}_.jpg"),
        (ExportFormat::Jpeg, "...com7", "com7_.jpg"),
        (ExportFormat::Original, "aux", "aux_.cr2"),
        (ExportFormat::Jpeg, "CONSOLE", "CONSOLE.jpg"),
        (ExportFormat::Jpeg, "COM10", "COM10.jpg"),
    ] {
        let o = ExportOptions { format, naming: "{title}".into(), ..Default::default() };
        let mut p = named("IMG_1.cr2");
        p.meta.title = title.into();
        assert_eq!(o.file_name_for(&p, 1), want, "{title:?}");
    }
}

/// A name holding a character Windows doesn't allow in a file name (a title `Why?` or `"Hi"` under `{title}`) or a
/// control character (a line break in a title) is written with `_` there, as `/ \ :` are: Windows refuses the
/// file, and so do the exFAT and SMB volumes macOS writes to.
#[test]
fn a_name_never_holds_a_character_a_file_name_cannot() {
    for format in [ExportFormat::Jpeg, ExportFormat::Original] {
        for title in ["Why?", "\"Hi\"", "a*b<c>d|e", "two\nlines\tand a tab"] {
            let o = ExportOptions { format, naming: "{title}".into(), ..Default::default() };
            let mut p = named("IMG_1.cr2");
            p.meta.title = title.into();
            let name = o.file_name_for(&p, 1);
            assert!(!name.chars().any(|c| matches!(c, '*' | '?' | '"' | '<' | '>' | '|') || c.is_control()), "{title:?} gave {name:?}");
        }
    }
}

/// A graphic is read within 8192 x 8192 pixels: a PNG header declaring more is refused before any pixel is allocated.
#[test]
fn a_graphic_past_the_pixel_cap_is_refused_before_it_is_decoded() {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }
    let mut ihdr = b"IHDR".to_vec();
    ihdr.extend(10_000u32.to_be_bytes());
    ihdr.extend(10_000u32.to_be_bytes());
    ihdr.extend([8, 0, 0, 0, 0]);
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend(13u32.to_be_bytes());
    png.extend(&ihdr);
    png.extend(crc32(&ihdr).to_be_bytes());
    // the start of the image data, so the header is read to its end (no pixels follow)
    png.extend(0u32.to_be_bytes());
    png.extend(b"IDAT");
    png.extend(crc32(b"IDAT").to_be_bytes());
    let dir = std::env::temp_dir().join(format!("lc-graphic-cap-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("huge.png");
    std::fs::write(&path, &png).unwrap();
    let e = read_graphic(&path.to_string_lossy()).unwrap_err();
    assert!(e.contains("too large") || e.contains("10000"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two photos of one batch that get the same export name (a raw and the JPEG beside it, naming
/// `{name}`) both reach the folder whatever the conflict policy: Overwrite and Skip are about files
/// already on disk, not about a name an earlier photo of the same batch took.
#[test]
fn photos_of_one_batch_with_the_same_name_never_replace_or_skip_each_other() {
    let guard = crate::originals::OriginalGuard::default();
    let exported = |bytes: &[u8]| Exported {
        file_name: "IMG_0001.jpg".into(),
        bytes: bytes.to_vec(),
        width: 1,
        height: 1,
        sidecars: vec![("xmp", bytes.to_vec())],
        gpu_fallback: None,
        location_removed: None,
        limit_quality: None,
        from_proxy: false,
        transparency_warning: None,
        exposure_warning: None,
    };
    for conflict in [Conflict::Overwrite, Conflict::Skip, Conflict::Unique] {
        let o = ExportOptions { conflict, ..Default::default() };
        let to = Destination { dir: "out".into(), exact: None };
        let mut written = Vec::new();
        let mut write = |p: &str, b: &[u8]| {
            written.push((p.to_string(), b.to_vec()));
            Ok(())
        };
        let mut placer = Placer::new(&o, &to, &mut write, Disk::with_exists(&|_| false), false);
        for (i, bytes) in [b"raw", b"jpg"].into_iter().enumerate() {
            placer.place(lightcraft_catalog::PhotoId(i as u64 + 1), "IMG_0001.jpg".into(), None, None, &guard, Ok(made(exported(bytes)))).unwrap();
        }
        let out = std::mem::take(&mut placer.out);
        drop(placer);
        assert!(out.iter().all(|f| f.get("skipped").is_none() && f.get("error").is_none()), "{conflict:?}: {out:?}");
        let paths: std::collections::HashSet<_> = written.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(paths.len(), written.len(), "{conflict:?}: a file of the batch was written over: {written:?}");
        assert_eq!(written.len(), 4, "{conflict:?}: both photos and both sidecars: {written:?}");
    }
}

#[test]
fn a_name_the_disk_cannot_inspect_is_a_write_error_under_unique_and_skip() {
    let dir = crate::tests::TestDir::new("export-long-name");
    let to = Destination { dir: dir.to_string_lossy().into_owned(), exact: None };
    let name = format!("{}.jpg", "a".repeat(4096));
    let target = dir.join(&name);
    let guard = crate::originals::OriginalGuard::default();
    for conflict in [Conflict::Skip, Conflict::Unique] {
        let options = ExportOptions { conflict, ..Default::default() };
        let mut write = write_file;
        let mut placer = Placer::new(&options, &to, &mut write, Disk::native(), false);
        let file = Exported {
            file_name: name.clone(),
            bytes: b"image".to_vec(),
            width: 1,
            height: 1,
            sidecars: Vec::new(),
            gpu_fallback: None,
            location_removed: None,
            limit_quality: None,
            from_proxy: false,
            transparency_warning: None,
            exposure_warning: None,
        };
        placer.place(lightcraft_catalog::PhotoId(1), name.clone(), None, None, &guard, Ok(made(file))).unwrap();
        let result = &placer.out[0];
        assert!(result["error"].is_string(), "{conflict:?} must report the filesystem error");
        assert_eq!(result["file"].as_str().map(std::path::Path::new), Some(target.as_path()), "{conflict:?} must try the requested file");
    }
    assert_eq!(std::fs::read_dir(&*dir).unwrap().count(), 0);
}

/// A photo whose sidecar fails after its image was written keeps its names: the batch goes on, and a later photo of
/// the same name is numbered instead of replacing that image.
#[test]
fn a_photo_whose_sidecar_fails_is_not_replaced_by_a_later_one() {
    let guard = crate::originals::OriginalGuard::default();
    for conflict in [Conflict::Overwrite, Conflict::Skip, Conflict::Unique] {
        let o = ExportOptions { conflict, ..Default::default() };
        let to = Destination { dir: "out".into(), exact: None };
        let mut written = Vec::new();
        let mut sidecar_failed = false;
        let mut write = |p: &str, _: &[u8]| {
            if p.ends_with(".xmp") && !sidecar_failed {
                sidecar_failed = true;
                return Err("the disk said no".to_string());
            }
            written.push(p.to_string());
            Ok(())
        };
        let mut placer = Placer::new(&o, &to, &mut write, Disk::with_exists(&|_| false), false);
        for i in [1, 2] {
            let e = image_with_sidecars(vec![("xmp", b"edits".to_vec())]);
            placer.place(lightcraft_catalog::PhotoId(i), "image.jpg".into(), None, None, &guard, Ok(made(e))).unwrap();
        }
        let out = std::mem::take(&mut placer.out);
        drop(placer);
        assert!(out[0].get("error").is_some() && out[1].get("path").is_some(), "{conflict:?}: {out:?}");
        assert_eq!(written, ["out/image.jpg", "out/image-2.jpg", "out/image-2.xmp"], "{conflict:?}");
    }
}

/// With Overwrite, a name already on disk is still written over, and with Skip it is still
/// skipped: the batch's own names don't change the policy for files that were there before.
#[test]
fn the_conflict_policy_still_applies_to_files_already_on_disk() {
    let guard = crate::originals::OriginalGuard::default();
    let exported = || Exported {
        file_name: "a.jpg".into(),
        bytes: b"new".to_vec(),
        width: 1,
        height: 1,
        sidecars: Vec::new(),
        gpu_fallback: None,
        location_removed: None,
        limit_quality: None,
        from_proxy: false,
        transparency_warning: None,
        exposure_warning: None,
    };
    for (conflict, want) in [(Conflict::Overwrite, Some("out/a.jpg")), (Conflict::Skip, None), (Conflict::Unique, Some("out/a-2.jpg"))] {
        let o = ExportOptions { conflict, ..Default::default() };
        let to = Destination { dir: "out".into(), exact: None };
        let mut written = Vec::new();
        let mut write = |p: &str, _: &[u8]| {
            written.push(p.to_string());
            Ok(())
        };
        let exists = |p: &str| p == "out/a.jpg";
        let mut placer = Placer::new(&o, &to, &mut write, Disk::with_exists(&exists), false);
        placer.place(lightcraft_catalog::PhotoId(1), "a.jpg".into(), None, None, &guard, Ok(made(exported()))).unwrap();
        drop(placer);
        assert_eq!(written.first().map(String::as_str), want, "{conflict:?}");
    }
}

/// Export `batch` (name, bytes) into `out` on a fake disk that holds `before` and tells letter case and Unicode forms
/// apart or not (`blind`, as APFS: `Café` composed and decomposed are one name); the disk afterwards, sorted, and
/// whether any photo was skipped or failed.
fn export_on_disk(blind: bool, before: &[(&str, &[u8])], batch: &[(&str, &[u8])], conflict: Conflict) -> (Vec<(String, Vec<u8>)>, bool) {
    use unicode_normalization::UnicodeNormalization;
    let guard = crate::originals::OriginalGuard::default();
    let fold = |a: &str| a.nfd().collect::<String>().to_lowercase();
    let same = |a: &str, b: &str| if blind { fold(a) == fold(b) } else { a == b };
    let o = ExportOptions { conflict, ..Default::default() };
    let to = Destination { dir: "out".into(), exact: None };
    let disk = std::cell::RefCell::new(before.iter().map(|(p, b)| (p.to_string(), b.to_vec())).collect::<Vec<_>>());
    let mut write = |p: &str, b: &[u8]| {
        let mut d = disk.borrow_mut();
        d.retain(|(q, _)| !same(q, p));
        d.push((p.to_string(), b.to_vec()));
        Ok(())
    };
    let exists = |p: &str| disk.borrow().iter().any(|(q, _)| same(q, p));
    let same_file = |a: &str, b: &str| same(a, b) && exists(a);
    let mut placer = Placer::new(&o, &to, &mut write, Disk { publish_new: None, exists: &exists, same_file: &same_file }, false);
    for (i, (name, bytes)) in batch.iter().enumerate() {
        let e = Exported {
            file_name: name.to_string(),
            bytes: bytes.to_vec(),
            width: 1,
            height: 1,
            sidecars: Vec::new(),
            gpu_fallback: None,
            location_removed: None,
            limit_quality: None,
            from_proxy: false,
            transparency_warning: None,
            exposure_warning: None,
        };
        placer.place(lightcraft_catalog::PhotoId(i as u64 + 1), name.to_string(), None, None, &guard, Ok(made(e))).unwrap();
    }
    let missed = placer.out.iter().any(|f| f.get("skipped").is_some() || f.get("error").is_some());
    drop(placer);
    let mut d = disk.into_inner();
    d.sort();
    (d, missed)
}

/// On a disk that doesn't tell letter case apart (macOS, Windows), two photos of one batch whose names differ only
/// in case (titles `Sunset` and `sunset` named `{title}`) are one file: the second gets a number whatever the policy,
/// as for the same name, instead of writing over the first (Overwrite) or being skipped because of it (Skip). Also
/// when the folder already holds the file from an earlier export.
#[test]
fn photos_of_one_batch_whose_names_differ_only_in_case_never_replace_or_skip_each_other() {
    // (also letters that are upper case already and fold to another one: the Kelvin sign, `ϴ`, `ẞ`)
    for (first, second) in [("Sunset.jpg", "sunset.jpg"), ("\u{212a}.jpg", "k.jpg"), ("\u{3f4}.jpg", "\u{3b8}.jpg"), ("\u{1e9e}.jpg", "\u{df}.jpg")] {
        let at = format!("out/{first}");
        for conflict in [Conflict::Overwrite, Conflict::Skip, Conflict::Unique] {
            for before in [&[][..], &[(at.as_str(), &b"old"[..])][..]] {
                // (Skip keeps the file that was there, and the second photo's name in another case is that file)
                if conflict == Conflict::Skip && !before.is_empty() {
                    continue;
                }
                let (disk, missed) = export_on_disk(true, before, &[(first, b"one"), (second, b"two")], conflict);
                let ours = disk.iter().filter(|(_, b)| b.as_slice() != b"old").count();
                assert!(!missed, "{first:?} {conflict:?} {before:?}: {disk:?}");
                assert_eq!(ours, 2, "{first:?} {conflict:?} {before:?}: both photos are on disk: {disk:?}");
            }
        }
    }
}

/// On a disk that tells letter case apart, `Sunset.jpg` and `sunset.jpg` (or `IMG_0001.JPG` and `img_0001.jpg`) are
/// two files: one already in the folder is still overwritten (Overwrite) or kept (Skip), as any file on disk is, and
/// no photo gets a number.
#[test]
fn on_a_case_sensitive_disk_names_that_differ_only_in_case_stay_two_files() {
    for (first, second) in [("Sunset.jpg", "sunset.jpg"), ("IMG_0001.JPG", "img_0001.jpg")] {
        let at = |n: &str| format!("out/{n}");
        for conflict in [Conflict::Overwrite, Conflict::Skip] {
            for before in [&[][..], &[(at(second).as_str(), &b"old"[..])][..]] {
                let (disk, _) = export_on_disk(false, before, &[(first, b"one"), (second, b"two")], conflict);
                let kept = if conflict == Conflict::Skip && !before.is_empty() { b"old".to_vec() } else { b"two".to_vec() };
                let mut want = vec![(at(first), b"one".to_vec()), (at(second), kept)];
                want.sort();
                assert_eq!(disk, want, "{conflict:?} {before:?}");
            }
        }
    }
}

/// A name with an accent comes composed (`é`, U+00E9) or decomposed (`e` and U+0301): names read from macOS often are
/// decomposed, typed titles composed. On a disk that doesn't tell the two forms apart (APFS, HFS+), two photos of one
/// batch whose names differ only so are one file: the second gets a number whatever the policy, as for the same name.
/// Also when the folder already holds the file from an earlier export.
#[test]
fn photos_of_one_batch_whose_names_differ_only_in_unicode_form_never_replace_or_skip_each_other() {
    for (first, second) in [("Caf\u{e9}.jpg", "Cafe\u{301}.jpg"), ("\u{d55c}\u{ac15}.jpg", "\u{1112}\u{1161}\u{11ab}\u{1100}\u{1161}\u{11bc}.jpg")] {
        for conflict in [Conflict::Overwrite, Conflict::Skip, Conflict::Unique] {
            let at = format!("out/{first}");
            for before in [&[][..], &[(at.as_str(), &b"old"[..])][..]] {
                // (Skip keeps the file that was there, and the second photo's name in another form is that file)
                if conflict == Conflict::Skip && !before.is_empty() {
                    continue;
                }
                let (disk, missed) = export_on_disk(true, before, &[(first, b"one"), (second, b"two")], conflict);
                let ours = disk.iter().filter(|(_, b)| b.as_slice() != b"old").count();
                assert!(!missed, "{first:?} {conflict:?} {before:?}: {disk:?}");
                assert_eq!(ours, 2, "{first:?} {conflict:?} {before:?}: both photos are on disk: {disk:?}");
            }
        }
    }
}

/// On a disk that tells Unicode forms apart (most Linux file systems, NTFS), a composed and a decomposed `Café.jpg`
/// are two files: no photo gets a number, and one already in the folder is still overwritten (Overwrite) or kept
/// (Skip).
#[test]
fn on_a_disk_that_tells_unicode_forms_apart_composed_and_decomposed_names_stay_two_files() {
    let (first, second) = ("Caf\u{e9}.jpg", "Cafe\u{301}.jpg");
    let at = |n: &str| format!("out/{n}");
    for conflict in [Conflict::Overwrite, Conflict::Skip] {
        for before in [&[][..], &[(at(second).as_str(), &b"old"[..])][..]] {
            let (disk, _) = export_on_disk(false, before, &[(first, b"one"), (second, b"two")], conflict);
            let kept = if conflict == Conflict::Skip && !before.is_empty() { b"old".to_vec() } else { b"two".to_vec() };
            let mut want = vec![(at(first), b"one".to_vec()), (at(second), kept)];
            want.sort();
            assert_eq!(disk, want, "{conflict:?} {before:?}");
        }
    }
}

/// The same on the disk the tests run on: a composed and a decomposed `Café.jpg` exported twice with Overwrite keep
/// both photos, in two files (APFS on macOS takes the names for one file: fails without the batch telling them
/// apart; a Linux disk that tells them apart: passes either way).
#[test]
fn names_that_differ_only_in_unicode_form_keep_both_photos_on_the_real_disk() {
    names_keep_both_photos_on_the_real_disk("unicode-form", "Caf\u{e9}.jpg", "Cafe\u{301}.jpg");
}

/// The same on the disk the tests run on, whichever kind it is (APFS on macOS doesn't tell case apart, most Linux
/// file systems do): two exports of `Sunset.jpg` and `sunset.jpg` (or Greek `Φως.jpg` and `ΦΩΣ.jpg`, whose lower
/// case differs in the final sigma, or the Kelvin sign and `k`, whose upper case differs) with Overwrite keep both
/// photos, in two files.
#[test]
fn names_that_differ_only_in_case_keep_both_photos_on_the_real_disk() {
    let folds = [("kelvin", "\u{212a}.jpg", "k.jpg"), ("theta", "\u{3f4}.jpg", "\u{3b8}.jpg"), ("sharp-s", "\u{1e9e}.jpg", "\u{df}.jpg")];
    for (tag, first, second) in [("latin", "Sunset.jpg", "sunset.jpg"), ("greek", "Φως.jpg", "ΦΩΣ.jpg")].into_iter().chain(folds) {
        names_keep_both_photos_on_the_real_disk(tag, first, second);
    }
}

fn names_keep_both_photos_on_the_real_disk(tag: &str, first: &str, second: &str) {
    let dir = std::env::temp_dir().join(format!("lc-export-case-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let guard = crate::originals::OriginalGuard::default();
    let o = ExportOptions { conflict: Conflict::Overwrite, ..Default::default() };
    let to = Destination { dir: dir.to_string_lossy().into_owned(), exact: None };
    for round in 0..2 {
        let mut write = crate::export::write_file;
        let mut placer = Placer::new(&o, &to, &mut write, Disk::native(), false);
        for (i, (name, bytes)) in [(first, b"one"), (second, b"two")].into_iter().enumerate() {
            let e = Exported {
                file_name: name.into(),
                bytes: bytes.to_vec(),
                width: 1,
                height: 1,
                sidecars: Vec::new(),
                gpu_fallback: None,
                location_removed: None,
                limit_quality: None,
                from_proxy: false,
                transparency_warning: None,
                exposure_warning: None,
            };
            placer.place(lightcraft_catalog::PhotoId(i as u64 + 1), name.into(), None, None, &guard, Ok(made(e))).unwrap();
        }
        assert!(placer.out.iter().all(|f| f.get("path").is_some()), "round {round}: {:?}", placer.out);
        drop(placer);
        let mut on_disk: Vec<Vec<u8>> = std::fs::read_dir(&dir).unwrap().map(|f| std::fs::read(f.unwrap().path()).unwrap()).collect();
        on_disk.sort();
        assert_eq!(on_disk, vec![b"one".to_vec(), b"two".to_vec()], "{first} and {second}, round {round}: both photos, in two files");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// What was shot on film is embedded as `lc:` properties. Make, Model and LensModel stay the scanner's unless the
/// export is told to write the film camera there: then they name the film camera and lens, the scanner is kept in
/// `lc:scanCamera` and `lc:scanLens`, and reading the file back puts the scanner back as the photo's camera.
#[test]
fn film_notes_are_embedded_and_the_film_camera_replaces_the_scanner_only_when_asked() {
    use lightcraft_catalog::{Catalog, Photo, PhotoId, Source};
    let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "scan.jpg", "jpeg", 10, 10, "2026-09-30T00:00:00");
    (p.meta.make, p.meta.camera) = ("Epson".into(), "Epson V600".into());
    (p.meta.lens_make, p.meta.lens) = ("Optik".into(), "Scanner lens".into());
    (p.meta.film_stock, p.meta.film_camera, p.meta.film_lens) = ("Portra 400".into(), "Pentax K1000".into(), "SMC 50mm f/2".into());
    let embedded = |o: &ExportOptions| {
        let m = export_metadata(&p, &Catalog::new(), o).unwrap();
        let jpg = encode_with_metadata(&test_image(), o, Some(&m)).unwrap();
        let xmp = lightcraft_meta::embedded(&jpg).xmp.expect("an XMP packet");
        (lightcraft_meta::extract(&jpg), lightcraft_meta::parse_xmp(&xmp).unwrap().metadata.film, xmp)
    };

    let (exif, film, _) = embedded(&ExportOptions::default());
    assert_eq!((exif.make.as_deref(), exif.model.as_deref(), exif.lens_model.as_deref()), (Some("Epson"), Some("V600"), Some("Scanner lens")));
    assert_eq!(
        (film.stock.as_deref(), film.camera.as_deref(), film.lens.as_deref()),
        (Some("Portra 400"), Some("Pentax K1000"), Some("SMC 50mm f/2"))
    );
    assert_eq!((film.scan_camera, film.scan_lens), (None, None));

    let no_camera = ExportOptions { metadata: MetadataPolicy::AllExceptCamera, ..Default::default() };
    let (_, film, _) = embedded(&no_camera);
    assert_eq!((film.stock.as_deref(), film.camera, film.lens), (Some("Portra 400"), None, None), "the stock is not camera identity");

    let as_exif = ExportOptions { film_camera_as_exif: true, ..Default::default() };
    let (exif, film, xmp) = embedded(&as_exif);
    assert_eq!((exif.make, exif.model.as_deref(), exif.lens_model.as_deref()), (None, Some("Pentax K1000"), Some("SMC 50mm f/2")));
    assert_eq!((film.scan_camera.as_deref(), film.scan_lens.as_deref()), (Some("Epson V600"), Some("Scanner lens")));
    // the option does nothing under a policy that leaves the camera out
    let (exif, _, _) = embedded(&ExportOptions { film_camera_as_exif: true, ..no_camera });
    assert_eq!(exif.model, None);

    // read back, as an import does: the file's Exif now says Pentax K1000, the packet says what it replaced
    let mut back = Photo::new(PhotoId(2), Source::Demo { scene: 0 }, "scan.jpg", "jpeg", 10, 10, "2026-09-30T00:00:00");
    (back.meta.camera, back.meta.lens) = ("Pentax K1000".into(), "SMC 50mm f/2".into());
    let sc = crate::sidecar::parse_sidecar(&xmp, crate::crs::Target::Rendered).unwrap();
    crate::sidecar::merge_into(&mut back, &sc, &[], "now");
    assert_eq!((back.meta.make.as_str(), back.meta.camera.as_str()), ("Epson", "Epson V600"), "camera and its make come back as they were");
    assert_eq!((back.meta.lens_make.as_str(), back.meta.lens.as_str()), ("Optik", "Scanner lens"));
    assert_eq!((back.meta.film_camera.as_str(), back.meta.film_stock.as_str()), ("Pentax K1000", "Portra 400"));

    // a scanner field that was blank stays blank on re-import, and a lens maker comes back without a lens name
    for (camera, lens_make, lens) in [("", "", ""), ("Epson V600", "Optik", "")] {
        let mut q = p.clone();
        q.meta.camera = camera.into();
        q.meta.make = if camera.is_empty() { String::new() } else { "Epson".into() };
        (q.meta.lens_make, q.meta.lens) = (lens_make.into(), lens.into());
        let m = export_metadata(&q, &Catalog::new(), &as_exif).unwrap();
        let jpg = encode_with_metadata(&test_image(), &as_exif, Some(&m)).unwrap();
        let xmp = lightcraft_meta::embedded(&jpg).xmp.expect("an XMP packet");
        let mut back = Photo::new(PhotoId(3), Source::Demo { scene: 0 }, "scan.jpg", "jpeg", 10, 10, "2026-09-30T00:00:00");
        (back.meta.camera, back.meta.lens) = ("Pentax K1000".into(), "SMC 50mm f/2".into());
        let sc = crate::sidecar::parse_sidecar(&xmp, crate::crs::Target::Rendered).unwrap();
        crate::sidecar::merge_into(&mut back, &sc, &[], "now");
        assert_eq!((back.meta.camera.as_str(), back.meta.make.as_str()), (camera, q.meta.make.as_str()), "camera {camera:?}");
        assert_eq!((back.meta.lens_make.as_str(), back.meta.lens.as_str()), (lens_make, lens), "lens {lens:?}");
    }
}

/// `filmCameraAsExif` is a stored export option: off unless given, and refused when it is not a boolean.
#[test]
fn film_camera_as_exif_is_an_off_by_default_boolean_option() {
    assert!(!ExportOptions::from_json(&json!({})).film_camera_as_exif);
    assert!(ExportOptions::from_json(&json!({"filmCameraAsExif": true})).film_camera_as_exif);
    assert!(ExportOptions::from_params(&json!({"filmCameraAsExif": "yes"})).is_err());
}

/// `filmCameraAsExif` replaces the scanner in Exif only where the file keeps it in XMP: an AVIF has no XMP, so its Exif
/// keeps the scanner's Make and Model, while a JPEG gets the film camera.
#[test]
fn film_camera_as_exif_keeps_the_scanner_in_a_format_without_xmp() {
    use lightcraft_catalog::{Catalog, Photo, PhotoId, Source};
    let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "scan.jpg", "jpeg", 10, 10, "2026-09-30T00:00:00");
    (p.meta.make, p.meta.camera) = ("Epson".into(), "Epson V600".into());
    (p.meta.film_camera, p.meta.film_lens) = ("Pentax K1000".into(), "SMC 50mm f/2".into());
    let exif_of = |format| {
        let o = ExportOptions { format, film_camera_as_exif: true, ..Default::default() };
        let m = export_metadata(&p, &Catalog::new(), &o).unwrap();
        let file = encode_with_metadata(&test_image(), &o, Some(&m)).unwrap();
        lightcraft_meta::extract(&file)
    };
    let avif = exif_of(ExportFormat::Avif);
    assert_eq!((avif.make.as_deref(), avif.model.as_deref()), (Some("Epson"), Some("V600")));
    let jpeg = exif_of(ExportFormat::Jpeg);
    assert_eq!((jpeg.make, jpeg.model.as_deref()), (None, Some("Pentax K1000")));
}

#[test]
fn late_export_collisions_preserve_the_winner_and_keep_the_group_together() {
    let dir = std::env::temp_dir().join(format!("lc-late-export-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let guard = crate::originals::OriginalGuard::default();
    for (ext, fallback) in [("jpg", false), ("xmp", false), ("jpg", true)] {
        let _no_links = fallback.then(lightcraft_catalog::safe_file::without_hard_links);
        let main = dir.join(format!("race-{ext}-{fallback}.jpg"));
        let winner = main.with_extension(ext);
        let to = Destination { dir: String::new(), exact: Some(main.to_string_lossy().into_owned()) };
        for conflict in [Conflict::Skip, Conflict::Unique] {
            let o = ExportOptions { conflict, ..Default::default() };
            // The competing file exists at publication but was missing at the probe.
            std::fs::write(&winner, b"winner").unwrap();
            let disk = Disk { exists: &|_| false, ..Disk::native() };
            let mut write = crate::export::write_file;
            let mut placer = Placer::new(&o, &to, &mut write, disk, true);
            let e = Exported {
                file_name: "image.jpg".into(),
                bytes: b"image".to_vec(),
                width: 1,
                height: 1,
                sidecars: vec![("xmp", b"edits".to_vec())],
                gpu_fallback: None,
                location_removed: None,
                limit_quality: None,
                from_proxy: false,
                transparency_warning: None,
                exposure_warning: None,
            };
            placer.place(lightcraft_catalog::PhotoId(1), "image.jpg".into(), None, None, &guard, Ok(made(e))).unwrap();
            assert_eq!(std::fs::read(&winner).unwrap(), b"winner");
            assert!(!main.with_extension(if ext == "jpg" { "xmp" } else { "jpg" }).exists());
            if conflict == Conflict::Skip {
                assert_eq!(placer.out[0]["skipped"], main.to_string_lossy().as_ref());
            } else {
                let renamed = dir.join(format!("race-{ext}-{fallback}-2.jpg"));
                assert_eq!(std::fs::read(&renamed).unwrap(), b"image");
                assert_eq!(std::fs::read(renamed.with_extension("xmp")).unwrap(), b"edits");
            }
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

fn image_with_sidecars(sidecars: Vec<(&'static str, Vec<u8>)>) -> Exported {
    Exported {
        file_name: "image.jpg".into(),
        bytes: b"image".to_vec(),
        width: 1,
        height: 1,
        sidecars,
        gpu_fallback: None,
        location_removed: None,
        limit_quality: None,
        from_proxy: false,
        transparency_warning: None,
        exposure_warning: None,
    }
}

/// The XMP is published, another writer wins the image name, and the rollback can't remove the XMP: the failure
/// names the XMP left behind and is no collision, so Skip doesn't report a clean skip and Unique doesn't go on to a
/// numbered name.
#[test]
fn an_incomplete_rollback_is_reported_with_the_file_left_behind() {
    use lightcraft_catalog::safe_file::{IncompleteRollback, fail_rollback_removals, write_new_group};
    let dir = std::env::temp_dir().join(format!("lc-export-rollback-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let (image, xmp) = (dir.join("direct.jpg"), dir.join("direct.xmp"));
    std::fs::write(&image, b"winner").unwrap();
    let err = {
        let _stuck = fail_rollback_removals();
        write_new_group(&[(&xmp, b"edits"), (&image, b"image")]).unwrap_err()
    };
    assert_ne!(err.kind(), std::io::ErrorKind::AlreadyExists, "{err}");
    let rollback = err.get_ref().and_then(|e| e.downcast_ref::<IncompleteRollback>()).unwrap_or_else(|| panic!("{err}"));
    assert_eq!(rollback.remaining.iter().map(|(p, _)| p).collect::<Vec<_>>(), [&xmp]);
    assert_eq!(rollback.cause.kind(), std::io::ErrorKind::AlreadyExists);

    let guard = crate::originals::OriginalGuard::default();
    for conflict in [Conflict::Skip, Conflict::Unique] {
        let main = dir.join(format!("race-{conflict:?}.jpg"));
        let xmp = main.with_extension("xmp");
        let to = Destination { dir: String::new(), exact: Some(main.to_string_lossy().into_owned()) };
        let o = ExportOptions { conflict, ..Default::default() };
        // The competing image exists at publication but was missing at the probe.
        std::fs::write(&main, b"winner").unwrap();
        let disk = Disk { exists: &|_| false, ..Disk::native() };
        let mut write = crate::export::write_file;
        let mut placer = Placer::new(&o, &to, &mut write, disk, false);
        {
            let _stuck = fail_rollback_removals();
            let e = image_with_sidecars(vec![("xmp", b"edits".to_vec())]);
            placer.place(lightcraft_catalog::PhotoId(1), "image.jpg".into(), None, None, &guard, Ok(made(e))).unwrap();
        }
        assert_eq!(placer.out.len(), 1, "{conflict:?}: {:?}", placer.out);
        let entry = &placer.out[0];
        assert!(entry.get("skipped").is_none() && entry.get("path").is_none(), "{conflict:?}: {entry}");
        let error = entry["error"].as_str().unwrap_or_else(|| panic!("{conflict:?}: no error in {entry}"));
        assert!(error.contains(xmp.to_string_lossy().as_ref()), "{conflict:?}: {error}");
        assert_eq!(std::fs::read(&main).unwrap(), b"winner");
        assert_eq!(std::fs::read(&xmp).unwrap(), b"edits", "{conflict:?}: the XMP the rollback could not remove");
        assert!(!dir.join(format!("race-{conflict:?}-2.jpg")).exists(), "{conflict:?}: went on to a numbered name");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// A single file on a destination that supplies no file ID (with hard links or without): a free name is written under
/// Unique and Skip, and a name taken after the probe is neither replaced nor removed — Skip skips it, Unique moves on —
/// and no temp file stays behind.
#[test]
fn a_single_export_without_file_ids_publishes_without_replacing_anything() {
    use lightcraft_catalog::safe_file::{without_file_ids, without_hard_links};
    let dir = std::env::temp_dir().join(format!("lc-export-no-file-id-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let guard = crate::originals::OriginalGuard::default();
    let _no_ids = without_file_ids();
    for fallback in [false, true] {
        let _no_links = fallback.then(without_hard_links);
        for conflict in [Conflict::Skip, Conflict::Unique] {
            let o = ExportOptions { conflict, ..Default::default() };
            let (free, taken) = (dir.join(format!("free-{fallback}-{conflict:?}.jpg")), dir.join(format!("taken-{fallback}-{conflict:?}.jpg")));
            std::fs::write(&taken, b"theirs").unwrap();
            for target in [&free, &taken] {
                let to = Destination { dir: String::new(), exact: Some(target.to_string_lossy().into_owned()) };
                // The taken name looks free at the probe, as when another writer creates it meanwhile.
                let disk = Disk { exists: &|_| false, ..Disk::native() };
                let mut write = crate::export::write_file;
                let mut placer = Placer::new(&o, &to, &mut write, disk, true);
                placer
                    .place(lightcraft_catalog::PhotoId(1), "image.jpg".into(), None, None, &guard, Ok(made(image_with_sidecars(Vec::new()))))
                    .unwrap();
                let entry = &placer.out[0];
                if target == &free {
                    assert_eq!(entry["path"], free.to_string_lossy().as_ref(), "{fallback} {conflict:?}: {entry}");
                } else if conflict == Conflict::Skip {
                    assert_eq!(entry["skipped"], taken.to_string_lossy().as_ref(), "{fallback} {conflict:?}: {entry}");
                } else {
                    let renamed = dir.join(format!("taken-{fallback}-{conflict:?}-2.jpg"));
                    assert_eq!(entry["path"], renamed.to_string_lossy().as_ref(), "{fallback} {conflict:?}: {entry}");
                    assert_eq!(std::fs::read(&renamed).unwrap(), b"image");
                }
            }
            assert_eq!(std::fs::read(&free).unwrap(), b"image", "{fallback} {conflict:?}");
            assert_eq!(std::fs::read(&taken).unwrap(), b"theirs", "{fallback} {conflict:?}: the taken name was replaced");
        }
    }
    let left: Vec<_> =
        std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with('.')).collect();
    assert!(left.is_empty(), "temp files left: {left:?}");
    let _ = std::fs::remove_dir_all(dir);
}
