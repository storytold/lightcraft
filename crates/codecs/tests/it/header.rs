//! `read_header` (import probes) agrees with a decode on dimensions and orientation, refuses what a
//! decode refuses (truncated files included), and returns errors — never panics — on hostile input.

use lightcraft_codecs::exif::minimal_exif;
use lightcraft_codecs::*;
use lightcraft_raster::Rgba8;

fn pixels(w: usize, h: usize) -> Rgba8 {
    Rgba8::from_fn(w, h, |x, y| [(x * 37 % 256) as u8, (y * 53 % 256) as u8, ((x ^ y) * 9 % 256) as u8, (128 + x % 100) as u8])
}

fn meta(exif: &Option<Vec<u8>>) -> EncodeMeta<'_> {
    EncodeMeta { exif: exif.as_deref(), xmp: Some("<x/>"), ..Default::default() }
}

/// A TIFF with an Orientation tag (`encode_tiff` writes none), via `craft-tiff`.
fn tiff_oriented(img: &Rgba8, orientation: u16) -> Vec<u8> {
    let rgb: Vec<u8> = img.data.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
    let mut ifd = craft_tiff::IfdBuilder::new()
        .with(craft_tiff::tags::IMAGE_WIDTH, craft_tiff::Value::Long(vec![img.width as u32]))
        .with(craft_tiff::tags::IMAGE_LENGTH, craft_tiff::Value::Long(vec![img.height as u32]))
        .with(craft_tiff::tags::BITS_PER_SAMPLE, craft_tiff::Value::Short(vec![8, 8, 8]))
        .with(craft_tiff::tags::COMPRESSION, craft_tiff::Value::Short(vec![1]))
        .with(craft_tiff::tags::PHOTOMETRIC, craft_tiff::Value::Short(vec![2]))
        .with(craft_tiff::tags::SAMPLES_PER_PIXEL, craft_tiff::Value::Short(vec![3]))
        .with(craft_tiff::tags::PLANAR_CONFIGURATION, craft_tiff::Value::Short(vec![1]))
        .with(craft_tiff::tags::ORIENTATION, craft_tiff::Value::Short(vec![orientation]));
    ifd.set_image(craft_tiff::ImageData::Strips { rows_per_strip: img.height as u32, strips: vec![rgb] });
    craft_tiff::TiffWriter::new(craft_tiff::ByteOrder::Little, false).write(&[ifd]).unwrap()
}

/// A minimal 8-bit RGB PSD (raw or PackBits-literal merged data) with an EXIF resource.
fn psd(w: usize, h: usize, orientation: Option<u16>, rle: bool) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(b"8BPS");
    b.extend_from_slice(&1u16.to_be_bytes());
    b.extend_from_slice(&[0; 6]);
    b.extend_from_slice(&3u16.to_be_bytes());
    b.extend_from_slice(&(h as u32).to_be_bytes());
    b.extend_from_slice(&(w as u32).to_be_bytes());
    b.extend_from_slice(&8u16.to_be_bytes());
    b.extend_from_slice(&3u16.to_be_bytes());
    b.extend_from_slice(&0u32.to_be_bytes()); // colour mode data
    let mut res = Vec::new();
    if let Some(o) = orientation {
        let exif = minimal_exif(o);
        res.extend_from_slice(b"8BIM");
        res.extend_from_slice(&1058u16.to_be_bytes());
        res.extend_from_slice(&[0, 0]); // empty pascal name, padded
        res.extend_from_slice(&(exif.len() as u32).to_be_bytes());
        res.extend_from_slice(&exif);
        if exif.len() % 2 == 1 {
            res.push(0);
        }
    }
    b.extend_from_slice(&(res.len() as u32).to_be_bytes());
    b.extend_from_slice(&res);
    b.extend_from_slice(&0u32.to_be_bytes()); // layer and mask info
    b.extend_from_slice(&(rle as u16).to_be_bytes());
    let plane = |c: usize| (0..w * h).map(move |i| ((i * (c + 3) * 11) % 256) as u8);
    if rle {
        // every row as literal runs of at most 128 bytes (PackBits' longest)
        let row_len = w + w.div_ceil(128);
        for _ in 0..3 * h {
            b.extend_from_slice(&(row_len as u16).to_be_bytes());
        }
        for c in 0..3 {
            let p: Vec<u8> = plane(c).collect();
            for row in p.chunks(w) {
                for run in row.chunks(128) {
                    b.push(run.len() as u8 - 1);
                    b.extend_from_slice(run);
                }
            }
        }
    } else {
        for c in 0..3 {
            b.extend(plane(c));
        }
    }
    b
}

/// Generated files of every format with a header reader, plus a fallback one (BMP via `image`).
fn fixtures(w: usize, h: usize) -> Vec<(String, Vec<u8>)> {
    let img = pixels(w, h);
    let e = EncodeImage::rgba8(&img);
    let rgb: Vec<u8> = img.data.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
    let rgb_e = EncodeImage::new(w as u32, h as u32, 3, Samples::U8(&rgb));
    let u16s: Vec<u16> = (0..w * h * 3).map(|i| (i * 331) as u16).collect();
    let mut out = Vec::new();
    for o in [None, Some(1), Some(6), Some(8)] {
        let exif = o.map(minimal_exif);
        let tag = format!("o{}", o.unwrap_or(0));
        out.push((format!("jpeg 420 {tag}"), encode_jpeg(&rgb_e, 85, ChromaSubsampling::S420, &meta(&exif)).unwrap()));
        out.push((format!("jpeg 444 {tag}"), encode_jpeg(&rgb_e, 85, ChromaSubsampling::S444, &meta(&exif)).unwrap()));
        out.push((format!("png rgba {tag}"), encode_png(&e, &meta(&exif)).unwrap()));
        out.push((format!("png 16-bit {tag}"), encode_png(&EncodeImage::new(w as u32, h as u32, 3, Samples::U16(&u16s)), &meta(&exif)).unwrap()));
        out.push((format!("webp {tag}"), encode_webp_lossless(&e, &meta(&exif)).unwrap()));
        out.push((format!("psd {tag}"), psd(w, h, o, false)));
        out.push((format!("psd rle {tag}"), psd(w, h, o, true)));
        out.push((format!("tiff {tag}"), tiff_oriented(&img, o.unwrap_or(1))));
    }
    out.push(("tiff lzw".into(), encode_tiff(&e, TiffCompression::Lzw, &EncodeMeta::default()).unwrap()));
    out.push(("tiff packbits".into(), encode_tiff(&e, TiffCompression::PackBits, &EncodeMeta::default()).unwrap()));
    let bmp_img = craft_image_codecs::Image::from_u8(w as u32, h as u32, craft_image_codecs::ChannelLayout::Rgb, rgb).unwrap();
    let bmp = craft_image_codecs::encode(&bmp_img, craft_image_codecs::Format::Bmp, &craft_image_codecs::EncodeOptions::default()).unwrap();
    out.push(("bmp".into(), bmp));
    out
}

/// What the import probe learnt before it read headers: a small decode.
fn decoded(bytes: &[u8]) -> Result<Header> {
    let d = decode(bytes, DecodeOptions::fit(64, 64))?;
    Ok(Header { format: d.format, width: d.source_width, height: d.source_height, orientation: d.orientation })
}

#[test]
fn header_matches_decode() {
    for (w, h) in [(160, 96), (96, 160), (7, 5)] {
        for (name, bytes) in fixtures(w, h) {
            let header = read_header(&bytes).unwrap_or_else(|e| panic!("{name} {w}×{h}: {e}"));
            assert_eq!(header, decoded(&bytes).unwrap(), "{name} {w}×{h}");
            assert_eq!((header.width, header.height), (w as u32, h as u32), "{name}");
        }
    }
    let o = |name: &str| fixtures(16, 8).into_iter().find(|f| f.0 == name).map(|f| read_header(&f.1).unwrap().orientation).unwrap();
    assert_eq!((o("jpeg 420 o6"), o("png rgba o8"), o("webp o6"), o("psd o8"), o("tiff o6"), o("jpeg 444 o0")), (6, 8, 6, 8, 6, 1));
}

/// The header probe's colour/compression policy is unchanged by the Clippy repair (#4264).
/// These are header-only fixtures, not compressed image streams for the decoder.
#[test]
fn tiff_header_colour_and_compression_policy() {
    for photometric in [0, 1, 2, 3, 4, 5, 6, 8, u16::MAX] {
        for compression in [1, 4, 5, 6, 7, 8, 32773, 32946, u16::MAX] {
            let mut ifd = craft_tiff::IfdBuilder::new()
                .with(craft_tiff::tags::IMAGE_WIDTH, craft_tiff::Value::Long(vec![1]))
                .with(craft_tiff::tags::IMAGE_LENGTH, craft_tiff::Value::Long(vec![1]))
                .with(craft_tiff::tags::BITS_PER_SAMPLE, craft_tiff::Value::Short(vec![8, 8, 8]))
                .with(craft_tiff::tags::SAMPLES_PER_PIXEL, craft_tiff::Value::Short(vec![3]))
                .with(craft_tiff::tags::COMPRESSION, craft_tiff::Value::Short(vec![compression]))
                .with(craft_tiff::tags::PHOTOMETRIC, craft_tiff::Value::Short(vec![photometric]));
            ifd.set_image(craft_tiff::ImageData::Strips { rows_per_strip: 1, strips: vec![vec![0; 3]] });
            let bytes = craft_tiff::TiffWriter::new(craft_tiff::ByteOrder::Little, false).write(&[ifd]).unwrap();
            let accepted = match photometric {
                0 | 1 | 2 | 3 | 5 => [1, 4, 5, 7, 8, 32773, 32946].contains(&compression),
                6 => compression == 7, // YCbCr is supported only with JPEG compression.
                _ => false,
            };
            assert_eq!(read_header(&bytes).is_ok(), accepted, "photometric={photometric}, compression={compression}");
        }
    }
}

/// Whenever the decode the probe used to run accepts a file (here: every cut of every fixture),
/// the header agrees with it: reading headers never refuses a file that decodes. The reverse
/// is checked for truncation, which the header readers detect.
#[test]
fn truncated_files_agree_with_decode() {
    // 160 px wide: large JPEGs take the DCT-scaled (strict) decode path the probe took for photos
    for (name, bytes) in fixtures(160, 96) {
        let n = bytes.len();
        let mut cuts: Vec<usize> = (0..100).map(|i| n * i / 100).collect();
        cuts.extend(n.saturating_sub(64)..n);
        for cut in cuts {
            let part = &bytes[..cut];
            if let Ok(d) = decoded(part) {
                assert_eq!(read_header(part).ok(), Some(d), "{name} cut at {cut}/{n}");
            }
        }
        for cut in [n / 4, n / 2, n * 9 / 10] {
            assert!(read_header(&bytes[..cut]).is_err(), "{name}: cut at {cut}/{n} accepted");
        }
    }
}

#[test]
fn truncation_details() {
    let f = fixtures(160, 96);
    let get = |name: &str| f.iter().find(|x| x.0 == name).map(|x| x.1.clone()).unwrap();
    let jpeg = get("jpeg 420 o6");
    assert!(read_header(&jpeg[..jpeg.len() - 2]).is_err(), "a JPEG without its EOI is truncated");
    let mut trailing = jpeg.clone();
    trailing.extend_from_slice(&[0; 100]);
    assert_eq!(read_header(&trailing).unwrap().orientation, 6, "bytes after the EOI are fine");
    let png = get("png rgba o6");
    assert!(read_header(&png[..png.len() - 2]).is_ok(), "a damaged IEND is ignored, as by a decode");
    assert!(read_header(&png[..png.len() - 12]).is_err(), "nothing after the image data: truncated");
}

/// A Samsung SEF trailer as the end of `image`: one `Panorama_Shot_Info` data block, then the
/// `SEFH` directory with one entry (type 0x08E0) whose offset counts back from `SEFH` by `back`,
/// the directory's length and `SEFT`.
fn with_sef_trailer(image: &[u8], back: u32, magic: &[u8; 4]) -> Vec<u8> {
    // marker-like bytes: both decoders refuse them as a second frame header after the scan
    sef_file(image, back, magic, 0x08E0, &[0xFF, 0xC0, 0, 0x11, 0xFF, 0xDA, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12], None)
}

/// [`with_sef_trailer`] with the entry's type, the block's data after its name, and the length
/// the entry gives (`None`: the block's own).
fn sef_file(image: &[u8], back: u32, magic: &[u8; 4], kind: u16, data: &[u8], len: Option<u32>) -> Vec<u8> {
    let mut b = image.to_vec();
    let mut block = vec![0, 0, 0xE0, 0x08];
    block.extend_from_slice(&18u32.to_le_bytes());
    block.extend_from_slice(b"Panorama_Shot_Info");
    block.extend_from_slice(data);
    b.extend_from_slice(&block);
    let mut dir = magic.to_vec();
    dir.extend_from_slice(&106u32.to_le_bytes());
    dir.extend_from_slice(&1u32.to_le_bytes());
    dir.extend_from_slice(&[0, 0]);
    dir.extend_from_slice(&kind.to_le_bytes());
    dir.extend_from_slice(&back.to_le_bytes());
    dir.extend_from_slice(&len.unwrap_or(block.len() as u32).to_le_bytes());
    let len = dir.len() as u32;
    b.extend_from_slice(&dir);
    b.extend_from_slice(&len.to_le_bytes());
    b.extend_from_slice(b"SEFT");
    b
}

/// Issue #3350: a Samsung panorama has no EOI; its scan data runs into the SEF trailer. It reads
/// and decodes (both decoders: zune-jpeg in full, jpeg-decoder DCT-scaled) as the image before the
/// trailer, and a file cut short with no trailer, or with a broken one, is still truncated.
#[test]
fn samsung_sef_trailer_without_eoi() {
    let jpeg = fixtures(160, 96).into_iter().find(|x| x.0 == "jpeg 420 o6").map(|x| x.1).unwrap();
    let scan = &jpeg[..jpeg.len() - 2];
    let block = 4 + 4 + 18 + 18;
    let pano = with_sef_trailer(scan, block, b"SEFH");
    let header = read_header(&pano).unwrap();
    assert_eq!((header.width, header.height, header.orientation), (160, 96, 6));
    let full = decode(&pano, DecodeOptions::default()).unwrap();
    assert_eq!((full.source_width, full.source_height), (160, 96));
    let reference = decode(&jpeg, DecodeOptions::default()).unwrap();
    assert_eq!(full.image.data, reference.image.data, "the same pixels as the file with its EOI");
    let small = decode(&pano, DecodeOptions::fit(32, 32)).unwrap();
    assert_eq!((small.source_width, small.source_height), (160, 96));
    // the fast display decode too, scaled (where the trailer after the scan used to fail it)
    let (fit, _) = lightcraft_codecs::decode_jpeg_srgb8_fit(&pano, 32, 32).unwrap().unwrap();
    let (fit_ref, _) = lightcraft_codecs::decode_jpeg_srgb8_fit(&jpeg, 32, 32).unwrap().unwrap();
    assert_eq!((fit.width, fit.height, &fit.data), (fit_ref.width, fit_ref.height, &fit_ref.data));
    // an FF D9 inside the SEF data is not the image's end
    let eoi_in_data = sef_file(scan, block, b"SEFH", 0x08E0, &[0xFF, 0xC0, 0, 0x11, 0xFF, 0xD9, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12], None);
    assert_eq!(read_header(&eoi_in_data).unwrap().width, 160);
    let small = decode(&eoi_in_data, DecodeOptions::fit(32, 32)).unwrap();
    assert_eq!((small.source_width, small.source_height), (160, 96));
    // still truncated: no trailer, offsets outside the file or past `SEFH`, no `SEFH`, an empty
    // entry, an entry whose type isn't its block's, a cut before the first scan
    assert!(read_header(scan).is_err());
    assert!(read_header(&with_sef_trailer(scan, u32::MAX, b"SEFH")).is_err());
    assert!(read_header(&with_sef_trailer(scan, block - 1, b"SEFH")).is_err());
    assert!(read_header(&with_sef_trailer(scan, block, b"SEFX")).is_err());
    assert!(read_header(&sef_file(scan, 0, b"SEFH", 0x08E0, &[], Some(0))).is_err());
    assert!(read_header(&sef_file(scan, block, b"SEFH", 0x0A01, &[0; 18], None)).is_err());
    let cut_in_headers = with_sef_trailer(&jpeg[..40], block, b"SEFH");
    assert!(read_header(&cut_in_headers).is_err());
    assert!(decode(&cut_in_headers, DecodeOptions::fit(32, 32)).is_err());
}

/// eXIf after the image data counts, as it does for a decode (which reads the whole file).
#[test]
fn png_exif_after_idat() {
    let img = pixels(9, 4);
    let plain = encode_png(&EncodeImage::rgba8(&img), &EncodeMeta::default()).unwrap();
    let exif = minimal_exif(6);
    let mut chunk = (exif.len() as u32).to_be_bytes().to_vec();
    chunk.extend_from_slice(b"eXIf");
    chunk.extend_from_slice(&exif);
    chunk.extend_from_slice(&[0; 4]); // CRC: not checked by either reader
    let iend = plain.len() - 12;
    let mut b = plain[..iend].to_vec();
    b.extend_from_slice(&chunk);
    b.extend_from_slice(&plain[iend..]);
    assert_eq!(read_header(&b).unwrap().orientation, 6);
}

fn jpeg_segments(sof: u8, w: u16, h: u16, comps: u8) -> Vec<u8> {
    let mut b = vec![0xFF, 0xD8, 0xFF, sof, 0, 8 + 3 * comps as u16 as u8, 8];
    b.extend_from_slice(&h.to_be_bytes());
    b.extend_from_slice(&w.to_be_bytes());
    b.push(comps);
    for c in 0..comps {
        b.extend_from_slice(&[c + 1, 0x11, 0]);
    }
    b.extend_from_slice(&[0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 63, 0]);
    b.extend_from_slice(&[0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD0, 0x56]);
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

fn png_ihdr(w: u32, h: u32, depth: u8, color: u8) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    b.extend_from_slice(&w.to_be_bytes());
    b.extend_from_slice(&h.to_be_bytes());
    b.extend_from_slice(&[depth, color, 0, 0, 0, 0, 0, 0, 0]);
    b
}

fn png_chunk(b: &mut Vec<u8>, kind: &[u8; 4], len: u32, data: &[u8]) {
    b.extend_from_slice(&len.to_be_bytes());
    b.extend_from_slice(kind);
    b.extend_from_slice(data);
    b.extend_from_slice(&[0; 4]);
}

#[test]
fn hostile_headers_are_errors() {
    // a well-formed synthetic JPEG header is read
    assert_eq!(read_header(&jpeg_segments(0xC0, 33, 21, 3)).unwrap(), Header { format: Format::Jpeg, width: 33, height: 21, orientation: 1 });
    let jpeg_bad = [
        jpeg_segments(0xC0, 0, 21, 3),        // zero width
        jpeg_segments(0xC0, 33, 0, 3),        // zero height (DNL)
        jpeg_segments(0xC0, 65535, 65535, 3), // 4.3 Gpx
        jpeg_segments(0xC9, 33, 21, 3),       // arithmetic coding
        jpeg_segments(0xC5, 33, 21, 3),       // hierarchical
        jpeg_segments(0xC0, 33, 21, 2),       // two components
        jpeg_segments(0xC0, 33, 21, 3)[..30].to_vec(),
        vec![0xFF, 0xD8, 0xFF, 0xE1, 0, 0],       // segment length 0
        vec![0xFF, 0xD8, 0xFF, 0xE1, 0xFF, 0xFF], // segment past the end
        vec![0xFF, 0xD8, 0xFF, 0xD9],
    ];
    for (i, b) in jpeg_bad.iter().enumerate() {
        assert!(read_header(b).is_err(), "JPEG case {i}");
    }
    let mut no_sos = jpeg_segments(0xC0, 33, 21, 3);
    no_sos.truncate(2 + 2 + 17);
    no_sos.extend_from_slice(&[0xFF, 0xD9]);
    assert!(read_header(&no_sos).is_err(), "JPEG without a scan");

    let mut ok = png_ihdr(5, 3, 8, 2);
    png_chunk(&mut ok, b"IDAT", 1, &[0]);
    png_chunk(&mut ok, b"IEND", 0, &[]);
    assert_eq!(read_header(&ok).unwrap(), Header { format: Format::Png, width: 5, height: 3, orientation: 1 });
    let png_case = |ihdr: Vec<u8>, chunks: &[(&[u8; 4], u32, &[u8])]| {
        let mut b = ihdr;
        for (k, l, d) in chunks {
            png_chunk(&mut b, k, *l, d);
        }
        b
    };
    let idat: (&[u8; 4], u32, &[u8]) = (b"IDAT", 1, &[0]);
    let iend: (&[u8; 4], u32, &[u8]) = (b"IEND", 0, &[]);
    let png_bad = [
        png_case(png_ihdr(0, 3, 8, 2), &[idat, iend]),
        png_case(png_ihdr(5, 0, 8, 2), &[idat, iend]),
        png_case(png_ihdr(0x8000_0000, 1, 8, 2), &[idat, iend]),
        png_case(png_ihdr(65536, 65536, 8, 2), &[idat, iend]),
        png_case(png_ihdr(5, 3, 4, 2), &[idat, iend]), // RGB at 4 bits
        png_case(png_ihdr(5, 3, 8, 5), &[idat, iend]), // no colour type 5
        png_case(png_ihdr(5, 3, 8, 3), &[idat, iend]), // indexed without PLTE
        png_case(png_ihdr(5, 3, 8, 2), &[iend]),       // no IDAT
        png_case(png_ihdr(5, 3, 8, 2), &[idat]),       // nothing after the image data
        png_case(png_ihdr(5, 3, 8, 2), &[(b"IDAT", 0xFFFF_FFFF, &[0]), iend]),
        png_case(png_ihdr(5, 3, 8, 2), &[(b"tEXt", 0x7FFF_FFFF, &[0]), idat, iend]),
        png_ihdr(5, 3, 8, 2)[..20].to_vec(),
        b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDX\0\0\0\x05\0\0\0\x03\x08\x02\0\0\0".to_vec(),
    ];
    for (i, b) in png_bad.iter().enumerate() {
        assert!(read_header(b).is_err(), "PNG case {i}");
    }

    let tiff = encode_tiff(&EncodeImage::rgba8(&pixels(6, 4)), TiffCompression::None, &EncodeMeta::default()).unwrap();
    let ifd = u32::from_le_bytes([tiff[4], tiff[5], tiff[6], tiff[7]]) as usize;
    let mut tiff_bad = vec![b"II*\0\xff\xff\xff\x7f".to_vec(), b"II*\0\x08\0\0\0".to_vec(), b"II*\0\x04\0\0\0".to_vec()];
    // cut short after the IFD
    assert!(ifd < tiff.len() / 2, "the IFD comes before the image data");
    tiff_bad.push(tiff[..tiff.len() - 10].to_vec());
    for (i, b) in tiff_bad.iter().enumerate() {
        assert!(read_header(b).is_err(), "TIFF case {i}");
    }
    // a strip offset pointing past the end of the file
    let t = |b: &[u8], p: usize| u16::from_le_bytes([b[p], b[p + 1]]);
    let n = t(&tiff, ifd) as usize;
    let mut far = tiff.clone();
    for e in 0..n {
        let p = ifd + 2 + e * 12;
        if t(&far, p) == 273 && t(&far, p + 2) == 4 && u32::from_le_bytes([far[p + 4], far[p + 5], far[p + 6], far[p + 7]]) == 1 {
            far[p + 8..p + 12].copy_from_slice(&0x7FFF_0000u32.to_le_bytes());
        }
    }
    assert_ne!(far, tiff, "the strip offset was found");
    assert!(read_header(&far).is_err(), "strip past the end");

    let webp_bad = [
        b"RIFF\0\0\0\0WEBP".to_vec(),
        b"RIFF\0\0\0\0WEBPVP8L\xff\xff\xff\xff\x2f".to_vec(),
        b"RIFF\0\0\0\0WEBPXXXX\xff\xff\xff\xff".to_vec(),
        b"RIFF\0\0\0\0WEBPVP8 \x04\0\0\0\0\0\0\0".to_vec(),
    ];
    for (i, b) in webp_bad.iter().enumerate() {
        assert!(read_header(b).is_err(), "WebP case {i}");
    }

    let good = psd(4, 3, Some(6), true);
    assert_eq!(read_header(&good).unwrap().orientation, 6);
    let set = |pos: usize, v: &[u8]| {
        let mut b = good.clone();
        b[pos..pos + v.len()].copy_from_slice(v);
        b
    };
    let res_len = u32::from_be_bytes([good[30], good[31], good[32], good[33]]) as usize;
    let compression = 34 + res_len + 4;
    let mut psd_bad = vec![
        set(12, &0u16.to_be_bytes()),           // no channels
        set(12, &57u16.to_be_bytes()),          // too many
        set(12, &2u16.to_be_bytes()),           // too few for RGB
        set(14, &0x7FFF_FFFFu32.to_be_bytes()), // absurd height
        set(18, &0u32.to_be_bytes()),           // zero width
        set(22, &1u16.to_be_bytes()),           // 1-bit
        set(22, &7u16.to_be_bytes()),           // bad depth
        set(24, &9u16.to_be_bytes()),           // Lab
        set(24, &77u16.to_be_bytes()),          // unknown mode
        set(24, &2u16.to_be_bytes()),           // indexed without a palette
        set(compression, &2u16.to_be_bytes()),  // ZIP
        set(26, &0xFFFF_FFFFu32.to_be_bytes()), // colour mode data past the end
        set(30, &0xFFFF_FFF0u32.to_be_bytes()), // resources past the end
    ];
    // a 1 × 2^30 RLE image declared in a tiny file: refused without reading 2^30 row counts
    let mut tall = good.clone();
    tall[14..18].copy_from_slice(&(1u32 << 30).to_be_bytes());
    tall[18..22].copy_from_slice(&1u32.to_be_bytes());
    psd_bad.push(tall);
    psd_bad.push(good[..good.len() - 1].to_vec());
    for (i, b) in psd_bad.iter().enumerate() {
        assert!(read_header(b).is_err(), "PSD case {i}");
    }

    for b in [&b""[..], b"\xFF\xD8\xFF", b"\x89PNG\r\n\x1a\n", b"II*\0", b"MM\0*", b"8BPS\0\x01", b"GIF89a", b"not an image at all"] {
        assert!(read_header(b).is_err(), "{b:?}");
    }
}

/// The same with a few random bytes changed: whenever the decode accepts the damaged file, the
/// header agrees with it (deterministic seed).
#[test]
fn mutated_files_agree_with_decode() {
    let mut s: u64 = 0x1234_5678_9abc_def1;
    let mut rnd = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s
    };
    let (mut decodable, mut disagreements) = (0, Vec::new());
    for (name, bytes) in fixtures(160, 96) {
        for _ in 0..300 {
            let mut b = bytes.clone();
            for _ in 0..1 + rnd() % 3 {
                let i = rnd() as usize % b.len();
                b[i] = rnd() as u8;
            }
            if let Ok(d) = decoded(&b) {
                decodable += 1;
                let h = read_header(&b);
                if h.as_ref().ok() != Some(&d) {
                    disagreements.push(format!("{name}: decode {d:?}, header {h:?}"));
                }
            }
        }
    }
    assert!(decodable > 1000, "{decodable}");
    assert!(disagreements.is_empty(), "{disagreements:#?}");
}

/// An arithmetic-coded JPEG, which import refuses but a decode reads, has its size read for planning the
/// decode's memory; a hierarchical one has none.
#[test]
fn read_size_reads_an_arithmetic_jpeg() {
    for sof in [0xC9, 0xCA] {
        let b = jpeg_segments(sof, 33, 21, 3);
        assert!(read_header(&b).is_err());
        assert_eq!(read_size(&b).unwrap(), (33, 21));
    }
    assert!(read_size(&jpeg_segments(0xC5, 33, 21, 3)).is_err());
}

/// `read_size` gives every format's `read_header` size, and a JPEG XL's from its headers alone (a
/// merge plans its memory with it before decoding; `read_header` decodes a JPEG XL, small): the
/// size a decode reports, also when the file is cut after its headers.
#[test]
fn read_size_reads_a_jpeg_xl_from_its_headers() {
    for (name, bytes) in fixtures(160, 96) {
        let h = read_header(&bytes).unwrap();
        assert_eq!(read_size(&bytes).unwrap(), (h.width, h.height), "{name}");
    }
    for (w, h) in [(160usize, 96usize), (96, 160)] {
        let e = encode_jxl(&EncodeImage::rgba8(&pixels(w, h)), &JxlOptions { lossless: true, ..Default::default() }, &EncodeMeta::default()).unwrap();
        let d = decode(&e, DecodeOptions::default()).unwrap();
        assert_eq!(read_size(&e).unwrap(), (d.source_width, d.source_height), "{w}×{h}");
        assert_eq!(read_size(&e).unwrap(), (w as u32, h as u32));
        assert!(decode(&e[..e.len() / 2], DecodeOptions::default()).is_err());
        assert_eq!(read_size(&e[..e.len() / 2]).ok(), Some((w as u32, h as u32)), "headers alone");
        assert!(read_size(&e[..8]).is_err(), "no headers");
    }
}
