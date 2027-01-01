//! Export end to end: output sizes, original + XMP, DNG.

use serde_json::json;

use crate::Session;
use crate::export::{Destination, ExportFormat, ExportOptions, export_photo};
use crate::tests_xmp::{synthetic_dng_with, synthetic_psb_with_metadata, synthetic_psd_with_metadata, temp_dir};

fn jpeg_with_xmp(metadata: &lightcraft_meta::Metadata) -> Vec<u8> {
    let pixels = [96u8; 12];
    let image = lightcraft_codecs::EncodeImage::new(2, 2, 3, lightcraft_codecs::Samples::U8(&pixels));
    let xmp = lightcraft_meta::write_xmp(metadata, None);
    let encoded = lightcraft_codecs::EncodeMeta { xmp: Some(&xmp), ..Default::default() };
    lightcraft_codecs::encode_jpeg(&image, 90, lightcraft_codecs::ChromaSubsampling::S444, &encoded).unwrap()
}

/// A catalogued clip (a real file is not needed: nothing renders it).
fn add_video(s: &mut Session, name: &str) -> lightcraft_catalog::PhotoId {
    use lightcraft_catalog::{MediaKind, Op, Photo, Source};
    let id = s.catalog.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: format!("/lightcraft-video-export/{name}") }, name, "MP4", 1920, 1080, "2026-05-04T10:00:00");
    p.kind = MediaKind::Video;
    p.duration = Some(84.0);
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

/// A video in a selection does not fail a rendered export batch: it keeps its place with a
/// per-file warning, and every other photo is written.
#[test]
fn a_video_in_an_export_batch_is_skipped_with_a_warning() {
    let mut s = Session::with_demo();
    let still = s.visible()[0];
    let video = add_video(&mut s, "clip.mp4");
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 64}));
    let items = crate::export::prepare_batch(&mut s, &[still, video], &o).unwrap();
    assert_eq!(items.len(), 2, "the clip keeps its place so its warning is reported");
    let to = Destination { dir: "out".into(), exact: None };
    let mut written = 0;
    let mut write = |_: &str, _: &[u8]| {
        written += 1;
        Ok(())
    };
    let files = crate::export::run_batch(items, &o, &to, &mut write, crate::export::Disk::with_exists(&|_| false), true, &mut |_, _| true).unwrap();
    assert_eq!(written, 1, "the still is written, the clip is not");
    let warning = files.iter().find(|f| f.get("warning").is_some()).expect("the clip's warning");
    assert_eq!(warning["file"], "clip.mp4");
    assert!(warning["warning"].as_str().unwrap_or_default().contains("not exported"), "{warning}");
    // one photo alone says why, instead of "no such photo"
    let err = export_photo(&mut s, video, &o, 1).err().expect("a video is not rendered");
    assert!(err.contains("video") && !err.contains("no such photo"), "{err}");
}

/// Native QuickTime GPS is not visible to the generic metadata extractor used for images.
fn video_with_native_gps(mdta: bool) -> Vec<u8> {
    use super::import::{synthetic_mp4, write_test_box};
    let mut bytes = synthetic_mp4(1000, 1000, 640, 360, 0);
    let moov_at = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
    let mut moov = bytes[moov_at + 8..].to_vec();
    let location = b"+37.7749-122.4194/";
    if mdta {
        let key = b"com.apple.quicktime.location.ISO6709";
        let mut keys = vec![0; 4];
        keys.extend_from_slice(&1u32.to_be_bytes());
        write_test_box(&mut keys, b"mdta", key);
        let mut value = vec![0, 0, 0, 1, 0, 0, 0, 0];
        value.extend_from_slice(location);
        let mut data = Vec::new();
        write_test_box(&mut data, b"data", &value);
        let mut ilst = Vec::new();
        write_test_box(&mut ilst, &1u32.to_be_bytes(), &data);
        let mut meta = vec![0; 4];
        write_test_box(&mut meta, b"keys", &keys);
        write_test_box(&mut meta, b"ilst", &ilst);
        write_test_box(&mut moov, b"meta", &meta);
    } else {
        let mut text = (location.len() as u16).to_be_bytes().to_vec();
        text.extend_from_slice(&0u16.to_be_bytes());
        text.extend_from_slice(location);
        let mut udta = Vec::new();
        write_test_box(&mut udta, b"\xa9xyz", &text);
        write_test_box(&mut moov, b"udta", &udta);
    }
    bytes.truncate(moov_at);
    write_test_box(&mut bytes, b"moov", &moov);
    bytes
}

#[test]
fn original_video_location_removal_refuses_native_gps_but_allows_location_free_clips() {
    let dir = temp_dir("video-original-location");
    for (index, bytes) in
        [video_with_native_gps(false), video_with_native_gps(true), super::import::synthetic_mp4(1000, 1000, 640, 360, 0)].into_iter().enumerate()
    {
        let path = dir.join(format!("clip-{index}.mp4"));
        std::fs::write(&path, &bytes).unwrap();
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
        let id = s.catalog.photos().next().unwrap().id;
        if index < 2 {
            assert!(lightcraft_meta::probe_video(&bytes).unwrap().metadata.gps.is_some());
            assert!(lightcraft_meta::try_extract(&bytes).unwrap().gps.is_none(), "generic extraction cannot establish that a clip has no GPS");
            assert!(s.catalog.photo(id).unwrap().meta.gps.is_some());
        }
        let original = ExportOptions::from_json(&json!({"format": "original", "removeLocation": false}));
        assert_eq!(export_photo(&mut s, id, &original, 1).unwrap().bytes, bytes, "unrestricted Original remains byte-for-byte");
        let private = ExportOptions::from_json(&json!({"format": "original", "removeLocation": true}));
        if index == 2 {
            let exported = export_photo(&mut s, id, &private, 1).unwrap();
            assert_eq!(exported.bytes, bytes);
            assert_eq!(
                crate::export::copy_original(path.to_str().unwrap(), dir.join("private.mp4").to_str().unwrap(), true).unwrap(),
                bytes.len() as u64
            );
            continue;
        }
        let error = export_photo(&mut s, id, &private, 1).err().unwrap();
        assert!(error.contains("can't remove embedded GPS") && error.contains("original video"), "{error}");
        let items = crate::export::prepare_batch(&mut s, &[id], &private).unwrap();
        let files = crate::export::run_batch(
            items,
            &private,
            &Destination { dir: "out".into(), exact: None },
            &mut |_, _| panic!("a private video must not be written"),
            crate::export::Disk::with_exists(&|_| false),
            false,
            &mut |_, _| true,
        )
        .unwrap();
        assert!(files[0]["error"].as_str().unwrap().contains("original video"));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A host preflight runs before the sidecars are written: a browser download that would fail its
/// Original check starts no download at all.
#[test]
fn a_streamed_original_preflight_runs_before_its_sidecars() {
    use crate::export::{Conflict, Destination};
    let dir = temp_dir("video-preflight");
    let path = dir.join("clip.mp4");
    std::fs::write(&path, super::import::synthetic_mp4(1000, 1000, 640, 360, 0)).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let o = ExportOptions { format: ExportFormat::Original, naming: "{name}".into(), conflict: Conflict::Overwrite, ..Default::default() };
    let out = dir.join("out");
    let to = Destination { dir: out.to_string_lossy().to_string(), exact: None };
    let items = crate::export::prepare_batch(&mut s, &[id], &o).unwrap();
    let check = |_: &str, _: bool| Err("the original video is still loading".to_string());
    let check: &crate::export::OriginalCheck = &check;
    let error = crate::export::run_batch_with_host(
        items,
        &o,
        &to,
        &mut |_, _| panic!("nothing may be downloaded or written"),
        crate::export::Disk::with_exists(&|_| false),
        true,
        &mut |_, _| true,
        crate::export::HostOriginals { copy: Some(&mut crate::export::copy_original), check: Some(check) },
    )
    .files
    .unwrap_err();
    assert!(error.contains("still loading"), "{error}");
    assert!(!out.join("clip.xmp").exists(), "the sidecar is written only after the check");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The flattened XMP property inventory is bounded: a packet that buries its GPS past the budget
/// must not look location-free to either Original export path, buffered or streaming.
#[test]
fn original_video_location_removal_refuses_a_packet_past_the_property_budget() {
    use super::import::{synthetic_mp4, write_test_box};
    let long = "u".repeat(4000);
    let mut packet = String::from(concat!(
        r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description"#,
        r#" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:exif="http://ns.adobe.com/exif/1.0/" "#
    ));
    for i in 0..400 {
        packet.push_str(&format!("dc:{long}{i}=\"x\" "));
    }
    for i in 0..1100 {
        packet.push_str(&format!("dc:z{i}=\"x\" "));
    }
    packet.push_str(r#"exif:GPSLatitude="37,46.494N" exif:GPSLongitude="122,15.120W"/></rdf:RDF>"#);
    assert!(lightcraft_meta::parse_xmp(&packet).unwrap().metadata.gps.is_none(), "the fixture hides its coordinates");

    let dir = temp_dir("video-original-budget");
    let source = dir.join("clip.mp4");
    let destination = dir.join("destination.mp4");
    let mut bytes = synthetic_mp4(1000, 1000, 640, 360, 0);
    write_test_box(&mut bytes, b"XMP_", packet.as_bytes());
    assert!(lightcraft_meta::try_extract(&bytes).unwrap().gps.is_none(), "the generic extractor cannot see it either");
    std::fs::write(&source, &bytes).unwrap();

    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [source.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let unrestricted = ExportOptions::from_json(&json!({"format": "original", "removeLocation": false}));
    assert_eq!(export_photo(&mut s, id, &unrestricted, 1).unwrap().bytes, bytes);

    let private = ExportOptions::from_json(&json!({"format": "original", "removeLocation": true}));
    let error = export_photo(&mut s, id, &private, 1).err().expect("an inventory it cannot read completely must refuse");
    assert!(error.contains("exceeds the size limit") && error.contains("original video"), "{error}");
    let copied = crate::export::copy_original(source.to_str().unwrap(), destination.to_str().unwrap(), true).unwrap_err();
    assert!(copied.contains("exceeds the size limit"), "{copied}");
    assert!(!destination.exists(), "the refused copy leaves no file");
    std::fs::remove_dir_all(dir).unwrap();
}

/// QuickTime atoms left behind for a cleared location carry no place, so Remove Location copies
/// the clip unchanged instead of refusing a location-free file.
#[test]
fn original_video_location_removal_allows_a_cleared_location_atom() {
    use super::import::{synthetic_mp4, write_test_box};
    let dir = temp_dir("video-original-cleared-location");
    let mut bytes = synthetic_mp4(1000, 1000, 640, 360, 0);
    let moov_at = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
    let mut moov = bytes[moov_at + 8..].to_vec();
    let mut udta = Vec::new();
    write_test_box(&mut udta, b"\xa9xyz", &[0, 0, 0, 0]);
    write_test_box(&mut moov, b"udta", &udta);
    bytes.truncate(moov_at);
    write_test_box(&mut bytes, b"moov", &moov);
    let source = dir.join("cleared.mp4");
    std::fs::write(&source, &bytes).unwrap();

    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [source.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let private = ExportOptions::from_json(&json!({"format": "original", "removeLocation": true}));
    assert_eq!(export_photo(&mut s, id, &private, 1).unwrap().bytes, bytes);
    let destination = dir.join("copy.mp4");
    assert_eq!(crate::export::copy_original(source.to_str().unwrap(), destination.to_str().unwrap(), true).unwrap(), bytes.len() as u64);
    assert_eq!(std::fs::read(&destination).unwrap(), bytes);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn original_video_location_removal_checks_embedded_place_names_in_buffers_and_copies() {
    let dir = temp_dir("video-original-place-names");
    let source = dir.join("source.mov");
    let destination = dir.join("destination.mov");
    for field in ["sublocation", "city", "state", "country", "lc:location"] {
        for value in ["Private place", "", " "] {
            let metadata = lightcraft_meta::Metadata {
                sublocation: (field == "sublocation").then(|| value.to_string()),
                city: (field == "city").then(|| value.to_string()),
                state: (field == "state").then(|| value.to_string()),
                country: (field == "country").then(|| value.to_string()),
                ..Default::default()
            };
            let lc = if field == "lc:location" { vec![("location", value)] } else { Vec::new() };
            let packet = lightcraft_meta::write_xmp_lc(&metadata, &lc);
            for uuid in [false, true] {
                let mut bytes = super::import::synthetic_mp4(1000, 1000, 640, 360, 0);
                let mut body = if uuid {
                    vec![0xbe, 0x7a, 0xcf, 0xcb, 0x97, 0xa9, 0x42, 0xe8, 0x9c, 0x71, 0x99, 0x94, 0x91, 0xe3, 0xaf, 0xac]
                } else {
                    Vec::new()
                };
                body.extend_from_slice(packet.as_bytes());
                super::import::write_test_box(&mut bytes, if uuid { b"uuid" } else { b"XMP_" }, &body);
                assert!(lightcraft_meta::probe_video(&bytes).unwrap().metadata.gps.is_none());
                std::fs::write(&source, &bytes).unwrap();
                std::fs::write(&destination, b"existing destination").unwrap();
                let mut s = Session::new().with_fs();
                s.execute("library.import", &json!({"paths": [source.to_string_lossy()]})).unwrap();
                let id = s.catalog.photos().next().unwrap().id;
                let private = ExportOptions::from_json(&json!({"format": "original", "removeLocation": true}));
                let buffered = export_photo(&mut s, id, &private, 1);
                let copied = crate::export::copy_original(source.to_str().unwrap(), destination.to_str().unwrap(), true);
                if value.trim().is_empty() {
                    assert_eq!(buffered.unwrap().bytes, bytes);
                    assert_eq!(copied.unwrap(), bytes.len() as u64);
                } else {
                    assert!(buffered.err().unwrap().contains("embedded location metadata"), "{field}, uuid={uuid}");
                    assert!(copied.unwrap_err().contains("embedded location metadata"), "{field}, uuid={uuid}");
                    assert_eq!(std::fs::read(&destination).unwrap(), b"existing destination");
                }
                let unchanged = ExportOptions::from_json(&json!({"format": "original", "removeLocation": false}));
                assert_eq!(export_photo(&mut s, id, &unchanged, 1).unwrap().bytes, bytes);
                crate::export::copy_original(source.to_str().unwrap(), destination.to_str().unwrap(), false).unwrap();
                assert_eq!(std::fs::read(&destination).unwrap(), bytes);
            }
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn original_video_location_removal_checks_timed_tracks_in_buffers_and_copies() {
    use super::import::{synthetic_mp4, write_test_box};
    let dir = temp_dir("video-original-timed-tracks");
    let source = dir.join("source.mp4");
    let destination = dir.join("destination.mp4");
    let private = ExportOptions::from_json(&json!({"format": "original", "removeLocation": true}));
    let unrestricted = ExportOptions::from_json(&json!({"format": "original", "removeLocation": false}));

    for (handler, format, allowed) in [(b"meta", b"gpmd", false), (b"meta", b"data", false), (b"soun", b"gpmd", false), (b"soun", b"mp4a", true)] {
        // Extend the synthetic video with a second track and an opaque sample in mdat.
        let mut bytes = synthetic_mp4(1000, 1000, 640, 360, 0);
        let moov_at = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        let mut moov = bytes[moov_at + 8..].to_vec();
        bytes.truncate(moov_at);
        let sample_offset = (bytes.len() + 8) as u32;
        let sample = b"opaque sample";
        write_test_box(&mut bytes, b"mdat", sample);

        let mut description = vec![0; if format == b"mp4a" { 28 } else { 8 }];
        description[7] = 1; // data reference index
        let mut stsd = [0u32, 1].map(u32::to_be_bytes).concat();
        write_test_box(&mut stsd, format, &description);
        let mut stbl = Vec::new();
        write_test_box(&mut stbl, b"stsd", &stsd);
        write_test_box(&mut stbl, b"stts", &[0u32, 1, 1, 1000].map(u32::to_be_bytes).concat());
        write_test_box(&mut stbl, b"stsc", &[0u32, 1, 1, 1, 1].map(u32::to_be_bytes).concat());
        write_test_box(&mut stbl, b"stsz", &[0u32, sample.len() as u32, 1].map(u32::to_be_bytes).concat());
        write_test_box(&mut stbl, b"stco", &[0u32, 1, sample_offset].map(u32::to_be_bytes).concat());
        let mut minf = Vec::new();
        write_test_box(&mut minf, b"stbl", &stbl);
        let mut hdlr = [0; 24];
        hdlr[8..12].copy_from_slice(handler);
        let mut mdia = Vec::new();
        write_test_box(&mut mdia, b"hdlr", &hdlr);
        write_test_box(&mut mdia, b"minf", &minf);
        let mut trak = Vec::new();
        write_test_box(&mut trak, b"mdia", &mdia);
        write_test_box(&mut moov, b"trak", &trak);
        write_test_box(&mut bytes, b"moov", &moov);
        assert!(lightcraft_meta::probe_video(&bytes).unwrap().metadata.gps.is_none());

        std::fs::write(&source, &bytes).unwrap();
        std::fs::write(&destination, b"existing destination").unwrap();
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [source.to_string_lossy()]})).unwrap();
        let id = s.catalog.photos().next().unwrap().id;
        let buffered = export_photo(&mut s, id, &private, 1);
        let copied = crate::export::copy_original(source.to_str().unwrap(), destination.to_str().unwrap(), true);
        if allowed {
            assert_eq!(buffered.unwrap().bytes, bytes);
            assert_eq!(copied.unwrap(), bytes.len() as u64);
            assert_eq!(std::fs::read(&destination).unwrap(), bytes);
        } else {
            let buffered_error = buffered.err().expect("private buffered export must refuse unverified track samples");
            let copied_error = copied.unwrap_err();
            assert!(buffered_error.contains("timed location metadata"), "{buffered_error}");
            assert!(copied_error.contains("timed location metadata"), "{copied_error}");
            assert_eq!(std::fs::read(&destination).unwrap(), b"existing destination");
        }
        assert_eq!(export_photo(&mut s, id, &unrestricted, 1).unwrap().bytes, bytes);
        crate::export::copy_original(source.to_str().unwrap(), destination.to_str().unwrap(), false).unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), bytes);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn original_video_buffers_use_current_size_and_streaming_preserves_the_clip() {
    use crate::files::check_buffered_original_size;
    let streamed_len = 64 * 1024 + 1;
    assert!(check_buffered_original_size(streamed_len).is_ok());
    let dir = temp_dir("video-original-size");
    let path = dir.join("growing.mp4");
    std::fs::write(&path, super::import::synthetic_mp4(1000, 1000, 640, 360, 0)).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let o = ExportOptions::from_json(&json!({"format": "original"}));
    let prepared = crate::export::prepare_export(&mut s, id, &o, 1).unwrap();
    // Complete a sparse mdat so the grown clip also passes strict privacy verification.
    use std::io::{Seek, SeekFrom, Write};
    let mut source = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    source.set_len(streamed_len).unwrap();
    let original_len = s.catalog.photo(id).unwrap().file_size;
    source.seek(SeekFrom::Start(original_len)).unwrap();
    source.write_all(&0u32.to_be_bytes()).unwrap();
    source.write_all(b"mdat").unwrap();
    drop(source);
    assert!(s.catalog.photo(id).unwrap().file_size < streamed_len, "the catalog size is deliberately stale");
    assert_eq!(prepared.run().unwrap().bytes.len() as u64, streamed_len);
    if let Some(ram) = crate::memory::total_ram() {
        std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(ram + 1).unwrap();
        let error = export_photo(&mut s, id, &o, 1).err().unwrap();
        assert!(error.contains("physical RAM") && !error.contains("app.memoryBudget"), "{error}");
        std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(streamed_len).unwrap();
    }
    let destination = dir.join("large-copy.mp4");
    let sidecar = destination.with_extension("xmp");
    std::fs::write(&sidecar, b"existing sidecar").unwrap();
    let to = crate::export::Destination { dir: String::new(), exact: Some(destination.to_string_lossy().into_owned()) };
    let private = ExportOptions::from_json(&json!({"format": "original", "removeLocation": true}));
    for conflict in [crate::export::Conflict::Skip, crate::export::Conflict::Unique] {
        let options = ExportOptions { conflict, ..private.clone() };
        let files = crate::export::export_batch(
            &mut s,
            &[id],
            &options,
            &to,
            &mut |_, _| panic!("native create-new writes through the checked streaming publisher"),
            crate::export::Disk::native(),
        )
        .unwrap();
        assert_eq!(std::fs::read(&sidecar).unwrap(), b"existing sidecar");
        assert!(!destination.exists());
        if conflict == crate::export::Conflict::Skip {
            assert_eq!(files[0]["skipped"], destination.to_string_lossy().as_ref());
        } else {
            let copied = dir.join("large-copy-2.mp4");
            assert_eq!(files[0]["path"], copied.to_string_lossy().as_ref());
            assert_eq!(files[0]["bytes"], streamed_len);
            assert_eq!(std::fs::read(copied).unwrap(), std::fs::read(&path).unwrap(), "the streamed copy preserves all bytes");
            assert!(dir.join("large-copy-2.xmp").is_file());
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn streamed_original_video_checks_privacy_and_protects_existing_files() {
    let dir = temp_dir("video-copy-privacy");
    let source = dir.join("source.mp4");
    let destination = dir.join("destination.mp4");
    let location_free = super::import::synthetic_mp4(1000, 1000, 640, 360, 0);
    let mut malformed = location_free.clone();
    malformed.extend_from_slice(&[0, 0, 0]);
    for bytes in [video_with_native_gps(false), video_with_native_gps(true), malformed] {
        std::fs::write(&source, &bytes).unwrap();
        std::fs::write(&destination, b"existing destination").unwrap();
        assert!(crate::export::copy_original(source.to_str().unwrap(), destination.to_str().unwrap(), true).is_err());
        assert_eq!(std::fs::read(&destination).unwrap(), b"existing destination");
        crate::export::copy_original(source.to_str().unwrap(), destination.to_str().unwrap(), false).unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), bytes);
    }
    std::fs::write(&source, &location_free).unwrap();
    assert!(crate::export::copy_original(source.to_str().unwrap(), source.to_str().unwrap(), false).is_err());
    assert_eq!(std::fs::read(&source).unwrap(), location_free);
    std::fs::write(&destination, b"existing destination").unwrap();
    {
        let _failure = lightcraft_catalog::safe_file::fail_writes_after(4);
        let error = crate::export::copy_original(source.to_str().unwrap(), destination.to_str().unwrap(), false).unwrap_err();
        assert!(error.contains("injected"), "{error}");
    }
    assert_eq!(std::fs::read(&destination).unwrap(), b"existing destination");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "a failed stream leaves no temporary or partial output");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn full_size_export_of_a_cropped_photo_is_not_upscaled() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let (pw, ph) = {
        let p = s.catalog.photo(id).unwrap();
        (p.width as usize, p.height as usize)
    };
    s.execute("crop.set", &json!({"rect": [0.25, 0.25, 0.75, 0.75]})).unwrap();
    let e = export_photo(&mut s, id, &ExportOptions::default(), 1).unwrap();
    assert!(e.width.abs_diff(pw / 2) <= 1 && e.height.abs_diff(ph / 2) <= 1, "{}×{} from {pw}×{ph}", e.width, e.height);
    // and the size modes apply to the cropped size
    let o = ExportOptions::from_json(&json!({"percent": 50}));
    let e = export_photo(&mut s, id, &o, 1).unwrap();
    assert!(e.width.abs_diff(pw / 4) <= 1, "{} vs {}", e.width, pw / 4);
    let o = ExportOptions::from_json(&json!({"width": 200, "height": 200, "format": "png"}));
    let e = export_photo(&mut s, id, &o, 1).unwrap();
    assert_eq!(e.width.max(e.height), 200);
    // the print resolution lands in the file
    let i = e.bytes.windows(4).position(|w| w == b"pHYs").expect("pHYs");
    assert_eq!(u32::from_be_bytes(e.bytes[i + 4..i + 8].try_into().unwrap()), 9449, "240 ppi");
}

#[test]
fn original_export_copies_the_file_and_writes_its_edits_beside_it() {
    let dir = temp_dir("export-orig");
    let src = dir.join("Shot.dng");
    let dng = synthetic_dng_with(None, Default::default());
    std::fs::write(&src, &dng).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.7})).unwrap();

    let o = ExportOptions::from_json(&json!({"format": "original", "naming": "{name}-{seq}"}));
    let e = export_photo(&mut s, id, &o, 3).unwrap();
    assert_eq!(e.file_name, "Shot-003.dng");
    assert_eq!(e.bytes, dng, "the original, byte for byte");
    assert_eq!(e.sidecars.len(), 1);
    let (ext, xmp) = &e.sidecars[0];
    assert_eq!(*ext, "xmp");
    let name = "Shot-003.xmp";
    let copy = dir.join("copy");
    std::fs::create_dir_all(&copy).unwrap();
    std::fs::write(copy.join(&e.file_name), &e.bytes).unwrap();
    std::fs::write(copy.join(name), xmp).unwrap();
    let mut s2 = Session::new().with_fs();
    s2.execute("library.import", &json!({"paths": [copy.join(&e.file_name).to_string_lossy()]})).unwrap();
    assert_eq!(s2.catalog.photos().next().unwrap().develop.light.exposure, 0.7, "edits travel in the sidecar");

    // DNG: re-encoded raw data with the edits embedded
    let o = ExportOptions { format: ExportFormat::Dng, ..Default::default() };
    let e = export_photo(&mut s, id, &o, 1).unwrap();
    assert_eq!(e.file_name, "Shot.dng");
    assert!(e.sidecars.is_empty());
    let back = lightcraft_raw::decode(&e.bytes).expect("our DNG decodes");
    let orig = lightcraft_raw::decode(&dng).unwrap();
    assert_eq!((back.width, back.height), (orig.width, orig.height));
    assert_eq!(back.data, orig.data, "lossless");
    let out = dir.join("out.dng");
    std::fs::write(&out, &e.bytes).unwrap();
    let mut s2 = Session::new().with_fs();
    s2.execute("library.import", &json!({"paths": [out.to_string_lossy()]})).unwrap();
    assert_eq!(s2.catalog.photos().next().unwrap().develop.light.exposure, 0.7, "edits embedded in the DNG are read back");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn original_and_dng_need_a_file() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    for f in ["original", "dng"] {
        let err = export_photo(&mut s, id, &ExportOptions::from_json(&json!({"format": f})), 1).err().unwrap();
        assert!(err.contains("no original file"), "{err}");
    }
}

#[test]
fn dng_export_rejects_non_raw_photos() {
    let dir = temp_dir("export-dng-jpeg");
    let src = dir.join("a.png");
    let img = lightcraft_raster::Rgba8::from_fn(32, 24, |x, y| [(x * 8) as u8, (y * 10) as u8, 90, 255]);
    std::fs::write(&src, crate::export::encode_image(&img, &ExportOptions { format: ExportFormat::Png, ..Default::default() }).unwrap()).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let err = export_photo(&mut s, id, &ExportOptions { format: ExportFormat::Dng, ..Default::default() }, 1).err().unwrap();
    assert!(err.contains("needs a raw photo"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #6703: the DNG was written in the camera's stock colour, and the export reported success.
#[test]
fn dng_export_refuses_the_infrared_look_it_would_drop() {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    let dir = temp_dir("export-dng-infrared");
    let src = dir.join("a.arw");
    std::fs::write(&src, synthetic_dng_with(None, Default::default())).unwrap();
    let mut s = Session::new();
    let mut photo = Photo::new(PhotoId(1), Source::File { path: src.to_string_lossy().into_owned() }, "a.arw", "ARW", 16, 16, "");
    photo.kind = MediaKind::Raw;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.execute("library.select", &json!({"ids": [1]})).unwrap();
    let opts = |f: &str| ExportOptions::from_json(&json!({"format": f}));
    assert!(export_photo(&mut s, PhotoId(1), &opts("dng"), 1).is_ok());
    s.execute("develop.infrared", &json!({"enabled": true})).unwrap();
    let err = export_photo(&mut s, PhotoId(1), &opts("dng"), 1).err().expect("refused");
    assert!(err.contains("Infrared camera look"), "{err}");
    assert!(export_photo(&mut s, PhotoId(1), &opts("original"), 1).is_ok(), "the original keeps the look in its sidecar");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Review of #1966: a preset without `format` keeps its `bitDepth` until the format written is
/// known. With `path: a.png` it writes the 16-bit PNG it asks for; a format without that depth
/// gets its own, as stored settings do, while a depth the call itself passes is still refused.
#[test]
fn a_preset_depth_is_judged_against_the_format_written() {
    use crate::export::ExportPreset;
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    s.export_presets.push(ExportPreset { name: "Deep".into(), params: json!({"bitDepth": 16, "longEdge": 64}) });
    let p = s.export_params(&json!({"preset": "deep", "path": "/out/a.png"})).unwrap();
    let o = ExportOptions::from_params(&p).unwrap();
    assert_eq!((o.format, o.bit_depth), (ExportFormat::Png, Some(16)));
    assert_eq!(export_photo(&mut s, id, &o, 1).unwrap().bytes[24], 16, "a 16-bit PNG");
    let p = s.export_params(&json!({"preset": "deep", "path": "/out/a.jpg"})).unwrap();
    assert_eq!(ExportOptions::from_params(&p).unwrap().bit_depth, None);
    let p = s.export_params(&json!({"preset": "deep", "path": "/out/a.jpg", "bitDepth": 16})).unwrap();
    assert!(ExportOptions::from_params(&p).unwrap_err().to_string().contains("`bitDepth` must be 8 for jpeg"));
    // such a preset can be saved: its depth is judged when it exports; with a format, at once
    s.execute("export.savePreset", &json!({"name": "Deep 2", "params": {"bitDepth": 16}})).unwrap();
    assert!(s.execute("export.savePreset", &json!({"name": "Deep 3", "params": {"format": "jpeg", "bitDepth": 16}})).is_err());
}

/// Review of #1966: savePreset without `params` saves the previous export, a stored setting. A
/// depth written before #1952 at the format's own depth is dropped, as Export with Previous does,
/// instead of refusing the save; without `format`, the depth waits for the format written.
#[test]
fn a_preset_saved_from_the_previous_export_drops_its_unfit_depth() {
    let mut s = Session::with_demo();
    s.last_export = Some(json!({"format": "jpeg", "bitDepth": 16, "quality": 80, "dir": "/out"}));
    s.execute("export.savePreset", &json!({"name": "Old"})).unwrap();
    assert_eq!(s.export_presets[0].params, json!({"format": "jpeg", "quality": 80}));
    s.last_export = Some(json!({"bitDepth": 16, "dir": "/out"}));
    s.execute("export.savePreset", &json!({"name": "Deep"})).unwrap();
    let p = s.export_params(&json!({"preset": "Deep", "path": "/out/a.png"})).unwrap();
    assert_eq!(ExportOptions::from_params(&p).unwrap().bit_depth, Some(16));
}

#[test]
fn presets_conflicts_and_subfolders() {
    use crate::export::{Destination, export_batch};
    let mut s = Session::with_demo();
    let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
    // built-ins and user presets; the call's own params override the preset's
    let names: Vec<String> =
        s.execute("export.presets", &json!({})).unwrap().as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap().to_string()).collect();
    assert!(names.contains(&"JPEG (Small)".to_string()) && names.contains(&"Original + Settings".to_string()), "{names:?}");
    let p = s.export_params(&json!({"preset": "jpeg (small)", "quality": 50})).unwrap();
    assert_eq!((p["longEdge"].as_u64(), p["quality"].as_u64(), p.get("preset")), (Some(2048), Some(50), None));
    assert!(s.export_params(&json!({"preset": "nope"})).unwrap_err().contains("unknown export preset"));
    assert!(s.execute("export.savePreset", &json!({"name": "JPEG (Large)", "params": {}})).is_err(), "built-in names are reserved");
    s.execute("export.savePreset", &json!({"name": "Web", "params": {"format": "png", "width": 64, "ids": [1], "dir": "/x"}})).unwrap();
    let web = s.export_params(&json!({"preset": "Web"})).unwrap();
    assert_eq!(web, json!({"format": "png", "width": 64}), "targets are not part of a preset");
    s.execute("export.savePreset", &json!({"name": "web", "params": {"format": "webp"}})).unwrap();
    assert_eq!(s.export_presets.len(), 1, "same name (any case) replaces");
    s.execute("export.deletePreset", &json!({"name": "WEB"})).unwrap();
    assert!(s.export_presets.is_empty());

    // a fake file system: what exists, what was written
    let existing = ["out/Sub/LC01347.png".to_string()];
    let to = Destination { dir: "out".into(), exact: None };
    let batch = |s: &mut Session, ids: &[_], o: &ExportOptions| {
        let mut written: Vec<String> = Vec::new();
        let mut write = |p: &str, _: &[u8]| {
            written.push(p.to_string());
            Ok(())
        };
        let files = export_batch(s, ids, o, &to, &mut write, crate::export::Disk::with_exists(&|p| existing.contains(&p.to_string()))).unwrap();
        (files, written)
    };
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 32, "subfolder": "Sub", "naming": "LC01347"}));
    // both photos get the same name from the template: the first is renamed past the existing
    // file, the second past the first
    let (files, written) = batch(&mut s, &ids, &o);
    assert_eq!(written, ["out/Sub/LC01347-2.png", "out/Sub/LC01347-3.png"]);
    assert_eq!(files[0]["width"], 32);
    let (files, written) = batch(&mut s, &ids, &ExportOptions { conflict: crate::export::Conflict::Skip, ..o.clone() });
    assert_eq!(files.iter().filter(|f| f["skipped"] == "out/Sub/LC01347.png").count(), 2, "{files:?}");
    assert!(written.is_empty());
    let (_, written) = batch(&mut s, &ids[..1], &ExportOptions { conflict: crate::export::Conflict::Overwrite, ..o });
    assert_eq!(written, ["out/Sub/LC01347.png"]);
}

/// The size params are read in a fixed order (`resize`, `width`/`height`, `longEdge`, ...), so a
/// preset's size left beside the call's could win over it.
#[test]
fn a_size_in_the_call_replaces_the_presets_size() {
    use crate::export::{Resize, ResizeMode};
    let mut s = Session::with_demo();
    let size = |s: &Session, p: serde_json::Value| ExportOptions::from_params(&s.export_params(&p).unwrap()).unwrap().resize;
    // a built-in holds `longEdge`
    let builtin = size(&s, json!({"preset": "JPEG (Small)"})).unwrap();
    assert_eq!(size(&s, json!({"preset": "JPEG (Small)", "percent": 50})).map(|r| r.mode), Some(ResizeMode::Percent));
    assert_eq!(size(&s, json!({"preset": "JPEG (Small)", "longEdge": null})), Some(builtin), "null is not a size");
    // the Export dialog saves a `resize` object
    let saved = Resize { dont_enlarge: false, ..Resize::long_edge(4000) };
    s.execute("export.savePreset", &json!({"name": "Big", "params": ExportOptions::resize_json(Some(&saved))})).unwrap();
    let own = Resize { dont_enlarge: saved.dont_enlarge, height: 0, ..Resize::long_edge(800) };
    assert_eq!(size(&s, json!({"preset": "Big", "longEdge": 800})), Some(own), "the call's size, the preset's dontEnlarge");
    assert_eq!(size(&s, json!({"preset": "Big", "longEdge": 0})), None, "0 = full size");
    assert_eq!(size(&s, json!({"preset": "Big", "longEdge": null})), Some(saved));
    // also when the preset has it only inside its `resize`; the call's own flag wins, inside its `resize` or beside it;
    // a null flag, the preset's or the call's, is no flag
    let mut nested = json!({"resize": {"mode": "longEdge", "value": 4000, "dontEnlarge": false}});
    s.execute("export.savePreset", &json!({"name": "Nested", "params": nested})).unwrap();
    nested["dontEnlarge"] = json!(null);
    s.execute("export.savePreset", &json!({"name": "Null", "params": nested})).unwrap();
    for preset in ["Big", "Nested", "Null"] {
        let keeps_small = |own: serde_json::Value| {
            let mut p = own;
            p["preset"] = json!(preset);
            size(&s, p).unwrap().dont_enlarge
        };
        assert!(!keeps_small(json!({"longEdge": 3000})), "{preset}");
        assert!(!keeps_small(json!({"longEdge": 3000, "dontEnlarge": null})), "{preset}");
        assert!(!keeps_small(json!({"resize": {"mode": "longEdge", "value": 3000}})), "{preset}");
        assert!(keeps_small(json!({"resize": {"mode": "longEdge", "value": 3000, "dontEnlarge": true}})), "{preset}");
        assert!(keeps_small(json!({"longEdge": 3000, "dontEnlarge": true})), "{preset}");
    }
    // and a preset's `width` gives way to the call's `longEdge`
    s.execute("export.savePreset", &json!({"name": "Wide", "params": {"width": 64}})).unwrap();
    assert_eq!(size(&s, json!({"preset": "Wide", "longEdge": 800})).map(|r| r.mode), Some(ResizeMode::LongEdge));
    // the preset's `fit` was about its own `width` and `height`, and goes with them
    let boxed = json!({"width": 640, "height": 480, "fit": "widthHeight"});
    s.execute("export.savePreset", &json!({"name": "Box", "params": boxed})).unwrap();
    assert_eq!(size(&s, json!({"preset": "Box"})).map(|r| r.mode), Some(ResizeMode::WidthHeight));
    assert_eq!(size(&s, json!({"preset": "Box", "width": 320, "height": 200})).map(|r| r.mode), Some(ResizeMode::Dimensions));
    // one the preset has without a size is for the size a call gives, unless the call has its own
    s.execute("export.savePreset", &json!({"name": "Portrait", "params": {"fit": "widthHeight"}})).unwrap();
    assert_eq!(size(&s, json!({"preset": "Portrait", "width": 320, "height": 200})).map(|r| r.mode), Some(ResizeMode::WidthHeight));
    let own = json!({"preset": "Portrait", "width": 320, "height": 200, "fit": "dimensions"});
    assert_eq!(size(&s, own).map(|r| r.mode), Some(ResizeMode::Dimensions));
    // with a preset that has no size, a null one is passed on: whoever fills in a default size leaves it at full size
    s.execute("export.savePreset", &json!({"name": "Plain", "params": {"quality": 80}})).unwrap();
    assert!(ExportOptions::has_size_param(&s.export_params(&json!({"preset": "Plain", "longEdge": null})).unwrap()));
}

#[test]
fn export_subfolder_tokens_are_expanded_per_photo() {
    use crate::export::{Destination, export_batch};
    use lightcraft_catalog::Op;

    let mut s = Session::with_demo();
    let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
    for (&id, captured) in ids.iter().zip(["2025-12-31T12:00:00", "2026-01-01T12:00:00"]) {
        s.catalog.apply(Op::SetCaptured { id, captured: Some(captured.into()) }).unwrap();
    }
    let o = ExportOptions::from_params(&json!({
        "format": "png", "width": 32, "naming": "photo", "startNumber": 7,
        "subfolder": "{date:%Y}/{date:%Y-%m-%d}-{seq:02}"
    }))
    .unwrap();
    let to = Destination { dir: "out".into(), exact: None };
    let mut written = Vec::new();
    export_batch(
        &mut s,
        &ids,
        &o,
        &to,
        &mut |path, _| {
            written.push(path.to_string());
            Ok(())
        },
        crate::export::Disk::with_exists(&|_| false),
    )
    .unwrap();
    assert_eq!(written, ["out/2025/2025-12-31-07/photo.png", "out/2026/2026-01-01-08/photo.png"]);
}

/// Each of the four named delivery-target built-ins: listed as built-in, expanded to the settings the
/// issue asks for, valid as `app.export` params, round-tripped through a user preset, and rendered at
/// its size. A long edge is all a preset sets, so none of them crops the photo.
#[test]
fn named_builtin_presets_expand_round_trip_and_apply() {
    use crate::export::output_size;
    let mut s = Session::with_demo();
    // the issue's four named built-ins are listed, marked builtin
    let builtin: Vec<String> = s
        .execute("export.presets", &json!({}))
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["builtin"].as_bool().unwrap())
        .map(|p| p["name"].as_str().unwrap().to_string())
        .collect();
    // 0 = no resize: the photo's own (cropped) full size
    let issue = [
        ("Instagram Feed", json!({"format": "jpeg", "quality": 85, "longEdge": 1080, "colorSpace": "srgb", "sharpen": "screen"})),
        ("Instagram Story / Reel", json!({"format": "jpeg", "quality": 85, "longEdge": 1920, "colorSpace": "srgb", "sharpen": "screen"})),
        ("Web / Portfolio", json!({"format": "jpeg", "quality": 85, "longEdge": 2048, "colorSpace": "srgb", "metadata": "copyright"})),
        ("Full Resolution Master", json!({"format": "jpeg", "quality": 95, "longEdge": 0, "colorSpace": "displayP3"})),
    ];
    for (name, settings) in &issue {
        assert!(builtin.contains(&name.to_string()), "{name}: {builtin:?}");
        // expanding one yields exactly the issue's settings, and they validate as app.export params
        let params = s.export_params(&json!({"preset": name})).unwrap();
        assert_eq!(&params, settings, "{name}");
        ExportOptions::validate("app.export", &params).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        // round trip: save as a user preset → expand again → identical ExportOptions
        let mine = format!("My {name}");
        s.execute("export.savePreset", &json!({"name": mine, "params": params})).unwrap();
        let again = s.export_params(&json!({"preset": mine})).unwrap();
        assert_eq!(ExportOptions::from_json(&params), ExportOptions::from_json(&again), "{name}");
    }
    // built-in names (the new ones too) are reserved
    assert!(s.execute("export.savePreset", &json!({"name": "web / portfolio", "params": {}})).is_err());
    // applying each one really renders at its size, and the photo keeps its own shape. The fixture
    // is a demo scene at 2048×1365 instead of the demo library's 6000×4000: a preset only sets a
    // long edge, so its behaviour is the same at this size, and every preset edge (1080, 1920,
    // 2048) still lands — the largest one exactly at the fixture's own size, unresized.
    use lightcraft_catalog::{Op, Photo, Source};
    let id = s.catalog.alloc_photo_id();
    let photo = Photo::new(id, Source::Demo { scene: 1 }, "LC01200.JPG", "JPEG", 2048, 1365, "2026-09-28T09:30:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo.clone()) }).unwrap();
    for (name, settings) in &issue {
        let o = ExportOptions::from_json(settings);
        let e = export_photo(&mut s, id, &o, 1).unwrap();
        assert_eq!((e.width, e.height), output_size(&photo, &o), "{name}");
        match settings["longEdge"].as_u64().unwrap_or(0) {
            0 => assert!(o.resize.is_none(), "{name}: full size means no resize"),
            edge => assert_eq!(e.width.max(e.height) as u64, edge, "{name}: {}×{}", e.width, e.height),
        }
    }
}

/// Issue #2571: a subfolder with `..`, a root or a drive wrote outside the chosen folder. It is
/// cleaned where the folder is used, so a preset or the Export dialog's field (which set it
/// without `from_json`) are covered as well as command parameters.
#[test]
fn a_subfolder_never_leaves_the_destination_folder() {
    use crate::export::{Destination, export_batch};
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let to = Destination { dir: "out".into(), exact: None };
    let written_to = |s: &mut Session, sub: &str| {
        let o = ExportOptions { subfolder: sub.into(), naming: "x".into(), ..ExportOptions::from_json(&json!({"format": "png", "width": 16})) };
        let mut written: Vec<String> = Vec::new();
        let mut write = |p: &str, _: &[u8]| {
            written.push(p.to_string());
            Ok(())
        };
        export_batch(s, &[id], &o, &to, &mut write, crate::export::Disk::with_exists(&|_| false)).unwrap();
        written
    };
    for (sub, want) in [
        ("../../escaped", "out/escaped/x.png"),
        ("..", "out/x.png"),
        ("/etc", "out/etc/x.png"),
        ("C:\\Windows", "out/C__Windows/x.png"),
        ("a/./b/../c", "out/a/b/c/x.png"),
        (" Client / Jobs ", "out/Client/Jobs/x.png"),
    ] {
        assert_eq!(written_to(&mut s, sub), [want], "{sub:?}");
    }
    // command parameters get the same cleaning
    let o = ExportOptions::from_json(&json!({"subfolder": "../up"}));
    assert_eq!(o.subfolder, "up");
}

#[test]
fn clean_album_name_sanitizes_reserved_names_and_illegal_chars() {
    use crate::export::clean_album_name;

    assert_eq!(clean_album_name("Summer 2026"), "Summer 2026");
    assert_eq!(clean_album_name("Trip: Tokyo / Kyoto * 2026?"), "Trip_ Tokyo _ Kyoto _ 2026_");
    assert_eq!(clean_album_name("..hidden.."), "hidden");
    assert_eq!(clean_album_name("..."), "");
    assert_eq!(clean_album_name("   "), "");
    // Windows reserved device names (bare and with extension, ASCII and superscript)
    assert_eq!(clean_album_name("CON"), "CON_");
    assert_eq!(clean_album_name("con"), "con_");
    assert_eq!(clean_album_name("con.txt"), "con_.txt");
    assert_eq!(clean_album_name("PRN"), "PRN_");
    assert_eq!(clean_album_name("AUX"), "AUX_");
    assert_eq!(clean_album_name("NUL"), "NUL_");
    assert_eq!(clean_album_name("COM1"), "COM1_");
    assert_eq!(clean_album_name("com9"), "com9_");
    assert_eq!(clean_album_name("LPT1"), "LPT1_");
    assert_eq!(clean_album_name("lpt9"), "lpt9_");
    assert_eq!(clean_album_name("NUL.tar.gz"), "NUL_.tar.gz");
    assert_eq!(clean_album_name("COM¹"), "COM¹_");
    assert_eq!(clean_album_name("com²"), "com²_");
    assert_eq!(clean_album_name("lpt³"), "lpt³_");
    assert_eq!(clean_album_name("com¹.backup"), "com¹_.backup");
}

/// `{date}` and `{hour}` are the person's local date and time (the host's zone), not UTC's: an evening export west
/// of UTC, or a morning one east of it, goes to that day's folder.
#[test]
fn subfolder_date_and_hour_are_local_time() {
    use crate::export::expand_subfolder;
    let secs = i64::try_from(web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).unwrap().as_secs()).unwrap();
    let local = crate::import::local_civil(secs);
    let expected = format!("{}/{}", local.get(..10).unwrap().replace('-', ""), local.get(11..16).unwrap().replace(':', ""));
    let got = expand_subfolder("{date}/{hour}", None, None);
    // (a minute may turn between the two readings)
    let next = crate::import::local_civil(secs + 60);
    let later = format!("{}/{}", next.get(..10).unwrap().replace('-', ""), next.get(11..16).unwrap().replace(':', ""));
    assert!(got == expected || got == later, "{got} is not the local {expected}");
}

#[test]
fn expand_subfolder_variables_and_ordering() {
    use crate::export::expand_subfolder;

    let fixed_time = chrono::NaiveDate::from_ymd_opt(2026, 11, 5).unwrap().and_hms_opt(14, 30, 0);
    assert_eq!(expand_subfolder("{album}", Some("Vacation"), fixed_time), "Vacation");
    assert_eq!(expand_subfolder("{album}", None, fixed_time), "");
    assert_eq!(expand_subfolder("{date}", None, fixed_time), "20261105");
    assert_eq!(expand_subfolder("{hour}", None, fixed_time), "1430");
    assert_eq!(expand_subfolder("{album}/{date}_{hour}", Some("Portraits / 2026"), fixed_time), "Portraits _ 2026/20261105_1430");
    assert_eq!(expand_subfolder("Exports/{album}/{date}", None, fixed_time), "Exports/20261105");

    // Token replacement order: album named literally {date} or {hour} is not double-expanded
    assert_eq!(expand_subfolder("{album}", Some("{date}"), fixed_time), "{date}");
    assert_eq!(expand_subfolder("{album}/{date}", Some("{date}"), fixed_time), "{date}/20261105");
    assert_eq!(expand_subfolder("{album}/{hour}", Some("{hour}"), fixed_time), "{hour}/1430");
}

#[test]
fn export_presets_persist_subfolder_variables() {
    let mut s = Session::with_demo();
    s.execute(
        "export.savePreset",
        &json!({
            "name": "Date & Album",
            "params": {
                "format": "jpeg",
                "subfolder": "{album}/{date}_{hour}"
            }
        }),
    )
    .unwrap();
    let loaded = s.export_params(&json!({"preset": "Date & Album"})).unwrap();
    assert_eq!(loaded["subfolder"], "{album}/{date}_{hour}");
    let opts = ExportOptions::from_json(&loaded);
    assert_eq!(opts.subfolder, "{album}/{date}_{hour}");
}

#[test]
fn export_batch_subfolder_expansion_in_and_outside_album_view() {
    use crate::export::{Destination, export_batch};

    let mut s = Session::with_demo();
    let opts = ExportOptions::from_json(&json!({
        "format": "jpeg",
        "subfolder": "{album}/{date}_{hour}"
    }));

    // Export batch with active album view
    let id = s.active().unwrap();
    let album_id = s.execute("album.create", &json!({"name": "Holiday: Spain", "addSelected": true})).unwrap()["id"].as_u64().unwrap();
    s.source = crate::LibrarySource::Album(lightcraft_catalog::AlbumId(album_id));

    let to = Destination { dir: "out".into(), exact: None };
    let mut written = Vec::new();
    let mut write = |p: &str, _: &[u8]| {
        written.push(p.to_string());
        Ok(())
    };
    export_batch(&mut s, &[id], &opts, &to, &mut write, crate::export::Disk::with_exists(&|_| false)).unwrap();
    assert_eq!(written.len(), 1);
    assert!(written[0].starts_with("out/Holiday_ Spain/"), "actual: {}", written[0]);
    assert!(!written[0].contains("{date}"), "date not expanded: {}", written[0]);
    assert!(!written[0].contains("{hour}"), "hour not expanded: {}", written[0]);

    // Multi-photo batch: verify both photos resolve date and hour, use the exact same batch timestamp
    // and do not cross minute boundaries
    let mut written_multi = Vec::new();
    let mut write_multi = |p: &str, _: &[u8]| {
        written_multi.push(p.to_string());
        Ok(())
    };
    export_batch(&mut s, &[id, id], &opts, &to, &mut write_multi, crate::export::Disk::with_exists(&|_| false)).unwrap();
    assert_eq!(written_multi.len(), 2);
    // Both items must have identical subfolder paths
    let sub0 = written_multi[0].strip_prefix("out/Holiday_ Spain/").unwrap_or("");
    let sub1 = written_multi[1].strip_prefix("out/Holiday_ Spain/").unwrap_or("");
    let dir0 = sub0.split('/').next().unwrap_or("");
    let dir1 = sub1.split('/').next().unwrap_or("");
    assert_eq!(dir0, dir1, "batch items must share the exact same timestamp subfolder");
    let (d, h) = dir0.split_once('_').unwrap_or(("", ""));
    assert_eq!(d.len(), 8, "date segment must be YYYYMMDD (8 digits): {d}");
    assert_eq!(h.len(), 4, "hour segment must be HHMM (4 digits): {h}");
    assert!(d.chars().all(|c| c.is_ascii_digit()), "date must be digits: {d}");
    assert!(h.chars().all(|c| c.is_ascii_digit()), "hour must be digits: {h}");

    // Outside album view: {album} expands to empty string, not an arbitrary first album
    s.source = crate::LibrarySource::All;
    let mut written_outside = Vec::new();
    let mut write_outside = |p: &str, _: &[u8]| {
        written_outside.push(p.to_string());
        Ok(())
    };
    export_batch(&mut s, &[id], &opts, &to, &mut write_outside, crate::export::Disk::with_exists(&|_| false)).unwrap();
    assert_eq!(written_outside.len(), 1);
    assert!(!written_outside[0].contains("Holiday"), "outside album view should not use album name: {}", written_outside[0]);
    assert!(!written_outside[0].contains("//"), "clean_subfolder prevents double slashes: {}", written_outside[0]);
}

#[test]
fn prepared_exports_run_on_another_thread() {
    fn send<T: Send>(_: &T) {}
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let o = ExportOptions::from_json(&json!({"format": "png", "width": 48}));
    let items: Vec<_> = (1..=2).map(|seq| crate::export::prepare_export(&mut s, id, &o, seq).unwrap()).collect();
    send(&items);
    let to = crate::export::Destination::default();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let files = std::thread::spawn(move || {
        let mut written = Vec::new();
        let mut write = |p: &str, b: &[u8]| {
            written.push((p.to_string(), b.len()));
            Ok(())
        };
        // cancel after the first photo
        crate::export::run_batch(items, &o, &to, &mut write, crate::export::Disk::with_exists(&|_| false), false, &mut |done, name| {
            seen2.lock().unwrap().push((done, name.to_string()));
            done < 1
        })
        .unwrap()
    })
    .join()
    .unwrap();
    assert_eq!(files.len(), 1, "cancelled before the second: {files:?}");
    assert_eq!(files[0]["width"], 48);
    assert_eq!(seen.lock().unwrap().len(), 2);
}

/// Issue #78: a GPU render whose work never ran (a driver that drops a submission without an
/// error) gave an all-black export. The export must come from the CPU instead — the same
/// image — with the reason recorded on the export itself.
///
/// Issue #675: this test runs beside every other engine test, many of them rendering on the GPU.
/// It asks only about its own export (`Exported::gpu_fallback`), never the process-wide
/// `lightcraft_gpu::last_fallback` another thread's render overwrites, and the simulated failure
/// switches the GPU off for this thread alone, so neither the fault nor `reset_failures` reaches
/// the other tests.
#[test]
fn export_falls_back_to_the_cpu_when_gpu_work_is_lost() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.4})).unwrap();
    s.execute("develop.set", &json!({"control": "effects.clarity", "value": 20})).unwrap();
    let o = ExportOptions::from_json(&json!({"format": "png"}));
    let mean = |b: &[u8]| {
        let d = lightcraft_codecs::decode(b, Default::default()).unwrap().image;
        d.data.iter().map(|p| (p[0] + p[1] + p[2]) as f64).sum::<f64>() / (3 * d.data.len()) as f64
    };
    let gpu = lightcraft_gpu::available();
    let healthy = mean(&export_photo(&mut s, id, &o, 1).unwrap().bytes);
    lightcraft_gpu::inject_fault(lightcraft_gpu::Fault::DropWork);
    let faulted = export_photo(&mut s, id, &o, 1).unwrap();
    if gpu {
        let why = faulted.gpu_fallback.clone().unwrap_or_default();
        assert!(why.contains("incomplete"), "{why}");
        // the GPU is off for this thread now: the next export is not even tried on it
        assert!(!lightcraft_gpu::available());
        assert!(lightcraft_gpu::unavailable_reason().unwrap_or_default().contains("incomplete"), "{:?}", lightcraft_gpu::unavailable_reason());
        // the thread's own `inject_fault` stopped only its own GPU use: the others still have it
        let elsewhere = std::thread::spawn(|| (lightcraft_gpu::available(), lightcraft_gpu::unavailable_reason())).join().unwrap();
        assert_eq!(elsewhere, (true, None), "a simulated failure must not switch the GPU off for the other threads");
    } else {
        assert_eq!(faulted.gpu_fallback, None);
    }
    let cpu = export_photo(&mut s, id, &o, 1).unwrap();
    assert_eq!(cpu.gpu_fallback, None, "not tried on the GPU: no fallback to report");
    lightcraft_gpu::reset_failures();
    assert_eq!(lightcraft_gpu::available(), gpu, "reset_failures gives this thread the GPU back");
    let px = |b: &[u8]| lightcraft_codecs::decode(b, Default::default()).unwrap().image.data;
    assert!(px(&faulted.bytes) == px(&cpu.bytes), "the fallback is the CPU render");
    let m = mean(&faulted.bytes);
    assert!(m > 0.02, "not black: mean {m}");
    assert!((m - healthy).abs() < 0.01, "GPU {healthy} vs CPU {m}");
}

/// A JPEG original `dir/IMG_1.jpg` imported into a library on disk.
fn library_with_jpeg(tag: &str) -> (Session, lightcraft_catalog::PhotoId, std::path::PathBuf, std::path::PathBuf, Vec<u8>) {
    let dir = temp_dir(tag);
    let src = dir.join("IMG_1.jpg");
    let img = lightcraft_raster::Rgba8::from_fn(48, 32, |x, y| [(x * 5) as u8, (y * 7) as u8, 120, 255]);
    let bytes = crate::export::encode_image(&img, &ExportOptions::default()).unwrap();
    std::fs::write(&src, &bytes).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    s.execute("develop.set", &json!({"ids": [id.0], "control": "light.exposure", "value": 1.0})).unwrap();
    (s, id, dir, src, bytes)
}

fn preset_export_preserves_originals(command: &str, selection: serde_json::Value, tag: &str) {
    let (mut s, _, dir, src, original) = library_with_jpeg(tag);
    // something for mask.exportEffects to write (the other commands ignore it)
    s.mask_effects.push(crate::cmd::mask_effects::MaskEffect { name: "Glow".into(), ..Default::default() });
    let sidecar = src.with_extension("xmp");
    let appended_sidecar = dir.join("IMG_1.jpg.xmp");
    std::fs::write(&sidecar, b"existing sidecar").unwrap();
    std::fs::write(&appended_sidecar, b"appended sidecar").unwrap();
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    let mut targets = vec![src.clone(), dir.join("sub/../IMG_1.jpg"), sidecar.clone()];
    targets.push(appended_sidecar.clone());
    #[cfg(unix)]
    {
        let alias = dir.join("alias.jpg");
        std::os::unix::fs::symlink(&src, &alias).unwrap();
        targets.push(alias);
        let alias = dir.join("alias.xmp");
        std::os::unix::fs::symlink(&sidecar, &alias).unwrap();
        targets.push(alias);
    }
    for path in targets {
        let mut params = selection.clone();
        params["path"] = json!(path.to_string_lossy());
        let error = s.execute(command, &params).unwrap_err().to_string();
        assert!(error.contains("never writes over an original"), "{error}");
        assert_eq!(std::fs::read(&src).unwrap(), original);
        assert_eq!(std::fs::read(&sidecar).unwrap(), b"existing sidecar");
        assert_eq!(std::fs::read(&appended_sidecar).unwrap(), b"appended sidecar");
    }
    // `..` through a folder that does not exist yet could reach the original once it is created
    let mut params = selection.clone();
    params["path"] = json!(dir.join("missing/../IMG_1.jpg").to_string_lossy());
    let error = s.execute(command, &params).unwrap_err().to_string();
    // Windows resolves `..` lexically and finds the original; Unix cannot resolve it and refuses
    assert!(error.contains("cannot be resolved") || error.contains("never writes over an original"), "{error}");
    assert!(!dir.join("missing").exists());
    assert_eq!(std::fs::read(&src).unwrap(), original);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn preset_export_never_overwrites_originals_or_sidecars() {
    preset_export_preserves_originals("preset.export", json!({"ids": ["lc.warm-glow"]}), "preset-export-guard");
}

#[test]
fn curve_preset_export_never_overwrites_originals_or_sidecars() {
    preset_export_preserves_originals("curve.exportPresets", json!({"names": ["Linear"]}), "curve-export-guard");
}

/// A new file named like a photo's sidecar, in the photo's folder, would be read back as that
/// photo's edits: refused even though nothing is there yet.
#[test]
fn preset_export_never_creates_a_photos_sidecar() {
    let (mut s, _, dir, _, _) = library_with_jpeg("preset-export-new-sidecar");
    std::fs::create_dir_all(dir.join("presets")).unwrap();
    for name in ["IMG_1.xmp", "IMG_1.jpg.xmp", "presets/../IMG_1.xmp"] {
        let path = dir.join(name);
        assert!(!path.exists(), "{name} isn't there before the export");
        let error = s.execute("preset.export", &json!({"ids": ["lc.warm-glow"], "path": path.to_string_lossy()})).unwrap_err().to_string();
        assert!(error.contains("XMP sidecar of IMG_1.jpg"), "{error}");
        assert!(!path.exists(), "{name} was not created");
    }
    // the same name in another folder is an ordinary preset file
    let elsewhere = dir.join("presets/IMG_1.xmp");
    s.execute("preset.export", &json!({"ids": ["lc.warm-glow"], "path": elsewhere.to_string_lossy()})).unwrap();
    assert!(elsewhere.exists());
    let _ = std::fs::remove_dir_all(dir);
}

/// #1944: Export Keywords went straight to `std::fs::write`, replacing a library original.
#[test]
fn keyword_export_never_overwrites_originals_or_sidecars() {
    preset_export_preserves_originals("keyword.export", json!({}), "keyword-export-guard");
}

#[test]
fn keyword_export_preserves_the_previous_file_on_write_failure() {
    let dir = temp_dir("keyword-export-failure");
    let mut s = Session::with_demo();
    let path = dir.join("keywords.txt");
    let params = json!({"path": path.to_string_lossy()});
    s.execute("keyword.export", &params).unwrap();
    let previous = std::fs::read(&path).unwrap();
    {
        let _fault = lightcraft_catalog::safe_file::fail_writes_after(4);
        assert!(s.execute("keyword.export", &params).is_err(), "keyword.export must report the failed write");
    }
    assert_eq!(std::fs::read(&path).unwrap(), previous, "the prior export is kept");
    s.execute("keyword.export", &params).unwrap();
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary files remain");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn preset_exports_preserve_previous_files_on_write_failure() {
    let dir = temp_dir("preset-export-failure");
    let mut s = Session::new();
    s.mask_effects.push(crate::cmd::mask_effects::MaskEffect { name: "Glow".into(), ..Default::default() });
    for (command, selection, file) in [
        ("preset.export", json!({"ids": ["lc.warm-glow"]}), "look.lcpreset"),
        ("curve.exportPresets", json!({"names": ["Linear"]}), "curve.lccurve"),
        ("mask.exportEffects", json!({"names": ["Glow"]}), "effects.lceffect"),
    ] {
        let path = dir.join(file);
        let mut params = selection;
        params["path"] = json!(path.to_string_lossy());
        s.execute(command, &params).unwrap();
        let previous = std::fs::read(&path).unwrap();
        {
            let _fault = lightcraft_catalog::safe_file::fail_writes_after(4);
            assert!(s.execute(command, &params).is_err(), "{command} must report the failed write");
        }
        assert_eq!(std::fs::read(&path).unwrap(), previous, "{command} preserves the prior export");
        assert_eq!(s.execute(command, &params).unwrap()["count"], 1, "replacement still succeeds");
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3, "no temporary files remain");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn mask_effect_export_never_overwrites_originals_or_sidecars() {
    preset_export_preserves_originals("mask.exportEffects", json!({"names": ["Glow"]}), "effect-export-guard");
}

fn disk_batch(
    s: &mut Session,
    id: lightcraft_catalog::PhotoId,
    o: &ExportOptions,
    to: &crate::export::Destination,
) -> Result<Vec<serde_json::Value>, String> {
    crate::export::export_batch(s, &[id], o, to, &mut crate::export::write_file, crate::export::Disk::native())
}

/// Issue #93: exporting into the photo's own folder as `{name}` with "Overwrite" replaced the
/// original with the re-encoded render. It is refused now, whatever the policy or exact path.
#[test]
fn export_never_overwrites_an_original() {
    use crate::export::{Conflict, Destination};
    let (mut s, id, dir, src, original) = library_with_jpeg("export-guard");
    let folder = Destination { dir: dir.to_string_lossy().to_string(), exact: None };
    let o = ExportOptions { naming: "{name}".into(), conflict: Conflict::Overwrite, ..Default::default() };
    let err = disk_batch(&mut s, id, &o, &folder).unwrap_err();
    assert!(err.contains("original of IMG_1.jpg"), "{err}");
    assert_eq!(std::fs::read(&src).unwrap(), original, "the original is byte-identical");

    // the exact path of the control channel / MCP, also spelled another way
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    for exact in [src.to_string_lossy().to_string(), dir.join("sub/../IMG_1.jpg").to_string_lossy().to_string()] {
        let to = Destination { dir: String::new(), exact: Some(exact) };
        for conflict in [Conflict::Unique, Conflict::Skip, Conflict::Overwrite] {
            assert!(disk_batch(&mut s, id, &ExportOptions { conflict, ..o.clone() }, &to).unwrap_err().contains("never writes over an original"));
        }
    }
    // the "Original" format re-writing the file onto itself (and its sidecar)
    let orig = ExportOptions { format: ExportFormat::Original, ..o.clone() };
    assert!(disk_batch(&mut s, id, &orig, &folder).is_err());
    assert_eq!(std::fs::read(&src).unwrap(), original);
    assert!(s.execute("export.checkTarget", &json!({"path": src.to_string_lossy()})).is_err());
    assert!(s.execute("export.checkTarget", &json!({"path": dir.join("free.jpg").to_string_lossy()})).is_ok());

    // Unique moves past it; Overwrite still replaces an ordinary earlier export
    let unique = ExportOptions { conflict: Conflict::Unique, ..o.clone() };
    let files = disk_batch(&mut s, id, &unique, &folder).unwrap();
    assert!(files[0]["path"].as_str().unwrap().ends_with("IMG_1-2.jpg"), "{files:?}");
    let earlier = dir.join("IMG_1-2.jpg");
    std::fs::write(&earlier, b"an earlier export").unwrap();
    let named = ExportOptions { naming: "{name}-2".into(), ..o };
    disk_batch(&mut s, id, &named, &folder).unwrap();
    assert_ne!(std::fs::read(&earlier).unwrap(), b"an earlier export", "an ordinary file is overwritten");
    assert_eq!(std::fs::read(&src).unwrap(), original);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #2965: an export that waited its turn is checked against the library as it is when it starts. A
/// file catalogued at its destination while it waited is an original by then, and is not written over.
#[test]
fn a_waiting_export_checks_the_originals_catalogued_while_it_waited() {
    use crate::export::{Conflict, Destination, prepare_export, run_batch};
    let (mut s, id, dir, _src, _) = library_with_jpeg("export-waited");
    let later = dir.join("LATER.jpg");
    let img = lightcraft_raster::Rgba8::from_fn(16, 16, |x, _| [(x * 9) as u8, 40, 200, 255]);
    let theirs = crate::export::encode_image(&img, &ExportOptions::default()).unwrap();
    std::fs::write(&later, &theirs).unwrap();
    let o = ExportOptions { conflict: Conflict::Overwrite, ..Default::default() };
    let to = Destination { dir: String::new(), exact: Some(later.to_string_lossy().to_string()) };
    // prepared while LATER.jpg is still an ordinary file…
    let mut waiting = prepare_export(&mut s, id, &o, 1).unwrap();
    // …which is imported while the export waits
    s.execute("library.import", &json!({"paths": [later.to_string_lossy()]})).unwrap();
    crate::export::refresh_guards(std::slice::from_mut(&mut waiting), s.original_guard());
    let mut write = |path: &str, bytes: &[u8]| crate::export::write_file(path, bytes);
    let files = run_batch(vec![waiting], &o, &to, &mut write, crate::export::Disk::native(), false, &mut |_, _| true).unwrap();
    assert!(files[0]["error"].as_str().is_some_and(|e| e.contains("original")), "{files:?}");
    assert_eq!(std::fs::read(&later).unwrap(), theirs, "the photo catalogued while the export waited is untouched");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #2965: a waiting export keeps the protection of the library it was asked for in when
/// another library is open by the time it starts. Its own photo's original stays untouched.
#[test]
fn a_waiting_export_keeps_its_library_s_originals_across_a_library_switch() {
    use crate::export::{Conflict, Destination, prepare_export, run_batch};
    let (mut s, id, dir, src, original) = library_with_jpeg("export-waited-switch");
    let o = ExportOptions { conflict: Conflict::Overwrite, ..Default::default() };
    // asked to write over its own original: refused at the start
    let to = Destination { dir: String::new(), exact: Some(src.to_string_lossy().to_string()) };
    let mut waiting = prepare_export(&mut s, id, &o, 1).unwrap();
    // while it waits, another library is opened: nothing of the first one is in it
    let (other, _, other_dir, _, _) = library_with_jpeg("export-waited-switch-other");
    crate::export::refresh_guards(std::slice::from_mut(&mut waiting), other.original_guard());
    let mut write = |path: &str, bytes: &[u8]| crate::export::write_file(path, bytes);
    let files = run_batch(vec![waiting], &o, &to, &mut write, crate::export::Disk::native(), false, &mut |_, _| true).unwrap();
    assert!(files[0]["error"].as_str().is_some_and(|e| e.contains("original")), "{files:?}");
    assert_eq!(std::fs::read(&src).unwrap(), original, "the original of the library it was asked in is untouched");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&other_dir);
}

/// The exact target's identity can change while collisions are probed. Check it again before
/// writing the group, without losing the early refusal before Unique or Skip chooses a name.
#[test]
fn explicit_export_rechecks_the_original_guard_after_collision_probes() {
    use crate::export::{Conflict, Destination, Disk, export_batch};
    for sidecar in [false, true] {
        let (mut s, id, dir, src, original) = library_with_jpeg("export-exact-recheck");
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let target = out.join("IMG_1.jpg");
        let protected = if sidecar { src.with_extension("xmp") } else { src.clone() };
        let changed = if sidecar { target.with_extension("xmp") } else { target.clone() };
        if sidecar {
            std::fs::write(&protected, b"original sidecar").unwrap();
        }
        if let Err(error) = std::fs::hard_link(&protected, &changed) {
            let _ = std::fs::remove_dir_all(&dir);
            lightcraft_testkit::skip!(System, "no hard links in {}: {error}", dir.display());
            return;
        }
        std::fs::remove_file(&changed).unwrap();
        let to = Destination { dir: String::new(), exact: Some(target.to_string_lossy().into()) };
        let opts = ExportOptions { format: ExportFormat::Original, conflict: Conflict::Overwrite, ..Default::default() };
        let probed = std::cell::Cell::new(false);
        let exists = |path: &str| {
            if std::path::Path::new(path) == changed && !probed.replace(true) {
                std::fs::hard_link(&protected, &changed).unwrap();
            }
            std::path::Path::new(path).exists()
        };
        let mut written = Vec::new();
        let mut write = |path: &str, _: &[u8]| {
            written.push(path.to_string());
            Ok(())
        };
        let error = export_batch(&mut s, &[id], &opts, &to, &mut write, Disk::with_exists(&exists)).unwrap_err();
        assert!(probed.get(), "the target changed after its early validation");
        assert!(error.contains("never writes over an original"), "{error}");
        assert!(written.is_empty(), "the image and sidecar are both refused");
        assert_eq!(std::fs::read(&src).unwrap(), original);
        if sidecar {
            assert!(!target.exists());
            assert_eq!(std::fs::read(protected).unwrap(), b"original sidecar");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn an_explicit_export_path_cannot_fall_back_to_batch_names() {
    use crate::export::{Destination, Disk, export_batch};
    let (mut s, id, dir, _, _) = library_with_jpeg("export-exact-multiple");
    let to = Destination { dir: String::new(), exact: Some("chosen.jpg".into()) };
    let mut write = |_: &str, _: &[u8]| panic!("an ambiguous destination must not write");
    let err = export_batch(&mut s, &[id, id], &ExportOptions::default(), &to, &mut write, Disk::with_exists(&|_| false)).unwrap_err();
    assert!(err.contains("exactly one photo"), "{err}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #1405: explicit paths must honor the same conflict policy as folder exports.
#[test]
fn explicit_export_paths_preserve_existing_files_and_rename_or_skip() {
    use crate::export::{Conflict, Destination};
    let (mut s, id, dir, src, original) = library_with_jpeg("export-exact-conflict");
    let target = dir.join("chosen.name.jpg");
    let next = dir.join("chosen.name-2.jpg");
    std::fs::write(&target, b"precious existing file").unwrap();
    std::fs::write(&next, b"previous numbered export").unwrap();
    let to = Destination { dir: dir.join("unused").to_string_lossy().into(), exact: Some(target.to_string_lossy().into()) };
    let opts = ExportOptions::default();
    let skipped = disk_batch(&mut s, id, &ExportOptions { conflict: Conflict::Skip, ..opts.clone() }, &to).unwrap();
    assert_eq!(skipped[0]["skipped"], target.to_string_lossy().as_ref());
    assert_eq!(std::fs::read(&target).unwrap(), b"precious existing file");
    let unique = disk_batch(&mut s, id, &opts, &to).unwrap();
    assert_eq!(std::path::Path::new(unique[0]["path"].as_str().unwrap()), dir.join("chosen.name-3.jpg"));
    assert!(lightcraft_codecs::decode(&std::fs::read(dir.join("chosen.name-3.jpg")).unwrap(), Default::default()).is_ok());
    assert_eq!(std::fs::read(&target).unwrap(), b"precious existing file");
    assert_eq!(std::fs::read(&next).unwrap(), b"previous numbered export");
    disk_batch(&mut s, id, &ExportOptions { conflict: Conflict::Overwrite, ..opts }, &to).unwrap();
    assert!(lightcraft_codecs::decode(&std::fs::read(&target).unwrap(), Default::default()).is_ok());
    assert_eq!(std::fs::read(&src).unwrap(), original);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn explicit_export_paths_keep_sidecars_with_the_selected_basename() {
    use crate::export::{Conflict, Destination};
    let (mut s, id, dir, _, original) = library_with_jpeg("export-exact-sidecar");
    let target = dir.join("chosen.jpg");
    let sidecar = dir.join("chosen.xmp");
    std::fs::write(&sidecar, b"precious sidecar").unwrap();
    let to = Destination { dir: String::new(), exact: Some(target.to_string_lossy().into()) };
    let opts = ExportOptions { format: ExportFormat::Original, ..Default::default() };
    let skipped = disk_batch(&mut s, id, &ExportOptions { conflict: Conflict::Skip, ..opts.clone() }, &to).unwrap();
    assert_eq!(skipped[0]["skipped"], target.to_string_lossy().as_ref());
    assert!(!target.exists());
    let unique = disk_batch(&mut s, id, &opts, &to).unwrap();
    assert_eq!(std::path::Path::new(unique[0]["path"].as_str().unwrap()), dir.join("chosen-2.jpg"));
    assert_eq!(std::path::Path::new(unique[0]["sidecars"][0].as_str().unwrap()), dir.join("chosen-2.xmp"));
    assert_eq!(std::fs::read(dir.join("chosen-2.jpg")).unwrap(), original);
    assert!(std::fs::read_to_string(dir.join("chosen-2.xmp")).unwrap().contains("xmpmeta"));
    assert_eq!(std::fs::read(&sidecar).unwrap(), b"precious sidecar");
    disk_batch(&mut s, id, &ExportOptions { conflict: Conflict::Overwrite, ..opts }, &to).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), original);
    assert!(std::fs::read_to_string(&sidecar).unwrap().contains("xmpmeta"));
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn native_export_treats_a_trailing_backslash_as_part_of_the_filename() {
    use crate::export::Destination;
    let (mut s, id, dir, _, original) = library_with_jpeg("export-exact-backslash");
    let target = dir.join("chosen.v1\\");
    std::fs::write(&target, b"existing file").unwrap();
    let to = Destination { dir: String::new(), exact: Some(target.to_string_lossy().into()) };
    let opts = ExportOptions { format: ExportFormat::Original, ..Default::default() };
    let files = disk_batch(&mut s, id, &opts, &to).unwrap();
    let numbered = dir.join("chosen-2.v1\\");
    let sidecar = numbered.with_extension("xmp");
    assert_eq!(files[0]["path"], numbered.to_string_lossy().as_ref());
    assert_eq!(files[0]["sidecars"][0], sidecar.to_string_lossy().as_ref());
    assert_eq!(std::fs::read(numbered).unwrap(), original);
    assert!(sidecar.is_file());
    assert_eq!(std::fs::read(target).unwrap(), b"existing file");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn explicit_export_paths_preserve_windows_and_relative_basename_groups() {
    use crate::export::{Conflict, Destination, DestinationMode, Disk, export_batch};
    let (mut s, id, dir, _, _) = library_with_jpeg("export-exact-paths");
    for (target, next, expected) in [
        (r"C:\album.v1\chosen.name.jpg", r"C:\album.v1\chosen.name-2.jpg", r"C:\album.v1\chosen.name-3.jpg"),
        ("album.v1/chosen.name.jpg", "album.v1/chosen.name-2.jpg", "album.v1/chosen.name-3.jpg"),
        ("chosen.name.jpg", "chosen.name-2.jpg", "chosen.name-3.jpg"),
    ] {
        let sidecar = std::path::Path::new(target).with_extension("xmp").to_string_lossy().into_owned();
        let expected_sidecar = std::path::Path::new(expected).with_extension("xmp").to_string_lossy().into_owned();
        // An explicit path takes precedence over both destinationMode and subfolder.
        let to = Destination { dir: "unused".into(), exact: Some(target.into()) };
        let opts = ExportOptions {
            format: ExportFormat::Original,
            destination_mode: DestinationMode::SameAsOriginal,
            subfolder: "ignored".into(),
            ..Default::default()
        };
        for conflict in [Conflict::Skip, Conflict::Unique, Conflict::Overwrite] {
            let mut written = Vec::new();
            let mut write = |p: &str, _: &[u8]| {
                written.push(p.to_string());
                Ok(())
            };
            let files = export_batch(
                &mut s,
                &[id],
                &ExportOptions { conflict, ..opts.clone() },
                &to,
                &mut write,
                Disk::with_exists(&|p| p == sidecar || p == next),
            )
            .unwrap();
            match conflict {
                Conflict::Skip => {
                    assert_eq!(files[0]["skipped"], target);
                    assert!(written.is_empty());
                }
                Conflict::Unique => {
                    assert_eq!(files[0]["path"], expected);
                    assert_eq!(written, [expected_sidecar.clone(), expected.to_string()]);
                }
                Conflict::Overwrite => {
                    assert_eq!(files[0]["path"], target);
                    assert_eq!(written, [sidecar.clone(), target.to_string()]);
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn explicit_original_export_refuses_the_same_name_for_image_and_sidecar() {
    use crate::export::{Conflict, Destination};
    let (mut s, id, dir, _, _) = library_with_jpeg("export-exact-same-name");
    let target = dir.join("chosen.xmp");
    let to = Destination { dir: String::new(), exact: Some(target.to_string_lossy().into()) };
    for conflict in [Conflict::Unique, Conflict::Skip, Conflict::Overwrite] {
        let opts = ExportOptions { format: ExportFormat::Original, conflict, ..Default::default() };
        let err = disk_batch(&mut s, id, &opts, &to).unwrap_err();
        assert!(err.contains("different file names"), "{err}");
        assert!(!target.exists());
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Review of #1405: an explicit path naming a folder is refused, not renamed to `out-2` beside it.
#[test]
fn explicit_export_path_to_a_folder_is_refused_under_every_policy() {
    use crate::export::{Conflict, Destination};
    let (mut s, id, dir, _, _) = library_with_jpeg("export-exact-folder");
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let spellings = [
        out.to_string_lossy().into_owned(),
        format!("{}/", out.display()),
        format!("{}/", dir.join("new").display()),
        #[cfg(windows)]
        format!("{}\\", dir.join("new").display()),
    ];
    for exact in spellings {
        for conflict in [Conflict::Unique, Conflict::Skip, Conflict::Overwrite] {
            let to = Destination { dir: String::new(), exact: Some(exact.clone()) };
            let err = disk_batch(&mut s, id, &ExportOptions { conflict, ..Default::default() }, &to).unwrap_err();
            assert!(err.contains("is a folder"), "{exact} {conflict:?}: {err}");
        }
    }
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0, "nothing written inside it");
    assert!(!dir.join("out-2").exists() && !dir.join("new").exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn explicit_original_export_treats_protected_sidecars_as_collisions() {
    use crate::export::{Conflict, Destination};
    let (mut s, id, dir, src, original) = library_with_jpeg("export-exact-original-sidecar");
    let target = dir.join("IMG_1.jpeg");
    let sidecar = src.with_extension("xmp");
    let to = Destination { dir: String::new(), exact: Some(target.to_string_lossy().into()) };
    let opts = ExportOptions { format: ExportFormat::Original, ..Default::default() };
    for existing in [false, true] {
        let check_protected = || {
            assert!(!target.exists());
            if existing {
                assert_eq!(std::fs::read(&sidecar).unwrap(), b"the original's sidecar");
            } else {
                assert!(!sidecar.exists());
            }
        };
        if existing {
            std::fs::write(&sidecar, b"the original's sidecar").unwrap();
        }
        let skipped = disk_batch(&mut s, id, &ExportOptions { conflict: Conflict::Skip, ..opts.clone() }, &to).unwrap();
        assert_eq!(skipped[0]["skipped"], target.to_string_lossy().as_ref());
        check_protected();
        let err = disk_batch(&mut s, id, &ExportOptions { conflict: Conflict::Overwrite, ..opts.clone() }, &to).unwrap_err();
        assert!(err.contains("XMP sidecar of IMG_1.jpg"), "{err}");
        check_protected();
        let unique = disk_batch(&mut s, id, &opts, &to).unwrap();
        let numbered = dir.join("IMG_1-2.jpeg");
        let numbered_sidecar = numbered.with_extension("xmp");
        assert_eq!(unique[0]["path"], numbered.to_string_lossy().as_ref());
        assert_eq!(unique[0]["sidecars"][0], numbered_sidecar.to_string_lossy().as_ref());
        assert_eq!(std::fs::read(&numbered).unwrap(), original);
        assert!(std::fs::read_to_string(&numbered_sidecar).unwrap().contains("xmpmeta"));
        check_protected();
        std::fs::remove_file(numbered).unwrap();
        std::fs::remove_file(numbered_sidecar).unwrap();
    }
    assert_eq!(std::fs::read(src).unwrap(), original);
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn explicit_original_export_treats_dangling_links_as_taken_names() {
    use crate::export::{Conflict, Destination};
    let (mut s, id, dir, _, original) = library_with_jpeg("export-exact-dangling-link");
    let missing = dir.join("missing");
    let opts = ExportOptions { format: ExportFormat::Original, ..Default::default() };
    for (stem, extension) in [("image-link", "jpg"), ("sidecar-link", "xmp")] {
        let target = dir.join(format!("{stem}.jpg"));
        let link = target.with_extension(extension);
        std::os::unix::fs::symlink(&missing, &link).unwrap();
        let other_extension = if extension == "jpg" { "xmp" } else { "jpg" };
        let other = target.with_extension(other_extension);
        let to = Destination { dir: String::new(), exact: Some(target.to_string_lossy().into()) };
        let skipped = disk_batch(&mut s, id, &ExportOptions { conflict: Conflict::Skip, ..opts.clone() }, &to).unwrap();
        assert_eq!(skipped[0]["skipped"], target.to_string_lossy().as_ref());
        assert_eq!(std::fs::read_link(&link).unwrap(), missing);
        assert!(!other.exists());

        let unique = disk_batch(&mut s, id, &opts, &to).unwrap();
        let numbered = dir.join(format!("{stem}-2.jpg"));
        let numbered_sidecar = numbered.with_extension("xmp");
        assert_eq!(unique[0]["path"], numbered.to_string_lossy().as_ref());
        assert_eq!(unique[0]["sidecars"][0], numbered_sidecar.to_string_lossy().as_ref());
        assert_eq!(std::fs::read(numbered).unwrap(), original);
        assert!(numbered_sidecar.is_file());
        assert_eq!(std::fs::read_link(link).unwrap(), missing);
        assert!(!other.exists());
        assert!(!missing.exists());
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #93: the XMP sidecar of an "Original" export ignored the conflict policy.
#[test]
fn export_sidecars_follow_the_conflict_policy() {
    use crate::export::{Conflict, Destination};
    let (mut s, id, dir, _src, original) = library_with_jpeg("export-sidecar");
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let theirs = out.join("IMG_1.xmp");
    std::fs::write(&theirs, b"someone else's sidecar").unwrap();
    let to = Destination { dir: out.to_string_lossy().to_string(), exact: None };
    let o = ExportOptions { format: ExportFormat::Original, naming: "{name}".into(), ..Default::default() };

    // Unique: the photo and its sidecar both move to the next free name
    let files = disk_batch(&mut s, id, &ExportOptions { conflict: Conflict::Unique, ..o.clone() }, &to).unwrap();
    assert!(files[0]["path"].as_str().unwrap().ends_with("IMG_1-2.jpg"), "{files:?}");
    assert!(files[0]["sidecars"][0].as_str().unwrap().ends_with("IMG_1-2.xmp"), "{files:?}");
    assert_eq!(std::fs::read(&theirs).unwrap(), b"someone else's sidecar");
    assert_eq!(std::fs::read(out.join("IMG_1-2.jpg")).unwrap(), original);
    // Skip: a taken sidecar name skips the photo
    std::fs::remove_file(out.join("IMG_1-2.jpg")).unwrap();
    std::fs::remove_file(out.join("IMG_1-2.xmp")).unwrap();
    let files = disk_batch(&mut s, id, &ExportOptions { conflict: Conflict::Skip, ..o.clone() }, &to).unwrap();
    assert!(files[0]["skipped"].as_str().is_some(), "{files:?}");
    assert!(!out.join("IMG_1.jpg").exists());
    assert_eq!(std::fs::read(&theirs).unwrap(), b"someone else's sidecar");
    // Overwrite: replaced, as asked
    disk_batch(&mut s, id, &ExportOptions { conflict: Conflict::Overwrite, ..o }, &to).unwrap();
    assert!(std::fs::read_to_string(&theirs).unwrap().contains("xmpmeta"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A sidecar that cannot be replaced must not leave the new clip beside the old metadata: the
/// clip is only published once its sidecars are written, and an earlier group is restored.
#[test]
fn a_failed_sidecar_write_keeps_the_previous_clip_and_metadata() {
    use crate::export::{Conflict, Destination};
    let (mut s, id, dir, _src, _) = library_with_jpeg("export-sidecar-failure");
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let to = Destination { dir: out.to_string_lossy().to_string(), exact: None };
    let o = ExportOptions { format: ExportFormat::Original, naming: "{name}".into(), conflict: Conflict::Overwrite, ..Default::default() };
    disk_batch(&mut s, id, &o, &to).unwrap();
    let (clip, side) = (out.join("IMG_1.jpg"), out.join("IMG_1.xmp"));
    // Make the existing clip differ from what this export would write: a bug that replaced it
    // before its sidecar failed would otherwise leave the same bytes and go unnoticed.
    std::fs::write(&clip, b"an earlier export").unwrap();
    let (previous_clip, previous_side) = (std::fs::read(&clip).unwrap(), std::fs::read(&side).unwrap());
    let err = crate::export::export_batch(
        &mut s,
        &[id],
        &o,
        &to,
        &mut |path, bytes| {
            if path.ends_with(".xmp") { Err("injected sidecar failure".to_string()) } else { crate::export::write_file(path, bytes) }
        },
        crate::export::Disk::with_exists(&|p| std::path::Path::new(p).exists()),
    )
    .unwrap_err();
    assert!(err.contains("injected sidecar failure"), "{err}");
    assert_eq!(std::fs::read(&clip).unwrap(), previous_clip, "the clip is not replaced when its metadata cannot be");
    assert_eq!(std::fs::read(&side).unwrap(), previous_side);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An Original export's sidecar carries the film fields under the export's metadata policy, as a rendered export does:
/// All writes the three, All except camera the stock only, Copyright and None none.
#[test]
fn an_original_exports_sidecar_follows_the_metadata_policy_for_film_fields() {
    use crate::export::{Destination, MetadataPolicy};
    let (mut s, id, dir, _src, _) = library_with_jpeg("export-film-policy");
    let params = json!({"ids": [id.0], "filmStock": "Portra 400", "filmCamera": "Pentax K1000", "filmLens": "SMC 50mm f/2"});
    s.execute("photo.setMeta", &params).unwrap();
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let to = Destination { dir: out.to_string_lossy().to_string(), exact: None };
    for (policy, want) in [
        (MetadataPolicy::All, [true, true, true]),
        (MetadataPolicy::AllExceptCamera, [true, false, false]),
        (MetadataPolicy::Copyright, [false, false, false]),
        (MetadataPolicy::None, [false, false, false]),
    ] {
        let o = ExportOptions {
            format: ExportFormat::Original,
            naming: "{name}".into(),
            metadata: policy,
            conflict: crate::export::Conflict::Overwrite,
            ..Default::default()
        };
        disk_batch(&mut s, id, &o, &to).unwrap();
        let xmp = std::fs::read_to_string(out.join("IMG_1.xmp")).unwrap();
        let has = ["lc:filmStock", "lc:filmCamera", "lc:filmLens"].map(|name| xmp.contains(name));
        assert_eq!(has, want, "{policy:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #93: the native writer truncated the target first; a failure mid-write (full disk,
/// unplugged drive) now leaves the previous file intact and no partial one.
#[test]
fn a_failed_export_write_keeps_the_previous_file() {
    use crate::export::{Conflict, Destination};
    let (mut s, id, dir, _src, _) = library_with_jpeg("export-midwrite");
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let prev = out.join("IMG_1.jpg");
    std::fs::write(&prev, b"last week's export").unwrap();
    let to = Destination { dir: out.to_string_lossy().to_string(), exact: None };
    let o = ExportOptions { conflict: Conflict::Overwrite, ..Default::default() };
    {
        let _fault = lightcraft_catalog::safe_file::fail_writes_after(100);
        let err = disk_batch(&mut s, id, &o, &to).unwrap_err();
        assert!(err.contains("injected"), "{err}");
    }
    assert_eq!(std::fs::read(&prev).unwrap(), b"last week's export");
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1, "no temp file left behind");
    disk_batch(&mut s, id, &o, &to).unwrap();
    assert_ne!(std::fs::read(&prev).unwrap(), b"last week's export");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn export_protects_the_target_of_an_imported_symlink() {
    use crate::export::{Conflict, Destination};
    let (original_session, _, dir, src, original) = library_with_jpeg("export-symlink-original");
    drop(original_session);
    let alias = dir.join("alias.jpg");
    std::os::unix::fs::symlink(&src, &alias).unwrap();
    let sidecar = dir.join("metadata.xmp");
    std::fs::write(&sidecar, b"<x/>").unwrap();
    std::os::unix::fs::symlink(&sidecar, alias.with_extension("xmp")).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [alias.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    s.execute("develop.set", &json!({"ids": [id.0], "control": "light.exposure", "value": 1.0})).unwrap();
    let o = ExportOptions { conflict: Conflict::Overwrite, ..Default::default() };
    let to = Destination { dir: String::new(), exact: Some(src.to_string_lossy().to_string()) };
    let result = disk_batch(&mut s, id, &o, &to);
    assert!(result.is_err(), "export replaced the original through its imported alias: {result:?}");
    assert_eq!(std::fs::read(&src).unwrap(), original);
    assert!(s.execute("export.checkTarget", &json!({"path": src.to_string_lossy()})).is_err());
    assert!(s.execute("export.checkTarget", &json!({"path": sidecar.to_string_lossy()})).is_err());
    assert_eq!(std::fs::read(&sidecar).unwrap(), b"<x/>");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #134: exports can always be made again, so they are written atomically but not synced to
/// disk file by file; an edit copy that becomes a library photo still is.
#[test]
fn exports_are_atomic_without_a_sync() {
    use crate::export::{Conflict, Destination};
    use lightcraft_catalog::safe_file::syncs_on_this_thread;
    let (mut s, id, dir, _src, _) = library_with_jpeg("export-nosync");
    let out = dir.join("out");
    let to = Destination { dir: out.to_string_lossy().to_string(), exact: None };
    let o = ExportOptions { conflict: Conflict::Unique, ..Default::default() };
    let before = syncs_on_this_thread();
    for _ in 0..3 {
        disk_batch(&mut s, id, &o, &to).unwrap();
    }
    // a volume that refuses the read-only reopen has each export synced instead (issue #6782)
    #[cfg(windows)]
    let expected = if lightcraft_catalog::safe_file::reopens_read_only(&dir).unwrap() { 0 } else { 3 };
    #[cfg(not(windows))]
    let expected = 0;
    assert_eq!(syncs_on_this_thread() - before, expected, "no per-file sync for exports");
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 3, "three exports, no temp files");
    let before_durable = syncs_on_this_thread();
    crate::export::write_file_durable(&out.join("edit.tif").to_string_lossy(), b"tiff").unwrap();
    assert!(syncs_on_this_thread() > before_durable, "the durable writer syncs");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The demo library's ocean sunset (a sun far above SDR white), selected and active.
fn sunset(s: &mut Session) -> lightcraft_catalog::PhotoId {
    let id = s.catalog.photos().find(|p| p.meta.title == "Golden horizon").map(|p| p.id).unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    id
}

#[test]
fn hdr_jpeg_export_writes_a_gain_map_and_sdr_edits_stay_plain() {
    use lightcraft_codecs::gainmap;
    let mut s = Session::with_demo();
    let id = sunset(&mut s);
    let o = ExportOptions::from_json(&json!({"longEdge": 320, "hdr": true}));
    assert!(o.hdr_output());
    // no HDR edit: an ordinary JPEG even with HDR output asked for
    let plain = export_photo(&mut s, id, &o, 1).unwrap();
    assert!(!gainmap::is_gain_map_jpeg(&plain.bytes));

    let r = s.execute("develop.hdr", &json!({"enabled": true, "maxEv": 3})).unwrap();
    assert_eq!(r["enabled"], true);
    let e = export_photo(&mut s, id, &o, 1).unwrap();
    assert!(gainmap::is_gain_map_jpeg(&e.bytes));
    let gm = gainmap::read_jpeg(&e.bytes).unwrap();
    assert!(gm.meta.alternate_headroom > 0.5 && gm.meta.alternate_headroom <= 3.05, "headroom {}", gm.meta.alternate_headroom);
    // the base is the SDR rendition: the same pixels as the SDR export (the decoders agree)
    let a = lightcraft_codecs::decode(&e.bytes, Default::default()).unwrap();
    let b = lightcraft_codecs::decode(&plain.bytes, Default::default()).unwrap();
    assert_eq!((a.width, a.height), (b.width, b.height));
    let diff = a.image.data.iter().zip(&b.image.data).map(|(p, q)| (p[1] - q[1]).abs()).fold(0.0f32, f32::max);
    assert!(diff < 0.02, "base differs from the SDR export by {diff}");
    // HDR off again: the gain map goes away
    s.execute("develop.hdr", &json!({"enabled": false})).unwrap();
    assert!(!gainmap::is_gain_map_jpeg(&export_photo(&mut s, id, &o, 1).unwrap().bytes));
}

#[test]
fn hdr_float_tiff_keeps_highlights_above_white() {
    let mut s = Session::with_demo();
    let id = sunset(&mut s);
    s.execute("develop.hdr", &json!({"enabled": true, "maxEv": 2})).unwrap();
    let max_of = |s: &mut Session, hdr: bool| {
        let o = ExportOptions::from_json(&json!({"longEdge": 240, "format": "tiff", "bitDepth": 32, "hdr": hdr}));
        let e = export_photo(s, id, &o, 1).unwrap();
        let d = lightcraft_codecs::decode(&e.bytes, Default::default()).unwrap();
        d.image.data.iter().flat_map(|p| p.iter().copied()).fold(0.0f32, f32::max)
    };
    let hdr = max_of(&mut s, true);
    let sdr = max_of(&mut s, false);
    assert!(sdr <= 1.0 + 1e-3, "SDR float TIFF stays in 0..1 ({sdr})");
    assert!(hdr > 1.2 && hdr <= 4.0 + 1e-3, "HDR float TIFF max {hdr}");
}

#[test]
fn hdr_avif_export_is_pq_rec2020() {
    let mut s = Session::with_demo();
    let id = sunset(&mut s);
    let o = ExportOptions::from_json(&json!({"longEdge": 160, "format": "avif", "hdr": true, "quality": 70}));
    assert!(o.hdr_output());
    let sdr = export_photo(&mut s, id, &o, 1).unwrap();
    s.execute("develop.hdr", &json!({"enabled": true, "maxEv": 2})).unwrap();
    let hdr = export_photo(&mut s, id, &o, 1).unwrap();
    // the `colr` nclx box: BT.2020 primaries (9), PQ (16), BT.2020 NCL (9), full range
    let nclx = |b: &[u8]| b.windows(4).position(|w| w == b"nclx").map(|i| b[i + 4..i + 11].to_vec());
    let c = nclx(&hdr.bytes).expect("colr nclx box");
    assert_eq!(c, vec![0, 9, 0, 16, 0, 9, 0x80]);
    assert!(hdr.bytes.windows(4).any(|w| w == b"clli"), "content light level box");
    // a photo without an HDR edit exports as an ordinary (sRGB) AVIF
    assert!(nclx(&sdr.bytes).is_none_or(|c| c[3] != 16));
}

#[test]
fn hdr_avif_export_hlg() {
    let mut s = Session::with_demo();
    let id = sunset(&mut s);
    let o = ExportOptions::from_json(&json!({"longEdge": 160, "format": "avif", "hdr": true, "hdrTransfer": "hlg", "quality": 70}));
    assert_eq!(o.hdr_transfer, crate::export::HdrCurve::Hlg);
    assert_eq!(o.to_json()["hdrTransfer"], "hlg");
    s.execute("develop.hdr", &json!({"enabled": true, "maxEv": 2})).unwrap();
    let hdr = export_photo(&mut s, id, &o, 1).unwrap();
    // nclx: BT.2020 primaries (9), HLG (18), BT.2020 NCL (9), full range; no content light level box
    let i = hdr.bytes.windows(4).position(|w| w == b"nclx").expect("colr nclx box");
    assert_eq!(hdr.bytes[i + 4..i + 11].to_vec(), vec![0, 9, 0, 18, 0, 9, 0x80]);
    assert!(!hdr.bytes.windows(4).any(|w| w == b"clli"));
}

/// An exported AVIF's metadata reads back (issue #693: HEIF-family files had no metadata reader).
/// avif-serialize writes the EXIF as an `Exif` item in two extents, its offset field and the TIFF.
#[test]
fn exported_avif_metadata_reads_back() {
    use lightcraft_catalog::{Catalog, Photo, PhotoId, Source};
    let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "jpeg", 10, 10, "2026-09-30T00:00:00");
    p.meta.camera = "Synthetic X2".into();
    p.captured = Some("2026-10-12T12:34:56".into());
    let m = crate::export::export_metadata(&p, &Catalog::new(), &ExportOptions::default()).unwrap();
    let img = lightcraft_raster::Rgba8::new(48, 32);
    let avif = crate::export::encode_with_metadata(&img, &ExportOptions::from_json(&json!({"format": "avif", "quality": 60})), Some(&m)).unwrap();
    assert_eq!(lightcraft_codecs::sniff(&avif), Some(lightcraft_codecs::Format::Avif));
    let back = lightcraft_meta::extract(&avif);
    assert_eq!(back.model.as_deref(), Some("Synthetic X2"));
    assert_eq!(back.capture_time.map(|d| d.to_iso()).as_deref(), Some("2026-10-12T12:34:56"));
}

/// "Remove location info" holds for the file-copying formats too: the sidecar and the DNG's
/// packet carry no location, and an original that embeds GPS is refused rather than copied.
#[test]
fn remove_location_holds_for_original_and_dng_exports() {
    let dir = temp_dir("export-noloc");
    let gps =
        lightcraft_meta::Metadata { gps: Some(lightcraft_meta::Gps { latitude: 48.85, longitude: 2.35, altitude: None }), ..Default::default() };
    // a raw with no embedded GPS, located in the catalog
    let raw = dir.join("Raw.dng");
    std::fs::write(&raw, synthetic_dng_with(None, Default::default())).unwrap();
    // a JPEG with GPS in its EXIF
    let jpg = dir.join("Geo.jpg");
    let img = lightcraft_raster::Rgba8::from_fn(32, 24, |x, y| [(x * 8) as u8, (y * 10) as u8, 90, 255]);
    let exif = lightcraft_meta::write_exif(&gps);
    let meta = lightcraft_codecs::EncodeMeta { exif: Some(&exif), ..Default::default() };
    std::fs::write(&jpg, lightcraft_codecs::encode_jpeg(&lightcraft_codecs::EncodeImage::rgba8(&img), 90, Default::default(), &meta).unwrap())
        .unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy(), jpg.to_string_lossy()]})).unwrap();
    let id = |s: &Session, n: &str| s.catalog.photos().find(|p| p.file_name == n).unwrap().id;
    let (rid, jid) = (id(&s, "Raw.dng"), id(&s, "Geo.jpg"));
    s.execute("photo.setMeta", &json!({"ids": [rid.0, jid.0], "gps": [48.85, 2.35], "city": "Paris"})).unwrap();
    let opts = |f: &str, remove: bool| ExportOptions::from_json(&json!({"format": f, "removeLocation": remove}));

    // original raw: the sidecar keeps the location unless it is removed
    let side = |e: &crate::export::Exported| lightcraft_meta::parse_xmp(std::str::from_utf8(&e.sidecars[0].1).unwrap()).unwrap().metadata;
    let kept = side(&export_photo(&mut s, rid, &opts("original", false), 1).unwrap());
    assert!(kept.gps.is_some() && kept.city.is_some());
    let gone = side(&export_photo(&mut s, rid, &opts("original", true), 1).unwrap());
    assert!(gone.gps.is_none() && gone.city.is_none(), "{gone:?}");

    // dng: the embedded packet
    let e = export_photo(&mut s, rid, &opts("dng", false), 1).unwrap();
    assert!(lightcraft_meta::extract(&e.bytes).gps.is_some());
    let e = export_photo(&mut s, rid, &opts("dng", true), 1).unwrap();
    let m = lightcraft_meta::extract(&e.bytes);
    assert!(m.gps.is_none() && m.city.is_none(), "{m:?}");

    // original JPEG embedding GPS: copied as is normally, refused when the location must go
    let e = export_photo(&mut s, jid, &opts("original", false), 1).unwrap();
    assert!(lightcraft_meta::extract(&e.bytes).gps.is_some());
    let err = export_photo(&mut s, jid, &opts("original", true), 1).err().unwrap();
    assert!(err.contains("can't remove the location") && err.contains("export as JPEG"), "{err}");
    assert!(!err.contains("DNG"), "a JPEG can't be exported as DNG: {err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_location_refuses_original_with_embedded_place_names() {
    let dir = temp_dir("export-noloc-place-fields");
    let value = "Embedded Place";
    let cases = [
        ("sublocation", lightcraft_meta::Metadata { sublocation: Some(value.into()), ..Default::default() }),
        ("city", lightcraft_meta::Metadata { city: Some(value.into()), ..Default::default() }),
        ("state", lightcraft_meta::Metadata { state: Some(value.into()), ..Default::default() }),
        ("country", lightcraft_meta::Metadata { country: Some(value.into()), ..Default::default() }),
    ];
    let mut paths = Vec::new();
    for (name, metadata) in &cases {
        let path = dir.join(format!("{name}.jpg"));
        std::fs::write(&path, jpeg_with_xmp(metadata)).unwrap();
        paths.push(path.to_string_lossy().to_string());
    }

    let mut session = Session::new().with_fs();
    session.execute("library.import", &json!({"paths": paths})).unwrap();
    let options = ExportOptions { format: ExportFormat::Original, remove_location: true, ..Default::default() };
    for (name, _) in cases {
        let photo_id = session.catalog.photos().find(|p| p.file_name == format!("{name}.jpg")).unwrap().id;
        let original = std::fs::read(dir.join(format!("{name}.jpg"))).unwrap();
        let embedded = lightcraft_meta::try_extract(&original).unwrap();
        assert!(embedded.gps.is_none(), "{name} fixture should isolate place names");
        let place_name = match name {
            "sublocation" => embedded.sublocation.as_deref(),
            "city" => embedded.city.as_deref(),
            "state" => embedded.state.as_deref(),
            "country" => embedded.country.as_deref(),
            _ => None,
        };
        assert_eq!(place_name, Some(value), "{name} fixture should be parsed");
        let error = export_photo(&mut session, photo_id, &options, 1).err().expect("embedded place name should refuse Original export");
        assert!(error.contains("place names") && error.contains("export as JPEG or TIFF"), "{name}: {error}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A place only an IPTC Extension LocationShown holds, which the catalog doesn't model, still
/// refuses an Original copy with Remove Location on, for JPEG and PSD alike.
#[test]
fn remove_location_refuses_original_with_iptc_extension_location_xmp() {
    let dir = temp_dir("export-noloc-iptc-extension");
    let packet = concat!(
        r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" "#,
        r#"xmlns:place="http://iptc.org/std/Iptc4xmpExt/2008-02-29/">"#,
        r#"<rdf:Description><place:LocationShown><rdf:Bag><rdf:li rdf:parseType="Resource">"#,
        r#"<place:City>Rome</place:City></rdf:li></rdf:Bag></place:LocationShown></rdf:Description></rdf:RDF>"#
    );
    let pixels = [96u8; 12];
    let image = lightcraft_codecs::EncodeImage::new(2, 2, 3, lightcraft_codecs::Samples::U8(&pixels));
    let encoded = lightcraft_codecs::EncodeMeta { xmp: Some(packet), ..Default::default() };
    let jpeg = lightcraft_codecs::encode_jpeg(&image, 90, lightcraft_codecs::ChromaSubsampling::S444, &encoded).unwrap();
    let psd = lightcraft_codecs::encode_psd(&image, &encoded).unwrap();
    let cases = [("Location.jpg", jpeg), ("Location.psd", psd)];
    let mut paths = Vec::new();
    for (name, bytes) in &cases {
        let path = dir.join(name);
        let metadata = lightcraft_meta::try_extract(bytes).unwrap();
        assert!(metadata.gps.is_none() && metadata.city.is_none(), "the catalog metadata does not expose this IPTC field");
        std::fs::write(&path, bytes).unwrap();
        paths.push(path.to_string_lossy().to_string());
    }

    let mut session = Session::new().with_fs();
    session.execute("library.import", &json!({"paths": paths})).unwrap();
    let options = ExportOptions { format: ExportFormat::Original, remove_location: true, ..Default::default() };
    for (name, _) in cases {
        let id = session.catalog.photos().find(|photo| photo.file_name == name).unwrap().id;
        let error = export_photo(&mut session, id, &options, 1).err().expect("IPTC Extension location must refuse Original export");
        assert!(error.contains("other XMP location metadata"), "{name}: {error}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_location_refuses_original_with_unreadable_non_psd_xmp() {
    let dir = temp_dir("export-noloc-malformed-xmp");
    let path = dir.join("Unreadable.jpg");
    let pixels = [96u8; 12];
    let image = lightcraft_codecs::EncodeImage::new(2, 2, 3, lightcraft_codecs::Samples::U8(&pixels));
    let xmp = "<x:xmpmeta><broken";
    let encoded = lightcraft_codecs::EncodeMeta { xmp: Some(xmp), ..Default::default() };
    let bytes = lightcraft_codecs::encode_jpeg(&image, 90, lightcraft_codecs::ChromaSubsampling::S444, &encoded).unwrap();
    assert!(lightcraft_meta::parse_xmp(xmp).is_err(), "fixture XMP should be malformed");
    let metadata = lightcraft_meta::try_extract(&bytes).unwrap();
    assert!(metadata.gps.is_none() && metadata.city.is_none(), "best-effort extraction omits malformed XMP");
    std::fs::write(&path, bytes).unwrap();

    let mut session = Session::new().with_fs();
    session.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = session.catalog.photos().next().unwrap().id;
    let options = ExportOptions { format: ExportFormat::Original, remove_location: true, ..Default::default() };
    let error = export_photo(&mut session, id, &options, 1).err().expect("unreadable XMP must not pass location removal");
    assert!(error.contains("can't verify location metadata") && error.contains("malformed embedded XMP"), "{error}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// JPEG Extended XMP is checked too: GPS in it, an announced extension that is missing, or one
/// under another GUID each refuse an Original copy with Remove Location on.
#[test]
fn remove_location_checks_jpeg_extended_xmp_before_an_original_copy() {
    let dir = temp_dir("export-noloc-extended-xmp");
    let rdf = |body: &str| {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmpNote="http://ns.adobe.com/xmp/note/" xmlns:exif="http://ns.adobe.com/exif/1.0/">{body}</rdf:Description></rdf:RDF></x:xmpmeta>"#
        )
    };
    let main = rdf("<xmpNote:HasExtendedXMP>0123456789ABCDEF0123456789ABCDEF</xmpNote:HasExtendedXMP>");
    let pixels = [96u8; 12];
    let image = lightcraft_codecs::EncodeImage::new(2, 2, 3, lightcraft_codecs::Samples::U8(&pixels));
    let encoded = lightcraft_codecs::EncodeMeta { xmp: Some(&main), ..Default::default() };
    let announced_only = lightcraft_codecs::encode_jpeg(&image, 90, lightcraft_codecs::ChromaSubsampling::S444, &encoded).unwrap();
    let prepend_app1 = |jpeg: &[u8], payload: &[u8]| {
        let mut output = jpeg[..2].to_vec();
        output.extend_from_slice(&[0xff, 0xe1]);
        output.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
        output.extend_from_slice(payload);
        output.extend_from_slice(&jpeg[2..]);
        output
    };
    let with_extension = |jpeg: &[u8], guid: &[u8], body: &str| {
        let extended = rdf(body);
        let mut payload = b"http://ns.adobe.com/xmp/extension/\0".to_vec();
        payload.extend_from_slice(guid);
        payload.extend_from_slice(&u32::try_from(extended.len()).unwrap().to_be_bytes());
        payload.extend_from_slice(&0u32.to_be_bytes());
        payload.extend_from_slice(extended.as_bytes());
        prepend_app1(jpeg, &payload)
    };
    let guid = b"0123456789ABCDEF0123456789ABCDEF";
    let extra = b"FEDCBA9876543210FEDCBA9876543210";
    let latitude = "<exif:GPSLatitude>37,46.494N</exif:GPSLatitude>";
    let with_gps = with_extension(&announced_only, guid, latitude);
    let clean = with_extension(&announced_only, guid, "");
    let lower = main.replace("ABCDEF", "abcdef");
    let lower = lightcraft_codecs::EncodeMeta { xmp: Some(&lower), ..Default::default() };
    let lower = lightcraft_codecs::encode_jpeg(&image, 90, lightcraft_codecs::ChromaSubsampling::S444, &lower).unwrap();
    let clean_lower = with_extension(&lower, guid, "");
    let standard = |body: &str| [b"http://ns.adobe.com/xap/1.0/\0".as_slice(), rdf(body).as_bytes()].concat();
    let plain = lightcraft_codecs::encode_jpeg(&image, 90, lightcraft_codecs::ChromaSubsampling::S444, &Default::default()).unwrap();
    let second_packet = prepend_app1(&prepend_app1(&plain, &standard(latitude)), &standard(""));
    assert!(lightcraft_meta::try_extract(&with_gps).unwrap().gps.is_none(), "the catalog doesn't read Extended XMP");

    let cases = [
        ("Extended.jpg", with_gps, Some("other XMP location metadata")),
        ("OtherGuid.jpg", with_extension(&announced_only, extra, ""), Some("under the same GUID")),
        ("Announced.jpg", announced_only, Some("announces Extended XMP")),
        ("ExtraGuid.jpg", with_extension(&clean, extra, latitude), Some("under the same GUID")),
        ("SecondPacket.jpg", second_packet, Some("other XMP location metadata")),
        ("Lowercase.jpg", clean_lower, None),
    ];
    let mut paths = Vec::new();
    for (name, bytes, _) in &cases {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        paths.push(path.to_string_lossy().to_string());
    }
    let mut session = Session::new().with_fs();
    session.execute("library.import", &json!({"paths": paths})).unwrap();
    let options = ExportOptions { format: ExportFormat::Original, remove_location: true, ..Default::default() };
    for (name, bytes, expected) in cases {
        let id = session.catalog.photos().find(|photo| photo.file_name == name).unwrap().id;
        let result = export_photo(&mut session, id, &options, 1);
        if let Some(expected) = expected {
            let error = result.err().expect("Original copy should be refused");
            assert!(error.contains(expected), "{name}: {error}");
        } else {
            assert_eq!(result.unwrap().bytes, bytes);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// An XMP packet whose flattened inventory hit the key budget can't prove GPS is absent, so an
/// Original copy with Remove Location on is refused.
#[test]
fn remove_location_refuses_original_image_with_truncated_xmp_inventory() {
    let dir = temp_dir("export-noloc-truncated-xmp");
    // Flattened keys repeat their whole ancestor path, so a small packet can still exhaust the
    // key budget: 2200 leaves under four 200-byte names spend it long before the GPS elements.
    let level = "n".repeat(200);
    let mut packet = String::from(concat!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/" xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" "#,
        r#"xmlns:lc="https://lightcraft.example/lc/" xmlns:exif="http://ns.adobe.com/exif/1.0/"><rdf:RDF><rdf:Description><lc:root rdf:parseType="Resource">"#
    ));
    for _ in 0..4 {
        packet.push_str(&format!("<lc:{level} rdf:parseType=\"Resource\">"));
    }
    for i in 0..2200 {
        packet.push_str(&format!("<lc:leaf{i} lc:att=\"v\"/>"));
    }
    for _ in 0..4 {
        packet.push_str(&format!("</lc:{level}>"));
    }
    packet.push_str("</lc:root>");
    // Whatever the deep block left unspent is below one leaf key: powers of two drain it without
    // overshooting the budget (a key larger than what remains is skipped, not charged).
    for n in [512usize, 256, 128, 64, 32, 16, 8, 4, 2, 1] {
        packet.push_str(&format!("<{}/>", "z".repeat(n)));
    }
    packet.push_str(r#"<exif:GPSLatitude>37,46.494N</exif:GPSLatitude><exif:GPSLongitude>122,15.120W</exif:GPSLongitude></rdf:Description></rdf:RDF></x:xmpmeta>"#);
    let parsed = lightcraft_meta::parse_xmp_inventory(&packet).unwrap();
    assert!(parsed.properties_truncated, "the fixture really exhausts the key budget");
    assert!(parsed.metadata.gps.is_none(), "the budget hides the coordinates");

    let path = dir.join("Buried.jpg");
    let pixels = [96u8; 12];
    let image = lightcraft_codecs::EncodeImage::new(2, 2, 3, lightcraft_codecs::Samples::U8(&pixels));
    let encoded = lightcraft_codecs::EncodeMeta { xmp: Some(&packet), ..Default::default() };
    let bytes = lightcraft_codecs::encode_jpeg(&image, 90, lightcraft_codecs::ChromaSubsampling::S444, &encoded).unwrap();
    assert!(lightcraft_meta::try_extract(&bytes).unwrap().gps.is_none(), "the catalog cannot see it either");
    std::fs::write(&path, bytes).unwrap();

    let mut session = Session::new().with_fs();
    session.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = session.catalog.photos().next().unwrap().id;
    let options = ExportOptions { format: ExportFormat::Original, remove_location: true, ..Default::default() };
    let error = export_photo(&mut session, id, &options, 1).err().expect("an incomplete inventory must not pass");
    assert!(error.contains("XMP property inventory exceeds the size limit"), "{error}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_location_original_place_refusal_writes_no_files() {
    use crate::export::{Destination, prepare_batch, run_batch};

    let dir = temp_dir("export-noloc-place-no-write");
    let source = dir.join("City.jpg");
    let original = jpeg_with_xmp(&lightcraft_meta::Metadata { city: Some("Embedded Place".into()), ..Default::default() });
    std::fs::write(&source, &original).unwrap();
    let output = dir.join("out");
    std::fs::create_dir_all(&output).unwrap();

    let mut session = Session::new().with_fs();
    session.execute("library.import", &json!({"paths": [source.to_string_lossy()]})).unwrap();
    let id = session.catalog.photos().next().unwrap().id;
    let options = ExportOptions { format: ExportFormat::Original, remove_location: true, ..Default::default() };
    let items = prepare_batch(&mut session, &[id], &options).unwrap();
    let destination = Destination { dir: output.to_string_lossy().to_string(), exact: None };
    let mut writes = Vec::new();
    let mut write = |path: &str, bytes: &[u8]| -> Result<(), String> {
        writes.push(path.to_string());
        std::fs::write(path, bytes).map_err(|error| error.to_string())
    };
    let exists = |path: &str| std::path::Path::new(path).exists();
    let result = run_batch(items, &options, &destination, &mut write, crate::export::Disk::with_exists(&exists), true, &mut |_, _| true);

    let error = result.unwrap_err();
    assert!(error.contains("place names"), "{error}");
    assert!(writes.is_empty(), "refused export called the writer: {writes:?}");
    assert!(!output.join("City.jpg").exists());
    assert!(!output.join("City.xmp").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_location_checks_embedded_places_after_catalog_clear() {
    let dir = temp_dir("export-noloc-place-catalog-clear");
    let source = dir.join("City.jpg");
    let original = jpeg_with_xmp(&lightcraft_meta::Metadata { city: Some("Embedded Place".into()), ..Default::default() });
    std::fs::write(&source, &original).unwrap();

    let mut session = Session::new().with_fs();
    session.execute("library.import", &json!({"paths": [source.to_string_lossy()]})).unwrap();
    let id = session.catalog.photos().next().unwrap().id;
    assert_eq!(session.catalog.photo(id).unwrap().meta.city, "Embedded Place");
    session.execute("photo.setMeta", &json!({"ids": [id.0], "city": ""})).unwrap();
    assert!(session.catalog.photo(id).unwrap().meta.city.is_empty());
    assert_eq!(lightcraft_meta::try_extract(&std::fs::read(&source).unwrap()).unwrap().city.as_deref(), Some("Embedded Place"));

    let options = ExportOptions { format: ExportFormat::Original, remove_location: true, ..Default::default() };
    let error = export_photo(&mut session, id, &options, 1).err().expect("embedded place name should refuse Original export");
    assert!(error.contains("place names"), "{error}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_location_allows_original_without_embedded_location() {
    let dir = temp_dir("export-noloc-place-controls");
    let embedded_path = dir.join("Embedded.jpg");
    let no_location_path = dir.join("NoLocation.jpg");
    let blank_path = dir.join("Blank.jpg");
    let embedded = jpeg_with_xmp(&lightcraft_meta::Metadata { city: Some("Embedded Place".into()), ..Default::default() });
    let no_location = jpeg_with_xmp(&Default::default());
    let blank = jpeg_with_xmp(&lightcraft_meta::Metadata { city: Some("  \t".into()), ..Default::default() });
    std::fs::write(&embedded_path, &embedded).unwrap();
    std::fs::write(&no_location_path, &no_location).unwrap();
    std::fs::write(&blank_path, &blank).unwrap();
    assert!(lightcraft_meta::try_extract(&blank).unwrap().city.is_none(), "whitespace-only XMP place names are blank");

    let mut session = Session::new().with_fs();
    session
        .execute(
            "library.import",
            &json!({"paths": [embedded_path.to_string_lossy(), no_location_path.to_string_lossy(), blank_path.to_string_lossy()]}),
        )
        .unwrap();
    let photo_id = |name: &str| session.catalog.photos().find(|p| p.file_name == name).unwrap().id;
    let embedded_id = photo_id("Embedded.jpg");
    let no_location_id = photo_id("NoLocation.jpg");
    let blank_id = photo_id("Blank.jpg");

    let keep = ExportOptions { format: ExportFormat::Original, ..Default::default() };
    let kept = export_photo(&mut session, embedded_id, &keep, 1).unwrap();
    assert_eq!(kept.bytes, embedded, "removeLocation=false still copies the source byte for byte");
    assert_eq!(lightcraft_meta::try_extract(&kept.bytes).unwrap().city.as_deref(), Some("Embedded Place"));

    let remove = ExportOptions { format: ExportFormat::Original, remove_location: true, ..Default::default() };
    for (id, source) in [(no_location_id, &no_location), (blank_id, &blank)] {
        let exported = export_photo(&mut session, id, &remove, 1).unwrap();
        assert_eq!(&exported.bytes, source);
    }

    session.execute("photo.setMeta", &json!({"ids": [no_location_id.0], "city": "Catalog-only Place"})).unwrap();
    let catalog_only = export_photo(&mut session, no_location_id, &remove, 1).unwrap();
    let sidecar = catalog_only.sidecars.first().unwrap().1.as_slice();
    let packet = std::str::from_utf8(sidecar).unwrap();
    assert!(lightcraft_meta::parse_xmp(packet).unwrap().metadata.city.is_none(), "catalog-only place name is removed from the sidecar");

    let _ = std::fs::remove_dir_all(&dir);
}

/// `metadata: "NONE"` as `app.export` sends it: the JPEG carries no location or camera data
/// (it used to be read as `all` and carry both).
#[test]
fn metadata_none_in_any_case_exports_no_metadata() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    s.execute("photo.setMeta", &json!({"ids": [id.0], "gps": [48.85, 2.35], "city": "Paris"})).unwrap();
    let export = |s: &mut Session, extra: serde_json::Value| {
        let mut p = json!({"format": "jpeg", "longEdge": 64});
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        lightcraft_meta::extract(&export_photo(s, id, &ExportOptions::from_params(&p).unwrap(), 1).unwrap().bytes)
    };
    let all = export(&mut s, json!({}));
    assert!(all.gps.is_some() && all.city.is_some(), "the default keeps everything: {all:?}");
    for v in ["none", "NONE", "None"] {
        let m = export(&mut s, json!({"metadata": v}));
        assert!(m.gps.is_none() && m.city.is_none() && m.model.is_none(), "{v}: {m:?}");
    }
    let m = export(&mut s, json!({"metadata": "ALL", "removeLocation": true}));
    assert!(m.gps.is_none() && m.city.is_none(), "{m:?}");
}

/// A raw's Exif Make, Model and LensMake reach an exported JPEG apart, as stitching tools read them.
#[test]
fn export_writes_camera_make_and_lens_make_to_exif() {
    let dir = temp_dir("export-raw-exif");
    let src = dir.join("Canon.dng");
    let meta = lightcraft_meta::Metadata {
        make: Some("Canon".into()),
        model: Some("EOS R5".into()),
        lens_make: Some("Sigma".into()),
        lens_model: Some("RF 24-105mm f/4L IS USM".into()),
        ..Default::default()
    };
    std::fs::write(&src, synthetic_dng_with(None, meta)).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let e = export_photo(&mut s, id, &ExportOptions::from_json(&json!({"format": "jpeg", "longEdge": 64, "metadata": "all"})), 1).unwrap();
    let back = lightcraft_meta::extract(&e.bytes);
    assert_eq!(back.make.as_deref(), Some("Canon"), "EXIF Make is missing: {back:?}");
    assert_eq!(back.model.as_deref(), Some("EOS R5"), "EXIF Model holds the model alone: {back:?}");
    assert_eq!(back.lens_make.as_deref(), Some("Sigma"), "EXIF LensMake is missing: {back:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Review of #5085: Metadata None governs what a rendered file embeds, not the XMP of an Original
/// or DNG export. With `metadata: none`, `rights` still reaches an Original's sidecar (the copied file
/// unchanged) and a DNG's own XMP, while a rendered export is refused as one where `rights` does
/// nothing, and a rendered file holding both (a preset read without checks) embeds neither.
#[test]
fn rights_with_metadata_none_reach_original_and_dng_but_no_rendered_file() {
    let dir = temp_dir("export-rights-none");
    let src = dir.join("Shot.dng");
    let own = lightcraft_meta::Metadata { artist: Some("Catalogue Person".into()), copyright: Some("(c) Catalogue".into()), ..Default::default() };
    let source = synthetic_dng_with(None, own);
    std::fs::write(&src, &source).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let rights = json!({"creator": "Studio X", "copyright": ""});
    let rights_of = |xmp: &str| {
        let m = lightcraft_meta::parse_xmp(xmp).unwrap().metadata;
        (m.artist, m.copyright)
    };
    let sidecar = |e: &crate::export::Exported| rights_of(std::str::from_utf8(&e.sidecars[0].1).unwrap());
    let plain = sidecar(&export_photo(&mut s, id, &ExportOptions::from_json(&json!({"format": "original"})), 1).unwrap());
    assert_eq!(plain.0.as_deref(), Some("Catalogue Person"), "the fixture's creator is the catalogue's: {plain:?}");

    let o = ExportOptions::from_params(&json!({"format": "original", "metadata": "none", "rights": rights}))
        .expect("an Original export takes `rights` under metadata none");
    let e = export_photo(&mut s, id, &o, 1).unwrap();
    assert_eq!(e.bytes, source, "the original is copied as it is");
    let over = sidecar(&e);
    assert_eq!(over, (Some("Studio X".into()), None), "the override is in the sidecar");
    assert_ne!(over, plain);

    let o = ExportOptions::from_params(&json!({"format": "dng", "metadata": "none", "rights": rights}))
        .expect("a DNG export takes `rights` under metadata none");
    let e = export_photo(&mut s, id, &o, 1).unwrap();
    let xmp = lightcraft_meta::embedded(&e.bytes).xmp.expect("the DNG embeds its XMP");
    assert_eq!(rights_of(&xmp), (Some("Studio X".into()), None), "the override is in the DNG");

    for format in ["jpeg", "tiff", "rendereddng"] {
        let err = ExportOptions::from_params(&json!({"format": format, "metadata": "none", "rights": rights})).unwrap_err().to_string();
        assert!(err.contains("no effect"), "{format}: {err}");
    }
    let unchecked = ExportOptions::from_json(&json!({"format": "jpeg", "longEdge": 64, "metadata": "none", "rights": rights}));
    assert!(unchecked.rights.is_some());
    let back = lightcraft_meta::extract(&export_photo(&mut s, id, &unchecked, 1).unwrap().bytes);
    assert!(back.artist.is_none() && back.copyright.is_none() && back.model.is_none(), "metadata none embeds nothing: {back:?}");
    assert_eq!(s.catalog.photo(id).unwrap().meta.creator, "Catalogue Person", "the catalogue is not changed");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An original raw whose own metadata holds GPS is refused under "Remove location info".
#[test]
fn remove_location_refuses_a_raw_that_embeds_gps() {
    let dir = temp_dir("export-noloc-raw");
    let gps = lightcraft_meta::Metadata { gps: Some(lightcraft_meta::Gps { latitude: 10.0, longitude: 20.0, altitude: None }), ..Default::default() };
    let raw = dir.join("Geo.dng");
    let bytes = synthetic_dng_with(Some(&lightcraft_meta::write_xmp(&gps, None)), Default::default());
    assert!(lightcraft_meta::extract(&bytes).gps.is_some(), "fixture embeds GPS");
    std::fs::write(&raw, bytes).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let err = export_photo(&mut s, id, &ExportOptions::from_json(&json!({"format": "original", "removeLocation": true})), 1).err().unwrap();
    assert!(err.contains("can't remove the location") && err.contains("DNG"), "a raw can go out as DNG: {err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A HEIC whose only GPS is in its thumbnail's EXIF (the pictures have no data: an original's
/// export never decodes it). Item 1 is the photo, 2 its thumbnail, 3 the thumbnail's EXIF, kept in
/// the `meta` box's `idat`.
fn heic_with_gps_in_its_thumbnail() -> Vec<u8> {
    let gps = lightcraft_meta::Gps { latitude: 48.85, longitude: 2.35, altitude: None };
    let exif = [&[0u8, 0, 0, 0][..], &lightcraft_meta::write_exif(&lightcraft_meta::Metadata { gps: Some(gps), ..Default::default() })].concat();
    heic_with_metadata_in_its_thumbnail(b"Exif", &exif)
}

fn heic_with_metadata_in_its_thumbnail(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let bx = |kind: &[u8], body: &[u8]| [&((body.len() + 8) as u32).to_be_bytes()[..], kind, body].concat();
    let full = |kind: &[u8], body: &[u8]| bx(kind, &[&[0u8, 0, 0, 0][..], body].concat());
    let infe = |id: u8, kind: &[u8]| {
        let fields = if kind == b"mime" { b"\0application/rdf+xml\0".as_slice() } else { b"\0" };
        bx(b"infe", &[&[2, 0, 0, 0, 0, id, 0, 0][..], kind, fields].concat())
    };
    let iinf = full(b"iinf", &[&[0, 3][..], &infe(1, b"hvc1"), &infe(2, b"hvc1"), &infe(3, kind)].concat());
    let iref = full(b"iref", &[bx(b"thmb", &[0, 2, 0, 1, 0, 1]), bx(b"cdsc", &[0, 3, 0, 1, 0, 2])].concat());
    // `iloc` version 1, 4-byte offsets and lengths: item 3 from `idat` (construction method 1)
    let mut iloc = vec![1, 0, 0, 0, 0x44, 0, 0, 1, 0, 3, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0];
    iloc.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    let meta = full(b"meta", &[full(b"pitm", &[0, 1]), iinf, iref, bx(b"iloc", &iloc), bx(b"idat", payload)].concat());
    [bx(b"ftyp", b"heic\0\0\0\0mif1heic"), meta].concat()
}

/// "Remove location info" refuses an original that embeds GPS anywhere it can be read, here only
/// in a HEIC's thumbnail (#693 review), and doesn't offer DNG for a photo that isn't a raw.
#[test]
fn remove_location_refuses_a_heic_whose_thumbnail_has_gps() {
    use lightcraft_catalog::{Op, Photo, Source};
    let dir = temp_dir("export-noloc-heic");
    let path = dir.join("IMG_0003.HEIC");
    std::fs::write(&path, heic_with_gps_in_its_thumbnail()).unwrap();
    let mut s = Session::new().with_fs();
    let id = s.catalog.alloc_photo_id();
    let p = Photo::new(id, Source::File { path: path.to_string_lossy().into() }, "IMG_0003.HEIC", "HEIC", 32, 32, "2026-10-12T00:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let opts = |remove: bool| ExportOptions::from_json(&json!({"format": "original", "removeLocation": remove}));
    assert!(export_photo(&mut s, id, &opts(false), 1).is_ok(), "copied as is when the location may stay");
    let err = export_photo(&mut s, id, &opts(true), 1).err().expect("refused: the thumbnail's EXIF has GPS");
    assert!(err.contains("can't remove the location") && err.contains("export as JPEG or TIFF"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A listed metadata item with an unreadable placement is not proof that an original has no GPS.
/// Exercise the real file-copy path; these damaged containers do not need a working decoder.
#[test]
fn remove_location_refuses_heic_with_unresolved_iloc() {
    use lightcraft_catalog::{Op, Photo, Source};
    let dir = temp_dir("export-noloc-heic-iloc");
    let path = dir.join("Placement.HEIC");
    let mut s = Session::new().with_fs();
    let id = s.catalog.alloc_photo_id();
    let p = Photo::new(id, Source::File { path: path.to_string_lossy().into() }, "Placement.HEIC", "HEIC", 32, 32, "2026-10-12T00:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let opts = |remove: bool| ExportOptions::from_json(&json!({"format": "original", "removeLocation": remove}));

    let original = heic_with_gps_in_its_thumbnail();
    assert!(lightcraft_meta::embeds_location(&original), "the intact fixture has GPS");
    let kind_at = original.windows(4).position(|w| w == b"iloc").unwrap();
    let body = kind_at + 4;
    for damage in ["none", "missing", "version", "field size", "truncated entry"] {
        let mut bytes = original.clone();
        match damage {
            "missing" => bytes[kind_at..body].copy_from_slice(b"free"),
            "version" => bytes[body] = 3,
            "field size" => bytes[body + 4] = 0x24,
            "truncated entry" => bytes[body + 15] = 2, // two extents declared, only one present
            _ => {}
        }
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(export_photo(&mut s, id, &opts(false), 1).unwrap().bytes, bytes, "location may stay: {damage}");
        let err = export_photo(&mut s, id, &opts(true), 1).err().expect("unresolved GPS must not be copied");
        assert!(err.contains("can't remove the location") && err.contains("export as JPEG or TIFF"), "{damage}: {err}");
    }

    // Ordinary files without GPS still export, with and without an EXIF item.
    for exif in [None, Some(lightcraft_meta::write_exif(&lightcraft_meta::Metadata { model: Some("Synthetic".into()), ..Default::default() }))] {
        let mut spec = craft_heif::testdata::Spec::new(32, 32, &|_, _| [0, 0, 0]);
        spec.exif = exif;
        let bytes = craft_heif::testdata::build(&spec);
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(export_photo(&mut s, id, &opts(true), 1).unwrap().bytes, bytes);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A damaged item catalog cannot authorize copying the GPS bytes that `iloc` still references.
#[test]
fn remove_location_refuses_heic_with_incomplete_exif_catalog() {
    let original = heic_with_gps_in_its_thumbnail();
    let idat = original.windows(4).position(|w| w == b"idat").unwrap();
    assert!(lightcraft_meta::try_read_exif(&original[idat + 8..]).unwrap().gps.is_some(), "real EXIF payload");
    assert_incomplete_catalog_refused(&original, "exif");
}

#[test]
fn remove_location_refuses_heic_with_incomplete_xmp_catalog() {
    let gps =
        lightcraft_meta::Metadata { gps: Some(lightcraft_meta::Gps { latitude: 48.85, longitude: 2.35, altitude: None }), ..Default::default() };
    let xmp = lightcraft_meta::write_xmp(&gps, None);
    assert!(lightcraft_meta::parse_xmp(&xmp).unwrap().metadata.gps.is_some(), "real XMP payload");
    assert_incomplete_catalog_refused(&heic_with_metadata_in_its_thumbnail(b"mime", xmp.as_bytes()), "xmp");
}

fn assert_incomplete_catalog_refused(original: &[u8], label: &str) {
    use lightcraft_catalog::{Op, Photo, Source};
    let dir = temp_dir(&format!("export-noloc-heic-catalog-{label}"));
    let path = dir.join("Catalog.HEIC");
    let mut s = Session::new().with_fs();
    let id = s.catalog.alloc_photo_id();
    let p = Photo::new(id, Source::File { path: path.to_string_lossy().into() }, "Catalog.HEIC", "HEIC", 32, 32, "2026-10-12T00:00:00");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let opts = |remove: bool| ExportOptions::from_json(&json!({"format": "original", "removeLocation": remove}));
    let iinf = original.windows(4).position(|w| w == b"iinf").unwrap();
    let infe = original.windows(4).rposition(|w| w == b"infe").unwrap();
    let idat = original.windows(4).position(|w| w == b"idat").unwrap();
    assert!(lightcraft_meta::embeds_location(original), "intact GPS container");
    for damage in ["truncated type", "missing catalog", "unsupported table", "unsupported entry", "unknown entry", "truncated catalog"] {
        let mut bytes = original.to_vec();
        match damage {
            "truncated type" => bytes[infe - 4..infe].copy_from_slice(&18u32.to_be_bytes()),
            "missing catalog" => bytes[iinf..iinf + 4].copy_from_slice(b"free"),
            "unsupported table" => bytes[iinf + 4] = 2,
            "unsupported entry" => bytes[infe + 4] = 4,
            "unknown entry" => bytes[infe..infe + 4].copy_from_slice(b"free"),
            "truncated catalog" => bytes[iinf - 4..iinf].copy_from_slice(&u32::MAX.to_be_bytes()),
            other => panic!("unknown damage {other}"),
        }
        assert_eq!(&bytes[idat..], &original[idat..], "GPS bytes retained");
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(export_photo(&mut s, id, &opts(false), 1).unwrap().bytes, bytes, "location may stay: {damage}");
        let result = export_photo(&mut s, id, &opts(true), 1);
        assert!(result.is_err(), "Remove location copied the original with {damage}");
        let err = result.err().unwrap();
        assert!(err.contains("can't remove the location") && err.contains("export as JPEG or TIFF"), "{damage}: {err}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_location_refuses_a_psd_that_embeds_gps() {
    let dir = temp_dir("export-noloc-psd");
    let gps = lightcraft_meta::Metadata { gps: Some(lightcraft_meta::Gps { latitude: 45.0, longitude: 7.0, altitude: None }), ..Default::default() };
    let path = dir.join("Geo.psd");
    let bytes = synthetic_psd_with_metadata(&gps);
    assert_eq!(lightcraft_meta::extract(&bytes).gps, gps.gps, "the fixture embeds EXIF GPS");
    std::fs::write(&path, &bytes).unwrap();
    let mut session = Session::new().with_fs();
    session.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = session.catalog.photos().next().unwrap().id;
    let err = export_photo(&mut session, id, &ExportOptions::from_json(&json!({"format": "original", "removeLocation": true})), 1).err().unwrap();
    assert!(err.contains("can't remove the location") && err.contains("export as JPEG"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_location_refuses_a_psd_with_unreadable_xmp() {
    let dir = temp_dir("export-noloc-psd-xmp");
    let path = dir.join("Unreadable.psd");
    let pixels = [40, 80, 120];
    let image = lightcraft_codecs::EncodeImage::new(1, 1, 3, lightcraft_codecs::Samples::U8(&pixels));
    let xmp = "<x:xmpmeta><broken";
    let embedded = lightcraft_codecs::EncodeMeta { xmp: Some(xmp), ..Default::default() };
    let bytes = lightcraft_codecs::encode_psd(&image, &embedded).unwrap();
    assert_eq!(lightcraft_meta::extract(&bytes), lightcraft_meta::Metadata::default(), "ordinary extraction stays best-effort");
    std::fs::write(&path, bytes).unwrap();

    let mut session = Session::new().with_fs();
    session.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = session.catalog.photos().next().unwrap().id;
    let err = export_photo(&mut session, id, &ExportOptions::from_json(&json!({"format": "original", "removeLocation": true})), 1).err().unwrap();
    assert!(err.contains("can't verify location metadata") && err.contains("malformed PSD/PSB"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_location_refuses_a_psd_with_invalid_utf8_xmp() {
    let dir = temp_dir("export-noloc-psd-invalid-utf8");
    let path = dir.join("Invalid.psd");
    let gps = lightcraft_meta::Metadata { gps: Some(lightcraft_meta::Gps { latitude: 45.0, longitude: 7.0, altitude: None }), ..Default::default() };
    let xmp = lightcraft_meta::write_xmp(&gps, None);
    let pixels = [40, 80, 120];
    let image = lightcraft_codecs::EncodeImage::new(1, 1, 3, lightcraft_codecs::Samples::U8(&pixels));
    let embedded = lightcraft_codecs::EncodeMeta { xmp: Some(&xmp), ..Default::default() };
    let mut bytes = lightcraft_codecs::encode_psd(&image, &embedded).unwrap();
    assert_eq!(lightcraft_meta::extract(&bytes).gps, gps.gps);
    let latitude = bytes.windows(2).position(|bytes| bytes == b"45").unwrap();
    bytes[latitude] = 0xff;
    assert!(lightcraft_meta::extract(&bytes).gps.is_none());
    std::fs::write(&path, bytes).unwrap();

    let mut session = Session::new().with_fs();
    session.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = session.catalog.photos().next().unwrap().id;
    let err = export_photo(&mut session, id, &ExportOptions::from_json(&json!({"format": "original", "removeLocation": true})), 1).err().unwrap();
    assert!(err.contains("can't verify location metadata") && err.contains("malformed PSD/PSB"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_location_refuses_a_psd_with_unreadable_resources() {
    let dir = temp_dir("export-noloc-psd-malformed");
    let gps = lightcraft_meta::Metadata { gps: Some(lightcraft_meta::Gps { latitude: 45.0, longitude: 7.0, altitude: None }), ..Default::default() };
    let path = dir.join("Geo.psd");
    let valid_bytes = synthetic_psd_with_metadata(&gps);
    assert_eq!(lightcraft_meta::extract(&valid_bytes).gps, gps.gps, "the fixture embeds EXIF GPS before corruption");
    std::fs::write(&path, &valid_bytes).unwrap();
    let mut session = Session::new().with_fs();
    session.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = session.catalog.photos().next().unwrap().id;
    // Import the decodable original first. The malformed resource list below is the file state the
    // export safety check must refuse; it is not a fixture the image importer should have to decode.
    let mut bytes = valid_bytes;
    let colour_length = usize::try_from(u32::from_be_bytes(bytes[26..30].try_into().unwrap())).unwrap();
    let resource_length_at = 30 + colour_length;
    let resource_length = usize::try_from(u32::from_be_bytes(bytes[resource_length_at..resource_length_at + 4].try_into().unwrap())).unwrap();
    let resource_start = resource_length_at + 4;
    let resource_end = resource_start + resource_length;
    bytes.splice(resource_end..resource_end, *b"BAD!");
    bytes[resource_length_at..resource_length_at + 4].copy_from_slice(&u32::try_from(resource_length + 4).unwrap().to_be_bytes());

    assert!(lightcraft_meta::extract(&bytes).gps.is_none(), "the malformed trailing resource reproduces the metadata gap");
    std::fs::write(&path, bytes).unwrap();
    let err = export_photo(&mut session, id, &ExportOptions::from_json(&json!({"format": "original", "removeLocation": true})), 1).err().unwrap();
    assert!(err.contains("can't verify location metadata") && err.contains("malformed PSD/PSB"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

fn add_original_photo(session: &mut Session, path: &std::path::Path, name: &str, format: &str) -> lightcraft_catalog::PhotoId {
    use lightcraft_catalog::{Op, Photo, Source};
    let id = session.catalog.alloc_photo_id();
    let photo = Photo::new(id, Source::File { path: path.to_string_lossy().into() }, name, format, 16, 16, "2026-12-26T00:00:00");
    session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    id
}

fn psd_image_resource(id: u16, data: &[u8]) -> Vec<u8> {
    let mut resource = b"8BIM".to_vec();
    resource.extend_from_slice(&id.to_be_bytes());
    resource.extend_from_slice(&[0, 0]);
    resource.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
    resource.extend_from_slice(data);
    if !data.len().is_multiple_of(2) {
        resource.push(0);
    }
    resource
}

fn psd_with_exif_resource(id: u16, metadata: &lightcraft_meta::Metadata) -> Vec<u8> {
    let pixels = [40, 80, 120];
    let image = lightcraft_codecs::EncodeImage::new(1, 1, 3, lightcraft_codecs::Samples::U8(&pixels));
    let document = lightcraft_codecs::encode_psd(&image, &Default::default()).unwrap();
    let resource = psd_image_resource(id, &lightcraft_meta::write_exif(metadata));
    psd_with_added_resources(document, resource)
}

fn iptc_city_dataset(city: &str) -> Vec<u8> {
    let code = u16::try_from(city.len()).unwrap().to_be_bytes();
    let mut iim = vec![0x1c, 2, 90, code[0], code[1]];
    iim.extend_from_slice(city.as_bytes());
    iim
}

fn jpeg_with_iptc_city(city: &str) -> Vec<u8> {
    let pixels = [96u8; 12];
    let image = lightcraft_codecs::EncodeImage::new(2, 2, 3, lightcraft_codecs::Samples::U8(&pixels));
    let jpeg = lightcraft_codecs::encode_jpeg(&image, 90, lightcraft_codecs::ChromaSubsampling::S444, &Default::default()).unwrap();
    let iim = iptc_city_dataset(city);
    let mut photoshop = b"Photoshop 3.0\0".to_vec();
    photoshop.extend_from_slice(b"8BIM\x04\x04\x00\x00");
    photoshop.extend_from_slice(&u32::try_from(iim.len()).unwrap().to_be_bytes());
    photoshop.extend_from_slice(&iim);
    if iim.len() % 2 == 1 {
        photoshop.push(0);
    }
    let mut segment = vec![0xff, 0xed];
    segment.extend_from_slice(&u16::try_from(photoshop.len() + 2).unwrap().to_be_bytes());
    segment.extend_from_slice(&photoshop);
    let mut out = vec![0xff, 0xd8];
    out.extend(segment);
    out.extend_from_slice(&jpeg[2..]);
    out
}

fn original_remove_options() -> ExportOptions {
    ExportOptions::from_json(&json!({"format": "original", "removeLocation": true}))
}

fn jpeg_with_packet(packet: &str) -> Vec<u8> {
    let pixels = [96u8; 12];
    let image = lightcraft_codecs::EncodeImage::new(2, 2, 3, lightcraft_codecs::Samples::U8(&pixels));
    let encoded = lightcraft_codecs::EncodeMeta { xmp: Some(packet), ..Default::default() };
    lightcraft_codecs::encode_jpeg(&image, 90, lightcraft_codecs::ChromaSubsampling::S444, &encoded).unwrap()
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    [u32::try_from(data.len()).unwrap().to_be_bytes().as_slice(), kind, data, &[0; 4]].concat()
}

fn png_with_itxt_packets(packets: &[(&str, bool)]) -> Vec<u8> {
    let pixels = [96u8; 12];
    let image = lightcraft_codecs::EncodeImage::new(2, 2, 3, lightcraft_codecs::Samples::U8(&pixels));
    let mut png = lightcraft_codecs::encode_png(&image, &Default::default()).unwrap();
    let mut chunks = Vec::new();
    for (packet, compressed) in packets {
        let mut data = b"XML:com.adobe.xmp\0".to_vec();
        if *compressed {
            data.extend_from_slice(&[1, 0, 0, 0]);
            data.extend_from_slice(&miniz_oxide::deflate::compress_to_vec_zlib(packet.as_bytes(), 6));
        } else {
            data.extend_from_slice(&[0, 0, 0, 0]);
            data.extend_from_slice(packet.as_bytes());
        }
        chunks.extend(png_chunk(b"iTXt", &data));
    }
    let iend = png.windows(4).rposition(|window| window == b"IEND").unwrap() - 4;
    png.splice(iend..iend, chunks);
    png
}

fn raf_with_embedded_jpeg(jpeg: &[u8]) -> Vec<u8> {
    let mut raf = b"FUJIFILMCCD-RAW 0201FF000000TEST".to_vec();
    raf.resize(120, 0);
    raf[84..88].copy_from_slice(&120u32.to_be_bytes());
    raf[88..92].copy_from_slice(&u32::try_from(jpeg.len()).unwrap().to_be_bytes());
    raf.extend_from_slice(jpeg);
    raf
}

fn cr3_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    [u32::try_from(body.len() + 8).unwrap().to_be_bytes().as_slice(), kind, body].concat()
}

fn cr3_with_xmp(packet: &str) -> Vec<u8> {
    let mut cr3 = cr3_box(b"ftyp", b"crx \0\0\0\0crx ");
    let body = [lightcraft_meta::cr3::XMP_UUID.as_slice(), packet.as_bytes()].concat();
    cr3.extend(cr3_box(b"uuid", &body));
    cr3
}

/// Unsupported containers are refused rather than copied after a best-effort read found nothing.
#[test]
fn remove_location_refuses_unsupported_formats_before_copying() {
    let dir = temp_dir("export-noloc-unsupported");
    let mut bmp = [0u8; 26];
    bmp[..2].copy_from_slice(b"BM");
    bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
    assert_eq!(lightcraft_codecs::sniff(&bmp), Some(lightcraft_codecs::Format::Bmp));
    let gif = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xf9\x04\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";
    assert_eq!(lightcraft_codecs::sniff(gif), Some(lightcraft_codecs::Format::Gif));
    let mrw = b"\0MRM\0\0\0\x08";
    assert_eq!(lightcraft_codecs::sniff(mrw), Some(lightcraft_codecs::Format::RawOther));

    let mut session = Session::new().with_fs();
    for (name, format, bytes) in [("Picture.bmp", "BMP", bmp.to_vec()), ("Picture.gif", "GIF", gif.to_vec()), ("Picture.mrw", "MRW", mrw.to_vec())] {
        let path = dir.join(name);
        std::fs::write(&path, &bytes).unwrap();
        let id = add_original_photo(&mut session, &path, name, format);
        let keep = ExportOptions::from_json(&json!({"format": "original", "removeLocation": false}));
        assert_eq!(export_photo(&mut session, id, &keep, 1).unwrap().bytes, bytes, "location may stay: {name}");
        let error = export_photo(&mut session, id, &original_remove_options(), 1).err().expect("unsupported format must refuse Original export");
        assert!(error.contains("can't verify location metadata") && error.contains("unsupported"), "{name}: {error}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Compressed PNG XMP is decoded and checked, every packet is checked, and damaged chunks refuse.
#[test]
fn remove_location_checks_compressed_png_and_incomplete_chunk_inventory() {
    let dir = temp_dir("export-noloc-png-compressed");
    let packet = |body: &str| {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/">{body}</rdf:Description></rdf:RDF></x:xmpmeta>"#
        )
    };
    let clean = packet("<photoshop:City></photoshop:City>");
    let located = packet("<photoshop:City>Rome</photoshop:City>");
    let clean_png = png_with_itxt_packets(&[("", false), (clean.as_str(), true)]);
    let located_png = png_with_itxt_packets(&[("", false), (located.as_str(), true)]);

    let mut bad_compression_png = png_with_itxt_packets(&[]);
    let mut field = b"XML:com.adobe.xmp\0\x01\x00\0\0".to_vec();
    field.extend_from_slice(b"not zlib");
    let chunk = png_chunk(b"iTXt", &field);
    let iend = bad_compression_png.windows(4).rposition(|window| window == b"IEND").unwrap() - 4;
    bad_compression_png.splice(iend..iend, chunk);
    let mut truncated_png = clean_png.clone();
    truncated_png.pop();

    let mut session = Session::new().with_fs();
    let cases = [
        ("Clean.png", clean_png.clone(), true, None),
        ("Located.png", located_png, false, Some("other XMP location metadata")),
        ("BadCompression.png", bad_compression_png, false, Some("invalid or oversized compressed PNG XMP")),
        ("Truncated.png", truncated_png, false, Some("incomplete PNG chunk inventory")),
    ];
    for (name, bytes, allowed, expected) in &cases {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        let id = add_original_photo(&mut session, &path, name, "PNG");
        let result = export_photo(&mut session, id, &original_remove_options(), 1);
        if *allowed {
            assert_eq!(&result.unwrap().bytes, bytes, "{name}");
        } else {
            let error = result.err().expect("damaged or located PNG must be refused");
            assert!(error.contains("can't verify location metadata") || error.contains("can't remove the location"), "{name}: {error}");
            let expected = expected.unwrap();
            assert!(error.contains(expected), "{name}: {error}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A foreign-namespace `HasExtendedXMP` is not a link, and JPEG/WebP/TIFF/PSD metadata is
/// inventoried completely before a clean Original copy is allowed.
#[test]
fn remove_location_uses_namespace_aware_extended_xmp_and_validates_supported_formats() {
    let dir = temp_dir("export-noloc-supported-formats");
    let foreign = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:custom="urn:example:custom" xmlns:dc="http://purl.org/dc/elements/1.1/" custom:HasExtendedXMP="0123456789ABCDEF0123456789ABCDEF"><dc:title>Clean</dc:title></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let clean_jpeg = jpeg_with_packet(foreign);
    let located = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/"><photoshop:City>Rome</photoshop:City></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let located_jpeg = jpeg_with_packet(located);
    let image = lightcraft_codecs::EncodeImage::new(2, 2, 3, lightcraft_codecs::Samples::U8(&[96u8; 12]));
    let clean_meta = lightcraft_codecs::EncodeMeta { xmp: Some(foreign), ..Default::default() };
    let located_meta = lightcraft_codecs::EncodeMeta { xmp: Some(located), ..Default::default() };
    let clean_webp = lightcraft_codecs::encode_webp_lossless(&image, &clean_meta).unwrap();
    let located_webp = lightcraft_codecs::encode_webp_lossless(&image, &located_meta).unwrap();
    let clean_psd = lightcraft_codecs::encode_psd(&image, &clean_meta).unwrap();
    let located_psd = lightcraft_codecs::encode_psd(&image, &located_meta).unwrap();
    let clean_tiff = lightcraft_codecs::encode_tiff(&image, lightcraft_codecs::TiffCompression::None, &clean_meta).unwrap();
    let located_tiff = lightcraft_codecs::encode_tiff(&image, lightcraft_codecs::TiffCompression::None, &located_meta).unwrap();

    let mut damaged_jpeg = clean_jpeg.clone();
    let signature = b"http://ns.adobe.com/xap/1.0/\0";
    let at = damaged_jpeg.windows(signature.len()).position(|window| window == signature).unwrap();
    damaged_jpeg[at - 2..at].copy_from_slice(&u16::MAX.to_be_bytes());
    assert_eq!(lightcraft_codecs::sniff(&damaged_jpeg), Some(lightcraft_codecs::Format::Jpeg));
    let mut truncated_webp = clean_webp.clone();
    truncated_webp.pop();
    let mut damaged_psd = clean_psd.clone();
    let colour_len = usize::try_from(u32::from_be_bytes(damaged_psd[26..30].try_into().unwrap())).unwrap();
    let resource_len_at = 30 + colour_len;
    damaged_psd[resource_len_at..resource_len_at + 4].copy_from_slice(&u32::MAX.to_be_bytes());

    let cases = [
        ("Clean.jpg", clean_jpeg.clone(), Some("JPEG"), true, None),
        ("Located.jpg", located_jpeg, Some("JPEG"), false, Some("other XMP location metadata")),
        ("Damaged.jpg", damaged_jpeg, Some("JPEG"), false, Some("JPEG segment is truncated")),
        ("Clean.webp", clean_webp.clone(), Some("WEBP"), true, None),
        ("Located.webp", located_webp, Some("WEBP"), false, Some("other XMP location metadata")),
        ("Truncated.webp", truncated_webp, Some("WEBP"), false, Some("incomplete WebP RIFF inventory")),
        ("Clean.tif", clean_tiff, Some("TIF"), true, None),
        ("Located.tif", located_tiff, Some("TIF"), false, Some("other XMP location metadata")),
        ("Clean.psd", clean_psd.clone(), Some("PSD"), true, None),
        ("Located.psd", located_psd, Some("PSD"), false, Some("other XMP location metadata")),
        ("Damaged.psd", damaged_psd, Some("PSD"), false, Some("malformed PSD/PSB")),
    ];
    let mut session = Session::new().with_fs();
    for (name, bytes, format, allowed, expected) in &cases {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        let id = add_original_photo(&mut session, &path, name, format.unwrap_or(""));
        let result = export_photo(&mut session, id, &original_remove_options(), 1);
        if *allowed {
            assert_eq!(&result.unwrap().bytes, bytes, "{name}");
        } else {
            let error = result.err().expect("damaged or located container must be refused");
            assert!(error.contains("can't verify location metadata") || error.contains("can't remove the location"), "{name}: {error}");
            let expected = expected.unwrap();
            assert!(error.contains(expected), "{name}: {error}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// RAF and CR3 originals use the shared JPEG/CR3 inventories, and damaged containers refuse.
#[test]
fn remove_location_checks_raf_and_cr3_metadata() {
    let dir = temp_dir("export-noloc-raf-cr3");
    let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/"><photoshop:City>Rome</photoshop:City></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let clean = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Clean</dc:title></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let clean_raf = raf_with_embedded_jpeg(&jpeg_with_packet(clean));
    let located_raf = raf_with_embedded_jpeg(&jpeg_with_packet(packet));
    let mut truncated_raf = clean_raf.clone();
    let raf_len = u32::try_from(truncated_raf.len()).unwrap();
    truncated_raf[88..92].copy_from_slice(&raf_len.to_be_bytes());
    let clean_cr3 = cr3_with_xmp(clean);
    let located_cr3 = cr3_with_xmp(packet);
    let mut damaged_cr3 = clean_cr3.clone();
    damaged_cr3.pop();

    let mut session = Session::new().with_fs();
    let cases = [
        ("Clean.raf", &clean_raf, "RAF", true, None),
        ("Located.raf", &located_raf, "RAF", false, Some("other XMP location metadata")),
        ("Truncated.raf", &truncated_raf, "RAF", false, Some("RAF embedded JPEG is truncated")),
        ("Clean.cr3", &clean_cr3, "CR3", true, None),
        ("Located.cr3", &located_cr3, "CR3", false, Some("other XMP location metadata")),
        ("Damaged.cr3", &damaged_cr3, "CR3", false, Some("malformed CR3 container")),
    ];
    for (name, bytes, format, allowed, expected) in cases {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        let id = add_original_photo(&mut session, &path, name, format);
        let result = export_photo(&mut session, id, &original_remove_options(), 1);
        if allowed {
            assert_eq!(&result.unwrap().bytes, bytes, "{name}");
        } else {
            let error = result.err().expect("damaged or located raw must be refused");
            assert!(error.contains("can't verify location metadata") || error.contains("can't remove the location"), "{name}: {error}");
            let expected = expected.unwrap();
            assert!(error.contains(expected), "{name}: {error}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_location_checks_cr3_merged_exif_and_preview_iptc() {
    use craft_tiff::{ByteOrder, IfdBuilder, TiffWriter, Value, tags};

    let dir = temp_dir("export-noloc-cr3-exif-iptc");
    let cmt1 = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { make: Some("Canon".into()), ..Default::default() });
    // A version-only CMT4 makes the merged Exif distinct even when the preview is the sole source of location.
    let gps_version = IfdBuilder::new().with(tags::GPS_VERSION_ID, Value::Byte(vec![2, 3, 0, 0]));
    let gps_position = gps_version
        .clone()
        .with(tags::GPS_LATITUDE_REF, Value::Ascii("N".into()))
        .with(tags::GPS_LATITUDE, Value::Rational(vec![(45, 1), (0, 1), (0, 1)]))
        .with(tags::GPS_LONGITUDE_REF, Value::Ascii("E".into()))
        .with(tags::GPS_LONGITUDE, Value::Rational(vec![(7, 1), (0, 1), (0, 1)]));
    let canon_uuid = [0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0, 0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48];
    let mut session = Session::new().with_fs();
    let keep = ExportOptions { remove_location: false, ..original_remove_options() };
    for (name, gps, has_gps, city) in [
        ("MergedGps.cr3", &gps_position, true, None),
        ("PreviewCity.cr3", &gps_version, false, Some("Rome")),
        ("Clean.cr3", &gps_version, false, None),
    ] {
        let cmt4 = TiffWriter::new(ByteOrder::Little, false).write(std::slice::from_ref(gps)).unwrap();
        let canon = [canon_uuid.as_slice(), &cr3_box(b"CMT1", &cmt1), &cr3_box(b"CMT4", &cmt4)].concat();
        let mut bytes = cr3_box(b"ftyp", b"crx \0\0\0\0crx ");
        bytes.extend(cr3_box(b"moov", &cr3_box(b"uuid", &canon)));
        if let Some(city) = city {
            let jpeg = jpeg_with_iptc_city(city);
            let mut preview = vec![0; 16];
            preview[6..8].copy_from_slice(&2u16.to_be_bytes());
            preview[8..10].copy_from_slice(&2u16.to_be_bytes());
            preview[12..16].copy_from_slice(&u32::try_from(jpeg.len()).unwrap().to_be_bytes());
            preview.extend(jpeg);
            bytes.extend(cr3_box(b"PRVW", &preview));
        }

        let inventory = lightcraft_meta::complete_inventory(&bytes).unwrap();
        let merged = inventory.embedded.exif.as_ref().unwrap();
        assert!(!inventory.exif.contains(merged), "{name}: merged Exif must be distinct");
        assert!(inventory.exif.iter().all(|block| !lightcraft_meta::exif_has_location(block)), "{name}: the individual CMT blocks have no location");
        assert_eq!(lightcraft_meta::try_read_exif(merged).unwrap().gps.is_some(), has_gps, "{name}");
        assert_eq!(lightcraft_meta::exif_has_location(merged), has_gps, "{name}");
        let expected_iptc: Vec<_> = city.map(iptc_city_dataset).into_iter().collect();
        assert_eq!(inventory.iptc, expected_iptc, "{name}: the inventory must read the preview city dataset");

        let path = dir.join(name);
        std::fs::write(&path, &bytes).unwrap();
        let id = add_original_photo(&mut session, &path, name, "CR3");
        assert_eq!(export_photo(&mut session, id, &keep, 1).unwrap().bytes, bytes, "{name}");
        let result = export_photo(&mut session, id, &original_remove_options(), 1);
        if has_gps || city.is_some() {
            let error = result.err().expect("embedded location must refuse Original export");
            assert!(error.contains("can't remove the location"), "{name}: {error}");
        } else {
            assert_eq!(result.unwrap().bytes, bytes, "{name}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_location_checks_jpeg_lightcraft_location_by_namespace() {
    let dir = temp_dir("export-noloc-jpeg-lc-location");
    let ordinary = lightcraft_meta::write_xmp_lc(&Default::default(), &[("location", "Old Town")]);
    let aliased = ordinary.replace("xmlns:lc=", "xmlns:place=").replace("lc:location", "place:location");
    let foreign = ordinary.replace(lightcraft_meta::LC_NS, "urn:example:foreign");
    let blank = lightcraft_meta::write_xmp_lc(&Default::default(), &[("location", "  ")]);
    let cases = [
        ("Ordinary.jpg", ordinary, Some("Old Town")),
        ("Aliased.jpg", aliased, Some("Old Town")),
        ("Foreign.jpg", foreign, None),
        ("Blank.jpg", blank, Some("")),
    ];

    let mut session = Session::new().with_fs();
    let keep = ExportOptions { remove_location: false, ..original_remove_options() };
    for (name, packet, location) in cases {
        let bytes = jpeg_with_packet(&packet);
        let inventory = lightcraft_meta::complete_inventory(&bytes).unwrap();
        let embedded = &inventory.xmp[0].packet;
        assert_eq!(embedded, &packet, "{name}");
        let xmp = lightcraft_meta::parse_xmp(embedded).unwrap();
        assert!(xmp.metadata.sublocation.is_none(), "{name}: the standard place field is absent");
        assert_eq!(xmp.values.get("lc:location").and_then(lightcraft_meta::XmpValue::text), location, "{name}");

        let path = dir.join(name);
        std::fs::write(&path, &bytes).unwrap();
        session.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
        let id = session.catalog.photos().find(|photo| photo.file_name == name).unwrap().id;
        assert_eq!(export_photo(&mut session, id, &keep, 1).unwrap().bytes, bytes, "{name}");
        let result = export_photo(&mut session, id, &original_remove_options(), 1);
        if location.is_some_and(|location| !location.is_empty()) {
            let error = result.err().expect("LightCraft location must refuse Original export");
            assert!(error.contains("can't remove the location"), "{name}: {error}");
        } else {
            assert_eq!(result.unwrap().bytes, bytes, "{name}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// JPEG XL containers are inventoried, damaged containers are refused, and a bare codestream
/// (which has no container metadata this walker can prove absent) is refused as unsupported.
#[test]
fn remove_location_checks_jxl_container_inventory_and_refuses_bare_codestream() {
    let dir = temp_dir("export-noloc-jxl");
    let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/"><photoshop:City>Rome</photoshop:City></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let clean = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Clean</dc:title></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let image = lightcraft_codecs::EncodeImage::new(2, 2, 3, lightcraft_codecs::Samples::U8(&[96u8; 12]));
    let options = lightcraft_codecs::JxlOptions { lossless: true, effort: lightcraft_codecs::JxlEffort::Fast, ..Default::default() };
    let clean_jxl =
        lightcraft_codecs::encode_jxl(&image, &options, &lightcraft_codecs::EncodeMeta { xmp: Some(clean), ..Default::default() }).unwrap();
    let located_jxl =
        lightcraft_codecs::encode_jxl(&image, &options, &lightcraft_codecs::EncodeMeta { xmp: Some(packet), ..Default::default() }).unwrap();
    assert_eq!(lightcraft_codecs::sniff(&clean_jxl), Some(lightcraft_codecs::Format::Jxl));
    let mut damaged_jxl = clean_jxl.clone();
    damaged_jxl.pop();

    let mut session = Session::new().with_fs();
    for (name, bytes, allowed, expected) in [
        ("Clean.jxl", clean_jxl.clone(), true, None),
        ("Located.jxl", located_jxl, false, Some("other XMP location metadata")),
        ("Damaged.jxl", damaged_jxl, false, Some("malformed JPEG XL container")),
    ] {
        let path = dir.join(name);
        std::fs::write(&path, &bytes).unwrap();
        let id = add_original_photo(&mut session, &path, name, "JXL");
        let result = export_photo(&mut session, id, &original_remove_options(), 1);
        if allowed {
            assert_eq!(&result.unwrap().bytes, &bytes, "{name}");
        } else {
            let error = result.err().expect("damaged or located JPEG XL must be refused");
            assert!(error.contains("can't verify location metadata") || error.contains("can't remove the location"), "{name}: {error}");
            let expected = expected.unwrap();
            assert!(error.contains(expected), "{name}: {error}");
        }
    }

    let bare = [0xff, 0x0a, 1, 2, 3, 4, 5, 6];
    let path = dir.join("Bare.jxl");
    std::fs::write(&path, bare).unwrap();
    let id = add_original_photo(&mut session, &path, "Bare.jxl", "JXL");
    let error = export_photo(&mut session, id, &original_remove_options(), 1).err().expect("bare JPEG XL codestream must be refused");
    assert!(error.contains("unsupported"), "{error}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_location_checks_psd_exif_data_2_and_iptc_iim_place() {
    let dir = temp_dir("export-noloc-psd-1059-iptc");
    let gps = lightcraft_meta::Metadata { gps: Some(lightcraft_meta::Gps { latitude: 45.0, longitude: 7.0, altitude: None }), ..Default::default() };
    let psd = psd_with_exif_resource(1059, &gps);
    let jpeg = jpeg_with_iptc_city("Rome");
    let mut session = Session::new().with_fs();
    for (name, format, bytes, expected) in [("ExifData2.psd", "PSD", psd, "place names"), ("IptcCity.jpg", "JPEG", jpeg, "place names")] {
        let path = dir.join(name);
        std::fs::write(&path, &bytes).unwrap();
        let id = add_original_photo(&mut session, &path, name, format);
        let error = export_photo(&mut session, id, &original_remove_options(), 1).err().expect("embedded location must refuse Original export");
        assert!(error.contains("can't remove the location") && error.contains(expected), "{name}: {error}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn psd_image_resources(document: &[u8]) -> std::ops::Range<usize> {
    let color_len = usize::try_from(u32::from_be_bytes(document[26..30].try_into().unwrap())).unwrap();
    let resource_len_at = 30 + color_len;
    let resource_start = resource_len_at + 4;
    let resource_len = usize::try_from(u32::from_be_bytes(document[resource_len_at..resource_start].try_into().unwrap())).unwrap();
    resource_start..resource_start + resource_len
}

fn psd_with_added_resources(mut document: Vec<u8>, added: Vec<u8>) -> Vec<u8> {
    let resources = psd_image_resources(&document);
    let new_len = u32::try_from(resources.len() + added.len()).unwrap();
    document[resources.start - 4..resources.start].copy_from_slice(&new_len.to_be_bytes());
    document.splice(resources.end..resources.end, added);
    document
}

fn psd_with_jpeg_thumbnails(document: Vec<u8>, thumbnails: &[(u16, &[u8])]) -> Vec<u8> {
    let mut added = Vec::new();
    for &(id, jpeg) in thumbnails {
        // Generated 2×2 JPEGs use the thumbnail header from the November 2019 file format specification.
        // https://www.adobe.com/devnet-apps/photoshop/fileformatashtml/
        let compressed_size = u32::try_from(jpeg.len()).unwrap();
        // JPEG format, dimensions, padded row size, raw size, compressed size.
        let mut data: Vec<_> = [1u32, 2, 2, 8, 16, compressed_size].into_iter().flat_map(u32::to_be_bytes).collect();
        data.extend_from_slice(&24u16.to_be_bytes());
        data.extend_from_slice(&1u16.to_be_bytes());
        data.extend_from_slice(jpeg);
        added.extend(psd_image_resource(id, &data));
    }
    psd_with_added_resources(document, added)
}

#[test]
fn remove_location_checks_jpeg_thumbnail_resources_in_psd_and_psb() {
    let dir = temp_dir("export-noloc-psd-psb-thumbnails");
    let gps = lightcraft_meta::Metadata { gps: Some(lightcraft_meta::Gps { latitude: 45.0, longitude: 7.0, altitude: None }), ..Default::default() };
    let gps_jpeg = jpeg_with_xmp(&gps);
    let city_jpeg = jpeg_with_iptc_city("Rome");
    let clean_jpeg = jpeg_with_xmp(&Default::default());
    assert_eq!(lightcraft_meta::try_extract(&gps_jpeg).unwrap().gps, gps.gps);
    assert_eq!(lightcraft_meta::complete_inventory(&city_jpeg).unwrap().iptc, [iptc_city_dataset("Rome")]);

    let cases = [
        ("Legacy", vec![(1033, gps_jpeg.as_slice())], true),
        ("Current", vec![(1036, city_jpeg.as_slice())], true),
        ("CleanFirst", vec![(1033, clean_jpeg.as_slice()), (1036, city_jpeg.as_slice())], true),
        ("RepeatedId", vec![(1036, clean_jpeg.as_slice()), (1036, city_jpeg.as_slice())], true),
        ("Clean", vec![(1033, clean_jpeg.as_slice()), (1036, clean_jpeg.as_slice())], false),
    ];
    let composite = lightcraft_meta::Metadata { make: Some("Synthetic".into()), ..Default::default() };
    let options = original_remove_options();
    for (ext, document) in [("psd", synthetic_psd_with_metadata(&composite)), ("psb", synthetic_psb_with_metadata(&composite))] {
        for (name, thumbnails, located) in &cases {
            let name = format!("{name}.{ext}");
            let path = dir.join(&name);
            let bytes = psd_with_jpeg_thumbnails(document.clone(), thumbnails);
            let metadata = lightcraft_meta::try_extract(&bytes).unwrap();
            assert_eq!(metadata.make, composite.make, "{name}: the original's top-level metadata is readable");
            assert!(metadata.gps.is_none() && metadata.city.is_none(), "{name}: the composite has no location metadata");
            std::fs::write(&path, &bytes).unwrap();

            let mut session = Session::new().with_fs();
            let imported = session.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
            assert_eq!(imported["imported"].as_array().map(Vec::len), Some(1), "{name}: {imported}");
            let id = session.catalog.photos().next().unwrap().id;
            let result = export_photo(&mut session, id, &options, 1);
            if *located {
                let error = result.err().expect("location in a thumbnail must refuse Original export");
                assert!(error.contains("can't remove the location"), "{name}: {error}");
            } else {
                assert_eq!(result.unwrap().bytes, bytes, "{name}: clean Original export preserves every byte");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn psd_with_embedded_smart_object(mut document: Vec<u8>, jpeg: &[u8]) -> Vec<u8> {
    // Generated Linked Layer record following Adobe's November 2019 file format specification.
    // https://www.adobe.com/devnet-apps/photoshop/fileformatashtml/
    let mut item = b"liFD".to_vec();
    item.extend_from_slice(&1u32.to_be_bytes());
    item.extend_from_slice(b"\x07fixture"); // Pascal string ID
    let filename: Vec<_> = "embedded.jpg\0".encode_utf16().collect();
    item.extend_from_slice(&u32::try_from(filename.len()).unwrap().to_be_bytes());
    item.extend(filename.into_iter().flat_map(u16::to_be_bytes));
    item.extend_from_slice(b"JPEG\0\0\0\0"); // file type and creator
    item.extend_from_slice(&u64::try_from(jpeg.len()).unwrap().to_be_bytes());
    item.push(0); // no open descriptor
    item.extend_from_slice(jpeg);
    let mut linked = u64::try_from(item.len()).unwrap().to_be_bytes().to_vec();
    linked.extend(item);
    linked.resize(linked.len().next_multiple_of(4), 0);

    let length_width = if document[4..6] == [0, 2] { 8 } else { 4 };
    let mut layers = vec![0; length_width + 4]; // empty layer info and global mask
    layers.extend_from_slice(b"8BIMlnk2");
    let linked_len = u64::try_from(linked.len()).unwrap().to_be_bytes();
    layers.extend_from_slice(&linked_len[8 - length_width..]);
    layers.extend(linked);
    let layer_len = u64::try_from(layers.len()).unwrap().to_be_bytes();
    let layer_at = psd_image_resources(&document).end;
    assert!(document[layer_at..layer_at + length_width].iter().all(|&byte| byte == 0), "the source fixture is flat");
    document.splice(layer_at..layer_at + length_width, layer_len[8 - length_width..].iter().copied().chain(layers));
    document
}

#[test]
fn remove_location_refuses_psd_and_psb_with_gps_in_an_embedded_smart_object() {
    let dir = temp_dir("export-noloc-psd-psb-smart-object");
    let gps = lightcraft_meta::Metadata { gps: Some(lightcraft_meta::Gps { latitude: 45.0, longitude: 7.0, altitude: None }), ..Default::default() };
    let jpeg = jpeg_with_xmp(&gps);
    assert_eq!(lightcraft_meta::try_extract(&jpeg).unwrap().gps, gps.gps);
    let composite = lightcraft_meta::Metadata { make: Some("Synthetic".into()), ..Default::default() };
    let remove = original_remove_options();
    let keep = ExportOptions { remove_location: false, ..remove.clone() };

    for (ext, clean) in [("psd", synthetic_psd_with_metadata(&composite)), ("psb", synthetic_psb_with_metadata(&composite))] {
        let embedded = psd_with_embedded_smart_object(clean.clone(), &jpeg);
        let metadata = lightcraft_meta::try_extract(&embedded).unwrap();
        assert_eq!(metadata.make, composite.make, "{ext}: the document metadata remains readable");
        assert!(metadata.gps.is_none(), "{ext}: GPS appears only in the embedded JPEG");
        let mut session = Session::new().with_fs();
        for (name, bytes, located) in [("Embedded", embedded, true), ("Clean", clean, false)] {
            let name = format!("{name}.{ext}");
            let path = dir.join(&name);
            std::fs::write(&path, &bytes).unwrap();
            let imported = session.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
            assert_eq!(imported["imported"].as_array().map(Vec::len), Some(1), "{name}: {imported}");
            let id = session.catalog.photos().find(|photo| photo.file_name == name).unwrap().id;
            if located {
                assert_eq!(export_photo(&mut session, id, &keep, 1).unwrap().bytes, bytes, "{name}");
                let error = export_photo(&mut session, id, &remove, 1).err().expect("the embedded smart object must prevent a location-free copy");
                let unverifiable =
                    error.contains("can't verify location metadata") && (error.contains("smart-object") || error.contains("smart object"));
                assert!(error.contains("can't remove the location") || unverifiable, "{name}: {error}");
            } else {
                assert_eq!(export_photo(&mut session, id, &remove, 1).unwrap().bytes, bytes, "{name}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn private_location_refuses_original_psd_with_duplicate_secondary_exif() {
    let dir = temp_dir("export-private-psd-duplicate-secondary-exif");
    let path = dir.join("Private.psd");
    let gps = lightcraft_meta::Gps { latitude: 45.0, longitude: 7.0, altitude: None };
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { gps: Some(gps), ..Default::default() });
    let xmp = lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { title: Some("Synthetic title".into()), ..Default::default() }, None);
    let pixels = [40, 80, 120];
    let image = lightcraft_codecs::EncodeImage::new(1, 1, 3, lightcraft_codecs::Samples::U8(&pixels));
    let metadata = lightcraft_codecs::EncodeMeta { exif: Some(&exif), xmp: Some(&xmp), ..Default::default() };
    let document = lightcraft_codecs::encode_psd(&image, &metadata).unwrap();
    let secondary_exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { make: Some("Secondary".into()), ..Default::default() });
    let secondary = psd_image_resource(1059, &secondary_exif);
    let bytes = psd_with_added_resources(document, [secondary.as_slice(), secondary.as_slice()].concat());
    std::fs::write(&path, &bytes).unwrap();

    let mut session = Session::new().with_fs();
    let imported = session.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    assert_eq!(imported["imported"].as_array().map(Vec::len), Some(1), "{imported}");
    let photo = session.catalog.photos().next().unwrap();
    assert_eq!(photo.meta.gps, Some((gps.latitude, gps.longitude)), "primary EXIF survives import");
    assert_eq!(photo.meta.title, "Synthetic title", "standalone XMP survives import");
    let id = photo.id;
    let options = ExportOptions { remove_location: false, ..original_remove_options() };
    assert_eq!(export_photo(&mut session, id, &options, 1).unwrap().bytes, bytes);

    session.execute("map.location.add", &json!({"name": "Private", "lat": gps.latitude, "lon": gps.longitude, "private": true})).unwrap();
    let error = export_photo(&mut session, id, &options, 1).err().expect("a private location must protect the original");
    assert!(error.contains("can't remove the location") || error.contains("can't verify location metadata"), "{error}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hdr_png_export_is_16_bit_pq_rec2020() {
    let mut s = Session::with_demo();
    let id = sunset(&mut s);
    let o = ExportOptions::from_json(&json!({"longEdge": 160, "format": "png", "hdr": true}));
    assert!(o.hdr_output());
    assert_eq!(o.effective_space(), lightcraft_pipeline::OutputSpace::Rec2020);
    // a photo without an HDR edit exports as an ordinary (sRGB, 8-bit) PNG
    let sdr = export_photo(&mut s, id, &o, 1).unwrap();
    assert!(!sdr.bytes.windows(4).any(|w| w == b"cICP"));
    assert_eq!(sdr.bytes[24], 8, "8-bit");
    s.execute("develop.hdr", &json!({"enabled": true, "maxEv": 2})).unwrap();
    let hdr = export_photo(&mut s, id, &o, 1).unwrap();
    let at = hdr.bytes.windows(4).position(|w| w == b"cICP").expect("cICP chunk");
    assert_eq!(&hdr.bytes[at + 4..at + 8], &[9, 16, 0, 1], "BT.2020, PQ, RGB, full range");
    assert_eq!(hdr.bytes[24], 16, "16-bit");
    // the highlights above SDR white are there: MaxCLL beyond the 203 cd/m² of SDR white
    let at = hdr.bytes.windows(4).position(|w| w == b"cLLI").expect("cLLI chunk");
    let max_cll = u32::from_be_bytes(hdr.bytes[at + 4..at + 8].try_into().unwrap()) as f32 / 10_000.0;
    assert!(max_cll > 250.0 && max_cll <= 4.0 * 203.0 + 1.0, "MaxCLL {max_cll}");
    // HDR output off: the HDR edit exports its SDR rendition
    let plain = export_photo(&mut s, id, &ExportOptions::from_json(&json!({"longEdge": 160, "format": "png"})), 1).unwrap();
    assert!(!plain.bytes.windows(4).any(|w| w == b"cICP"));
}

#[test]
fn hdr_jxl_export_is_pq_rec2020() {
    let mut s = Session::with_demo();
    let id = sunset(&mut s);
    let o = ExportOptions::from_json(&json!({"longEdge": 160, "format": "jxl", "hdr": true, "quality": 90}));
    assert!(o.hdr_output());
    let sdr = export_photo(&mut s, id, &o, 1).unwrap();
    s.execute("develop.hdr", &json!({"enabled": true, "maxEv": 2})).unwrap();
    let hdr = export_photo(&mut s, id, &o, 1).unwrap();
    let encoding = |b: &[u8]| {
        let dec = craft_jxl::decode(b, craft_jxl::DecodeLimits::default()).unwrap();
        (dec.rendered_cicp, dec.bit_depth)
    };
    let (cicp, bits) = encoding(&hdr.bytes);
    assert_eq!(cicp, Some([9, 16, 0, 1]), "{cicp:?}");
    assert_eq!(bits, 16);
    // a photo without an HDR edit exports as an ordinary SDR file
    let (cicp, _) = encoding(&sdr.bytes);
    assert_ne!(cicp.map(|c| c[1]), Some(16), "{cicp:?}");
}

#[test]
fn jxl_export_writes_metadata() {
    let mut s = Session::with_demo();
    let id = sunset(&mut s);
    let o = ExportOptions::from_json(&json!({"longEdge": 120, "format": "jxl", "quality": 80}));
    let e = export_photo(&mut s, id, &o, 1).unwrap();
    let d = lightcraft_codecs::decode(&e.bytes, Default::default()).unwrap();
    assert_eq!(d.width.max(d.height), 120);
    assert!(d.xmp.as_deref().is_some_and(|x| x.contains("Golden horizon")), "title in the XMP box");
    assert!(d.exif.is_some(), "EXIF box");
}

/// Issue #236: Add to Apple Photos after an export. A fake runner stands in for osascript: tests
/// never start it, nor Photos.
#[cfg(not(target_arch = "wasm32"))]
mod apple_photos {
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};

    use super::disk_batch;
    use crate::Session;
    use crate::apple_photos::{Imports, MARKER, Output, Runner};
    use crate::export::{AfterExport, Destination, ExportOptions};
    use crate::tests_xmp::temp_dir;

    type Calls = Arc<Mutex<Vec<Vec<String>>>>;

    /// Records the arguments; Photos "imports" the first `keep` files (all: `usize::MAX`).
    fn fake(keep: usize) -> (Runner, Calls) {
        let calls: Calls = Arc::default();
        let c = calls.clone();
        let r: Runner = Arc::new(move |args: &[String], _| {
            c.lock().unwrap().push(args.to_vec());
            let files = args.len() - args.iter().position(|a| a == MARKER).unwrap() - 2;
            let ids: Vec<String> = (0..files.min(keep)).map(|i| format!("ID-{i}/L0/001")).collect();
            Ok(Output { status: Some(0), stdout: ids.join("\n") + "\n", stderr: String::new() })
        });
        (r, calls)
    }

    /// The paths after the album: the files Photos was asked to import.
    fn imported_paths(args: &[String]) -> Vec<String> {
        args[args.iter().position(|a| a == MARKER).unwrap() + 2..].to_vec()
    }

    fn export_two(s: &mut Session, tag: &str) -> Vec<Value> {
        let dir = temp_dir(tag);
        let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
        let o = ExportOptions::from_json(&json!({"longEdge": 48, "naming": "{name}-{seq}"}));
        let to = Destination { dir: dir.to_string_lossy().into(), exact: None };
        let mut files = Vec::new();
        for id in ids {
            files.extend(disk_batch(s, id, &o, &to).unwrap());
        }
        files
    }

    #[test]
    fn exported_files_go_to_photos_in_order() {
        let mut s = Session::with_demo();
        let files = export_two(&mut s, "photos-flow");
        let written: Vec<String> = files.iter().map(|f| f["path"].as_str().unwrap().to_string()).collect();
        assert_eq!(written.len(), 2);
        let (runner, calls) = fake(usize::MAX);
        let imports = Imports::default();
        let after = AfterExport::apple_photos(runner.clone(), "  Trip \"2026\"\n ", &imports).unwrap();
        // a skipped file and a failed photo are not sent
        let mut results = files.clone();
        results.insert(1, json!({"skipped": "/elsewhere/x.jpg"}));
        results.push(json!({"photo": 9, "file": "y", "error": "no source"}));
        let out = after.run(&results, false).unwrap();
        assert_eq!(out["imported"], 2, "{out}");
        assert_eq!(out["requested"], 2);
        assert_eq!(out["ids"], json!(["ID-0/L0/001", "ID-1/L0/001"]));
        assert_eq!(out["album"], "Trip \"2026\"");
        assert!(out.get("warning").is_none());
        let args = calls.lock().unwrap()[0].clone();
        assert_eq!(imported_paths(&args), written, "the files written, in order, as whole arguments");
        assert!(written.iter().all(|p| std::path::Path::new(p).is_absolute()));
        assert_eq!(args[args.iter().position(|a| a == MARKER).unwrap() + 1], "Trip \"2026\"");
        // a cancelled export adds nothing
        let out = AfterExport::apple_photos(runner.clone(), "", &imports).unwrap().run(&files, true).unwrap();
        assert!(out["skipped"].as_str().unwrap().contains("cancelled"));
        assert_eq!(calls.lock().unwrap().len(), 1);
        // Photos took one of the two: said so, not an error
        let (runner, _) = fake(1);
        let out = AfterExport::apple_photos(runner, "", &Imports::default()).unwrap().run(&files, false).unwrap();
        assert_eq!((out["imported"].as_u64(), out["requested"].as_u64()), (Some(1), Some(2)));
        assert!(out["warning"].as_str().unwrap().contains("1 of 2"), "{out}");
        assert!(out["album"].is_null());
        // permission refused: the outcome says where to allow it; the files stay written
        let denied: Runner = Arc::new(|_: &[String], _| {
            Ok(Output {
                status: Some(1),
                stdout: String::new(),
                stderr: "execution error: Not authorized to send Apple events to Photos. (-1743)".into(),
            })
        });
        let out = AfterExport::apple_photos(denied, "", &Imports::default()).unwrap().run(&files, false).unwrap();
        assert!(out["error"].as_str().unwrap().contains("Privacy & Security › Automation"), "{out}");
        assert!(written.iter().all(|p| std::path::Path::new(p).is_file()));
        // nothing asked: nothing done
        assert!(AfterExport::default().is_none());
        assert_eq!(AfterExport::default().run(&files, false), None);
    }

    #[test]
    fn photos_is_refused_before_anything_is_written_when_it_cannot_be_reached() {
        let mut s = Session::with_demo();
        assert!(s.apple_photos.is_none(), "only with_fs installs the runner");
        let on = ExportOptions { add_to_photos: true, ..Default::default() };
        let e = s.after_export(&on).err().unwrap();
        if cfg!(target_os = "macos") {
            assert!(e.contains("isn't connected in this session"), "{e}");
        } else {
            assert_eq!(e, "Apple Photos is only available on macOS");
        }
        assert!(s.after_export(&ExportOptions::default()).unwrap().is_none());
        // with a runner: macOS adds, other platforms still refuse
        let (runner, calls) = fake(usize::MAX);
        s.apple_photos = Some(runner);
        let after = s.after_export(&on);
        assert_eq!(after.is_ok(), cfg!(target_os = "macos"), "{:?}", after.as_ref().err());
        match after {
            Ok(after) => {
                let files = export_two(&mut s, "photos-session");
                assert_eq!(after.run(&files, false).unwrap()["imported"], 2);
                assert_eq!(calls.lock().unwrap().len(), 1);
            }
            Err(e) => assert!(e.contains("only available on macOS"), "{e}"),
        }
    }

    #[test]
    fn the_add_to_photos_command_needs_a_runner_and_checks_its_input() {
        let mut s = Session::with_demo();
        let files = export_two(&mut s, "photos-cmd");
        let paths: Vec<String> = files.iter().map(|f| f["path"].as_str().unwrap().to_string()).collect();
        let info = |s: &Session| s.commands().into_iter().find(|c| c.id == "export.addToPhotos").unwrap();
        // no runner: listed, disabled, with the reason
        let i = info(&s);
        assert!(!i.enabled);
        let why = i.disabled_reason.unwrap();
        assert!(why.contains(if cfg!(target_os = "macos") { "isn't connected" } else { "only available on macOS" }), "{why}");
        let e = s.execute("export.addToPhotos", &json!({"paths": paths})).unwrap_err().to_string();
        assert!(e.contains("Apple Photos"), "{e}");
        let (runner, calls) = fake(usize::MAX);
        s.apple_photos = Some(runner);
        assert!(info(&s).enabled);
        // no window: it waits for Photos by default
        let r = s.execute("export.addToPhotos", &json!({"paths": paths, "album": "Läufe/日本 \\ \"q\""})).unwrap();
        assert_eq!((r["imported"].as_u64(), r["running"].as_bool(), r["job"].as_u64()), (Some(2), Some(false), Some(1)), "{r}");
        assert_eq!(r["album"], "Läufe/日本 \\ \"q\"");
        assert_eq!(imported_paths(&calls.lock().unwrap()[0]), paths);
        // bad input never reaches the runner (paths from the temp folder: absolute on every platform)
        let missing = std::env::temp_dir().join("lc-photos-nonexistent").join("a.jpg").to_string_lossy().into_owned();
        for (p, msg) in [
            (json!({}), "missing `paths`"),
            (json!({"paths": "a.jpg"}), "missing `paths`"),
            (json!({"paths": [1]}), "array of file paths"),
            (json!({"paths": []}), "no files"),
            (json!({"paths": ["relative.jpg"]}), "absolute"),
            (json!({"paths": [missing]}), "no such file"),
            (json!({"paths": paths, "album": 3}), "`album` must be a string"),
            (json!({"paths": paths, "wait": "yes"}), "`wait` must be true or false"),
            (json!({"paths": paths, "albm": "x"}), "unknown parameter `albm`"),
        ] {
            let e = s.execute("export.addToPhotos", &p).unwrap_err().to_string();
            assert!(e.contains(msg), "{p}: {e}");
        }
        assert_eq!(calls.lock().unwrap().len(), 1);
        // not journaled: replaying actions must not import again
        assert!(!s.journal.iter().any(|(id, _)| id == "export.addToPhotos"));
    }

    /// The desktop app answers control requests on its UI thread: `export.addToPhotos` must not
    /// wait there for Photos (minutes, or a permission prompt). It returns the running job; the
    /// outcome comes from `export.photosImports`; a second import, or an export asking for Photos,
    /// is refused until it ends, so a retry never adds the files twice.
    #[test]
    fn a_slow_photos_import_runs_in_the_background() {
        let mut s = Session::with_demo();
        let files = export_two(&mut s, "photos-slow");
        let paths: Vec<String> = files.iter().map(|f| f["path"].as_str().unwrap().to_string()).collect();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let runner: Runner = Arc::new(move |args: &[String], _| {
            // a regression (waiting on the caller's thread) fails after 20 s instead of hanging
            let _ = wait.lock().unwrap().recv_timeout(std::time::Duration::from_secs(20));
            let n = args.len() - args.iter().position(|a| a == MARKER).unwrap() - 2;
            Ok(Output { status: Some(0), stdout: (0..n).map(|i| format!("ID-{i}\n")).collect(), stderr: String::new() })
        });
        s.apple_photos = Some(runner);
        s.apple_photos_background = true; // as in the desktop app
        let t0 = std::time::Instant::now();
        let r = s.execute("export.addToPhotos", &json!({"paths": paths, "album": "Slow"})).unwrap();
        assert!(t0.elapsed() < std::time::Duration::from_secs(5), "answered without waiting for Photos");
        assert_eq!(r, json!({"job": 1, "running": true, "requested": 2, "album": "Slow"}));
        let status = |s: &mut Session| s.execute("export.photosImports", &json!({"job": 1})).unwrap();
        assert_eq!(status(&mut s)["running"], true);
        // a retry is refused, and says why
        let e = s.execute("export.addToPhotos", &json!({"paths": paths})).unwrap_err().to_string();
        assert!(e.contains("still adding 2 file(s) from an earlier request (import 1)"), "{e}");
        if cfg!(target_os = "macos") {
            let on = ExportOptions { add_to_photos: true, ..Default::default() };
            assert!(s.after_export(&on).err().unwrap().contains("still adding"), "refused before writing anything");
        }
        go.send(()).unwrap();
        while status(&mut s)["running"] == true {
            assert!(t0.elapsed() < std::time::Duration::from_secs(20), "the import finishes");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let done = status(&mut s);
        assert_eq!((done["imported"].as_u64(), done["album"].as_str()), (Some(2), Some("Slow")), "{done}");
        let all = s.execute("export.photosImports", &json!({})).unwrap();
        assert_eq!(all["imports"].as_array().map(Vec::len), Some(1));
        assert!(s.execute("export.photosImports", &json!({"job": 7})).unwrap_err().to_string().contains("no import 7"));
        // the window's thread never waits for Photos: `wait: true` is refused here, before any import
        let e = s.execute("export.addToPhotos", &json!({"paths": paths, "wait": true})).unwrap_err().to_string();
        assert!(e.contains("isn't available in the desktop app"), "{e}");
        // finished: the next one may start
        go.send(()).unwrap();
        assert_eq!(s.execute("export.addToPhotos", &json!({"paths": paths})).unwrap()["job"], 2);
    }

    /// Review of #236: an export adding to Photos reserves the import before it writes its files.
    /// While it renders, `export.addToPhotos` is refused, naming the export's job, instead of
    /// taking Photos and leaving the export to fail its Photos step after writing.
    #[test]
    fn an_export_holds_photos_from_before_it_writes() {
        let mut s = Session::with_demo();
        let (runner, calls) = fake(usize::MAX);
        s.apple_photos = Some(runner.clone());
        let elsewhere = export_two(&mut s, "photos-hold-other");
        let other: Vec<String> = elsewhere.iter().map(|f| f["path"].as_str().unwrap().to_string()).collect();
        // what Session::after_export does on macOS (it refuses other platforms first)
        let after = AfterExport::apple_photos(runner, "Held", &s.apple_photos_imports).unwrap();
        let job = s.execute("export.photosImports", &json!({"job": 1})).unwrap();
        assert_eq!((job["running"].as_bool(), job["exporting"].as_bool()), (Some(true), Some(true)), "{job}");
        let e = s.execute("export.addToPhotos", &json!({"paths": other})).unwrap_err().to_string();
        assert!(e.contains("An export is about to add its files to Apple Photos (import 1)"), "{e}");
        if cfg!(target_os = "macos") {
            let on = ExportOptions { add_to_photos: true, ..Default::default() };
            assert!(s.after_export(&on).err().unwrap().contains("(import 1)"), "a second export is refused before writing");
        }
        assert!(calls.lock().unwrap().is_empty());
        // the export writes its files and hands them over: imported under its own job
        let files = export_two(&mut s, "photos-hold");
        let out = after.run(&files, false).unwrap();
        assert_eq!((out["job"].as_u64(), out["imported"].as_u64(), out["album"].as_str()), (Some(1), Some(2), Some("Held")), "{out}");
        // then the slot is free
        assert_eq!(s.execute("export.addToPhotos", &json!({"paths": other})).unwrap()["job"], 2);
        // an export that fails (its AfterExport dropped) frees it too
        drop(AfterExport::apple_photos(fake(usize::MAX).0, "", &s.apple_photos_imports).unwrap());
        assert!(s.apple_photos_imports.running().is_none());
        assert_eq!(s.execute("export.addToPhotos", &json!({"paths": other})).unwrap()["job"], 4);
    }

    /// Review of #236: a runner that panics while the command or an export waits for it is that
    /// import's error; the slot is freed, so the next import isn't refused as "still running"
    /// and a process ending doesn't wait for it.
    #[test]
    fn a_panicking_runner_never_holds_photos() {
        let mut s = Session::with_demo();
        let files = export_two(&mut s, "photos-panic");
        let paths: Vec<String> = files.iter().map(|f| f["path"].as_str().unwrap().to_string()).collect();
        s.apple_photos = Some(Arc::new(|_: &[String], _| panic!("runner exploded")));
        // the command (no window: it waits)
        let e = s.execute("export.addToPhotos", &json!({"paths": paths})).unwrap_err().to_string();
        assert!(e.contains("stopped unexpectedly"), "{e}");
        assert!(s.apple_photos_imports.running().is_none());
        assert_eq!(s.execute("export.photosImports", &json!({"job": 1})).unwrap()["running"], false);
        // an export's reservation
        let runner = s.apple_photos.clone().unwrap();
        let out = AfterExport::apple_photos(runner, "", &s.apple_photos_imports).unwrap().run(&files, false).unwrap();
        assert!(out["error"].as_str().unwrap().contains("stopped unexpectedly"), "{out}");
        assert!(s.apple_photos_imports.running().is_none());
        assert!(!s.wait_for_photos_imports(), "nothing left to wait for");
        // and the next import runs
        let (good, _) = fake(usize::MAX);
        s.apple_photos = Some(good);
        assert_eq!(s.execute("export.addToPhotos", &json!({"paths": paths})).unwrap()["imported"], 2);
    }

    /// The desktop app, lightcraft-cli and the MCP server get the real runner from `with_fs`, on
    /// macOS only. (Installed, never run here.)
    #[test]
    fn with_fs_installs_the_runner_on_macos_only() {
        let s = Session::new().with_fs();
        assert_eq!(s.apple_photos.is_some(), cfg!(target_os = "macos"));
        assert_eq!(s.commands().into_iter().find(|c| c.id == "export.addToPhotos").unwrap().enabled, cfg!(target_os = "macos"));
    }
}

/// Issue #956: "Same folder as original photo" puts each photo's export next to its own original
/// (plus the subfolder), so one batch from two folders lands in two folders. The conflict policy
/// and the original guard work per folder as they do for a specific folder.
#[test]
fn same_folder_as_original_exports_next_to_each_photo() {
    use crate::export::{Conflict, Destination, DestinationMode};
    let dir = temp_dir("export-same-folder");
    let (a, b) = (dir.join("A"), dir.join("B"));
    // two different photos (the same bytes would be imported once)
    let jpeg = |blue: u8| {
        let img = lightcraft_raster::Rgba8::from_fn(48, 32, |x, y| [(x * 5) as u8, (y * 7) as u8, blue, 255]);
        crate::export::encode_image(&img, &ExportOptions::default()).unwrap()
    };
    let originals = [(&a, jpeg(120)), (&b, jpeg(30))];
    for (d, bytes) in &originals {
        std::fs::create_dir_all(d).unwrap();
        std::fs::write(d.join("IMG_1.jpg"), bytes).unwrap();
    }
    let mut s = Session::new().with_fs();
    let paths = [a.join("IMG_1.jpg").to_string_lossy().to_string(), b.join("IMG_1.jpg").to_string_lossy().to_string()];
    s.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids: Vec<_> = s.catalog.photos().map(|p| p.id).collect();
    assert_eq!(ids.len(), 2);
    // the folder of a specific-folder export is not used
    let to = Destination { dir: dir.join("unused").to_string_lossy().to_string(), exact: None };
    let o = ExportOptions { destination_mode: DestinationMode::SameAsOriginal, subfolder: "Exports".into(), ..Default::default() };
    let exists = |p: &str| std::path::Path::new(p).exists();
    let files =
        crate::export::export_batch(&mut s, &ids, &o, &to, &mut crate::export::write_file, crate::export::Disk::with_exists(&exists)).unwrap();
    let written: Vec<&str> = files.iter().map(|f| f["path"].as_str().unwrap()).collect();
    // `export` joins the subfolder and name with `/` (`join_path`), on Windows too.
    let mut want = vec![format!("{}/Exports/IMG_1.jpg", a.to_string_lossy()), format!("{}/Exports/IMG_1.jpg", b.to_string_lossy())];
    let mut got: Vec<String> = written.iter().map(|p| p.to_string()).collect();
    want.sort();
    got.sort();
    assert_eq!(got, want);
    assert!(!dir.join("unused").exists(), "nothing written to the specific folder");
    // again: each folder's own collision gets the next free name
    let files =
        crate::export::export_batch(&mut s, &ids, &o, &to, &mut crate::export::write_file, crate::export::Disk::with_exists(&exists)).unwrap();
    assert!(files.iter().all(|f| f["path"].as_str().unwrap().ends_with("Exports/IMG_1-2.jpg")), "{files:?}");
    // no subfolder: next to the original, which is never written over
    let beside = ExportOptions { subfolder: String::new(), conflict: Conflict::Overwrite, ..o.clone() };
    let err = crate::export::export_batch(&mut s, &ids, &beside, &to, &mut crate::export::write_file, crate::export::Disk::with_exists(&exists))
        .unwrap_err();
    assert!(err.contains("original of IMG_1.jpg"), "{err}");
    let unique = ExportOptions { conflict: Conflict::Unique, ..beside };
    let files =
        crate::export::export_batch(&mut s, &ids, &unique, &to, &mut crate::export::write_file, crate::export::Disk::with_exists(&exists)).unwrap();
    assert!(files.iter().all(|f| f["path"].as_str().unwrap().ends_with("IMG_1-2.jpg")), "{files:?}");
    for (d, bytes) in &originals {
        assert_eq!(&std::fs::read(d.join("IMG_1.jpg")).unwrap(), bytes, "the original is untouched");
        assert!(d.join("IMG_1-2.jpg").exists());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #956: a photo with no folder on disk (a demo photo) or whose folder is gone gets its own
/// error in "Same folder as original photo" mode instead of a file written somewhere else.
#[test]
fn same_folder_as_original_refuses_photos_without_a_folder() {
    use crate::export::{Destination, DestinationMode};
    let o = ExportOptions { destination_mode: DestinationMode::SameAsOriginal, subfolder: "Exports".into(), ..Default::default() };
    let to = Destination { dir: "out".into(), exact: None };
    let mut s = Session::with_demo();
    let ids: Vec<_> = s.catalog.photos().take(2).map(|p| p.id).collect();
    let mut written = Vec::new();
    // the writer lives in a block of its own, so its borrow of `written` has ended by the time
    // the assertion below reads it
    let files = {
        let mut write = |p: &str, _: &[u8]| -> Result<(), String> {
            written.push(p.to_string());
            Ok(())
        };
        let err = crate::export::export_batch(&mut s, &ids, &o, &to, &mut write, crate::export::Disk::with_exists(&|_| false)).unwrap_err();
        assert!(err.contains("no folder on disk"), "{err}");
        // without stopping: one error per photo, nothing written
        let items = crate::export::prepare_batch(&mut s, &ids, &o).unwrap();
        crate::export::run_batch(items, &o, &to, &mut write, crate::export::Disk::with_exists(&|_| false), false, &mut |_, _| true).unwrap()
    };
    assert_eq!(files.len(), 2);
    for (f, id) in files.iter().zip(&ids) {
        assert_eq!(f["photo"], id.0, "{f}");
        assert!(f["error"].as_str().unwrap().contains("no folder on disk"), "{f}");
    }
    assert!(written.is_empty(), "{written:?}");

    // a photo on disk whose folder is gone (moved, an unplugged drive)
    let (mut s, id, dir, _src, _) = library_with_jpeg("export-same-folder-gone");
    let items = crate::export::prepare_batch(&mut s, &[id], &o).unwrap();
    let gone = dir.to_string_lossy().to_string();
    let exists = |p: &str| p != gone && !p.starts_with(&format!("{gone}/"));
    let mut write = |p: &str, _: &[u8]| -> Result<(), String> { Err(format!("wrote {p}")) };
    let files = crate::export::run_batch(items, &o, &to, &mut write, crate::export::Disk::with_exists(&exists), false, &mut |_, _| true).unwrap();
    let e = files[0]["error"].as_str().unwrap();
    assert!(e.contains("folder is missing") && e.contains(&gone), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library with one 300 × 200 PNG: transparent, with an opaque red 150 × 100 rectangle in the middle.
fn library_with_transparent_png(tag: &str) -> (Session, lightcraft_catalog::PhotoId, std::path::PathBuf) {
    let dir = temp_dir(tag);
    let src = dir.join("logo.png");
    let img =
        lightcraft_raster::Rgba8::from_fn(
            300,
            200,
            |x, y| if (75..225).contains(&x) && (50..150).contains(&y) { [200, 40, 30, 255] } else { [0, 0, 0, 0] },
        );
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap();
    std::fs::write(&src, png).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    (s, id, dir)
}

/// Issue #2976: exports of a transparent source keep its alpha in PNG and TIFF at 8 and 16 bits, in
/// WebP at 8 bits and in 32-bit float TIFF, with the colour of the opaque part as it was (no white
/// mixed in); TIFF stores it unassociated (`ExtraSamples` = 2, as #1670 writes it).
#[test]
fn transparent_sources_keep_their_alpha_in_png_tiff_and_webp() {
    let (mut s, id, dir) = library_with_transparent_png("export-alpha");
    for (format, depth) in [("png", 8), ("png", 16), ("tiff", 8), ("tiff", 16), ("tiff", 32), ("webp", 8)] {
        let o = ExportOptions::from_json(&json!({"format": format, "bitDepth": depth}));
        let e = export_photo(&mut s, id, &o, 1).unwrap();
        let d = lightcraft_codecs::decode(&e.bytes, Default::default()).unwrap();
        assert!(d.has_alpha, "{format} {depth}-bit keeps alpha");
        assert_eq!((d.width, d.height), (300, 200), "{format} {depth}-bit");
        let a = d.alpha.as_ref().unwrap();
        for (x, y) in [(2, 2), (297, 197), (74, 100), (150, 49)] {
            assert!(a.get(x, y) < 1e-3, "{format} {depth}-bit: transparent at ({x}, {y})");
        }
        for (x, y) in [(75, 100), (150, 100), (224, 149)] {
            assert!(a.get(x, y) > 0.999, "{format} {depth}-bit: opaque at ({x}, {y})");
        }
        let edge = d.to_srgb8().get(75, 100);
        assert!(edge[0].abs_diff(200) <= 2 && edge[1].abs_diff(40) <= 2 && edge[2].abs_diff(30) <= 2, "{format} {depth}-bit edge {edge:?}");
        if format == "tiff" {
            // ExtraSamples (338), SHORT, count 1, value 2: unassociated alpha
            assert!(e.bytes.windows(10).any(|w| w == [0x52, 0x01, 3, 0, 1, 0, 0, 0, 2, 0]), "{depth}-bit TIFF alpha is unassociated");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn export_warns_when_an_original_read_falls_back_to_a_smart_preview() {
    use crate::export::{Destination, Disk, export_batch};
    use crate::media::SourceRef;
    use lightcraft_pipeline::{OutputDepth, OutputSpace};

    let (mut s, id, dir) = library_with_transparent_png("export-alpha-proxy");
    let smart_dir = dir.join("Smart Previews");
    std::fs::create_dir(&smart_dir).unwrap();
    s.media.smart_dir = Some(smart_dir);
    let built = s.execute("library.smartPreviews", &json!({"id": id.0})).unwrap();
    assert_eq!(built["built"], 1, "{built}");

    let png = ExportOptions::from_json(&json!({"format": "png"}));
    let jpeg = ExportOptions::from_json(&json!({"format": "jpeg"}));
    let to = Destination { dir: dir.join("exports").to_string_lossy().into_owned(), exact: None };
    let run = |s: &mut Session, opts: &ExportOptions| {
        let mut alpha = None;
        let files = export_batch(
            s,
            &[id],
            opts,
            &to,
            &mut |_, bytes| {
                alpha = Some(lightcraft_codecs::decode(bytes, Default::default()).unwrap().has_alpha);
                Ok(())
            },
            Disk::with_exists(&|_| false),
        )
        .unwrap();
        assert!(files[0]["path"].is_string(), "{files:?}");
        (files[0]["transparencyWarning"].as_str().map(str::to_owned), alpha.unwrap())
    };

    assert_eq!(run(&mut s, &png), (None, true), "an available Smart Preview does not affect an original export");

    // Its path still exists, so the job tries the original before falling back to the Smart Preview.
    std::fs::write(dir.join("logo.png"), b"unreadable original").unwrap();
    s.media.forget(id);
    let job = s.export_job(id, 300, 200, OutputSpace::Srgb, OutputDepth::U8).unwrap();
    assert!(matches!(job.source, SourceRef::File { fallback: Some(_), .. }));
    let (warning, alpha) = run(&mut s, &png);
    assert!(warning.is_some_and(|w| w.contains("Smart Preview") && w.contains("transparency")));
    assert!(!alpha, "the Smart Preview export has no alpha");
    assert_eq!(run(&mut s, &jpeg), (None, false), "JPEG exports do not preserve transparency");

    let _ = std::fs::remove_dir_all(&dir);
}

/// JPEG (and the other formats without alpha in this export) composites a transparent source onto
/// white as before; an opaque PNG source still exports as RGB (#1670).
#[test]
fn transparency_stays_on_white_where_it_is_not_kept() {
    let (mut s, id, dir) = library_with_transparent_png("export-alpha-white");
    // (AVIF is left out: it composites onto white too, but this build can't decode one to check)
    for format in ["jpeg", "psd", "jxl"] {
        let e = export_photo(&mut s, id, &ExportOptions::from_json(&json!({"format": format})), 1).unwrap();
        let d = lightcraft_codecs::decode(&e.bytes, Default::default()).unwrap();
        assert!(!d.has_alpha, "{format}");
        let corner = d.to_srgb8().get(2, 2);
        assert!(corner.iter().take(3).all(|&c| c >= 250), "{format} corner on white: {corner:?}");
    }
    let src = dir.join("opaque.png");
    let img = lightcraft_raster::Rgba8::from_fn(64, 48, |x, y| [(x * 3) as u8, (y * 5) as u8, 90, 255]);
    std::fs::write(&src, lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap()).unwrap();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let opaque = s.catalog.photos().map(|p| p.id).find(|&p| p != id).unwrap();
    let e = export_photo(&mut s, opaque, &ExportOptions::from_json(&json!({"format": "png"})), 1).unwrap();
    assert_eq!(e.bytes[25], 2, "PNG IHDR declares RGB");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The alpha follows the pixels through rotation, crop and resize.
#[test]
fn exported_alpha_follows_rotate_crop_and_resize() {
    let (mut s, id, dir) = library_with_transparent_png("export-alpha-geometry");
    // turned right: 200 × 300 with the rectangle at x 50..150, y 75..225; its left half: 100 × 300;
    // fitted to 150 px: 50 × 150, the rectangle at x 25..50, y 37.5..112.5
    s.execute("photo.rotateRight", &json!({})).unwrap();
    s.execute("crop.set", &json!({"rect": [0.0, 0.0, 0.5, 1.0]})).unwrap();
    let e = export_photo(&mut s, id, &ExportOptions::from_json(&json!({"format": "png", "longEdge": 150})), 1).unwrap();
    let d = lightcraft_codecs::decode(&e.bytes, Default::default()).unwrap();
    assert_eq!((d.width, d.height), (50, 150));
    let px = d.to_srgb8();
    // Sample the opaque interior beyond the Lanczos filter's three-pixel radius at the edges.
    for (x, y) in [(30, 75), (45, 43), (45, 107)] {
        let p = px.get(x, y);
        assert_eq!(p[3], 255, "opaque at ({x}, {y})");
        assert!(p[0] > 150 && p[1] < 80, "red at ({x}, {y}): {p:?}");
    }
    for (x, y) in [(10, 75), (30, 20), (30, 130)] {
        assert_eq!(px.get(x, y)[3], 0, "transparent at ({x}, {y})");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #2976: a source without transparency (no alpha channel, or one opaque everywhere) exports
/// exactly as before, byte for byte, through the PNG/TIFF/WebP path too: the grey a Transform brings
/// in around the photo stays grey and no alpha is written.
#[test]
fn opaque_sources_export_exactly_as_before() {
    let dir = temp_dir("export-alpha-opaque");
    let mut s = Session::new().with_fs();
    let img = lightcraft_raster::Rgba8::from_fn(96, 64, |x, y| [(x * 2) as u8, (y * 3) as u8, 90, 255]);
    let rgba = dir.join("rgba.png");
    std::fs::write(&rgba, lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap()).unwrap();
    let rgb = dir.join("rgb.png");
    let flat: Vec<u8> = img.data.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
    let rgb_png =
        lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::new(96, 64, 3, lightcraft_codecs::Samples::U8(&flat)), &Default::default());
    std::fs::write(&rgb, rgb_png.unwrap()).unwrap();
    s.execute("library.import", &json!({"paths": [rgba.to_string_lossy(), rgb.to_string_lossy()]})).unwrap();
    let ids: Vec<_> = s.catalog.photos().map(|p| p.id).collect();
    assert_eq!(ids.len(), 2);
    for id in ids {
        s.execute("develop.set", &json!({"ids": [id.0], "control": "geometry.vertical", "value": -60})).unwrap();
        for (format, depth) in [("png", 8), ("png", 16), ("tiff", 8), ("webp", 8)] {
            let o = ExportOptions::from_json(&json!({"format": format, "bitDepth": depth}));
            let e = export_photo(&mut s, id, &o, 1).unwrap();
            // the same render without the transparency path, as before #2976
            let (w, h) = crate::export::output_size(s.catalog.photo(id).unwrap(), &o);
            let meta = crate::export::export_metadata(s.catalog.photo(id).unwrap(), &s.catalog, &o);
            let mut job = s.export_job(id, w, h, o.effective_space(), o.effective_depth()).unwrap();
            job.request.exact_size = true;
            job.request.omit_deep_preview = true;
            let before = crate::export::encode_rendered(&job.run().rendered.unwrap(), &o, meta.as_ref()).unwrap();
            assert!(e.bytes == before, "{format} {depth}-bit: identical to the render without transparency");
            let d = lightcraft_codecs::decode(&e.bytes, Default::default()).unwrap();
            assert!(!d.has_alpha, "{format} {depth}-bit: no alpha");
            if (format, depth) == ("png", 8) {
                // the keystone brings in the light grey outside the photo at the bottom corners
                let corner = d.to_srgb8().get(1, d.height as usize - 2);
                assert!(corner[0] == corner[1] && corner[1] == corner[2] && corner[0] > 150, "grey corner: {corner:?}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #2976, end to end: a logo with soft, semi-transparent edges keeps them through a crop, a
/// 10° straighten and an exposure change, with the colour of its opaque part (no white fringe) and
/// transparent corners, in PNG, TIFF and WebP.
#[test]
fn soft_edges_keep_their_colour_through_crop_straighten_and_exposure() {
    let dir = temp_dir("export-alpha-soft");
    let src = dir.join("soft.png");
    // a blue disc of radius 90 with a 24 px soft edge
    let img = lightcraft_raster::Rgba8::from_fn(400, 300, |x, y| {
        let d = ((x as f32 + 0.5 - 200.0).powi(2) + (y as f32 + 0.5 - 150.0).powi(2)).sqrt();
        let a = ((90.0 - d) / 24.0 + 0.5).clamp(0.0, 1.0);
        if a > 0.0 { [30, 120, 200, (a * 255.0).round() as u8] } else { [0, 0, 0, 0] }
    });
    std::fs::write(&src, lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap()).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    s.execute("crop.set", &json!({"rect": [0.1, 0.1, 0.9, 0.9]})).unwrap();
    s.execute("crop.set", &json!({"angle": 10.0})).unwrap();
    s.execute("develop.set", &json!({"ids": [id.0], "control": "light.exposure", "value": 0.7})).unwrap();
    for format in ["png", "tiff", "webp"] {
        let e = export_photo(&mut s, id, &ExportOptions::from_json(&json!({"format": format})), 1).unwrap();
        let d = lightcraft_codecs::decode(&e.bytes, Default::default()).unwrap();
        assert!(d.has_alpha, "{format}");
        let px = d.to_srgb8();
        let (w, h) = (px.width, px.height);
        assert_eq!(px.get(1, 1)[3], 0, "{format}: transparent corner");
        let centre = px.get(w / 2, h / 2);
        assert_eq!(centre[3], 255, "{format}: opaque centre");
        assert!(centre[2] > 200, "{format}: the exposure brightened the disc: {centre:?}");
        // every soft-edge pixel has the colour of the opaque part
        let soft: Vec<[u8; 4]> = px.data.iter().copied().filter(|p| (24..=232).contains(&p[3])).collect();
        assert!(soft.len() > 500, "{format}: the soft edge survives ({} pixels)", soft.len());
        let tolerance = 3;
        for p in &soft {
            assert!((0..3).all(|c| p[c].abs_diff(centre[c]) <= tolerance), "{format}: soft-edge colour {p:?} vs the disc's {centre:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Review of #2976: a hard edge (the issue's opaque red rectangle on transparency) resampled by a
/// downscale or a straighten keeps its colour wherever its alpha is partial: no white mixed in.
#[test]
fn hard_edges_stay_red_when_downscaled_or_straightened() {
    let (mut s, id, dir) = library_with_transparent_png("export-alpha-hard-edge");
    let straightened = |s: &mut Session| s.execute("crop.set", &json!({"angle": 5.0})).map(|_| ());
    let cases: [(&str, serde_json::Value, bool); 2] =
        [("longEdge 150", json!({"format": "png", "longEdge": 150}), false), ("5° straighten", json!({"format": "png"}), true)];
    for (name, options, straighten) in cases {
        if straighten {
            straightened(&mut s).unwrap();
        }
        let e = export_photo(&mut s, id, &ExportOptions::from_json(&options), 1).unwrap();
        let d = lightcraft_codecs::decode(&e.bytes, Default::default()).unwrap();
        assert!(d.has_alpha, "{name}");
        let px = d.to_srgb8();
        let partial: Vec<[u8; 4]> = px.data.iter().copied().filter(|p| p[3] > 0 && p[3] < 255).collect();
        assert!(partial.len() > 20, "{name}: the edge is resampled ({} partial pixels)", partial.len());
        for p in &partial {
            assert!(p[0].abs_diff(200) <= 4 && p[1].abs_diff(40) <= 4 && p[2].abs_diff(30) <= 4, "{name}: edge pixel {p:?} is not red (200, 40, 30)");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The clipboard image is opaque: a transparent source is composited onto white, not pasted at
/// its straight colour (a 5 % black shadow must not turn black).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn copying_a_transparent_photo_composites_it_onto_white() {
    let dir = temp_dir("copy-alpha");
    let src = dir.join("shadow.png");
    let img = lightcraft_raster::Rgba8::from_fn(200, 100, |x, _| if x < 100 { [0, 0, 0, 0] } else { [0, 0, 0, 13] });
    std::fs::write(&src, lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap()).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let prepared = crate::export::prepare_export(&mut s, id, &ExportOptions::from_json(&json!({"format": "png"})), 1).unwrap();
    let px = prepared.clipboard_image(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false))).unwrap().unwrap();
    assert!(px.data.iter().all(|p| p[3] == 255));
    assert!(px.get(2, 2).iter().all(|&c| c >= 250), "transparent on white: {:?}", px.get(2, 2));
    assert!(px.get(150, 50).iter().all(|&c| c > 200), "a faint shadow stays light: {:?}", px.get(150, 50));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Output sharpening must not read the white hidden under transparent pixels: the visible pixels
/// of the red rectangle stay red.
#[test]
fn sharpening_does_not_pull_hidden_white_into_edges() {
    let (mut s, id, dir) = library_with_transparent_png("export-alpha-sharpen");
    for depth in [8, 16] {
        let o = ExportOptions::from_json(&json!({"format": "png", "bitDepth": depth, "sharpen": "screen"}));
        let e = export_photo(&mut s, id, &o, 1).unwrap();
        let px = lightcraft_codecs::decode(&e.bytes, Default::default()).unwrap().to_srgb8();
        for p in px.data.iter().filter(|p| p[3] > 0) {
            assert!(p[0].abs_diff(200) <= 4 && p[1].abs_diff(40) <= 4 && p[2].abs_diff(30) <= 4, "{depth}-bit: {p:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Review of #2976: a transparency plane that does not fit the source's pixels fails the export
/// with an error; the file is never written as flattened RGB in its place.
#[test]
fn a_transparency_that_does_not_fit_fails_the_export() {
    use lightcraft_pipeline::{OutputDepth, OutputSpace, SourceInfo};
    use std::sync::Arc;
    let (mut s, id, dir) = library_with_transparent_png("export-alpha-mismatch");
    let image = Arc::new(lightcraft_raster::Rgb32f::from_fn(300, 200, |_, _| [1.0; 3]));
    let info = SourceInfo { alpha: Some(Arc::new(lightcraft_raster::Plane::new(10, 10))), ..Default::default() };
    let mut job = s.export_job_with_alpha(id, 300, 200, OutputSpace::Srgb, OutputDepth::U8, true).unwrap();
    job.source = crate::media::SourceRef::Loaded(Box::new(crate::media::DecodedSource::new(image.clone(), Some(info.clone()))));
    let err = job.run().rendered.err().expect("the export fails");
    assert!(err.contains("transparency"), "{err}");
    // the same source exported without transparency (JPEG) renders as before
    let mut job = s.export_job_with_alpha(id, 300, 200, OutputSpace::Srgb, OutputDepth::U8, false).unwrap();
    job.source = crate::media::SourceRef::Loaded(Box::new(crate::media::DecodedSource::new(image, Some(info))));
    assert!(job.run().rendered.is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Review of #2976: a source the decoder fits down (a 600 × 400 transparent PNG exported at
/// `longEdge 240`, decoded at the 512 px source level) keeps its colour at a hard edge: the colour under
/// the transparent pixels (`[0, 0, 0, 0]`: black) must not bleed into the edge.
#[test]
fn hard_edges_stay_red_when_the_decoder_downscales() {
    let dir = temp_dir("export-alpha-decode-fit");
    let src = dir.join("big.png");
    let img = lightcraft_raster::Rgba8::from_fn(600, 400, |x, y| {
        if (150..450).contains(&x) && (100..300).contains(&y) { [200, 40, 30, 255] } else { [0, 0, 0, 0] }
    });
    std::fs::write(&src, lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap()).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let e = export_photo(&mut s, id, &ExportOptions::from_json(&json!({"format": "png", "longEdge": 240})), 1).unwrap();
    let d = lightcraft_codecs::decode(&e.bytes, Default::default()).unwrap();
    assert!(d.has_alpha);
    assert_eq!((d.width, d.height), (240, 160));
    let px = d.to_srgb8();
    let partial: Vec<[u8; 4]> = px.data.iter().copied().filter(|p| p[3] > 0 && p[3] < 255).collect();
    assert!(!partial.is_empty(), "the edge is resampled");
    for p in &partial {
        assert!(p[0].abs_diff(200) <= 4 && p[1].abs_diff(40) <= 4 && p[2].abs_diff(30) <= 4, "edge pixel {p:?} is not red (200, 40, 30)");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Review of #2976: a decode the decoder fits down keeps a straight 0..1 alpha plane for a
/// transparent file, and none for an RGBA file that is opaque everywhere (the fit brings 1.0 back
/// as 0.99999994: that must not send an opaque photo down the transparent export path).
#[test]
fn a_fitted_decode_keeps_alpha_only_for_real_transparency() {
    let png =
        |img: &lightcraft_raster::Rgba8| lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(img), &Default::default()).unwrap();
    let opaque = lightcraft_raster::Rgba8::from_fn(600, 400, |x, y| [(x % 256) as u8, (y % 256) as u8, 90, 255]);
    let (_, info) = crate::files::load_bytes(&png(&opaque), 300).unwrap();
    assert!(info.alpha.is_none(), "an opaque RGBA file has no transparency");
    let clear = lightcraft_raster::Rgba8::from_fn(600, 400, |x, y| {
        if (150..450).contains(&x) && (100..300).contains(&y) { [200, 40, 30, 255] } else { [0, 0, 0, 0] }
    });
    let (img, info) = crate::files::load_bytes(&png(&clear), 300).unwrap();
    let a = info.alpha.expect("a transparent file keeps its alpha");
    assert_eq!((a.width, a.height), (img.width, img.height));
    assert!(a.data.iter().all(|&v| (0.0..=1.0).contains(&v)), "straight alpha stays in 0..1");
}

/// Issue #2882: the demo photo's 16-bit TIFF export (2000 px long edge) with ZIP (the default) is
/// never larger than the same export uncompressed.
#[test]
fn sixteen_bit_zip_tiff_export_is_never_larger_than_uncompressed() {
    use crate::export::TiffCompression;
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let size = |s: &mut Session, tiff_compression| {
        let o = ExportOptions {
            format: ExportFormat::Tiff,
            bit_depth: Some(16),
            tiff_compression,
            ..ExportOptions::from_json(&json!({"longEdge": 2000}))
        };
        export_photo(s, id, &o, 1).unwrap().bytes.len()
    };
    let none = size(&mut s, TiffCompression::None);
    let zip = size(&mut s, TiffCompression::Deflate);
    let lzw = size(&mut s, TiffCompression::Lzw);
    eprintln!("demo photo, 16-bit TIFF: none {none} B, ZIP {zip} B, LZW {lzw} B");
    assert!(zip <= none, "16-bit ZIP {zip} B is larger than uncompressed {none} B");
}

/// An absurd export size is refused, not a multiply overflow (it panicked before the fix).
#[test]
fn huge_export_size_is_an_error() {
    use lightcraft_pipeline::{OutputDepth, OutputSpace};
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let huge = usize::MAX >> 8;
    assert!(s.render_export(id, huge, huge, OutputSpace::Srgb, OutputDepth::U8).is_err());
    assert!(s.render_export(id, 70_000, 10, OutputSpace::Srgb, OutputDepth::U8).is_err());
    assert!(s.render_now(id, huge, huge).is_err());
    assert!(s.render_now(id, 10, 70_000).is_err());
}

/// A user export preset whose name collides with a built-in one (in any case) is shadowed by it:
/// the built-ins are looked up first, so the user's preset can never be selected or exported, and
/// the save path refuses to recreate it under a free name. Loading the preferences renames it to a
/// name of its own instead, keeping its settings.
#[test]
fn a_user_preset_naming_a_built_in_is_renamed_when_the_library_opens() {
    let lib = temp_dir("export-preset-rename");
    {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        s.close_library().unwrap();
    }
    std::fs::write(lib.join("prefs.json"), r#"{"exportPresets": [{"name": "web / portfolio", "params": {"format": "png", "width": 64}}]}"#).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();

    let builtins: Vec<String> = crate::export::builtin_presets().into_iter().map(|p| p.name).collect();
    assert_eq!(s.export_presets.len(), 1, "the user's preset is kept");
    let name = s.export_presets[0].name.clone();
    assert!(!builtins.iter().any(|b| b.eq_ignore_ascii_case(&name)), "{name} still shadows a built-in");
    assert_eq!(s.export_presets[0].params, json!({"format": "png", "width": 64}), "its settings are kept");
    // it is reachable under its own name: the export takes the user's settings
    let p = s.export_params(&json!({"preset": name})).unwrap();
    assert_eq!((p["format"].as_str(), p["width"].as_u64()), (Some("png"), Some(64)), "{p}");
    // and the built-in of that name is still the built-in
    let b = s.export_params(&json!({"preset": "Web / Portfolio"})).unwrap();
    assert_eq!((b["format"].as_str(), b["longEdge"].as_u64()), (Some("jpeg"), Some(2048)), "{b}");
    let _ = std::fs::remove_dir_all(&lib);
}

/// The mark left by a dropped entry is said on every open, not only the one that dropped it, until
/// the list is kept (`map.locations.confirm`; exports: `keeping_the_saved_locations_list_lets_exports_keep_locations_again`).
#[test]
fn the_incomplete_mark_is_said_on_every_open_until_the_list_is_kept() {
    let dir = temp_dir("export-locations-said-on-open");
    let file = br#"{"version": 1, "locations": [{"id": 1, "name": "", "lat": 48.85, "lon": 2.35, "radius": 500, "private": true}]}"#;
    std::fs::write(dir.join("locations.json"), file).unwrap();
    let said = |s: &mut Session| {
        s.open_library(&dir, true).unwrap();
        s.take_library_warnings().iter().any(|w| w.contains("Keep This List"))
    };
    // (assigned, not shadowed: the earlier session lets go of the library's lock first)
    let mut s = Session::new().with_fs();
    assert!(said(&mut s));
    s = Session::new().with_fs();
    assert!(said(&mut s), "the mark is said again after reopening");
    s.execute("map.locations.confirm", &json!({})).unwrap();
    s = Session::new().with_fs();
    assert!(!said(&mut s));
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

/// With no album showing, a template that is only `{album}` sends files to the export folder; one with other parts
/// keeps them in a subfolder, and the warning must not claim otherwise.
#[test]
fn album_warning_wording_differs_when_other_subfolder_parts_remain() {
    use crate::export::subfolder_album_warning;
    let s = Session::with_demo();
    let warn = |subfolder: &str| subfolder_album_warning(&s, &ExportOptions { subfolder: subfolder.into(), ..Default::default() }, None, 1);
    assert_eq!(warn(""), None);
    assert_eq!(warn("deliveries"), None);
    let only = warn("{album}").unwrap();
    let mixed = warn("deliveries/{album}").unwrap();
    assert_ne!(only, mixed);
    assert!(only.contains("export folder"));
    assert!(!mixed.contains("export folder"));
    assert_eq!(warn("{album}/2024").unwrap(), mixed);
}

#[test]
fn album_warning_tracks_each_photos_subfolder() {
    use crate::export::{SUBFOLDER_NO_ALBUM_PART, SUBFOLDER_NO_ALBUM_TO_FOLDER, subfolder_album_warning};
    let mut s = Session::with_demo();
    let ids = s.visible()[..2].to_vec();
    for (&id, title) in ids.iter().zip(["", "Proofs"]) {
        let mut meta = s.catalog.photo(id).unwrap().meta.clone();
        meta.title = title.into();
        s.catalog.apply(lightcraft_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    }
    let warn =
        |s: &Session, subfolder: &str| subfolder_album_warning(s, &ExportOptions { subfolder: subfolder.into(), ..Default::default() }, None, 0);
    s.selection.ids = vec![ids[0]];
    for template in ["{ALBUM}", "{ Album }", "{ album }/{title}"] {
        assert_eq!(warn(&s, template).as_deref(), Some(SUBFOLDER_NO_ALBUM_TO_FOLDER), "{template}");
    }
    assert_eq!(warn(&s, "{album:unused}"), None);
    s.selection.ids = vec![ids[1]];
    assert_eq!(warn(&s, "{album}/{title}").as_deref(), Some(SUBFOLDER_NO_ALBUM_PART));
    let o = ExportOptions { subfolder: "{album}/{title}".into(), ..Default::default() };
    let to = crate::export::Destination { dir: "out".into(), exact: None };
    let requested = crate::export::subfolder_album_warning_for(&s, &o, &to, &ids[..1]);
    assert_eq!(requested.as_deref(), Some(SUBFOLDER_NO_ALBUM_TO_FOLDER));
    s.selection.ids = ids;
    assert_eq!(warn(&s, "{album}/{title}").as_deref(), Some(SUBFOLDER_NO_ALBUM_PART));
}

/// One photo to an exact file path ignores the subfolder, so the `{album}` warning would be noise; a folder export
/// or several photos still use it.
#[test]
fn album_warning_skipped_when_an_exact_path_overrides_the_subfolder() {
    use crate::export::{Destination, subfolder_album_warning};
    let s = Session::with_demo();
    let o = ExportOptions { subfolder: "deliveries/{album}".into(), ..Default::default() };
    let exact = Destination { dir: String::new(), exact: Some("/tmp/chosen.png".into()) };
    let folder = Destination { dir: "/tmp/out".into(), exact: None };
    assert_eq!(subfolder_album_warning(&s, &o, Some(&exact), 1), None);
    assert!(subfolder_album_warning(&s, &o, Some(&exact), 2).is_some());
    assert!(subfolder_album_warning(&s, &o, Some(&folder), 1).is_some());
}

/// `{album}` is cleaned before it names a folder: an album whose name has nothing usable left (only dots) is
/// dropped from the path just like no album at all, and the warning must say so then too, with its own reason.
#[test]
fn album_warning_follows_the_cleaned_album_name_the_export_uses() {
    use crate::export::{prepare_batch, subfolder_album_warning};
    let mut s = Session::with_demo();
    let id = s.visible_cloned()[0];
    let o = ExportOptions { subfolder: "{album}".into(), ..Default::default() };
    let outside = subfolder_album_warning(&s, &o, None, 1).expect("no album shown");
    let album = s.execute("album.create", &json!({"name": " ... "})).unwrap()["id"].as_u64().unwrap();
    s.execute("album.addPhotos", &json!({"id": album, "ids": [id.0]})).unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
    let subfolder = |s: &mut Session| prepare_batch(s, &[id], &o).unwrap()[0].subfolder.clone();
    assert!(subfolder(&mut s).is_empty(), "a name of only dots names no folder");
    let unusable = subfolder_album_warning(&s, &o, None, 1).expect("{album} is dropped, so the export warns");
    assert_ne!(unusable, outside, "an album is shown: the reason differs");
    s.execute("album.rename", &json!({"id": album, "name": "Trip"})).unwrap();
    assert!(!subfolder(&mut s).is_empty());
    assert_eq!(subfolder_album_warning(&s, &o, None, 1), None);
}

/// With Same folder as original photo an empty subfolder leaves each file in its original's folder, not in an
/// export folder; a subfolder with other parts still applies in either mode.
#[test]
fn album_warning_names_the_destination_the_mode_writes_to() {
    use crate::export::{DestinationMode, subfolder_album_warning};
    let s = Session::with_demo();
    let warn = |subfolder: &str, mode| {
        let o = ExportOptions { subfolder: subfolder.into(), destination_mode: mode, ..Default::default() };
        subfolder_album_warning(&s, &o, None, 2).unwrap()
    };
    let chosen = warn("{album}", DestinationMode::SpecificFolder);
    let own = warn("{album}", DestinationMode::SameAsOriginal);
    assert!(chosen.contains("export folder"), "{chosen}");
    assert!(!own.contains("export folder") && own.contains("original"), "{own}");
    assert_eq!(warn("deliveries/{album}", DestinationMode::SpecificFolder), warn("deliveries/{album}", DestinationMode::SameAsOriginal));
}

#[test]
fn a_damaged_locations_file_takes_the_location_out_of_exports() {
    // the saved locations are unknown while locations.json is damaged, so no photo keeps its GPS
    let dir = temp_dir("export-damaged-locations");
    std::fs::write(dir.join("locations.json"), br#"{"version": 1, "locations": [{"id": 1, "name": "Ho"#).unwrap();
    let raw = dir.join("Raw.dng");
    std::fs::write(&raw, synthetic_dng_with(None, Default::default())).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&dir, true).unwrap();
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let rid = s.catalog.photos().find(|p| p.file_name == "Raw.dng").unwrap().id;
    s.execute("photo.setMeta", &json!({"ids": [rid.0], "gps": [48.85, 2.35], "city": "Paris"})).unwrap();
    let opts = ExportOptions::from_json(&json!({"format": "dng", "removeLocation": false}));
    let e = export_photo(&mut s, rid, &opts, 1).unwrap();
    let m = lightcraft_meta::extract(&e.bytes);
    assert!(m.gps.is_none() && m.city.is_none(), "{m:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A locations.json that was read whole but couldn't be set aside (the copy's name is taken by a
/// folder) is never overwritten, yet it lost no location: exports keep the photos' locations.
#[test]
fn a_locations_file_read_whole_but_not_copied_leaves_exports_alone() {
    let dir = temp_dir("export-uncopied-locations");
    // only a folder link is broken: repaired, so the file is set aside, which fails below
    let file = br#"{"version": 2, "folders": [{"id": 1, "name": "A", "parent": 9}], "locations": [{"id": 1, "name": "Home", "lat": 48.85, "lon": 2.35, "radius": 500}]}"#;
    std::fs::write(dir.join("locations.json"), file).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    for secs in now.saturating_sub(5)..now + 60 {
        std::fs::create_dir_all(dir.join(format!("locations.json.corrupt-{secs}"))).unwrap();
    }
    let raw = dir.join("Raw.dng");
    std::fs::write(&raw, synthetic_dng_with(None, Default::default())).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&dir, true).unwrap();
    assert!(s.locations_writable().is_err(), "the file is not written this session");
    assert_eq!(s.execute("map.locations", &json!({})).unwrap()["incomplete"], false, "no location was lost");
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let rid = s.catalog.photos().find(|p| p.file_name == "Raw.dng").unwrap().id;
    s.execute("photo.setMeta", &json!({"ids": [rid.0], "gps": [10.0, 20.0], "city": "Paris"})).unwrap();
    let e = export_photo(&mut s, rid, &ExportOptions::from_json(&json!({"format": "dng", "removeLocation": false})), 1).unwrap();
    let m = lightcraft_meta::extract(&e.bytes);
    assert!(m.gps.is_some() && e.location_removed.is_none(), "{m:?}");
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A rendered export says why it lost its location when the saved locations may be missing entries.
#[test]
fn a_rendered_export_says_why_the_saved_locations_took_its_location_out() {
    let dir = temp_dir("export-rendered-unknown-locations");
    std::fs::write(dir.join("locations.json"), br#"{"version": 1, "locations": [{"id": 1, "name": "Ho"#).unwrap();
    let raw = dir.join("Raw.dng");
    std::fs::write(&raw, synthetic_dng_with(None, Default::default())).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&dir, true).unwrap();
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let rid = s.catalog.photos().find(|p| p.file_name == "Raw.dng").unwrap().id;
    s.execute("photo.setMeta", &json!({"ids": [rid.0], "gps": [48.85, 2.35]})).unwrap();
    let jpeg = ExportOptions::from_json(&json!({"format": "jpeg", "removeLocation": false}));
    let e = export_photo(&mut s, rid, &jpeg, 1).unwrap();
    assert!(e.location_removed.as_deref().is_some_and(|w| w.contains("saved locations")), "{:?}", e.location_removed);
    // a photo without a position loses nothing, so says nothing
    s.execute("photo.setMeta", &json!({"ids": [rid.0], "gps": null})).unwrap();
    let e = export_photo(&mut s, rid, &jpeg, 1).unwrap();
    assert!(e.location_removed.is_none());
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

/// While the saved locations are unknown, a photo without a position is inside none of them: its
/// place names stay, and its original isn't sent down the stricter remove-location path.
#[test]
fn a_photo_without_a_position_keeps_its_location_while_saved_locations_are_unknown() {
    let dir = temp_dir("export-unknown-locations-no-gps");
    std::fs::write(dir.join("locations.json"), br#"{"version": 1, "locations": [{"id": 1, "name": "Ho"#).unwrap();
    let raw = dir.join("Raw.dng");
    std::fs::write(&raw, synthetic_dng_with(None, Default::default())).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&dir, true).unwrap();
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let rid = s.catalog.photos().find(|p| p.file_name == "Raw.dng").unwrap().id;
    s.execute("photo.setMeta", &json!({"ids": [rid.0], "city": "Paris"})).unwrap();
    let e = export_photo(&mut s, rid, &ExportOptions::from_json(&json!({"format": "original", "removeLocation": false})), 1).unwrap();
    let side = lightcraft_meta::parse_xmp(std::str::from_utf8(&e.sidecars[0].1).unwrap()).unwrap().metadata;
    assert!(side.city.is_some(), "{side:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// After entries were left out of locations.json, keeping the list (`map.locations.confirm`) ends
/// the protection, also after a reopen; before that, a refused original says why.
#[test]
fn keeping_the_saved_locations_list_lets_exports_keep_locations_again() {
    let dir = temp_dir("export-confirm-locations");
    let file = br#"{"version": 1, "locations": [{"id": 1, "name": "", "lat": 48.85, "lon": 2.35, "radius": 500, "private": true}]}"#;
    std::fs::write(dir.join("locations.json"), file).unwrap();
    let gps = lightcraft_meta::Metadata { gps: Some(lightcraft_meta::Gps { latitude: 10.0, longitude: 20.0, altitude: None }), ..Default::default() };
    let raw = dir.join("Geo.dng");
    std::fs::write(&raw, synthetic_dng_with(Some(&lightcraft_meta::write_xmp(&gps, None)), Default::default())).unwrap();
    let opts = ExportOptions::from_json(&json!({"format": "original", "removeLocation": false}));
    let open = || {
        let mut s = Session::new().with_fs();
        s.open_library(&dir, true).unwrap();
        s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
        let rid = s.catalog.photos().find(|p| p.file_name == "Geo.dng").unwrap().id;
        s.execute("photo.setMeta", &json!({"ids": [rid.0], "gps": [10.0, 20.0]})).unwrap();
        (s, rid)
    };
    let (mut s, rid) = open();
    assert_eq!(s.execute("map.locations", &json!({})).unwrap()["incomplete"], true);
    let err = export_photo(&mut s, rid, &opts, 1).err().unwrap();
    assert!(err.contains("saved locations"), "says why the location is removed: {err}");
    s.execute("map.locations.confirm", &json!({})).unwrap();
    assert_eq!(s.execute("map.locations", &json!({})).unwrap()["incomplete"], false);
    assert!(export_photo(&mut s, rid, &opts, 1).is_ok());
    drop(s);
    let (mut s, rid) = open();
    assert!(export_photo(&mut s, rid, &opts, 1).is_ok(), "kept after a reopen");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A locations.json that couldn't be read can't be kept as it is (map.locations.confirm refuses
/// it): a refused original says to make the file readable and reopen, not to keep the list.
#[test]
fn an_original_refused_for_an_unreadable_locations_file_says_to_reopen() {
    let dir = temp_dir("export-unreadable-locations");
    // a folder where the file should be: reading fails
    std::fs::create_dir_all(dir.join("locations.json")).unwrap();
    let gps = lightcraft_meta::Metadata { gps: Some(lightcraft_meta::Gps { latitude: 10.0, longitude: 20.0, altitude: None }), ..Default::default() };
    let raw = dir.join("Geo.dng");
    std::fs::write(&raw, synthetic_dng_with(Some(&lightcraft_meta::write_xmp(&gps, None)), Default::default())).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&dir, true).unwrap();
    s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let rid = s.catalog.photos().find(|p| p.file_name == "Geo.dng").unwrap().id;
    s.execute("photo.setMeta", &json!({"ids": [rid.0], "gps": [10.0, 20.0]})).unwrap();
    assert!(s.execute("map.locations.confirm", &json!({})).is_err(), "the list can't be kept");
    let opts = ExportOptions::from_json(&json!({"format": "original", "removeLocation": false}));
    let err = export_photo(&mut s, rid, &opts, 1).err().unwrap();
    assert!(err.contains("reopen the library") && !err.contains("Keep This List"), "{err}");
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_original_with_malformed_xmp_refused_for_unreadable_locations_says_to_reopen() {
    let dir = temp_dir("export-unreadable-locations-xmp");
    std::fs::create_dir_all(dir.join("locations.json")).unwrap();
    let pixels = [96u8; 12];
    let image = lightcraft_codecs::EncodeImage::new(2, 2, 3, lightcraft_codecs::Samples::U8(&pixels));
    let encoded = lightcraft_codecs::EncodeMeta { xmp: Some("<x:xmpmeta><broken"), ..Default::default() };
    let bytes = lightcraft_codecs::encode_jpeg(&image, 90, lightcraft_codecs::ChromaSubsampling::S444, &encoded).unwrap();
    let path = dir.join("Broken.jpg");
    std::fs::write(&path, bytes).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&dir, true).unwrap();
    s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().find(|p| p.file_name == "Broken.jpg").unwrap().id;
    s.execute("photo.setMeta", &json!({"ids": [id.0], "gps": [10.0, 20.0]})).unwrap();
    let opts = ExportOptions::from_json(&json!({"format": "original", "removeLocation": false}));
    let err = export_photo(&mut s, id, &opts, 1).err().unwrap();
    assert!(err.contains("malformed embedded XMP") && err.contains("reopen the library"), "{err}");
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_location_dropped_from_locations_json_keeps_exports_protected_after_reopen() {
    // the entry with no name is left out when the library opens and the file is written without
    // it; the photo's GPS stays out of exports on that open and on every later one
    let dir = temp_dir("export-dropped-location-reopen");
    let file = br#"{"version": 1, "locations": [{"id": 1, "name": "", "lat": 48.85, "lon": 2.35, "radius": 500, "private": true}]}"#;
    std::fs::write(dir.join("locations.json"), file).unwrap();
    let raw = dir.join("Raw.dng");
    std::fs::write(&raw, synthetic_dng_with(None, Default::default())).unwrap();
    let opts = ExportOptions::from_json(&json!({"format": "dng", "removeLocation": false}));
    for _ in 0..2 {
        let mut s = Session::new().with_fs();
        s.open_library(&dir, true).unwrap();
        s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
        let rid = s.catalog.photos().find(|p| p.file_name == "Raw.dng").unwrap().id;
        s.execute("photo.setMeta", &json!({"ids": [rid.0], "gps": [48.85, 2.35], "city": "Paris"})).unwrap();
        let e = export_photo(&mut s, rid, &opts, 1).unwrap();
        let m = lightcraft_meta::extract(&e.bytes);
        assert!(m.gps.is_none() && m.city.is_none(), "{m:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
