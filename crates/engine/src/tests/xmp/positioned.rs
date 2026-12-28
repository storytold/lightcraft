use std::path::Path;

use lightcraft_catalog::{Photo, PhotoId};
use lightcraft_develop::MaskShape;
use lightcraft_geom::Orientation;
use serde_json::{Value, json};

use super::{only, temp_dir, write_jpeg_xmp, write_turned_jpeg};
use crate::Session;

const SETTINGS: &str = r#"crs:Exposure2012="0.3" crs:HasCrop="True" crs:CropAngle="0"
   crs:CropLeft="0.11" crs:CropTop="0.23" crs:CropRight="0.82" crs:CropBottom="0.89""#;

fn sidecar_packet(settings: &str) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
   {settings}>
   <crs:MaskGroupBasedCorrections><rdf:Seq><rdf:li>
    <rdf:Description crs:What="Correction" crs:CorrectionAmount="1" crs:CorrectionActive="true" crs:LocalExposure2012="-0.38">
     <crs:CorrectionMasks><rdf:Seq>
      <rdf:li crs:What="Mask/Gradient" crs:MaskActive="true" crs:FullX="0.24" crs:FullY="0.38" crs:ZeroX="0.71" crs:ZeroY="0.68"/>
     </rdf:Seq></crs:CorrectionMasks>
    </rdf:Description>
   </rdf:li></rdf:Seq></crs:MaskGroupBasedCorrections>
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
