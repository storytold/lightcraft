use std::path::Path;

use lightcraft_catalog::{Photo, PhotoId};
use lightcraft_develop::MaskShape;
use lightcraft_geom::Orientation;
use serde_json::{Value, json};

use super::{only, temp_dir, write_jpeg_xmp, write_turned_jpeg};
use crate::Session;

const SETTINGS: &str = r#"crs:Exposure2012="0.3" crs:HasCrop="True" crs:CropAngle="0"
   crs:CropLeft="0.11" crs:CropTop="0.23" crs:CropRight="0.82" crs:CropBottom="0.89""#;

const GRADIENT: &str =
    r#"<rdf:li crs:What="Mask/Gradient" crs:MaskActive="true" crs:FullX="0.24" crs:FullY="0.38" crs:ZeroX="0.71" crs:ZeroY="0.68"/>"#;
const RANGE: &str = r#"<rdf:li crs:What="Mask/RangeMask"><crs:CorrectionRangeMask crs:Type="2" crs:LumRange="0.4 0.5 0.8 0.9"/></rdf:li>"#;

fn sidecar_packet(settings: &str) -> String {
    packet_with_masks(settings, &correction(GRADIENT))
}

fn correction(components: &str) -> String {
    format!(
        r#"<rdf:li><rdf:Description crs:What="Correction" crs:CorrectionAmount="1" crs:CorrectionActive="true" crs:LocalExposure2012="-0.38">
 <crs:CorrectionMasks><rdf:Seq>{components}</rdf:Seq></crs:CorrectionMasks>
</rdf:Description></rdf:li>"#
    )
}

fn packet_with_masks(settings: &str, corrections: &str) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
   {settings}>
   <crs:MaskGroupBasedCorrections><rdf:Seq>{corrections}</rdf:Seq></crs:MaskGroupBasedCorrections>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>"#
    )
}

fn assert_positions(photo: &Photo, crop: [f64; 4], gradient: [f64; 4]) {
    let rect = photo.develop.crop.geometry.rect;
    let got_crop = [rect.x0, rect.y0, rect.x1, rect.y1];
    assert!(got_crop.into_iter().zip(crop).all(|(got, want)| (got - want).abs() < 1e-9), "crop {got_crop:?}, expected {crop:?}");

    let [mask] = photo.develop.masks.as_slice() else { panic!("expected one mask") };
    let [component] = mask.components.as_slice() else { panic!("expected one mask component") };
    let MaskShape::Linear { start, end } = &component.shape else { panic!("expected a gradient, got {:?}", component.shape) };
    let got_gradient = [start.x, start.y, end.x, end.y];
    assert!(got_gradient.into_iter().zip(gradient).all(|(got, want)| (got - want).abs() < 1e-9), "gradient {got_gradient:?}, expected {gradient:?}");
}

fn import(s: &mut Session, file: &Path) -> PhotoId {
    let report = s.execute("library.import", &json!({"paths": [file]})).unwrap();
    assert_eq!(report["imported"].as_array().map(Vec::len), Some(1), "{report}");
    only(s)
}

fn reread(s: &mut Session, id: PhotoId, sidecar: &Path) -> Value {
    let report = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(report["failed"], json!([]), "{report}");
    assert_eq!(report["read"], json!([{"id": id.0, "from": sidecar}]), "{report}");
    report
}

#[test]
fn xmp_only_jpeg_orientation_leaves_sidecar_positions_in_the_displayed_frame() {
    let dir = temp_dir("positioned-xmp-orientation");
    let file = dir.join("photo.jpg");
    let sidecar = dir.join("photo.xmp");
    let xmp = lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { orientation: Some(Orientation::Rotate90), ..Default::default() }, None);
    let jpeg = write_jpeg_xmp(&file, &xmp);
    assert!(lightcraft_meta::embedded(&jpeg).exif.is_none());
    assert_eq!(lightcraft_meta::extract(&jpeg).orientation, Some(Orientation::Rotate90));
    std::fs::write(&sidecar, sidecar_packet(SETTINGS)).unwrap();

    let mut s = Session::new().with_fs();
    let id = import(&mut s, &file);
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!((photo.width, photo.height), (32, 24));
    assert_positions(photo, [0.11, 0.23, 0.82, 0.89], [0.24, 0.38, 0.71, 0.68]);

    let changed =
        sidecar_packet(SETTINGS).replace(r#"crs:CropLeft="0.11""#, r#"crs:CropLeft="0.15""#).replace(r#"crs:FullY="0.38""#, r#"crs:FullY="0.43""#);
    std::fs::write(&sidecar, changed).unwrap();
    reread(&mut s, id, &sidecar);
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!((photo.width, photo.height), (32, 24));
    assert_positions(photo, [0.15, 0.23, 0.82, 0.89], [0.24, 0.43, 0.71, 0.68]);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn reread_and_sync_combine_file_orientation_with_an_existing_user_rotation() {
    let dir = temp_dir("positioned-user-orientation");
    let file = dir.join("photo.jpg");
    let sidecar = dir.join("photo.xmp");
    write_turned_jpeg(&file, None);

    let mut s = Session::new().with_fs();
    let id = import(&mut s, &file);
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!((photo.width, photo.height), (24, 32));
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    std::fs::write(&sidecar, sidecar_packet(SETTINGS)).unwrap();
    reread(&mut s, id, &sidecar);

    // EXIF and the user's quarter turn give a half turn from the stored pixels.
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!(photo.develop.orientation, Orientation::Rotate90);
    assert_positions(photo, [0.18, 0.11, 0.89, 0.77], [0.76, 0.62, 0.29, 0.32]);

    // A gradient alone must trigger the frame probe, even without a crop to place.
    let packet = sidecar_packet("").replace("0.24", "0.34");
    std::fs::write(&sidecar, packet).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    std::fs::File::options().write(true).open(&sidecar).unwrap().set_modified(later).unwrap();
    s.execute("folder.synchronize", &json!({"path": dir, "readMetadata": true})).unwrap();
    assert_positions(s.catalog.photo(id).unwrap(), [0.18, 0.11, 0.89, 0.77], [0.66, 0.62, 0.29, 0.32]);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn reread_with_an_unreadable_original_keeps_existing_masks_and_warns() {
    let dir = temp_dir("positioned-unreadable");
    let file = dir.join("photo.jpg");
    let sidecar = dir.join("photo.xmp");
    write_turned_jpeg(&file, None);

    let mut s = Session::new().with_fs();
    let id = import(&mut s, &file);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let before = s.catalog.photo(id).unwrap().develop.clone();
    assert_eq!(before.masks.len(), 1);

    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    std::fs::write(&sidecar, sidecar_packet(SETTINGS)).unwrap();
    let report = reread(&mut s, id, &sidecar);

    let after = &s.catalog.photo(id).unwrap().develop;
    assert_eq!(after.masks, before.masks, "{report}");
    assert_eq!(after.crop, before.crop, "{report}");
    assert_eq!(after.light.exposure, 0.3, "{report}");
    let warned = report["warnings"].as_array().into_iter().flatten().any(|warning| {
        warning["path"] == json!(file)
            && warning["fields"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|field| field.as_str().is_some_and(|field| field.to_ascii_lowercase().contains("mask")))
    });
    assert!(warned, "{report}");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn pure_range_masks_apply_without_a_stored_frame() {
    let dir = temp_dir("positioned-range-only");
    let file = dir.join("photo.jpg");
    let sidecar = dir.join("photo.xmp");
    write_turned_jpeg(&file, None);

    let mut s = Session::new().with_fs();
    let id = import(&mut s, &file);
    s.media.file_probe = None;
    let packet = packet_with_masks("", &correction(RANGE));
    let parsed = crate::sidecar::parse_sidecar(&packet, crate::crs::Target::Rendered).unwrap();
    assert!(!parsed.needs_frame());
    std::fs::write(&sidecar, packet).unwrap();
    let report = reread(&mut s, id, &sidecar);

    let [mask] = s.catalog.photo(id).unwrap().develop.masks.as_slice() else { panic!("expected one mask: {report}") };
    assert!(matches!(mask.components[0].shape, MaskShape::LuminanceRange { .. }));
    assert!(report["warnings"].as_array().is_none_or(Vec::is_empty), "{report}");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn mixed_masks_add_only_whole_coordinate_free_groups_when_the_original_is_unreadable() {
    let dir = temp_dir("positioned-mixed-masks");
    let file = dir.join("photo.jpg");
    let sidecar = dir.join("photo.xmp");
    write_turned_jpeg(&file, None);

    let mut s = Session::new().with_fs();
    let id = import(&mut s, &file);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let original = s.catalog.photo(id).unwrap().develop.masks[0].clone();

    let overlapping = RANGE.replace("0.4 0.5 0.8 0.9", "0.3 0.4 0.7 0.8");
    let corrections = [correction(RANGE), correction(&overlapping), correction(GRADIENT), correction(&format!("{GRADIENT}{RANGE}"))].concat();
    let packet = packet_with_masks("", &corrections);
    let mut parsed = crate::sidecar::parse_sidecar(&packet, crate::crs::Target::Rendered).unwrap();
    let held = parsed.prepare_frame(None).unwrap();
    let held_masks = held["masks"].as_array().unwrap();
    assert_eq!(held_masks.len(), 2);
    assert_eq!(held_masks[1]["components"].as_array().unwrap().len(), 2);

    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    std::fs::write(&sidecar, packet).unwrap();
    let report = reread(&mut s, id, &sidecar);
    let masks = s.catalog.photo(id).unwrap().develop.masks.clone();
    let [kept, range, second_range] = masks.as_slice() else { panic!("expected the catalog mask and both range masks: {report}") };
    assert_eq!(*kept, original);
    assert_ne!(kept.id, range.id);
    assert!(matches!(range.components[0].shape, MaskShape::LuminanceRange { .. }));
    s.execute("mask.move", &json!({"id": original.id, "to": 1})).unwrap();

    let changed = corrections.replacen(r#"crs:LocalExposure2012="-0.38""#, r#"crs:LocalExposure2012="0.47""#, 1);
    std::fs::write(&sidecar, packet_with_masks("", &changed)).unwrap();
    let report = reread(&mut s, id, &sidecar);
    let updated = s.catalog.photo(id).unwrap().develop.masks.clone();
    let [new_range, kept, unchanged] = updated.as_slice() else { panic!("expected the catalog mask between the range masks: {report}") };
    assert_eq!(*kept, original);
    assert_eq!(new_range.id, range.id);
    assert_eq!(new_range.components, range.components);
    assert!(new_range.adjust.exposure > range.adjust.exposure);
    assert_eq!(unchanged, second_range);

    reread(&mut s, id, &sidecar);
    assert_eq!(s.catalog.photo(id).unwrap().develop.masks, updated);

    std::fs::write(&sidecar, sidecar_packet("")).unwrap();
    reread(&mut s, id, &sidecar);
    assert_eq!(s.catalog.photo(id).unwrap().develop.masks, vec![original]);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn partial_sidecar_rereads_keep_a_locally_edited_range_after_reopening() {
    let dir = temp_dir("positioned-local-range-edit");
    let lib = temp_dir("positioned-local-range-library");
    let file = dir.join("photo.jpg");
    let sidecar = dir.join("photo.xmp");
    write_turned_jpeg(&file, None);

    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let id = import(&mut s, &file);
    s.selection = crate::Selection::single(id);
    std::fs::write(&file, b"unreadable original").unwrap();
    let overlapping = RANGE.replace("0.4 0.5 0.8 0.9", "0.3 0.4 0.7 0.8");
    let corrections = [correction(RANGE), correction(&overlapping), correction(GRADIENT)].concat();
    std::fs::write(&sidecar, packet_with_masks("", &corrections)).unwrap();
    reread(&mut s, id, &sidecar);
    let original = s.catalog.photo(id).unwrap().develop.masks[0].clone();
    s.execute("mask.adjust", &json!({"id": original.id, "values": {"exposure": 0.75}})).unwrap();
    let edited = s.catalog.photo(id).unwrap().develop.masks.clone();
    assert_eq!(edited.len(), 2);
    assert!(edited[0].adjust.exposure > original.adjust.exposure);

    reread(&mut s, id, &sidecar);
    assert_eq!(s.catalog.photo(id).unwrap().develop.masks, edited);
    s.close_library().unwrap();
    s.open_library(&lib, false).unwrap();
    for _ in 0..2 {
        reread(&mut s, id, &sidecar);
        assert_eq!(s.catalog.photo(id).unwrap().develop.masks, edited);
    }

    let unsupported = correction(&RANGE.replace("Mask/RangeMask", "Mask/Unsupported"));
    std::fs::write(&sidecar, packet_with_masks("", &unsupported)).unwrap();
    reread(&mut s, id, &sidecar);
    assert_eq!(s.catalog.photo(id).unwrap().develop.masks, edited);

    let disabled = corrections.replace(r#"crs:CorrectionActive="true""#, r#"crs:CorrectionActive="False""#);
    for list in [disabled.as_str(), ""] {
        std::fs::write(&sidecar, packet_with_masks("", list)).unwrap();
        reread(&mut s, id, &sidecar);
        assert_eq!(s.catalog.photo(id).unwrap().develop.masks, vec![edited[0].clone()]);
    }
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(lib);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_pasted_mask_survives_an_empty_partial_sidecar_read_after_local_deletion() {
    let dir = temp_dir("partial-mask-paste");
    let file = dir.join("photo.jpg");
    let sidecar = dir.join("photo.xmp");
    write_turned_jpeg(&file, None);
    let mut s = Session::new().with_fs();
    let id = import(&mut s, &file);
    s.selection = crate::Selection::single(id);
    std::fs::write(&file, b"unreadable original").unwrap();
    let corrections = [correction(RANGE), correction(GRADIENT)].concat();
    std::fs::write(&sidecar, packet_with_masks("", &corrections)).unwrap();
    let masks = |s: &Session| s.catalog.photo(id).unwrap().develop.masks.clone();
    reread(&mut s, id, &sidecar);
    let original = masks(&s);
    assert_eq!(original.len(), 1);
    let owned = s.catalog.photo(id).unwrap().meta.sidecar_additive_masks.clone();
    assert_eq!(owned.len(), 1);
    s.execute("develop.copy", &json!({"groups": ["masks"]})).unwrap();
    s.execute("mask.delete", &json!({"id": original[0].id})).unwrap();
    assert!(masks(&s).is_empty());
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(masks(&s), original);
    assert_eq!(s.catalog.photo(id).unwrap().meta.sidecar_additive_masks, owned);
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(masks(&s).is_empty());

    s.execute("develop.paste", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(masks(&s), original);
    std::fs::write(&sidecar, packet_with_masks("", "")).unwrap();
    reread(&mut s, id, &sidecar);
    assert_eq!(masks(&s), original);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn partial_sidecar_rereads_prefer_the_owned_range_in_either_order() {
    for local_first in [false, true] {
        let dir = temp_dir(&format!("positioned-range-copy-{local_first}"));
        let file = dir.join("photo.jpg");
        let sidecar = dir.join("photo.xmp");
        write_turned_jpeg(&file, None);
        let mut s = Session::new().with_fs();
        let id = import(&mut s, &file);
        s.selection = crate::Selection::single(id);
        std::fs::write(&file, b"unreadable original").unwrap();
        let corrections = [correction(RANGE), correction(GRADIENT)].concat();
        std::fs::write(&sidecar, packet_with_masks("", &corrections)).unwrap();
        reread(&mut s, id, &sidecar);

        let owned = s.catalog.photo(id).unwrap().develop.masks[0].clone();
        s.execute("mask.duplicate", &json!({"id": owned.id})).unwrap();
        let local_id = s.catalog.photo(id).unwrap().develop.masks[1].id;
        s.execute("mask.rename", &json!({"id": local_id, "name": owned.name})).unwrap();
        if local_first {
            s.execute("mask.move", &json!({"id": local_id, "to": 0})).unwrap();
        }
        let both = s.catalog.photo(id).unwrap().develop.masks.clone();
        let local = both[usize::from(!local_first)].clone();
        assert_eq!(local, lightcraft_develop::Mask { id: local_id, ..owned });
        reread(&mut s, id, &sidecar);
        assert_eq!(s.catalog.photo(id).unwrap().develop.masks, both);

        std::fs::write(&sidecar, lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { rating: Some(3), ..Default::default() }, None)).unwrap();
        reread(&mut s, id, &sidecar);
        let photo = s.catalog.photo(id).unwrap();
        assert_eq!(photo.rating, 3);
        assert_eq!(photo.develop.masks, both);

        std::fs::write(&sidecar, packet_with_masks("", "")).unwrap();
        reread(&mut s, id, &sidecar);
        assert_eq!(s.catalog.photo(id).unwrap().develop.masks, vec![local]);
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn sync_retries_held_masks_after_reopening_unless_the_photo_was_edited() {
    use std::time::{Duration, UNIX_EPOCH};

    for local_edit in [false, true] {
        let dir = temp_dir(&format!("sync-retry-{local_edit}"));
        let lib = temp_dir(&format!("sync-retry-lib-{local_edit}"));
        let file = dir.join("photo.jpg");
        let sidecar = dir.join("photo.xmp");
        write_turned_jpeg(&file, None);
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        s.clock = Box::new(|| "2026-01-01T10:00:00".into());
        let id = import(&mut s, &file);

        // The packet predates the partial read, so treating that read as a local edit would hide it.
        std::fs::write(&sidecar, sidecar_packet(r#"crs:Exposure2012="0.75""#)).unwrap();
        let saved = lightcraft_catalog::stacks::iso_seconds("2026-01-02T10:00:00").unwrap() as u64;
        std::fs::File::options().write(true).open(sidecar).unwrap().set_modified(UNIX_EPOCH + Duration::from_secs(saved)).unwrap();
        std::fs::write(&file, b"unreadable original").unwrap();
        let sync = |s: &mut Session| s.execute("folder.synchronize", &json!({"path": dir, "readMetadata": true, "importNew": false})).unwrap();
        s.clock = Box::new(|| "2026-01-03T10:00:00".into());
        let report = sync(&mut s);
        assert_eq!(report["read"], 1, "{report}");
        let photo = s.catalog.photo(id).unwrap();
        assert!(photo.develop.masks.is_empty());
        assert_eq!(photo.develop.light.exposure, 0.75);
        assert_eq!(photo.history.last().unwrap().settings.light.exposure, 0.75);
        assert_eq!(sync(&mut s)["read"], 0, "already warned about this source");

        s.close_library().unwrap();
        write_turned_jpeg(&file, None);
        s.open_library(&lib, false).unwrap();
        s.clock = Box::new(|| "2026-01-04T10:00:00".into());
        if local_edit {
            s.selection = crate::Selection::single(id);
            s.execute("develop.merge", &json!({"settings": {"light": {"exposure": 1.25}}})).unwrap();
        }
        let report = sync(&mut s);
        let photo = s.catalog.photo(id).unwrap();
        if local_edit {
            assert_eq!(report["read"], 0, "{report}");
            assert!(photo.develop.masks.is_empty());
            assert_eq!(photo.develop.light.exposure, 1.25);
        } else {
            assert_eq!(report["read"], 1, "{report}");
            assert_positions(photo, [0.0, 0.0, 1.0, 1.0], [0.62, 0.24, 0.32, 0.71]);
        }
        s.close_library().unwrap();
        for path in [lib, dir] {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}
