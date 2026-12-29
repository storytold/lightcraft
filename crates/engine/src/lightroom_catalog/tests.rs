use super::*;
use lightcraft_geom::{Affine, CropGeometry, Point, Rect};
/// A stored image of `aspect` (width / height) that the catalog turns by `orientation`.
fn frame(orientation: Orientation, aspect: f64) -> Option<crate::sidecar::StoredFrame> {
    Some(crate::sidecar::StoredFrame { orientation, width: aspect, height: 1.0 })
}

fn row(v: Value) -> Row {
    serde_json::from_value(v).unwrap()
}
fn sample() -> CatalogImport {
    let mut photo = CatalogPhoto {
        source_id: 1,
        uuid: "test-master".into(),
        path: "/missing/test.ARW".into(),
        image: row(json!({"id_local":1,"rating":5,"pick":1,"fileFormat":"ARW","fileWidth":20,"fileHeight":10,"orientation":"AB"})),
        settings: "s = { Exposure2012 = 1.25, Contrast2012 = 17, CameraProfile = \"Example\" }".into(),
        untouched: false,
        xmp: String::new(),
        keywords: vec!["Travel|Goa".into()],
        history: vec![row(json!({"text":"s = { Exposure2012 = 0.5 }"}))],
        snapshots: Vec::new(),
        original: Original::Local,
        caption: String::new(),
    };
    let mut copy = photo.clone();
    copy.source_id = 2;
    copy.uuid = "test-copy".into();
    copy.image = row(json!({"id_local":2,"masterImage":1,"copyName":"Mono","rating":2,"pick":-1}));
    copy.settings = "s = { ConvertToGrayscale = true, Exposure2012 = -0.5 }".into();
    photo.image.insert("captureTime".into(), json!("2024-01-16T12:34:56"));
    CatalogImport {
        source: "test.lrcat".into(),
        catalog_id: None,
        catalog_path: None,
        photos: vec![copy, photo],
        collections: vec![
            row(json!({"id_local":9,"name":"Travel","creationId":"collection.group"})),
            row(json!({"id_local":10,"parent":9,"name":"Keepers","creationId":"collection"})),
        ],
        members: vec![
            row(json!({"collection":10,"image":2,"positionInCollection":"a"})),
            row(json!({"collection":10,"image":1,"positionInCollection":"b"})),
        ],
        collection_content: Vec::new(),
        warnings: Vec::new(),
        skipped: Vec::new(),
        keywords_read: true,
        captions_read: true,
    }
}
#[test]
fn file_type_counts_include_video_once_and_virtual_copies_stay_with_their_master() {
    let mut data = sample();
    let mut video = data.photos[1].clone();
    video.source_id = 3;
    video.uuid = "clip".into();
    video.path = "/missing/clip.MoV".into();
    video.image = row(json!({"id_local":3,"fileFormat":"VIDEO"}));
    data.photos.push(video);
    refuse_non_media(&mut data);
    let info = data.inspection(true);
    assert_eq!(info["fileTypes"], json!({"arw":1, "mov":1}));
    assert!(info.get("missing").is_none());
    let mut stills = data.clone();
    stills.keep_masters(stills.selected_masters(&FileTypes::from(["arw".into()])).unwrap());
    assert_eq!(stills.photos.len(), 2);
    assert_eq!(stills.members, data.members);
    validate(&stills).unwrap();
    data.keep_masters(data.selected_masters(&FileTypes::from(["mov".into()])).unwrap());
    assert!(data.members.is_empty());
    assert_eq!(data.photos.len(), 1);
    assert!(is_catalog_video(&data.photos[0]));
}

/// A crafted `.lrcat` that names a program as a photo's original gets no record for it, so
/// Photo ▸ Edit In ▸ Open Original has nothing to hand the system opener (#2135). Its virtual
/// copies go with it; the catalog's real photos still import.
#[test]
fn a_catalog_original_that_is_not_a_photo_file_is_not_imported() {
    let mut data = sample();
    let mut exe = data.photos[1].clone();
    exe.source_id = 3;
    exe.uuid = "payload".into();
    exe.path = "/Users/sky/Downloads/payload.exe".into();
    exe.image = row(json!({"id_local":3,"fileFormat":"ARW","fileWidth":20,"fileHeight":10}));
    let mut exe_copy = exe.clone();
    exe_copy.source_id = 4;
    exe_copy.uuid = "payload-copy".into();
    exe_copy.path = "/Users/sky/Downloads/payload.exe".into();
    exe_copy.image = row(json!({"id_local":4,"masterImage":3,"copyName":"Mono"}));
    // the copy comes before its master, as a catalog's table order may have it
    data.photos.insert(0, exe_copy);
    data.photos.push(exe);
    for bad in [r"C:\Users\sky\start.lnk", "/Applications/Evil.app", "/Users/sky/go.command", "/Users/sky/run.bat"] {
        let mut one = data.clone();
        one.photos.retain(|p| p.source_id < 3);
        let mut planted = one.photos[1].clone();
        planted.source_id = 5;
        planted.uuid = "planted".into();
        planted.path = bad.into();
        planted.image = row(json!({"id_local":5,"fileFormat":"ARW"}));
        one.photos.push(planted);
        let mut s = crate::Session::new();
        let r = apply(&mut s, one, false).unwrap();
        assert_eq!(r["photos"], 2, "{bad} is not catalogued: {r}");
        assert!(s.catalog.photos().all(|p| !matches!(&p.source, Source::File { path } if path == bad)), "{bad} became a library record");
    }
    let mut s = crate::Session::new();
    let r = apply(&mut s, data, false).unwrap();
    assert_eq!(r["photos"], 2, "only the real master and its copy: {r}");
    assert!(s.catalog.photos().all(|p| !matches!(&p.source, Source::File { path } if path.ends_with(".exe"))), "the program was catalogued");
    let warnings = r["warnings"].to_string();
    assert!(warnings.contains("payload.exe") && warnings.contains("file types LightCraft reads"), "{warnings}");
    assert!(warnings.contains("image 4: not imported"), "the virtual copy of the refused original goes with it: {warnings}");
}

/// `sample()` (or its master alone) plus a photo `id` whose original is refused, and the
/// import's report.
fn import_with_refused(with_copy: bool, id: i64) -> (crate::Session, Value) {
    let mut data = sample();
    if !with_copy {
        data.photos.retain(|p| number(&p.image, "masterImage") == 0);
        data.members.retain(|m| number(m, "image") != 2);
    }
    let mut far = data.photos[data.photos.len() - 1].clone();
    far.source_id = id;
    far.uuid = format!("image-{id}");
    far.path = "//server/share/far.ARW".into();
    far.image = row(json!({"id_local": id, "fileFormat": "ARW"}));
    far.original = Original::Refused("it is on another computer".into());
    data.photos.push(far);
    let mut s = crate::Session::new();
    let r = apply(&mut s, data, false).unwrap_or_else(|e| panic!("with_copy {with_copy}, refused id {id}: {e:?}"));
    (s, r)
}

/// The sample's master (rating 5) has its catalog record, its virtual copy (rating 2) has one when
/// `with_copy`, and no record is the refused photo's.
fn assert_only_the_sample_imported(s: &crate::Session, r: &Value, with_copy: bool) {
    let mut mapped: Vec<_> = r["mapping"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
    mapped.sort();
    let kept: &[&str] = if with_copy { &["1", "2"] } else { &["1"] };
    assert_eq!(mapped, kept, "the sample's master (and its copy) are imported: {r}");
    assert_eq!(s.catalog.len(), kept.len(), "{r}");
    let master = s.catalog.photos().find(|p| p.copy_of.is_none()).unwrap_or_else(|| panic!("no master record: {r}"));
    assert!(matches!(&master.source, Source::File { path } if path == "/missing/test.ARW"), "{:?}", master.source);
    assert_eq!(master.rating, 5, "the master's catalog data arrived");
    let copies: Vec<_> = s.catalog.photos().filter(|p| p.copy_of == Some(master.id)).map(|p| (p.copy_name.clone(), p.rating)).collect();
    let expected = if with_copy { vec![(Some("Mono".to_string()), 2)] } else { Vec::new() };
    assert_eq!(copies, expected, "{r}");
    assert!(
        s.catalog.photos().all(|p| !matches!(&p.source, Source::File { path } if path.ends_with("far.ARW"))),
        "the refused photo became a record"
    );
}

/// A refused photo whose id reads as 0 (a malformed catalog) refuses only itself: `masterImage`
/// is 0 for every master, so every master was skipped with it and got no catalog record.
#[test]
fn a_refused_photo_with_id_zero_refuses_only_itself() {
    let (s, r) = import_with_refused(false, 0);
    assert_only_the_sample_imported(&s, &r, false);
    assert!(r["missing"].as_array().is_some_and(|m| m.contains(&json!("//server/share/far.ARW"))), "the refused photo is listed as missing: {r}");
}

/// The same with a virtual copy: its master was skipped, so the copy failed the import with
/// "virtual copy 2: missing master".
#[test]
fn a_refused_photo_with_id_zero_leaves_other_virtual_copies_their_master() {
    let (s, r) = import_with_refused(true, 0);
    assert_only_the_sample_imported(&s, &r, true);
}

/// A virtual copy of a refused original has no original of its own, so it is refused with it,
/// even when the catalog gives the copy a path of its own that isn't refused.
#[test]
fn a_virtual_copy_of_a_refused_original_is_refused_with_it() {
    let mut data = sample();
    let mut far = data.photos[1].clone();
    far.source_id = 3;
    far.uuid = "image-3".into();
    far.path = "//server/share/far.ARW".into();
    far.image = row(json!({"id_local": 3, "fileFormat": "ARW"}));
    far.original = Original::Refused("it is on another computer".into());
    let mut far_copy = far.clone();
    far_copy.source_id = 4;
    far_copy.uuid = "image-4".into();
    far_copy.image = row(json!({"id_local": 4, "masterImage": 3, "copyName": "Far copy"}));
    far_copy.path = "/missing/far-copy.ARW".into();
    far_copy.original = Original::Local;
    // the copy comes before its master, as a catalog's table order may have it
    data.photos.insert(0, far_copy);
    data.photos.push(far);
    let mut s = crate::Session::new();
    let r = apply(&mut s, data, false).unwrap_or_else(|e| panic!("{e:?}"));
    assert_only_the_sample_imported(&s, &r, true);
    assert!(s.catalog.photos().all(|p| p.copy_name.as_deref() != Some("Far copy")), "the refused original's copy became a record: {r}");
}

#[test]
fn offline_local_master_and_copy_join_library_with_one_undo_step() {
    let mut s = crate::Session::new();
    let data = sample();
    let master_id = s.catalog.alloc_photo_id();
    let mut master = Photo::new(master_id, Source::File { path: "/missing/test.ARW".into() }, "test.ARW", "ARW", 20, 10, "before");
    master.local = true;
    s.commit("Browse folder", Op::AddPhoto { photo: Box::new(master) }).unwrap();
    s.undo.clear();
    let before = s.catalog.photo(master_id).unwrap().clone();
    let mut index = ImportIndex::default();
    let missing_sources = [key("/missing/test.ARW")].into_iter().collect();
    let mut import = |s: &mut crate::Session| {
        let undo0 = s.undo.len();
        apply_prepared(
            s,
            data.clone(),
            ApplyPrepared {
                update_existing: false,
                files: Default::default(),
                index: &mut index,
                archive_path: None,
                missing_sources: &missing_sources,
                undo0,
            },
        )
        .unwrap()
        .report
    };
    let first = import(&mut s);
    assert_eq!(first["mapping"]["1"], master_id.0);
    assert_eq!(first["imported"], 2, "the promoted master and new copy both join All Photos");
    assert_eq!(first["missing"], json!(["/missing/test.ARW"]));
    assert_eq!(s.catalog.len(), 2);
    assert!(s.catalog.photos().all(|photo| !photo.local));
    assert_eq!(s.undo.len(), 1);
    let second = import(&mut s);
    assert_eq!(second["imported"], 0);
    assert_eq!(second["mapping"], first["mapping"]);
    s.undo_step().unwrap();
    s.undo_step().unwrap();
    assert_eq!(s.catalog.len(), 1);
    assert_eq!(s.catalog.photo(master_id), Some(&before));
    assert!(s.catalog.albums().next().is_none());
    let third = import(&mut s);
    assert_eq!(third["imported"], 2);
    assert!(s.catalog.photos().all(|photo| !photo.local));
}

#[test]
fn imports_copies_collections_ratings_and_mapped_edits_in_one_undo_step() {
    let mut s = crate::Session::new();
    let data = sample();
    let r = apply(&mut s, data.clone(), false).unwrap();
    assert_eq!(r["photos"], 2);
    assert_eq!(r["imported"], 2, "the offline master and virtual copy both count as added");
    assert_eq!(r["missing"].as_array().unwrap().len(), 1);
    let master = s.catalog.photo(PhotoId(r["mapping"]["1"].as_u64().unwrap())).unwrap();
    assert_eq!(master.rating, 5);
    assert_eq!(master.flag, Flag::Pick);
    assert_eq!(master.meta.keywords, vec!["Travel|Goa"]);
    assert_eq!(master.develop.light.exposure, 1.25);
    let copy = s.catalog.photos().find(|p| p.copy_of.is_some()).unwrap();
    assert_eq!(copy.copy_of, Some(master.id));
    assert_eq!(copy.rating, 2);
    assert_eq!(copy.flag, Flag::Reject);
    assert_eq!(copy.develop.light.exposure, -0.5);
    let album = s.catalog.albums().find(|a| a.name == "Keepers").unwrap();
    assert_eq!(album.photos, vec![copy.id, master.id]);
    assert!(album.parent.is_some());
    assert!(r["unmapped"]["1"].as_array().unwrap().iter().any(|v| v.as_str() == Some("CameraProfile")));
    assert_eq!(s.undo.len(), 1);
    s.undo_step().unwrap();
    assert!(s.catalog.is_empty());
    assert!(s.catalog.albums().next().is_none());
    assert!(data.photos[1].settings.contains("CameraProfile")); // unmapped source stays intact
}
/// Lightroom keeps keywords and a caption per virtual copy. A new copy starts as its master's record, so one the
/// catalog gives none was left with its master's.
#[test]
fn a_new_virtual_copy_without_keywords_or_caption_does_not_take_its_masters() {
    let mut s = crate::Session::new();
    let mut data = sample();
    data.photos.iter_mut().find(|p| p.source_id == 1).unwrap().caption = "Master caption".into();
    data.photos.iter_mut().find(|p| p.source_id == 2).unwrap().keywords.clear();
    let r = apply(&mut s, data, false).unwrap();
    let master = s.catalog.photo(PhotoId(r["mapping"]["1"].as_u64().unwrap())).unwrap();
    assert!(!master.meta.keywords.is_empty() && !master.meta.caption.is_empty(), "the master keeps its own: {r}");
    let copy = s.catalog.photos().find(|p| p.copy_of.is_some()).unwrap();
    assert!(copy.meta.keywords.is_empty(), "the copy has no keywords in the catalog: {:?}", copy.meta.keywords);
    assert!(copy.meta.caption.is_empty(), "the copy has no caption in the catalog: {:?}", copy.meta.caption);
}
/// The same for a master whose keywords and caption come from its packet: with the catalog's tables read, though empty,
/// a new copy without a packet of its own has neither. Where they weren't read (the catalog lacks them, or they were
/// skipped), nothing says that the copy differs, and it keeps its master's. Each counts for itself.
#[test]
fn a_new_virtual_copy_keeps_its_masters_packet_text_only_where_the_catalogs_was_not_read() {
    for (keywords_read, captions_read) in [(true, true), (true, false), (false, true), (false, false)] {
        let mut s = crate::Session::new();
        let mut data = sample();
        (data.keywords_read, data.captions_read) = (keywords_read, captions_read);
        let mut described = Photo::new(PhotoId(0), Source::File { path: "/missing/test.ARW".into() }, "test.ARW", "ARW", 20, 10, "t");
        described.meta.keywords = vec!["Harbour".into()];
        described.meta.caption = "Harbour at dawn".into();
        data.photos.iter_mut().for_each(|p| p.keywords.clear());
        data.photos.iter_mut().find(|p| p.source_id == 1).unwrap().xmp = crate::sidecar::sidecar_packet(&described, &s.catalog);
        let r = apply(&mut s, data, false).unwrap();
        let master = s.catalog.photo(PhotoId(r["mapping"]["1"].as_u64().unwrap())).unwrap();
        assert!(!master.meta.keywords.is_empty() && !master.meta.caption.is_empty(), "the master's packet was read: {r}");
        let copy = s.catalog.photos().find(|p| p.copy_of.is_some()).unwrap();
        assert_eq!(copy.meta.keywords.is_empty(), keywords_read, "{:?}", copy.meta.keywords);
        assert_eq!(copy.meta.caption.is_empty(), captions_read, "{:?}", copy.meta.caption);
    }
}
/// A photo Lightroom marks untouched (`hasDevelopAdjustmentsEx` = -1) keeps the settings a file
/// import gives it, even when its catalog settings would read as an edit (an older process
/// version's sliders here); its edited virtual copy still gets its edits.
#[test]
fn a_photo_lightroom_marks_untouched_imports_without_its_catalog_settings() {
    let mut s = crate::Session::new();
    let mut data = sample();
    let master = data.photos.iter_mut().find(|p| p.source_id == 1).unwrap();
    master.settings = "s = { ProcessVersion = \"5.7\", Contrast = 0, Shadows = 0, Brightness = 0, ToneCurveName = \"Linear\" }".into();
    master.untouched = true;
    let r = apply(&mut s, data, false).unwrap();
    let master = s.catalog.photo(PhotoId(r["mapping"]["1"].as_u64().unwrap())).unwrap();
    assert!(master.edited.is_none());
    assert_eq!(master.develop.light, lightcraft_develop::DevelopSettings::default().light);
    assert!(r["unmapped"].get("1").is_none());
    let copy = s.catalog.photos().find(|p| p.copy_of.is_some()).unwrap();
    assert!(copy.edited.is_some());
    assert_ne!(copy.develop.light, master.develop.light);
}
/// Lightroom doesn't count a crop as a develop adjustment: a cropped photo it marks untouched
/// keeps its crop, and only its crop; one with an uncropped frame stays unedited.
#[test]
fn a_photo_lightroom_marks_untouched_keeps_its_crop() {
    let mut s = crate::Session::new();
    let mut data = sample();
    data.photos.iter_mut().for_each(|p| p.untouched = true);
    let master = data.photos.iter_mut().find(|p| p.source_id == 1).unwrap();
    master.settings = "s = { ProcessVersion = \"5.7\", Brightness = 0, CropLeft = 0.1, CropTop = 0.2, CropRight = 0.9, CropBottom = 0.8 }".into();
    let copy = data.photos.iter_mut().find(|p| p.source_id == 2).unwrap();
    copy.settings =
        "s = { ProcessVersion = \"5.7\", Brightness = 0, CropLeft = 0, CropTop = 0, CropRight = 1, CropBottom = 1, CropAngle = 0 }".into();
    let r = apply(&mut s, data, false).unwrap();
    let master = s.catalog.photo(PhotoId(r["mapping"]["1"].as_u64().unwrap())).unwrap();
    let full = lightcraft_develop::DevelopSettings::default();
    assert!(master.edited.is_some(), "a crop is an edit");
    assert_ne!(master.develop.crop, full.crop);
    assert!(master.develop.crop.geometry.rect.width() < 1.0);
    assert_eq!(master.develop.light, full.light, "the crop alone, not the older process's sliders");
    assert!(r["unmapped"].get("1").is_none());
    let copy = s.catalog.photo(PhotoId(r["mapping"]["2"].as_u64().unwrap())).unwrap();
    assert!(copy.edited.is_none(), "an uncropped frame is no edit");
    assert_eq!(copy.develop.crop, full.crop);
}
/// An untouched virtual copy of an edited master has the master's import look, not the master's
/// edits it was cloned from (review of #4729).
#[test]
fn an_untouched_virtual_copy_of_an_edited_master_imports_without_the_masters_edits() {
    let mut s = crate::Session::new();
    let mut data = sample();
    data.photos.iter_mut().find(|p| p.source_id == 2).unwrap().untouched = true;
    let r = apply(&mut s, data, false).unwrap();
    let master = s.catalog.photo(PhotoId(r["mapping"]["1"].as_u64().unwrap())).unwrap();
    let copy = s.catalog.photo(PhotoId(r["mapping"]["2"].as_u64().unwrap())).unwrap();
    assert!(master.edited.is_some());
    assert!(copy.edited.is_none());
    assert_eq!(copy.develop.light, lightcraft_develop::DevelopSettings::default().light);
    assert_ne!(copy.develop.light, master.develop.light);
}
/// An untouched photo's catalog XMP states Lightroom's defaults as develop settings: they don't
/// make it edited, while the packet's metadata still applies (review of #4729).
#[test]
fn an_untouched_photo_takes_its_catalog_xmp_metadata_but_not_its_develop_settings() {
    let mut s = crate::Session::new();
    let mut data = sample();
    data.photos.retain(|p| p.source_id == 1);
    data.photos[0].untouched = true;
    data.photos[0].xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmlns:dc="http://purl.org/dc/elements/1.1/" crs:Exposure2012="+1.00">
 <dc:title><rdf:Alt><rdf:li xml:lang="x-default">Harbour</rdf:li></rdf:Alt></dc:title>
</rdf:Description></rdf:RDF></x:xmpmeta>"#
        .into();
    let r = apply(&mut s, data, false).unwrap();
    let p = s.catalog.photo(PhotoId(r["mapping"]["1"].as_u64().unwrap())).unwrap();
    assert!(p.edited.is_none());
    assert_eq!(p.develop.light, lightcraft_develop::DevelopSettings::default().light);
    assert_eq!(p.meta.title, "Harbour");
}
/// Re-importing with `updateExisting` replaces a photo's settings with the catalog's, and a photo
/// Lightroom marks untouched has none: it, and its virtual copy, go back to the look a file import
/// gives them, such as after an earlier import that read its defaults as edits. Without
/// `updateExisting` the photo keeps the settings it has.
#[test]
fn update_existing_gives_an_untouched_photo_and_its_copy_their_file_import_look() {
    // on disk, so the re-imports find the virtual copy again through the library's Lightroom index
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-untouched-{}", std::process::id()));
    let mut s = crate::Session::new();
    s.open_library(&dir, false).unwrap();
    let first = apply(&mut s, sample(), false).unwrap();
    let ids = [first["mapping"]["1"].as_u64().unwrap(), first["mapping"]["2"].as_u64().unwrap()].map(PhotoId);
    let untouched = || {
        let mut data = sample();
        data.photos.iter_mut().for_each(|p| p.untouched = true);
        data
    };
    let edited = ids.map(|id| s.catalog.photo(id).unwrap().develop.clone());
    let kept = apply(&mut s, untouched(), false).unwrap();
    assert_eq!(kept["mapping"], first["mapping"]);
    for (id, before) in ids.iter().zip(&edited) {
        let p = s.catalog.photo(*id).unwrap();
        assert!(p.edited.is_some(), "without updateExisting photo {} keeps its settings", id.0);
        assert_eq!(&p.develop, before);
    }
    let updated = apply(&mut s, untouched(), true).unwrap();
    assert_eq!(updated["mapping"], first["mapping"]);
    assert_eq!(s.catalog.len(), 2);
    for id in ids {
        let p = s.catalog.photo(id).unwrap();
        assert!(p.edited.is_none(), "photo {} is no longer edited", id.0);
        assert_eq!(p.develop.light, lightcraft_develop::DevelopSettings::default().light);
    }
    s.close_library().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}
/// The look `updateExisting` gives an untouched photo already in the library keeps the photo's own
/// rendering process, and its new virtual copy takes its master's: going back to a file import's
/// look is not a move to a newer process (review of #5062).
#[test]
fn update_existing_keeps_an_untouched_photos_own_process() {
    let older = lightcraft_develop::ProcessVersion::V1;
    assert_ne!(older, lightcraft_develop::ProcessVersion::LATEST);
    let mut s = crate::Session::new();
    let id = library_photo(&mut s, "/missing/test.ARW", |p| {
        p.develop = Arc::new(lightcraft_develop::DevelopSettings { process: older, ..(*p.develop).clone() });
        edited_here(p);
    });
    let mut data = sample();
    data.photos.iter_mut().for_each(|p| p.untouched = true);
    let r = apply(&mut s, data, true).unwrap();
    assert_eq!(r["mapping"]["1"], id.0, "the catalog photo is the library's");
    let master = s.catalog.photo(id).unwrap();
    assert!(master.edited.is_none());
    assert_eq!(master.develop.process, older);
    let copy = s.catalog.photo(PhotoId(r["mapping"]["2"].as_u64().unwrap())).unwrap();
    assert!(copy.edited.is_none());
    assert_eq!(copy.develop.process, older);
}
/// The file import look `updateExisting` gives an untouched photo on an older process is the one its own import gave
/// it: the default preset's look when it has one, else its camera defaults (a raw's as-shot white balance), in either
/// case on its own process; its new untouched virtual copy gets the same.
#[test]
fn update_existing_gives_an_untouched_photo_its_import_look_or_camera_defaults_in_its_own_process() {
    let older = lightcraft_develop::ProcessVersion::V1;
    assert_ne!(older, lightcraft_develop::ProcessVersion::LATEST);
    let plain = lightcraft_develop::DevelopSettings::default();
    let mut look = plain.clone();
    look.light.exposure = 0.7;
    let look = Arc::new(look);
    let with_look: Box<dyn Fn(&mut Photo)> = Box::new(|p| p.import_look = Some(look.clone()));
    let as_shot: Box<dyn Fn(&mut Photo)> = Box::new(|p| p.as_shot_wb = Some((5000.0, 10.0)));
    for (case, setup) in [("import look", with_look), ("camera defaults", as_shot)] {
        let mut s = crate::Session::new();
        let id = library_photo(&mut s, "/missing/test.ARW", |p| {
            setup(p);
            let mut edited = (*p.develop).clone();
            edited.process = older;
            edited.light.exposure = 2.0;
            p.develop = Arc::new(edited);
            edited_here(p);
        });
        let mut data = sample();
        data.photos.iter_mut().for_each(|p| p.untouched = true);
        let r = apply(&mut s, data, true).unwrap();
        assert_eq!(r["mapping"]["1"], id.0, "{case}: the catalog photo is the library's");
        let master = s.catalog.photo(id).unwrap();
        let expected = if master.import_look.is_some() {
            lightcraft_develop::DevelopSettings { process: older, ..(*look).clone() }
        } else {
            master.camera_defaults()
        };
        assert_eq!(expected.process, older, "{case}");
        assert_ne!(expected, plain, "{case}: the photo's import look is not the plain defaults");
        assert!(master.edited.is_none(), "{case}");
        assert_eq!(*master.develop, expected, "{case}");
        let copy = s.catalog.photo(PhotoId(r["mapping"]["2"].as_u64().unwrap())).unwrap();
        assert!(copy.edited.is_none(), "{case}");
        assert_eq!(*copy.develop, expected, "{case}: the copy has its master's import look");
    }
}
/// An untouched raw whose original is missing has no file to read, but it still gets what a file import gives a raw
/// (sharpening and colour noise reduction), as its untouched virtual copy does, and is not edited.
#[test]
fn an_untouched_raw_with_a_missing_original_gets_a_raws_import_defaults() {
    let mut s = crate::Session::new();
    let mut data = sample();
    data.photos.iter_mut().for_each(|p| p.untouched = true);
    let r = apply(&mut s, data, false).unwrap();
    assert_eq!(r["missing"].as_array().map(Vec::len), Some(1), "the original is missing: {r}");
    let master = s.catalog.photo(PhotoId(r["mapping"]["1"].as_u64().unwrap())).unwrap();
    let copy = s.catalog.photo(PhotoId(r["mapping"]["2"].as_u64().unwrap())).unwrap();
    let plain = lightcraft_develop::DevelopSettings::default();
    for (name, p) in [("master", master), ("copy", copy)] {
        assert!(p.edited.is_none(), "{name}");
        assert!(p.develop.detail.sharpen_amount > plain.detail.sharpen_amount, "{name} has a raw's sharpening");
        assert!(p.develop.detail.nr_color > plain.detail.nr_color, "{name} has a raw's colour noise reduction");
        assert!(!p.is_edited(), "{name} still looks as imported");
    }
    assert_eq!(master.develop, copy.develop, "the copy has its master's settings");
}
/// A library photo the user turned (Rotate Right) or flipped keeps that when `updateExisting` puts an untouched
/// photo back to its file import look, and so does its new virtual copy; the catalog's crop is drawn in the turned
/// frame.
#[test]
fn update_existing_keeps_an_untouched_photos_rotation_and_flip() {
    let mut s = crate::Session::new();
    let id = library_photo(&mut s, "/missing/test.ARW", |p| {
        let mut d = (*p.develop).clone();
        d.orientation = Orientation::Rotate90;
        d.crop.flip_h = true;
        p.develop = Arc::new(d);
        edited_here(p);
    });
    let mut data = sample();
    data.photos.iter_mut().for_each(|p| p.untouched = true);
    let r = apply(&mut s, data.clone(), true).unwrap();
    assert_eq!(r["mapping"]["1"], id.0, "the catalog photo is the library's");
    let master = s.catalog.photo(id).unwrap();
    let copy = s.catalog.photo(PhotoId(r["mapping"]["2"].as_u64().unwrap())).unwrap();
    for (name, p) in [("photo", master), ("copy", copy)] {
        assert!(p.edited.is_none(), "{name} is still unedited");
        assert_eq!(p.develop.orientation, Orientation::Rotate90, "{name} keeps its rotation");
        assert!(p.develop.crop.flip_h, "{name} keeps its flip");
        assert_eq!(p.develop.light, lightcraft_develop::DevelopSettings::default().light, "{name} is back to the import look");
    }
    // a cropped, rotated photo: the crop turns with it (the stored 0.1 / 0.2 – 0.9 / 0.8 frame, turned clockwise)
    data.photos.iter_mut().find(|p| p.source_id == 1).unwrap().settings =
        "s = { ProcessVersion = \"5.7\", Brightness = 0, CropLeft = 0.1, CropTop = 0.2, CropRight = 0.9, CropBottom = 0.8 }".into();
    apply(&mut s, data, true).unwrap();
    let master = s.catalog.photo(id).unwrap();
    assert!(master.edited.is_some(), "a crop is an edit");
    assert_eq!(master.develop.orientation, Orientation::Rotate90);
    let rect = master.develop.crop.geometry.rect;
    let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
    assert!(near(rect.x0, 0.2) && near(rect.y0, 0.1) && near(rect.x1, 0.8) && near(rect.y1, 0.9), "{rect:?}");
}
/// The `hasDevelopAdjustmentsEx` column of `Adobe_imageDevelopSettings` is what makes a photo untouched when a catalog
/// is read: -1 does, any other value or no such column doesn't.
#[test]
fn the_reader_takes_the_untouched_flag_from_the_develop_settings_table() {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let develop = |columns: &'static str, row: Vec<SqlValue>| {
        let mut tables = one_row(photo_tables(("/catalog/", "")));
        tables.push(("Adobe_imageDevelopSettings", columns, vec![row]));
        tables
    };
    let with = "id_local INTEGER PRIMARY KEY, image, text, hasDevelopAdjustmentsEx";
    let text = || T("s = { Exposure2012 = 0 }".into());
    let untouched = |tables: Vec<(&'static str, &'static str, Vec<Vec<SqlValue>>)>, name: &str| {
        let catalog = read_tables(&tables, name);
        assert_eq!(catalog.photos.len(), 1, "{name}");
        assert_eq!(catalog.photos[0].settings, "s = { Exposure2012 = 0 }", "{name}: the settings are read either way");
        catalog.photos[0].untouched
    };
    assert!(untouched(develop(with, vec![N, I(1), text(), I(-1)]), "flag-minus-one"));
    assert!(!untouched(develop(with, vec![N, I(1), text(), I(1)]), "flag-one"));
    assert!(!untouched(develop(with, vec![N, I(1), text(), I(0)]), "flag-zero"));
    assert!(!untouched(develop("id_local INTEGER PRIMARY KEY, image, text", vec![N, I(1), text()]), "no-flag-column"));
    // a photo with no row in the table at all is not untouched either
    let none = read_tables(&one_row(photo_tables(("/catalog/", ""))), "no-settings-table");
    assert!(!none.photos[0].untouched);
}
/// A new original whose XMP sidecar sets Exposure keeps it when the same catalog import, with `updateExisting`,
/// marks the photo untouched: the reset is for photos already in the library, not for ones this import just added.
#[test]
fn update_existing_keeps_what_the_sidecar_gave_an_original_this_import_added() {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-untouched-sidecar-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
    std::fs::write(
        dir.join("Photos/test.xmp"),
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="+1.00"/>
</rdf:RDF></x:xmpmeta>"#,
    )
    .unwrap();
    let mut tables = one_row(photo_tables((dir.to_str().unwrap(), "")));
    tables.push((
        "Adobe_imageDevelopSettings",
        "id_local INTEGER PRIMARY KEY, image, text, hasDevelopAdjustmentsEx",
        vec![vec![N, I(1), T("s = { Exposure2012 = 0 }".into()), I(-1)]],
    ));
    let source = dir.join("source.lrcat");
    std::fs::write(&source, native_catalog_rows(&tables, None)).unwrap();
    for update_existing in [false, true] {
        let mut s = crate::Session::new();
        s.media.file_probe = Some(Arc::new(|_| Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, ..Default::default() })));
        let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source.clone(), update_existing).unwrap();
        let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
        let r = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap().report;
        assert_eq!(r["imported"], 1, "updateExisting {update_existing}: {r}");
        let p = s.catalog.photos().next().unwrap();
        assert_eq!(p.develop.light.exposure, 1.0, "updateExisting {update_existing}: the sidecar's Exposure stays: {r}");
        assert_eq!(r["preservedExistingEdits"], 0, "updateExisting {update_existing}: a first import had no edits to keep: {r}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}
/// Issue #3434: importing a catalog into a new library gives each photo the catalog's develop settings, not older ones
/// its file holds (a raw's `.xmp` sidecar, a DNG's embedded XMP, a merged HDR DNG's), with or without `updateExisting`,
/// and reports no preserved edits: the library had nothing to keep.
#[test]
fn a_new_library_takes_the_catalog_develop_over_the_files_own_xmp() {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="+1.00"/>
</rdf:RDF></x:xmpmeta>"#;
    // (file name, format, whether the XMP is a sidecar rather than embedded, whether the DNG is one a merge wrote)
    let cases = [("test.ARW", "ARW", true, false), ("test.dng", "DNG", false, false), ("test-HDR.dng", "DNG", false, true)];
    for (name, format, sidecar, generated) in cases {
        let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-3434-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Photos")).unwrap();
        std::fs::write(dir.join("Photos").join(name), b"original").unwrap();
        if sidecar {
            std::fs::write(dir.join("Photos").join(Path::new(name).with_extension("xmp")), packet).unwrap();
        }
        let mut tables = one_row(photo_tables((dir.to_str().unwrap(), "")));
        tables[2].2[0][2] = T(name.into());
        tables[3].2[0][3] = T(format.into());
        // the catalog's newer edit, not saved to the file
        tables.push((
            "Adobe_imageDevelopSettings",
            "id_local INTEGER PRIMARY KEY, image, text, hasDevelopAdjustmentsEx",
            vec![vec![N, I(1), T("s = { Exposure2012 = -0.5, Contrast2012 = 20 }".into()), I(1)]],
        ));
        let source = dir.join("source.lrcat");
        std::fs::write(&source, native_catalog_rows(&tables, None)).unwrap();
        for update_existing in [false, true] {
            let case = format!("{name}, updateExisting {update_existing}");
            let mut s = crate::Session::new();
            let embedded = (!sidecar).then(|| packet.to_string());
            let format = format.to_string();
            s.media.file_probe = Some(Arc::new(move |_| {
                Ok(crate::media::ProbeInfo {
                    format: format.clone(),
                    kind: lightcraft_catalog::MediaKind::Raw,
                    width: 20,
                    height: 10,
                    xmp: embedded.clone(),
                    generated_dng: generated,
                    ..Default::default()
                })
            }));
            let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source.clone(), update_existing).unwrap();
            let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
            let r = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap().report;
            assert_eq!(r["imported"], 1, "{case}: {r}");
            let p = s.catalog.photos().next().unwrap();
            assert!(p.develop.light.exposure < 0.0, "{case}: the catalog's Exposure, not the file's: {r}");
            assert!(p.develop.light.contrast > 0.0, "{case}: the catalog's Contrast: {r}");
            assert_eq!(r["preservedExistingEdits"], 0, "{case}: a new library had no edits to keep: {r}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
/// Review of #6885: a catalog row with no usable develop text, only the XMP packet the catalog cached, gives a photo
/// whose settings came from its own file the packet's settings on the photo's import look: a slider the file's sidecar
/// set and the packet leaves out is the file's older edit, not kept. So for a new import, a browsed record not changed
/// since (its original there or offline), a new record of an original whose bytes match another library photo's, and a
/// photo an earlier row of the same file gave only metadata (a caption). So too for the third row of a matching-bytes
/// original whose second row, untouched, put it back to the state it was made with (its file's alone), and for one
/// whose bytes match a photo a person chose a lens profile for: the new record takes that lens as a fact of the
/// bytes, not as a person's edit, also when the catalog is imported again. Before, the packet merged onto the
/// sidecar's settings and the file's Contrast stayed.
#[test]
fn a_cached_xmp_only_row_doesnt_keep_the_files_other_sliders() {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let xmp = |settings: &str| {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" {settings}/>
</rdf:RDF></x:xmpmeta>"#
        )
    };
    let caption_only = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:description><rdf:Alt><rdf:li xml:lang="x-default">Harbour</rdf:li></rdf:Alt></dc:description></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let cases = [
        "new",
        "browsed",
        "browsed, original offline",
        "browsed, rated",
        "imported before",
        "same bytes",
        "same bytes, lens chosen",
        "after a caption row",
        "same bytes, after an untouched row",
    ];
    for case in cases {
        let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-6885-cached-{}-{}", case.replace(' ', "-"), std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Photos")).unwrap();
        std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
        std::fs::write(dir.join("Photos/test.xmp"), xmp(r#"crs:Exposure2012="+1.00" crs:Contrast2012="+30""#)).unwrap();
        let mut tables = one_row(photo_tables((dir.to_str().unwrap(), "")));
        // (no develop settings row: the catalog's settings are only in its cached packet)
        let mut packets = vec![vec![N, I(1), T(xmp(r#"crs:Exposure2012="-0.50""#))]];
        if case == "after a caption row" {
            // two rows for the file: the first's packet has a caption alone, the second's the settings
            let first = tables[3].2[0].clone();
            let mut second = first.clone();
            second[1] = T("fixture-image-2".into());
            tables[3].2 = vec![first, second];
            packets = vec![vec![N, I(1), T(caption_only.into())], vec![N, I(2), T(xmp(r#"crs:Exposure2012="-0.50""#))]];
        }
        if case == "same bytes, after an untouched row" {
            // three rows for the file: an edited packet, an untouched row, an edited packet
            let first = tables[3].2[0].clone();
            let (mut second, mut third) = (first.clone(), first.clone());
            second[1] = T("fixture-image-2".into());
            third[1] = T("fixture-image-3".into());
            tables[3].2 = vec![first, second, third];
            packets = vec![vec![N, I(1), T(xmp(r#"crs:Exposure2012="-0.25""#))], vec![N, I(3), T(xmp(r#"crs:Exposure2012="-0.50""#))]];
            tables.push((
                "Adobe_imageDevelopSettings",
                "id_local INTEGER PRIMARY KEY, image, text, hasDevelopAdjustmentsEx",
                vec![vec![N, I(2), T("s = { Exposure2012 = 0 }".into()), I(-1)]],
            ));
        }
        tables.push(("Adobe_AdditionalMetadata", "id_local INTEGER PRIMARY KEY, image, xmp", packets));
        let source = dir.join("source.lrcat");
        std::fs::write(&source, native_catalog_rows(&tables, None)).unwrap();
        let mut s = crate::Session::new();
        // (every file probed has the same bytes)
        s.media.file_probe = Some(Arc::new(|_| {
            let hash = Some("same-bytes".into());
            Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, file_size: 8, content_hash: hash, ..Default::default() })
        }));
        let path = read(&source).unwrap().photos[0].path.clone();
        let earlier = match case {
            "browsed" | "browsed, original offline" | "browsed, rated" => Some((path.clone(), true)),
            // an earlier File > Import of the folder, nothing changed since
            "imported before" => Some((path.clone(), false)),
            // another photo of the library with the same bytes, no sidecar of its own
            "same bytes" | "same bytes, lens chosen" | "same bytes, after an untouched row" => {
                std::fs::create_dir_all(dir.join("Other")).unwrap();
                std::fs::write(dir.join("Other/copy.ARW"), b"original").unwrap();
                Some((dir.join("Other/copy.ARW").to_string_lossy().to_string(), false))
            }
            _ => None,
        };
        if let Some((file, local)) = earlier {
            let mut import = crate::import::ImportJob::new(&mut s, crate::import::ImportOptions { local, ..Default::default() }).unwrap();
            let files = import.prepare_files(vec![file.clone()], &AtomicBool::new(false));
            let id = PhotoId(crate::import::commit_prepared(&mut s, &import.opts, import.now(), files).unwrap().imported[0]);
            assert_eq!(s.catalog.photo(id).unwrap().develop.light.contrast > 0.0, file == path, "{case}: only its own file has a sidecar");
            if case == "browsed, rated" {
                // a change of the person's that is no develop change
                s.commit("Rating", Op::SetRating { id, rating: 3 }).unwrap();
                assert!(!s.catalog.photo(id).unwrap().untouched_local(), "{case}: the record counts as changed");
            }
            if case == "same bytes, lens chosen" {
                // a lens profile chosen by hand for the other photo (the record fact the new record copies with the bytes)
                let lens = lightcraft_develop::EmbeddedLens { source: lightcraft_develop::LensSource::Chosen, ..Default::default() };
                s.commit("Lens Profile", Op::SetEmbeddedLens { id, lens: Some(Box::new(lens)) }).unwrap();
            }
        }
        if case == "browsed, original offline" {
            // (the import doesn't promote the Local record: it finds it with its original gone)
            std::fs::remove_dir_all(dir.join("Photos")).unwrap();
        }
        // (the lens case imports the catalog a second time: nobody here touched the photo in between)
        let rounds = if case == "same bytes, lens chosen" { 2 } else { 1 };
        for round in 1..=rounds {
            let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source.clone(), false).unwrap();
            let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
            let r = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap().report;
            let p = s.catalog.photos().find(|p| matches!(&p.source, Source::File { path: at } if *at == path)).unwrap();
            if case.starts_with("same bytes") {
                assert_eq!(s.catalog.len(), 2, "{case}, import {round}: a record of its own: {r}");
            }
            if case == "same bytes, lens chosen" {
                assert_eq!(p.embedded_lens.as_ref().map(|l| l.source), Some(lightcraft_develop::LensSource::Chosen), "{case}: the bytes' lens");
                assert!(!p.edited_here(), "{case}, import {round}: nobody here edited the new record: {r}");
            }
            let look = p.import_defaults();
            assert!(p.develop.light.exposure < 0.0, "{case}, import {round}: the packet's Exposure: {r}");
            assert_eq!(p.develop.light.contrast, look.light.contrast, "{case}, import {round}: not the file's Contrast: {r}");
            assert_eq!(r["preservedExistingEdits"], 0, "{case}, import {round}: {r}");
            if case == "after a caption row" {
                assert_eq!(s.catalog.len(), 1, "{case}: one record for the file: {r}");
                assert_eq!(p.meta.caption, "Harbour", "{case}: the first row's caption stays: {r}");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
/// Review of #6885: choosing a lens profile is a person's change also when the lens correction was already on (the
/// camera defaults or a lens refresh turned it on, so the choice changes no develop setting). The photo and its virtual
/// copy each get a History step, which outranks the record's word that nobody made its settings: a catalog import then
/// keeps the photo's settings and the chosen lens and counts the photo, and one undo takes the steps and the lens
/// back. Before, the choice left no step and the photo read as nobody's, so the catalog's settings replaced its own.
#[test]
fn a_lens_chosen_with_the_correction_already_on_is_kept_by_a_catalog_import() {
    use SqlValue::{Integer as I, Null as N, Text as T};
    use lightcraft_catalog::SettingsBy;
    use lightcraft_develop::LensSource;
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-6885-lens-on-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
    let mut tables = one_row(photo_tables((dir.to_str().unwrap(), "")));
    tables.push((
        "Adobe_imageDevelopSettings",
        "id_local INTEGER PRIMARY KEY, image, text, hasDevelopAdjustmentsEx",
        vec![vec![N, I(1), T("s = { Exposure2012 = -0.5, LensProfileEnable = 0 }".into()), I(1)]],
    ));
    let source = dir.join("source.lrcat");
    std::fs::write(&source, native_catalog_rows(&tables, None)).unwrap();
    let mut s = crate::Session::new();
    s.media.file_probe = Some(Arc::new(|_| {
        let mut meta = lightcraft_catalog::Meta { focal_mm: Some(50.0), ..Default::default() };
        meta.make = "Testcam".into();
        meta.camera = "Testcam TC-1".into();
        let kind = lightcraft_catalog::MediaKind::Raw;
        Ok(crate::media::ProbeInfo { format: "ARW".into(), kind, width: 20, height: 10, file_size: 8, meta, ..Default::default() })
    }));
    let path = read(&source).unwrap().photos[0].path.clone();
    let mut import = crate::import::ImportJob::new(&mut s, crate::import::ImportOptions::default()).unwrap();
    let files = import.prepare_files(vec![path.clone()], &AtomicBool::new(false));
    let id = PhotoId(crate::import::commit_prepared(&mut s, &import.opts, import.now(), files).unwrap().imported[0]);
    // the correction on, as the camera defaults or a lens refresh turn it on: no person's change
    let mut on = (*s.catalog.photo(id).unwrap().develop).clone();
    on.optics.lens_profile = true;
    s.catalog.apply(Op::SetDevelop { id, settings: Arc::new(on), label: "Lens Corrections".into(), edited: None }).unwrap();
    let copy = Photo { id: PhotoId(id.0 + 100), copy_of: Some(id), ..(**s.catalog.photo(id).unwrap()).clone() };
    s.catalog.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();
    let ids = [id, PhotoId(id.0 + 100)];
    for i in ids {
        let p = s.catalog.photo(i).unwrap();
        assert!(p.develop.optics.lens_profile && p.history.is_empty(), "photo {}", i.0);
        assert_eq!(p.settings_by(), SettingsBy::NoOne, "photo {}", i.0);
    }
    let db = lightcraft_lensdb::LensDb::parse(
        r#"<lensdatabase><camera><maker>Testcam</maker><model>TC-1</model><mount>T</mount><cropfactor>1</cropfactor></camera>
  <lens><maker>Testcam</maker><model>Testcam 50mm f/1.8</model><mount>T</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="50" k1="-0.01" /></calibration></lens></lensdatabase>"#,
    )
    .unwrap();
    let info = (s.media.file_probe.clone().unwrap())(&path).unwrap();
    let ops = crate::cmd::lens_choice::ops_for(&s, id, &db, "Testcam 50mm f/1.8", &info).unwrap();
    s.commit("Choose Lens Profile", Op::Batch { ops }).unwrap();
    for i in ids {
        let p = s.catalog.photo(i).unwrap();
        assert_eq!(p.embedded_lens.as_ref().map(|l| l.source), Some(LensSource::Chosen), "photo {}", i.0);
        assert!(p.edited_here(), "photo {}: a person chose the lens: {:?} {:?}", i.0, p.history, p.settings_by());
        assert_eq!(p.history.last().map(|h| h.settings.optics.lens_profile), Some(true), "photo {}", i.0);
    }
    let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source.clone(), false).unwrap();
    let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
    let r = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap().report;
    let p = s.catalog.photo(id).unwrap();
    assert!(p.develop.optics.lens_profile && p.develop.light.exposure == 0.0, "the photo's own settings stay: {r}");
    assert_eq!(p.embedded_lens.as_ref().map(|l| l.source), Some(LensSource::Chosen), "{r}");
    assert_eq!(r["preservedExistingEdits"], 1, "the photo is counted: {r}");
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    for i in ids {
        let p = s.catalog.photo(i).unwrap();
        assert!(p.embedded_lens.is_none() && p.history.is_empty(), "photo {}: one undo takes the choice back", i.0);
        assert_eq!(p.settings_by(), SettingsBy::NoOne, "photo {}", i.0);
    }
    std::fs::remove_dir_all(dir).unwrap();
}
/// Review of #6885: a virtual copy whose master has only its file's settings (its sidecar's Exposure and Contrast; the
/// master's row brings none) and whose own row has only a cached packet (Exposure): the copy's packet goes on the import
/// look, so the file's Contrast isn't left under it, and no edit is counted as kept. Before, the copy kept the sidecar's
/// Contrast.
#[test]
fn a_virtual_copys_packet_doesnt_keep_its_masters_file_sliders() {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let xmp = |settings: &str| {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" {settings}/>
</rdf:RDF></x:xmpmeta>"#
        )
    };
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-6885-copy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
    std::fs::write(dir.join("Photos/test.xmp"), xmp(r#"crs:Exposure2012="+1.00" crs:Contrast2012="+30""#)).unwrap();
    let mut tables = one_row(photo_tables((dir.to_str().unwrap(), "")));
    tables[3].1 = "id_local INTEGER PRIMARY KEY, id_global, rootFile, fileFormat, fileWidth, fileHeight, rating, pick, masterImage, copyName";
    let mut master = tables[3].2[0].clone();
    master.extend([N, N]);
    let copy = vec![N, T("fixture-copy".into()), I(1), T("ARW".into()), I(20), I(10), I(0), I(0), I(1), T("Copy 1".into())];
    tables[3].2 = vec![master, copy];
    tables.push(("Adobe_AdditionalMetadata", "id_local INTEGER PRIMARY KEY, image, xmp", vec![vec![N, I(2), T(xmp(r#"crs:Exposure2012="-0.50""#))]]));
    let source = dir.join("source.lrcat");
    std::fs::write(&source, native_catalog_rows(&tables, None)).unwrap();
    let mut s = crate::Session::new();
    s.media.file_probe =
        Some(Arc::new(|_| Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, file_size: 8, ..Default::default() })));
    let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source, false).unwrap();
    let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
    let r = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap().report;
    let copy = s.catalog.photos().find(|p| p.copy_of.is_some()).unwrap_or_else(|| panic!("a virtual copy: {r}"));
    let master = s.catalog.photo(copy.copy_of.unwrap()).unwrap();
    let look = copy.import_defaults();
    assert!(master.develop.light.contrast > look.light.contrast, "the master keeps its file's look: {r}");
    assert!(copy.develop.light.exposure < 0.0, "the copy's packet: {r}");
    assert_eq!(copy.develop.light.contrast, look.light.contrast, "not the master's file Contrast: {r}");
    assert_eq!(r["preservedExistingEdits"], 0, "{r}");
    std::fs::remove_dir_all(dir).unwrap();
}
/// Review of #6885: catalog rows of one new file, untouched ones with or without a crop in their develop text, then one
/// edited with only a cached packet. The edited row is the whole edit, as a later edited row is (#6298), and its packet
/// starts from the import look: the sliders and the crop the file's sidecar set go, and so does an earlier untouched
/// row's crop. So too for an original whose bytes match another library photo's (a record of its own). Before, the
/// file's Contrast could stay under the packet.
#[test]
fn a_cached_packet_after_untouched_rows_takes_neither_their_crop_nor_the_files_sliders() {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let xmp = |settings: &str| {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" {settings}/>
</rdf:RDF></x:xmpmeta>"#
        )
    };
    let file_crop = r#"crs:HasCrop="True" crs:CropLeft="0.1" crs:CropTop="0.2" crs:CropRight="0.9" crs:CropBottom="0.8""#;
    let catalog_crop = |(l, t, r, b): (f64, f64, f64, f64)| format!("s = {{ CropLeft = {l}, CropTop = {t}, CropRight = {r}, CropBottom = {b} }}");
    let (same, other) = ((0.1, 0.2, 0.9, 0.8), (0.3, 0.3, 0.7, 0.7));
    let no_crop = "s = { Exposure2012 = 0 }".to_string();
    // (case, the file's sidecar has the crop, the untouched rows' develop texts before the edited row)
    let cases = [
        ("same crop", true, vec![catalog_crop(same)]),
        ("new crop", false, vec![catalog_crop(same)]),
        ("file crop only", true, vec![no_crop.clone()]),
        ("same bytes, put back to its start", true, vec![catalog_crop(other), no_crop.clone()]),
        ("same bytes, cropped", true, vec![catalog_crop(other)]),
    ];
    for (case, sidecar_crop, untouched_rows) in cases {
        let same_bytes = case.starts_with("same bytes");
        let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-6885-crop-{}-{}", case.replace([' ', ','], "-"), std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Photos")).unwrap();
        std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
        let sidecar = format!(r#"crs:Exposure2012="+1.00" crs:Contrast2012="+30" {}"#, if sidecar_crop { file_crop } else { "" });
        std::fs::write(dir.join("Photos/test.xmp"), xmp(&sidecar)).unwrap();
        let mut tables = one_row(photo_tables((dir.to_str().unwrap(), "")));
        // the untouched rows, their crops in their develop texts, then one edited row, its settings only in its packet
        let first = tables[3].2[0].clone();
        let rows = untouched_rows.len() + 1;
        tables[3].2 = (1..=rows)
            .map(|n| {
                let mut row = first.clone();
                if n > 1 {
                    row[1] = T(format!("fixture-image-{n}"));
                }
                row
            })
            .collect();
        let texts = untouched_rows.iter().zip(1..).map(|(text, n)| vec![N, I(n), T(text.clone()), I(-1)]).collect();
        tables.push(("Adobe_imageDevelopSettings", "id_local INTEGER PRIMARY KEY, image, text, hasDevelopAdjustmentsEx", texts));
        let packet = vec![N, I(rows as i64), T(xmp(r#"crs:Exposure2012="-0.50""#))];
        tables.push(("Adobe_AdditionalMetadata", "id_local INTEGER PRIMARY KEY, image, xmp", vec![packet]));
        let source = dir.join("source.lrcat");
        std::fs::write(&source, native_catalog_rows(&tables, None)).unwrap();
        let mut s = crate::Session::new();
        // (with same bytes, every file probed has the same content hash)
        s.media.file_probe = Some(Arc::new(move |_| {
            let content_hash = same_bytes.then(|| "same-bytes".to_string());
            Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, file_size: 8, content_hash, ..Default::default() })
        }));
        let path = read(&source).unwrap().photos[0].path.clone();
        if same_bytes {
            // another photo of the library with the same bytes, no sidecar of its own: the catalogue's rows make a
            // record of their own, staged for the later rows
            std::fs::create_dir_all(dir.join("Other")).unwrap();
            std::fs::write(dir.join("Other/copy.ARW"), b"original").unwrap();
            let file = dir.join("Other/copy.ARW").to_string_lossy().to_string();
            let mut import = crate::import::ImportJob::new(&mut s, crate::import::ImportOptions::default()).unwrap();
            let files = import.prepare_files(vec![file], &AtomicBool::new(false));
            crate::import::commit_prepared(&mut s, &import.opts, import.now(), files).unwrap();
        }
        let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source, false).unwrap();
        let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
        let r = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap().report;
        assert_eq!(s.catalog.len(), if same_bytes { 2 } else { 1 }, "{case}: one record for the file: {r}");
        let p = s.catalog.photos().find(|p| matches!(&p.source, Source::File { path: at } if *at == path)).unwrap();
        let look = p.import_defaults();
        assert!(p.develop.light.exposure < 0.0, "{case}: the packet's Exposure: {r}");
        assert_eq!(p.develop.light.contrast, look.light.contrast, "{case}: not the file's Contrast: {r}");
        assert_eq!(p.develop.crop, look.crop, "{case}: neither the file's nor an untouched row's crop: {r}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
/// Review of #6885: a catalog row's cached packet starts from the import look only when it gives the photo a develop
/// setting. A packet with metadata alone (a caption), or whose only adjustment holds no number, leaves the file's
/// settings (its sidecar's Exposure and Contrast) as they are, with no edit counted; a packet after an edited row is the
/// whole edit, as a later edited row is (#6298): the first row's Contrast doesn't stay under it. Both for a new
/// import's photo and for a new record of an original whose bytes match another library photo's.
#[test]
fn a_cached_packet_starts_from_the_import_look_only_over_the_files_own_settings() {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let xmp = |settings: &str| {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" {settings}/>
</rdf:RDF></x:xmpmeta>"#
        )
    };
    let caption_only = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:description><rdf:Alt><rdf:li xml:lang="x-default">Harbour</rdf:li></rdf:Alt></dc:description></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let unusable = xmp(r#"crs:Contrast2012="lots""#);
    // (a saved Upright matrix with no Upright mode, malformed or well formed, is no setting the merge takes: it
    // discards the matrix)
    let malformed_matrix = xmp(r#"crs:UprightTransform_1="1,0,zero,0,1""#);
    let modeless_matrix = xmp(r#"crs:UprightVersion="151388160" crs:UprightTransformCount="6" crs:UprightTransform_1="1,0,0.1,0,1,0,0,0,1""#);
    for same_bytes in [false, true] {
        for (n, (after_edited_row, packet)) in
            [(false, caption_only), (false, unusable.as_str()), (false, malformed_matrix.as_str()), (false, modeless_matrix.as_str()), (true, "")]
                .into_iter()
                .enumerate()
        {
            let case = format!("same bytes {same_bytes}, after an edited row {after_edited_row}, packet {packet:.40}");
            let dir =
                std::env::temp_dir().join(format!("lightcraft-lrcat-6885-files-own-{same_bytes}-{after_edited_row}-{n}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("Photos")).unwrap();
            std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
            std::fs::write(dir.join("Photos/test.xmp"), xmp(r#"crs:Exposure2012="+1.00" crs:Contrast2012="+30""#)).unwrap();
            let mut tables = one_row(photo_tables((dir.to_str().unwrap(), "")));
            if after_edited_row {
                // two rows for the file: the first edited, its settings in its develop text (a lower Contrast); the
                // second edited, its settings only in its cached packet
                let first = tables[3].2[0].clone();
                let mut second = first.clone();
                second[1] = T("fixture-image-2".into());
                tables[3].2 = vec![first, second];
                tables.push((
                    "Adobe_imageDevelopSettings",
                    "id_local INTEGER PRIMARY KEY, image, text, hasDevelopAdjustmentsEx",
                    vec![vec![N, I(1), T("s = { Contrast2012 = -20 }".into()), I(1)]],
                ));
                tables.push((
                    "Adobe_AdditionalMetadata",
                    "id_local INTEGER PRIMARY KEY, image, xmp",
                    vec![vec![N, I(2), T(xmp(r#"crs:Exposure2012="-0.50""#))]],
                ));
            } else {
                // one edited row with no develop text, its packet a caption alone or a Contrast that is no number
                tables.push(("Adobe_AdditionalMetadata", "id_local INTEGER PRIMARY KEY, image, xmp", vec![vec![N, I(1), T(packet.into())]]));
            }
            let source = dir.join("source.lrcat");
            std::fs::write(&source, native_catalog_rows(&tables, None)).unwrap();
            let mut s = crate::Session::new();
            // (with same bytes, every file probed has the same content hash)
            s.media.file_probe = Some(Arc::new(move |_| {
                let content_hash = same_bytes.then(|| "same-bytes".to_string());
                Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, file_size: 8, content_hash, ..Default::default() })
            }));
            let path = read(&source).unwrap().photos[0].path.clone();
            if same_bytes {
                // another photo of the library with the same bytes, no sidecar of its own
                std::fs::create_dir_all(dir.join("Other")).unwrap();
                std::fs::write(dir.join("Other/copy.ARW"), b"original").unwrap();
                let file = dir.join("Other/copy.ARW").to_string_lossy().to_string();
                let mut import = crate::import::ImportJob::new(&mut s, crate::import::ImportOptions::default()).unwrap();
                let files = import.prepare_files(vec![file], &AtomicBool::new(false));
                crate::import::commit_prepared(&mut s, &import.opts, import.now(), files).unwrap();
            }
            let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source, false).unwrap();
            let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
            let r = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap().report;
            assert_eq!(s.catalog.len(), if same_bytes { 2 } else { 1 }, "{case}: one record for the file: {r}");
            let p = s.catalog.photos().find(|p| matches!(&p.source, Source::File { path: at } if *at == path)).unwrap();
            let look = p.import_defaults();
            if after_edited_row {
                assert!(p.develop.light.exposure < 0.0, "{case}: the packet's Exposure: {r}");
                assert_eq!(p.develop.light.contrast, look.light.contrast, "{case}: the last row alone, not the first row's Contrast: {r}");
            } else {
                assert!(p.develop.light.exposure > look.light.exposure, "{case}: the file's Exposure stays: {r}");
                assert!(p.develop.light.contrast > look.light.contrast, "{case}: the file's Contrast stays: {r}");
                if packet == caption_only {
                    assert_eq!(p.meta.caption, "Harbour", "{case}: the packet's caption: {r}");
                }
            }
            assert_eq!(r["preservedExistingEdits"], 0, "{case}: {r}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}
/// Review of #6885: the import's file step and its catalogue step are one record of the library's log, as they are one
/// undo step. A save cut short (the log's last record lost) keeps both or neither: a retry then imports the photo again
/// and gives it the catalogue's settings. Before, the file step's record survived alone, and the retry took the photo's
/// sidecar settings for edits made in the library and kept them, reporting them as preserved. So too when the import's
/// metadata preset gives its photos a country code that an older library needs an upgrade for, on a library that
/// upgraded at open and on one whose upgrade was put off (its snapshot couldn't be written then), with an edit queued
/// before the import: the upgrade, done during the import, saves that edit, and the import's records are still one
/// (before, they stayed two).
#[test]
fn a_catalog_import_cut_short_in_the_log_takes_the_catalog_develop_on_retry() {
    for library in [Older::No, Older::UpgradedAtOpen, Older::Deferred] {
        a_catalog_import_cut_short_in_the_log(library);
    }
}
/// The library a catalog import goes into: one of this build's format, or one of format 30 (before country codes)
/// that upgraded when it opened, or whose upgrade was put off at open.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Older {
    No,
    UpgradedAtOpen,
    Deferred,
}
/// A library's files in memory whose snapshots fail while `fail` is set (appends still work): an upgrade at open is
/// put off.
#[derive(Clone, Default)]
struct SnapshotsFail {
    files: lightcraft_catalog::MemStore,
    fail: Arc<AtomicBool>,
}
impl lightcraft_catalog::Store for SnapshotsFail {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.files.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other("snapshot refused (test)"));
        }
        self.files.write_atomic(name, data)
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.files.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.files.truncate(name, len)
    }
    fn describe(&self) -> String {
        "snapshots-fail".into()
    }
}
fn a_catalog_import_cut_short_in_the_log(older: Older) {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-6885-torn-{older:?}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
    std::fs::write(
        dir.join("Photos/test.xmp"),
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="+1.00"/>
</rdf:RDF></x:xmpmeta>"#,
    )
    .unwrap();
    let mut tables = one_row(photo_tables((dir.to_str().unwrap(), "")));
    tables.push((
        "Adobe_imageDevelopSettings",
        "id_local INTEGER PRIMARY KEY, image, text, hasDevelopAdjustmentsEx",
        vec![vec![N, I(1), T("s = { Exposure2012 = -0.5 }".into()), I(1)]],
    ));
    let source = dir.join("source.lrcat");
    std::fs::write(&source, native_catalog_rows(&tables, None)).unwrap();
    // a library at format 30, before country codes
    let format_30 =
        format!(r#"{{"format":"lightcraft-catalog","version":30,"seq":0,"catalog":{}}}"#, lightcraft_catalog::Catalog::new().to_snapshot());
    let library = dir.join("Library");
    let store = SnapshotsFail::default();
    match older {
        Older::No => {}
        Older::UpgradedAtOpen => {
            std::fs::create_dir_all(&library).unwrap();
            std::fs::write(library.join(lightcraft_catalog::journal::SNAPSHOT), &format_30).unwrap();
        }
        Older::Deferred => {
            store.files.set(lightcraft_catalog::journal::SNAPSHOT, format_30.into_bytes());
            store.fail.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let session = |store: &SnapshotsFail| {
        let mut s = crate::Session::new();
        if older == Older::Deferred {
            let stores = crate::library::LibraryStores {
                dir: "in-memory".into(),
                catalog: Box::new(store.clone()),
                files: Box::new(lightcraft_catalog::MemStore::new()),
                on_disk: false,
            };
            s.open_library_in(stores, false).unwrap();
        } else {
            s.open_library(&library, false).unwrap();
        }
        if older != Older::No {
            s.metadata_presets = vec![crate::cmd::metadata::MetadataPreset { name: "Place".into(), fields: json!({"countryCode": "FR"}) }];
            s.import_defaults.metadata_preset = Some("Place".into());
        }
        s.media.file_probe =
            Some(Arc::new(|_| Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, file_size: 8, ..Default::default() })));
        s
    };
    let import = |s: &mut crate::Session| {
        let mut job = crate::lightroom_job::LightroomJob::new(s, source.clone(), false).unwrap();
        let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
        let r = crate::lightroom_job::commit_prepared(s, prepared).unwrap().report;
        s.persist().unwrap();
        s.flush_log().unwrap();
        r
    };
    let mut s = session(&store);
    let upgrade_waits = |s: &crate::Session| s.library.as_ref().unwrap().journal().needs_snapshot_for_country_code();
    assert_eq!(upgrade_waits(&s), older == Older::Deferred, "{older:?}: the upgrade is put off only when its snapshot fails");
    if older != Older::No {
        // an edit queued before the import, which the upgrade saves
        library_photo(&mut s, "/elsewhere/other.ARW", |_| {});
        assert!(!s.pending_log.is_empty());
    }
    // (the snapshot can be written again: the import's country codes upgrade the library, saving the queued edit first)
    store.fail.store(false, std::sync::atomic::Ordering::SeqCst);
    let seq_before = s.library.as_ref().unwrap().journal().seq();
    let log_now = || {
        if older == Older::Deferred {
            store.files.files.lock().unwrap().get(lightcraft_catalog::journal::LOG).cloned().unwrap_or_default()
        } else {
            std::fs::read(library.join(lightcraft_catalog::journal::LOG)).unwrap_or_default()
        }
    };
    // (what is on disk now: the queued edit isn't saved yet)
    let records = |log: &[u8]| log.split(|b| *b == b'\n').filter(|r| !r.is_empty()).count();
    let records_before = records(&log_now());
    import(&mut s);
    assert!(!upgrade_waits(&s), "{older:?}: upgraded");
    if older == Older::Deferred {
        assert!(s.library.as_ref().unwrap().journal().seq() > seq_before, "the queued edit was saved during the import");
    }
    // the library's files as the save left them, then its log cut after each record the import saved (the last one
    // lost, the last two…, down to none of them): every cut a crash can leave
    let log = log_now();
    // (an upgrade during the import rewrites the log: then every record of it is the import's or after the snapshot)
    let saved_by_import = records(&log).checked_sub(records_before).filter(|n| *n > 0).unwrap_or(records(&log));
    assert!(saved_by_import > 0, "{older:?}: the import saved records");
    let cut = |bytes: &[u8], lost: usize| {
        let mut body = bytes.strip_suffix(b"\n").unwrap_or(bytes);
        for _ in 0..lost {
            body = &body[..body.iter().rposition(|b| *b == b'\n').unwrap_or(0)];
        }
        let mut cut = body.to_vec();
        if !cut.is_empty() {
            cut.push(b'\n');
        }
        cut
    };
    let files: Vec<(String, Vec<u8>)> = if older == Older::Deferred {
        store.files.files.lock().unwrap().iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    } else {
        let paths: Vec<_> = std::fs::read_dir(&library).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_file()).collect();
        paths.iter().map(|p| (p.to_string_lossy().into_owned(), std::fs::read(p).unwrap())).collect()
    };
    drop(s);
    let is_log = |name: &str| Path::new(name).file_name().is_some_and(|n| n == lightcraft_catalog::journal::LOG);
    for lost in 1..=saved_by_import {
        let crashed = SnapshotsFail::default();
        if older != Older::Deferred {
            // (a fresh copy of the library's folder: an earlier retry rewrote it)
            let _ = std::fs::remove_dir_all(&library);
            std::fs::create_dir_all(&library).unwrap();
        }
        for (name, bytes) in &files {
            let bytes = if is_log(name) { cut(bytes, lost) } else { bytes.clone() };
            if older == Older::Deferred {
                crashed.files.set(name, bytes);
            } else {
                std::fs::write(name, bytes).unwrap();
            }
        }
        let mut s = session(&crashed);
        let r = import(&mut s);
        let p = s.catalog.photos().find(|p| p.file_name == "test.ARW").unwrap();
        assert!(p.develop.light.exposure < 0.0, "{older:?}, {lost} record(s) lost: the catalog's Exposure, not the sidecar's: {r}");
        assert_eq!(r["preservedExistingEdits"], 0, "{older:?}, {lost} record(s) lost: {r}");
        if older != Older::No {
            assert_eq!(p.meta.country_code, "FR", "{r}");
            // (its record comes before the import's: only a cut of every record the save wrote takes it too)
            if lost < saved_by_import {
                assert!(s.catalog.photos().any(|p| p.file_name == "a.ARW"), "{older:?}, {lost} lost: the edit queued before the import was saved");
            }
        }
        drop(s);
    }
    std::fs::remove_dir_all(dir).unwrap();
}
/// Marks `p` as a person's edit made in LightCraft: an edit time and the History step every such edit adds.
fn edited_here(p: &mut Photo) {
    p.edited = Some("before".into());
    p.history.push(lightcraft_catalog::HistoryStep { label: "Edit".into(), settings: p.develop.clone(), start: false, by_no_one: false });
}
/// A library photo at `path`, already committed.
fn library_photo(s: &mut crate::Session, path: &str, edit: impl FnOnce(&mut Photo)) -> PhotoId {
    let id = s.catalog.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: path.into() }, "a.ARW", "ARW", 20, 10, "before");
    p.content_hash = Some("same-bytes".into());
    edit(&mut p);
    s.commit("Add", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}
/// A catalog photo whose file has the same bytes as a library photo in Recently Deleted (or a
/// virtual copy) is a new record of its own: it was counted as imported but landed in Recently
/// Deleted (or became a "copy" of nothing it was copied from), so a large import into a library
/// with a trash went missing photo by photo (#2589).
#[test]
fn a_content_duplicate_of_a_trashed_photo_or_virtual_copy_is_a_new_live_photo() {
    let trashed: fn(&mut Photo) = |p| p.deleted = true;
    let virtual_copy: fn(&mut Photo) = |p| {
        p.copy_of = Some(PhotoId(999));
        p.copy_name = Some("Copy 1".into());
    };
    for (case, edit) in [("trashed", trashed), ("virtual copy", virtual_copy)] {
        let mut s = crate::Session::new();
        let other = library_photo(&mut s, "/elsewhere/a.ARW", |p| {
            edit(p);
            // the other photo's own state, which the new record must not inherit
            let mut d = (*p.develop).clone();
            d.light.shadows = 77.0;
            p.develop = std::sync::Arc::new(d);
            p.edited = Some("earlier".into());
            p.history.push(lightcraft_catalog::HistoryStep {
                label: "Other photo's edit".into(),
                settings: p.develop.clone(),
                start: false,
                by_no_one: false,
            });
            p.versions.push(lightcraft_catalog::Version {
                name: "Other photo's version".into(),
                created: "before".into(),
                settings: p.develop.clone(),
                auto: false,
            });
            p.meta.title = "Other photo's title".into();
            p.meta.keywords = vec!["other-photo".into()];
            p.local_baseline = Some(7);
            // what the bytes determine is shared
            p.meta.camera = "Same Camera".into();
            p.file_size = 4096;
        });
        let mut data = sample();
        data.photos.retain(|p| number(&p.image, "masterImage") == 0);
        let files = crate::import::ImportReport {
            duplicates: vec![crate::import::Duplicate {
                path: "/missing/test.ARW".into(),
                existing: Some(other.0),
                reason: "content",
                existing_deleted: case == "trashed",
                // what the file itself carries
                file: Some(Box::new(crate::import::FileFacts {
                    meta: lightcraft_catalog::Meta { camera: "Same Camera".into(), ..Default::default() },
                    captured: None,
                    orientation: None,
                    stated_orientation: None,
                    sidecar: None,
                    proraw_local_tone: false,
                    camera_detail: None,
                })),
            }],
            ..Default::default()
        };
        let undo0 = s.undo.len();
        let r = apply_prepared(
            &mut s,
            data,
            ApplyPrepared {
                update_existing: false,
                files,
                index: &mut ImportIndex::default(),
                archive_path: None,
                missing_sources: &HashSet::new(),
                undo0,
            },
        )
        .unwrap()
        .report;
        assert_eq!(r["imported"], 1, "{case}: {r}");
        assert_eq!(r["inRecentlyDeleted"], 0, "{case}: {r}");
        let new = s.catalog.photo(PhotoId(r["mapping"]["1"].as_u64().unwrap())).unwrap();
        assert_ne!(new.id, other, "{case}");
        assert!(!new.deleted, "{case}: the new record must not be in Recently Deleted");
        assert_eq!((new.copy_of, new.copy_name.as_deref()), (None, None), "{case}: the new record is no virtual copy");
        assert_ne!(new.imported, "before", "{case}: imported now, not when the other photo was");
        assert_eq!(new.rating, 5, "{case}: the catalog's own metadata applies");
        assert_ne!(new.develop.light.shadows, 77.0, "{case}: no edits from the other photo");
        assert!(new.history.iter().all(|h| h.label != "Other photo's edit"), "{case}: no history from the other photo");
        assert!(new.versions.is_empty(), "{case}: no versions from the other photo");
        assert_ne!(new.meta.title, "Other photo's title", "{case}");
        assert!(!new.meta.keywords.iter().any(|k| k == "other-photo"), "{case}");
        assert_eq!(new.local_baseline, None, "{case}");
        assert_eq!((new.meta.camera.as_str(), new.file_size), ("Same Camera", 4096), "{case}: what the bytes determine is kept");
        assert_eq!(new.content_hash.as_deref(), Some("same-bytes"), "{case}");
        assert_eq!(s.catalog.photo(other).unwrap().deleted, case == "trashed", "{case}: the other photo is left as it was");
    }
}
/// A content duplicate starts from the settings a file import gives a raw (its as-shot white
/// balance and embedded lens corrections), as its file would on its own, before the catalog's
/// settings go on top; not from the generic defaults (#2589).
#[test]
fn a_content_duplicate_raw_starts_from_its_camera_defaults() {
    let mut s = crate::Session::new();
    let other = library_photo(&mut s, "/elsewhere/a.DNG", |p| {
        p.deleted = true;
        p.format = "DNG".into();
        p.kind = lightcraft_catalog::MediaKind::Raw;
        p.as_shot_wb = Some((5200.0, 4.0));
        p.embedded_lens = Some(Box::default());
    });
    let mut data = sample();
    data.photos.retain(|p| number(&p.image, "masterImage") == 0);
    // a catalog row with no develop settings of its own
    data.photos[0].settings.clear();
    let files = crate::import::ImportReport {
        duplicates: vec![crate::import::Duplicate {
            path: "/missing/test.ARW".into(),
            existing: Some(other.0),
            reason: "content",
            existing_deleted: true,
            file: None,
        }],
        ..Default::default()
    };
    let undo0 = s.undo.len();
    let r = apply_prepared(
        &mut s,
        data,
        ApplyPrepared {
            update_existing: false,
            files,
            index: &mut ImportIndex::default(),
            archive_path: None,
            missing_sources: &HashSet::new(),
            undo0,
        },
    )
    .unwrap()
    .report;
    let new = s.catalog.photo(PhotoId(r["mapping"]["1"].as_u64().unwrap())).unwrap();
    assert_eq!(*new.develop, new.camera_defaults(), "{r}");
    assert_eq!((new.develop.wb.temp, new.develop.wb.tint), (5200.0, 4.0), "the file's as-shot white balance");
    assert!(new.develop.optics.lens_profile, "the file's embedded lens corrections are on");
}
/// A content duplicate whose file wasn't read takes the camera's and the lens's maker with the camera and lens from the
/// photo with the same bytes: the camera rule of a profile made for one camera reads which words of the camera are the
/// maker's from it ("NIKON CORPORATION NIKON Z 8" is the Z 8 of the maker "NIKON CORPORATION"). Before, the new record
/// had the camera without its maker.
#[test]
fn an_offline_content_duplicate_keeps_the_camera_and_lens_makers() {
    let mut s = crate::Session::new();
    let other = library_photo(&mut s, "/elsewhere/a.NEF", |p| {
        p.meta.camera = "NIKON CORPORATION NIKON Z 8".into();
        p.meta.make = "NIKON CORPORATION".into();
        p.meta.lens = "NIKKOR Z 50mm f/1.8 S".into();
        p.meta.lens_make = "Nikon".into();
    });
    let mut data = sample();
    data.photos.retain(|p| number(&p.image, "masterImage") == 0);
    let files = crate::import::ImportReport {
        duplicates: vec![crate::import::Duplicate {
            path: "/missing/test.ARW".into(),
            existing: Some(other.0),
            reason: "content",
            existing_deleted: false,
            file: None,
        }],
        ..Default::default()
    };
    let undo0 = s.undo.len();
    let r = apply_prepared(
        &mut s,
        data,
        ApplyPrepared {
            update_existing: false,
            files,
            index: &mut ImportIndex::default(),
            archive_path: None,
            missing_sources: &HashSet::new(),
            undo0,
        },
    )
    .unwrap()
    .report;
    let new = s.catalog.photo(PhotoId(r["mapping"]["1"].as_u64().unwrap())).unwrap();
    assert_ne!(new.id, other);
    assert_eq!(new.meta.camera, "NIKON CORPORATION NIKON Z 8", "{r}");
    assert_eq!(new.meta.make, "NIKON CORPORATION", "the camera's maker comes with the camera");
    assert_eq!(new.meta.lens_make, "Nikon", "the lens's maker comes with the lens");
    assert_eq!(new.meta.camera_name().as_deref(), Some("Nikon Z 8"));
}
/// A content duplicate takes whether its raw carries a gain table map from its own file's probe, not
/// from the photo with the same bytes, which may have been imported before the flag was recorded: its
/// defaults then turn the camera local tone mapping on.
#[test]
fn a_content_duplicate_takes_the_gain_table_map_from_its_own_file() {
    let mut s = crate::Session::new();
    let other = library_photo(&mut s, "/elsewhere/a.DNG", |p| {
        p.format = "DNG".into();
        p.kind = lightcraft_catalog::MediaKind::Raw;
        p.as_shot_wb = Some((5200.0, 4.0));
        // stored before the flag existed
        p.proraw_local_tone = false;
    });
    let mut data = sample();
    data.photos.retain(|p| number(&p.image, "masterImage") == 0);
    data.photos[0].settings.clear();
    let files = crate::import::ImportReport {
        duplicates: vec![crate::import::Duplicate {
            path: "/missing/test.ARW".into(),
            existing: Some(other.0),
            reason: "content",
            existing_deleted: false,
            file: Some(Box::new(crate::import::FileFacts { proraw_local_tone: true, ..Default::default() })),
        }],
        ..Default::default()
    };
    let undo0 = s.undo.len();
    let r = apply_prepared(
        &mut s,
        data,
        ApplyPrepared {
            update_existing: false,
            files,
            index: &mut ImportIndex::default(),
            archive_path: None,
            missing_sources: &HashSet::new(),
            undo0,
        },
    )
    .unwrap()
    .report;
    let new = s.catalog.photo(PhotoId(r["mapping"]["1"].as_u64().unwrap())).unwrap();
    assert!(new.proraw_local_tone, "{r}");
    assert!(new.develop.profile.camera_local_tone, "the new record's defaults: {r}");
    assert!(!s.catalog.photo(other).unwrap().proraw_local_tone, "the other photo is left as it was");
}
/// A content duplicate keeps the metadata its file carries (copyright, rights, creator) and the
/// capture time its file gives it, as a file import of it would, when the catalog doesn't restate
/// them; it reads the file's, not the other photo's, which a person may have edited (#2589).
#[test]
fn a_content_duplicate_keeps_the_rights_metadata_and_capture_time_in_its_file() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-duplicate-rights-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    let source = dir.join("source.lrcat");
    std::fs::write(dir.join("Photos/test.ARW"), b"same bytes").unwrap();
    std::fs::write(&source, native_catalog(&photo_tables((dir.to_str().unwrap(), "")))).unwrap();
    let mut s = crate::Session::new();
    let other = library_photo(&mut s, "/elsewhere/a.ARW", |p| {
        p.deleted = true;
        // edited on the other record after its import
        p.meta.copyright = "Other photo's notice".into();
        p.meta.creator = "Other photo's creator".into();
        p.meta.gps = Some((1.0, 2.0));
        p.captured = Some("1999-12-31T23:00:00".into());
    });
    let file_meta = lightcraft_catalog::Meta {
        camera: "Same Camera".into(),
        copyright: "© Jo Example".into(),
        copyright_status: lightcraft_catalog::CopyrightStatus::Copyrighted,
        usage_terms: "No reuse".into(),
        creator: "Jo Example".into(),
        ..Default::default()
    };
    let probed = file_meta.clone();
    s.media.file_probe = Some(Arc::new(move |_| {
        Ok(crate::media::ProbeInfo {
            format: "ARW".into(),
            width: 20,
            height: 10,
            content_hash: Some("same-bytes".into()),
            meta: probed.clone(),
            captured: Some("2024-05-06T07:08:09".into()),
            ..Default::default()
        })
    }));
    let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source, false).unwrap();
    let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
    let r = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap().report;
    let new = s.catalog.photos().find(|p| p.id != other).unwrap_or_else(|| panic!("no new record: {r}"));
    assert_eq!(new.content_hash.as_deref(), Some("same-bytes"), "{r}");
    assert_eq!(new.rating, 5, "the catalog's own metadata applies: {r}");
    let m = &new.meta;
    assert_eq!(
        (m.copyright.as_str(), m.copyright_status, m.usage_terms.as_str(), m.creator.as_str(), m.camera.as_str()),
        ("© Jo Example", file_meta.copyright_status, "No reuse", "Jo Example", "Same Camera"),
        "the file's own metadata: {r}"
    );
    assert_eq!(m.gps, None, "nothing from the other photo's record");
    // the catalog row has no capture time: the file's, not the other photo's edited one
    assert_eq!(new.captured.as_deref(), Some("2024-05-06T07:08:09"), "{r}");
    std::fs::remove_dir_all(dir).unwrap();
}
/// A content duplicate's XMP sidecar goes into its new record as it does for a file import of it
/// (caption, copyright…) when the catalog doesn't restate them, also when its file has a capture
/// time of its own (#2589).
#[test]
fn a_content_duplicate_keeps_what_its_sidecar_says() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-duplicate-sidecar-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    let source = dir.join("source.lrcat");
    std::fs::write(dir.join("Photos/test.ARW"), b"same bytes").unwrap();
    std::fs::write(
        dir.join("Photos/test.xmp"),
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/">
<dc:description><rdf:Alt><rdf:li xml:lang="x-default">Harbour at dawn</rdf:li></rdf:Alt></dc:description>
<dc:rights><rdf:Alt><rdf:li xml:lang="x-default">© Sidecar Author</rdf:li></rdf:Alt></dc:rights>
</rdf:Description></rdf:RDF></x:xmpmeta>"#,
    )
    .unwrap();
    std::fs::write(&source, native_catalog(&photo_tables((dir.to_str().unwrap(), "")))).unwrap();
    let mut s = crate::Session::new();
    let other = library_photo(&mut s, "/elsewhere/a.ARW", |p| p.meta.caption = "Other photo's caption".into());
    s.media.file_probe = Some(Arc::new(|_| {
        Ok(crate::media::ProbeInfo {
            format: "ARW".into(),
            width: 20,
            height: 10,
            content_hash: Some("same-bytes".into()),
            captured: Some("2024-05-06T07:08:09".into()),
            ..Default::default()
        })
    }));
    let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source, false).unwrap();
    let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
    let r = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap().report;
    let new = s.catalog.photos().find(|p| p.id != other).unwrap_or_else(|| panic!("no new record: {r}"));
    assert_eq!((new.meta.caption.as_str(), new.meta.copyright.as_str()), ("Harbour at dawn", "© Sidecar Author"), "{r}");
    assert_eq!(new.captured.as_deref(), Some("2024-05-06T07:08:09"), "the file's own capture time: {r}");
    std::fs::remove_dir_all(dir).unwrap();
}
/// A file that becomes a content duplicate only after it was prepared (another import added a photo
/// with its bytes while the catalog was read) is turned into one just before the commit
/// (`revalidate_add`); its new record keeps what its sidecar says all the same (#2589).
#[test]
fn a_file_that_turns_out_to_be_a_content_duplicate_at_commit_keeps_what_its_sidecar_says() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-late-duplicate-sidecar-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    let source = dir.join("source.lrcat");
    std::fs::write(dir.join("Photos/test.ARW"), b"same bytes").unwrap();
    std::fs::write(
        dir.join("Photos/test.xmp"),
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/">
<dc:description><rdf:Alt><rdf:li xml:lang="x-default">Harbour at dawn</rdf:li></rdf:Alt></dc:description>
<dc:rights><rdf:Alt><rdf:li xml:lang="x-default">© Sidecar Author</rdf:li></rdf:Alt></dc:rights>
</rdf:Description></rdf:RDF></x:xmpmeta>"#,
    )
    .unwrap();
    std::fs::write(&source, native_catalog(&photo_tables((dir.to_str().unwrap(), "")))).unwrap();
    let mut s = crate::Session::new();
    s.media.file_probe = Some(Arc::new(|_| {
        Ok(crate::media::ProbeInfo {
            format: "ARW".into(),
            width: 20,
            height: 10,
            content_hash: Some("same-bytes".into()),
            captured: Some("2024-05-06T07:08:09".into()),
            ..Default::default()
        })
    }));
    // prepared while the library has no photo with the file's bytes: the file is ready to add
    let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source, false).unwrap();
    let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
    // then a photo with the same bytes arrives before the commit (the library is still the one
    // the job was prepared for: the commit checks its identity, not its photos)
    let other = library_photo(&mut s, "/elsewhere/a.ARW", |p| p.meta.caption = "Other photo's caption".into());
    let r = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap().report;
    assert_eq!(s.catalog.photos().count(), 2, "{r}");
    let new = s.catalog.photos().find(|p| p.id != other).unwrap_or_else(|| panic!("no new record: {r}"));
    assert_eq!((new.meta.caption.as_str(), new.meta.copyright.as_str()), ("Harbour at dawn", "© Sidecar Author"), "{r}");
    assert_eq!(s.catalog.photo(other).unwrap().meta.caption, "Other photo's caption", "{r}");
    std::fs::remove_dir_all(dir).unwrap();
}
/// A content duplicate's sidecar regions drawn on its photo as stored (its stored size as
/// `AppliedToDimensions`, no `mwg-rs:Rotation`) land on the upright photo, turned by its file's own
/// orientation as a file import of it turns them (#2674): the record's size is its file's upright one,
/// and the catalog's orientation is a develop rotation on top of it (#2589).
#[test]
fn a_content_duplicates_sidecar_regions_are_turned_by_its_files_orientation() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-duplicate-regions-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    let source = dir.join("source.lrcat");
    std::fs::write(dir.join("Photos/test.ARW"), b"same bytes").unwrap();
    std::fs::write(
        dir.join("Photos/test.xmp"),
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/"
  xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#" xmlns:stDim="http://ns.adobe.com/xap/1.0/sType/Dimensions#">
<mwg-rs:Regions rdf:parseType="Resource">
<mwg-rs:AppliedToDimensions rdf:parseType="Resource" stDim:w="32" stDim:h="24" stDim:unit="pixel"/>
<mwg-rs:RegionList><rdf:Bag><rdf:li rdf:parseType="Resource" mwg-rs:Name="Hannah" mwg-rs:Type="Face">
<mwg-rs:Area rdf:parseType="Resource" stArea:x="0.25" stArea:y="0.4" stArea:w="0.1" stArea:h="0.15" stArea:unit="normalized"/>
</rdf:li></rdf:Bag></mwg-rs:RegionList>
</mwg-rs:Regions>
</rdf:Description></rdf:RDF></x:xmpmeta>"#,
    )
    .unwrap();
    std::fs::write(&source, native_catalog(&photo_tables((dir.to_str().unwrap(), "")))).unwrap();
    let mut s = crate::Session::new();
    // stored 32 × 24, a quarter turn clockwise upright: 24 × 32 (the size the new record takes)
    let other = library_photo(&mut s, "/elsewhere/a.ARW", |p| (p.width, p.height) = (24, 32));
    s.media.file_probe = Some(Arc::new(|_| {
        Ok(crate::media::ProbeInfo {
            format: "ARW".into(),
            width: 24,
            height: 32,
            content_hash: Some("same-bytes".into()),
            captured: Some("2024-05-06T07:08:09".into()),
            orientation: Some(lightcraft_geom::Orientation::Rotate90),
            ..Default::default()
        })
    }));
    let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source, false).unwrap();
    let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
    let r = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap().report;
    let new = s.catalog.photos().find(|p| p.id != other).unwrap_or_else(|| panic!("no new record: {r}"));
    assert_eq!(new.meta.regions.len(), 1, "{r}");
    let b = new.meta.regions[0].rect;
    let got = [b.x0, b.y0, b.x1, b.y1];
    assert!(
        got.iter().zip([0.525, 0.2, 0.675, 0.3]).all(|(g, w)| (g - w).abs() < 1e-9),
        "the box is where the photo as stored had the face: {got:?}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}
/// Only the Lightroom import reads a content duplicate's XMP sidecar: any other import skips the
/// duplicate without looking its sidecar up (#2954), so the same file beside the same sidecar
/// reaches the report with no sidecar unless the import makes a record of it (#2589).
#[test]
fn only_an_import_that_makes_a_record_of_a_content_duplicate_reads_its_sidecar() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-duplicate-skip-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("test.ARW");
    std::fs::write(&file, b"same bytes").unwrap();
    std::fs::write(
        dir.join("test.xmp"),
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/">
<dc:description><rdf:Alt><rdf:li xml:lang="x-default">Harbour at dawn</rdf:li></rdf:Alt></dc:description>
</rdf:Description></rdf:RDF></x:xmpmeta>"#,
    )
    .unwrap();
    let paths = [file.to_string_lossy().into_owned()];
    for read_duplicates in [false, true] {
        let mut s = crate::Session::new();
        let other = library_photo(&mut s, "/elsewhere/a.ARW", |p| p.meta.caption = "Other photo's caption".into());
        s.media.file_probe =
            Some(Arc::new(|_| Ok(crate::media::ProbeInfo { format: "ARW".into(), content_hash: Some("same-bytes".into()), ..Default::default() })));
        let opts = crate::import::ImportOptions { read_duplicates, ..Default::default() };
        let r = crate::import::import_with(&mut s, &paths, &opts).unwrap();
        assert!(r.imported.is_empty() && s.catalog.photos().count() == 1, "{read_duplicates}: {r:?}");
        let [d] = r.duplicates.as_slice() else { panic!("{read_duplicates}: {r:?}") };
        assert_eq!((d.reason, d.existing), ("content", Some(other.0)), "{read_duplicates}");
        let caption = d.file.as_ref().and_then(|f| f.sidecar.as_ref()).and_then(|sc| sc.caption.clone());
        if read_duplicates {
            assert_eq!(caption.as_deref(), Some("Harbour at dawn"), "the Lightroom import reads it: {r:?}");
        } else {
            assert_eq!(caption, None, "a skipped duplicate's sidecar isn't looked up: {r:?}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}
/// A catalog photo matched (by path) to a library photo in Recently Deleted leaves it there, as
/// the import was set up to do (a Lightroom import doesn't restore, see `OnDeleted`), and the report
/// counts it so the photos don't go missing unexplained (#2589). A new virtual copy of it is
/// imported, not trashed with its master.
#[test]
fn a_catalog_photo_matching_a_trashed_record_stays_there_and_is_counted() {
    let mut s = crate::Session::new();
    let trashed = library_photo(&mut s, "/missing/test.ARW", |p| {
        p.deleted = true;
        p.deleted_at = Some("2026-03-01T10:00:00".into());
    });
    let r = apply(&mut s, sample(), false).unwrap();
    assert_eq!(r["mapping"]["1"], trashed.0, "{r}");
    assert_eq!(s.catalog.photo(trashed).unwrap().deleted_at.as_deref(), Some("2026-03-01T10:00:00"), "not deleted again");
    assert!(s.catalog.photo(trashed).unwrap().deleted, "the photo stays in Recently Deleted");
    assert_eq!(r["inRecentlyDeleted"], 1, "{r}");
    let copy = s.catalog.photos().find(|p| p.copy_of == Some(trashed)).unwrap();
    assert!(!copy.deleted, "the new virtual copy is imported, not trashed");
    assert_eq!(copy.deleted_at, None, "nor dated as trashed");
    assert_eq!(r["imported"], 1, "only the copy was added: {r}");
}
/// Importing the catalog again after its master and virtual copy were both moved to Recently
/// Deleted matches each through the import index: each is counted once, and neither is restored.
#[test]
fn a_reimport_counts_each_trashed_match_once() {
    let mut s = crate::Session::new();
    // one import index across both imports, as a library on disk keeps in Interop/
    let mut index = ImportIndex::default();
    let mut import = |s: &mut crate::Session| {
        let undo0 = s.undo.len();
        apply_prepared(
            s,
            sample(),
            ApplyPrepared {
                update_existing: false,
                files: Default::default(),
                index: &mut index,
                archive_path: None,
                missing_sources: &HashSet::new(),
                undo0,
            },
        )
        .unwrap()
        .report
    };
    let first = import(&mut s);
    let ids: Vec<PhotoId> = ["1", "2"].iter().map(|k| PhotoId(first["mapping"][k].as_u64().unwrap())).collect();
    for id in &ids {
        s.commit("Delete", Op::SetDeleted { id: *id, deleted: true, deleted_at: None }).unwrap();
    }
    let r = import(&mut s);
    assert_eq!(r["mapping"], first["mapping"], "{r}");
    assert_eq!(r["inRecentlyDeleted"], 2, "{r}");
    assert_eq!(r["imported"], 0, "{r}");
    assert!(ids.iter().all(|id| s.catalog.photo(*id).unwrap().deleted));
}
/// The import report's warnings about `album`.
fn warnings_naming(r: &Value, album: &str) -> Vec<String> {
    r["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).filter(|w| w.starts_with(&format!("{album}:"))).map(String::from).collect()
}
fn album_named<'a>(s: &'a crate::Session, name: &str) -> &'a lightcraft_catalog::Album {
    s.catalog.albums().find(|a| a.name == name).unwrap_or_else(|| panic!("no album {name}"))
}
/// A LightCraft album nests only in a folder. A collection Lightroom keeps inside a plain collection used to fail the
/// whole batch with "parent must be an existing folder", taking every album with it (#2165, #2532).
#[test]
fn a_collection_inside_a_plain_collection_joins_the_set_above_it() {
    let mut s = crate::Session::new();
    let mut data = sample();
    data.collections.push(row(json!({"id_local":11,"parent":10,"name":"Picks","creationId":"com.adobe.ag.library.collection"})));
    data.members.push(row(json!({"collection":11,"image":1,"positionInCollection":"a"})));
    let r = apply(&mut s, data, false).unwrap();
    assert_eq!(r["collections"], 3);
    assert_eq!(s.catalog.photos().count(), 2);
    let travel = album_named(&s, "Travel").id;
    assert_eq!(album_named(&s, "Keepers").parent, Some(travel));
    assert_eq!(album_named(&s, "Keepers").photos.len(), 2);
    assert_eq!(album_named(&s, "Picks").parent, Some(travel));
    assert_eq!(album_named(&s, "Picks").photos.len(), 1);
    let w = warnings_naming(&r, "Picks");
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(w[0].contains("Keepers") && w[0].contains("into “Travel”"), "{w:?}");
    assert!(warnings_naming(&r, "Keepers").is_empty());
}
/// Lightroom Classic saves a print, book, slideshow or web gallery inside a collection; with no set above it, the
/// creation lands at the top level.
#[test]
fn a_creation_saved_inside_a_top_level_collection_lands_at_the_top_level() {
    let mut s = crate::Session::new();
    let mut data = sample();
    data.collections.push(row(json!({"id_local":12,"name":"Loose","creationId":"com.adobe.ag.library.collection"})));
    data.collections.push(row(json!({"id_local":13,"parent":12,"name":"Poster","creationId":"com.adobe.ag.print"})));
    data.collections.push(row(json!({"id_local":14,"parent":10,"name":"Album Book","creationId":"com.adobe.ag.layout.book"})));
    data.members.push(row(json!({"collection":13,"image":1,"positionInCollection":"a"})));
    let r = apply(&mut s, data, false).unwrap();
    assert_eq!(r["collections"], 5);
    let poster = album_named(&s, "Poster");
    assert_eq!((poster.parent, poster.folder, poster.photos.len()), (None, false, 1));
    assert_eq!(album_named(&s, "Album Book").parent, Some(album_named(&s, "Travel").id));
    let w = warnings_naming(&r, "Poster");
    assert!(w.len() == 1 && w[0].contains("Loose") && w[0].contains("at the top level"), "{w:?}");
    assert_eq!(warnings_naming(&r, "Album Book").len(), 1);
    assert_eq!(album_named(&s, "Keepers").photos.len(), 2);
}
/// A parent that's gone from the catalog or system-only (Quick Collection, an unsaved print…) isn't imported; the
/// album lands at the top level, and the report says why it isn't where Lightroom had it.
#[test]
fn a_collection_whose_parent_is_missing_or_system_only_lands_at_the_top_level_with_a_warning() {
    let mut s = crate::Session::new();
    let mut data = sample();
    data.collections.push(row(json!({"id_local":11,"parent":99,"name":"Orphan","creationId":"com.adobe.ag.library.collection"})));
    data.collections.push(row(json!({"id_local":5,"name":"quick collection","creationId":"com.adobe.ag.library.collection","systemOnly":1})));
    data.collections.push(row(json!({"id_local":12,"parent":5,"name":"Stray","creationId":"com.adobe.ag.print"})));
    let r = apply(&mut s, data, false).unwrap();
    assert_eq!(r["collections"], 4);
    assert_eq!(album_named(&s, "Orphan").parent, None);
    assert_eq!(album_named(&s, "Stray").parent, None);
    assert!(s.catalog.albums().all(|a| a.name != "quick collection"));
    let w = warnings_naming(&r, "Orphan");
    assert!(w.len() == 1 && w[0].contains("isn't in the catalog"), "{w:?}");
    let w = warnings_naming(&r, "Stray");
    assert!(w.len() == 1 && w[0].contains("quick collection") && w[0].contains("at the top level"), "{w:?}");
    assert_eq!(album_named(&s, "Keepers").parent, Some(album_named(&s, "Travel").id));
}
/// Imports `data` keeping `index` between imports, as a library on disk does.
fn import_indexed(s: &mut crate::Session, data: CatalogImport, index: &mut ImportIndex) -> crate::Result<Value> {
    let undo0 = s.undo.len();
    let missing_sources = HashSet::new();
    let context =
        ApplyPrepared { update_existing: false, files: Default::default(), index, archive_path: None, missing_sources: &missing_sources, undo0 };
    apply_prepared(s, data, context).map(|applied| applied.report)
}
/// The sample with “Picks”, a collection Lightroom keeps inside the plain collection “Keepers”.
fn with_picks() -> CatalogImport {
    let mut data = sample();
    data.collections.push(row(json!({"id_local":11,"parent":10,"name":"Picks","creationId":"com.adobe.ag.library.collection"})));
    data.members.push(row(json!({"collection":11,"image":1,"positionInCollection":"a"})));
    data
}
/// Importing the catalog again finds the moved album where the first import put it, adds nothing twice and doesn't
/// warn again: the album is already in the library.
#[test]
fn a_relocated_collection_keeps_its_place_on_reimport_without_duplicates_or_a_second_warning() {
    let mut s = crate::Session::new();
    let mut index = ImportIndex::default();
    let first = import_indexed(&mut s, with_picks(), &mut index).unwrap();
    assert_eq!(warnings_naming(&first, "Picks").len(), 1);
    let second = import_indexed(&mut s, with_picks(), &mut index).unwrap();
    assert_eq!(second["collections"], 3);
    assert_eq!(s.catalog.albums().count(), 3);
    assert_eq!(album_named(&s, "Picks").parent, Some(album_named(&s, "Travel").id));
    assert_eq!(album_named(&s, "Picks").photos.len(), 1);
    assert_eq!(album_named(&s, "Keepers").photos.len(), 2);
    assert!(warnings_naming(&second, "Picks").is_empty(), "{second}");
}
/// Albums the user moved after an import stay where the user put them when the catalog is imported again.
#[test]
fn an_album_the_user_moved_keeps_its_place_on_reimport() {
    let mut s = crate::Session::new();
    let mut index = ImportIndex::default();
    import_indexed(&mut s, with_picks(), &mut index).unwrap();
    for name in ["Picks", "Keepers"] {
        let id = album_named(&s, name).id;
        s.commit("Move Album", Op::MoveAlbum { id, parent: None }).unwrap();
    }
    let r = import_indexed(&mut s, with_picks(), &mut index).unwrap();
    assert_eq!(s.catalog.albums().count(), 3);
    assert_eq!(album_named(&s, "Picks").parent, None);
    assert_eq!(album_named(&s, "Keepers").parent, None);
    assert!(warnings_naming(&r, "Picks").is_empty() && warnings_naming(&r, "Keepers").is_empty(), "{r}");
}
/// A collection new since the last import goes into the set's album, and the warning names that album as the
/// library calls it now, not by its Lightroom name.
#[test]
fn a_relocation_warning_names_the_set_as_the_user_renamed_it() {
    let mut s = crate::Session::new();
    let mut index = ImportIndex::default();
    import_indexed(&mut s, sample(), &mut index).unwrap();
    let travel = album_named(&s, "Travel").id;
    s.commit("Rename Album", Op::RenameAlbum { id: travel, name: "Trips".into() }).unwrap();
    let r = import_indexed(&mut s, with_picks(), &mut index).unwrap();
    assert_eq!(album_named(&s, "Picks").parent, Some(travel));
    let w = warnings_naming(&r, "Picks");
    assert!(w.len() == 1 && w[0].contains("inside “Keepers”") && w[0].ends_with("imported into “Trips” (Lightroom collection 11)"), "{w:?}");
}
/// The album an earlier import made for a Lightroom set may no longer be a folder (here: an index that names a plain
/// album). A collection in that set lands at the top level, and the warning says why without calling the set
/// something it isn't.
#[test]
fn a_set_whose_album_is_not_a_folder_puts_its_collections_at_the_top_level() {
    let mut s = crate::Session::new();
    let plain = s.catalog.alloc_album_id();
    s.commit("New Album", Op::AddAlbum { album: Album::new(plain, "Travel picks") }).unwrap();
    let mut index = ImportIndex::default();
    index.collections.insert(format!("{}:9", key("test.lrcat")), plain.0);
    let r = import_indexed(&mut s, sample(), &mut index).unwrap();
    assert_eq!(s.catalog.albums().count(), 2);
    assert!(!s.catalog.album(plain).unwrap().folder);
    let keepers = album_named(&s, "Keepers");
    assert_eq!((keepers.parent, keepers.photos.len()), (None, 2));
    let w = warnings_naming(&r, "Keepers");
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(w[0].contains("“Travel” is the album “Travel picks”") && w[0].contains("isn't a folder"), "{w:?}");
    assert!(!w[0].contains("isn't a collection set") && w[0].ends_with("at the top level (Lightroom collection 10)"), "{w:?}");
}
/// Only the outermost set inside a plain collection moves; the sets and creations inside it keep their places.
#[test]
fn sets_nested_under_a_plain_collection_keep_their_own_nesting() {
    let mut s = crate::Session::new();
    let mut data = sample();
    data.collections.push(row(json!({"id_local":12,"name":"Loose","creationId":"com.adobe.ag.library.collection"})));
    data.collections.push(row(json!({"id_local":13,"parent":12,"name":"Outer","creationId":"com.adobe.ag.library.group"})));
    data.collections.push(row(json!({"id_local":14,"parent":13,"name":"Inner","creationId":"com.adobe.ag.library.group"})));
    data.collections.push(row(json!({"id_local":15,"parent":14,"name":"Poster","creationId":"com.adobe.ag.print"})));
    data.members.push(row(json!({"collection":15,"image":1,"positionInCollection":"a"})));
    let r = apply(&mut s, data, false).unwrap();
    assert_eq!(r["collections"], 6);
    let outer = album_named(&s, "Outer");
    assert_eq!((outer.parent, outer.folder), (None, true));
    let inner = album_named(&s, "Inner");
    assert_eq!((inner.parent, inner.folder), (Some(outer.id), true));
    assert_eq!(album_named(&s, "Poster").parent, Some(inner.id));
    assert_eq!(album_named(&s, "Poster").photos.len(), 1);
    let w = warnings_naming(&r, "Outer");
    assert!(w.len() == 1 && w[0].contains("inside “Loose”") && w[0].ends_with("at the top level (Lightroom collection 13)"), "{w:?}");
    assert!(warnings_naming(&r, "Inner").is_empty() && warnings_naming(&r, "Poster").is_empty(), "{r}");
}
/// The album counter saturates: one at its end hands every collection the same id. The second collection used to be
/// dropped without a word while the report counted it; the import now stops and names it.
#[test]
fn an_exhausted_album_counter_stops_the_import_naming_the_collection() {
    let mut s = crate::Session::new();
    s.commit("New Album", Op::AddAlbum { album: Album::new(lightcraft_catalog::AlbumId(u64::MAX - 1), "Last") }).unwrap();
    let err = apply(&mut s, sample(), false).unwrap_err().to_string();
    assert!(err.contains("“Keepers”") && err.contains("no unused album id"), "{err}");
    assert_eq!(s.catalog.albums().count(), 1);
    assert!(s.catalog.is_empty());
}
/// A collection listed twice imports once. A different collection under the same Lightroom id used to stop the import;
/// like any bad record it now costs only itself (#1588): it is left out with a warning naming both, and its photos go
/// to the first.
#[test]
fn a_collection_listed_twice_imports_once_and_a_conflicting_one_is_skipped_with_a_warning() {
    let mut s = crate::Session::new();
    let mut data = sample();
    data.collections.push(data.collections[1].clone());
    let r = apply(&mut s, data, false).unwrap();
    assert_eq!(r["collections"], 2);
    assert_eq!(s.catalog.albums().filter(|a| a.name == "Keepers").count(), 1);
    assert_eq!(album_named(&s, "Keepers").photos.len(), 2);
    assert_eq!(r["warnings"], json!([]), "an exact repeat drops quietly");

    let mut s = crate::Session::new();
    let mut data = sample();
    // shallower than the first, so a depth-ordered pass would meet it first
    data.collections.push(row(json!({"id_local":10,"parent":0,"name":"Rejects","creationId":"collection"})));
    let r = apply(&mut s, data, false).unwrap();
    assert_eq!(r["photos"], 2, "{r}");
    assert_eq!(r["collections"], 2, "{r}");
    assert!(s.catalog.albums().all(|a| a.name != "Rejects"));
    let keepers = album_named(&s, "Keepers");
    assert_eq!(keepers.photos.len(), 2);
    assert!(keepers.parent.is_some(), "the first row's place is kept");
    assert_eq!(
        r["warnings"],
        json!(["collection “Rejects”: not imported, it has the id of collection “Keepers”; the photos listed under that id go to “Keepers”"])
    );
    assert_eq!(s.undo.len(), 1);
}
/// A collection member whose `collection` is missing, NULL, text or a fraction names no collection. It used to read as
/// collection 0 (and 11.5 as 11), so the collection with that id took in photos that aren't its own; now such members
/// join no album, with one warning. A whole number stored as a REAL (11.0) still names its collection.
#[test]
fn a_member_whose_collection_is_not_a_whole_number_joins_no_album() {
    let mut s = crate::Session::new();
    let mut data = sample();
    data.collections.push(row(json!({"id_local":0,"name":"Zero","creationId":"collection"})));
    data.collections.push(row(json!({"id_local":11,"name":"Eleven","creationId":"collection"})));
    data.members.extend([
        row(json!({"collection":0,"image":1,"positionInCollection":"a"})),
        row(json!({"collection":11,"image":2,"positionInCollection":"a"})),
        row(json!({"collection":11.0,"image":1,"positionInCollection":"b"})),
        row(json!({"collection":null,"image":2,"positionInCollection":"c"})),
        row(json!({"collection":"x","image":2,"positionInCollection":"d"})),
        row(json!({"image":2,"positionInCollection":"e"})),
        row(json!({"collection":11.5,"image":1,"positionInCollection":"f"})),
    ]);
    let r = apply(&mut s, data, false).unwrap();
    let id = |source: &str| PhotoId(r["mapping"][source].as_u64().unwrap());
    assert_eq!(album_named(&s, "Zero").photos, [id("1")], "{r}");
    assert_eq!(album_named(&s, "Eleven").photos, [id("2"), id("1")], "{r}");
    assert_eq!(album_named(&s, "Keepers").photos, [id("2"), id("1")], "{r}");
    assert_eq!(r["warnings"], json!(["AgLibraryCollectionImage: 4 records added to no album; their collection is not a collection id"]));
}
/// A collection left out for sharing collection 0's id says the photos under that id go to the first only when a
/// member names it: a member whose `collection` is NULL is not one of them.
#[test]
fn a_member_naming_no_collection_is_not_listed_under_id_0() {
    let mut s = crate::Session::new();
    let mut data = sample();
    data.collections.push(row(json!({"id_local":0,"name":"Zero","creationId":"collection"})));
    data.collections.push(row(json!({"id_local":0,"name":"Also zero","creationId":"collection"})));
    data.members.push(row(json!({"collection":null,"image":1,"positionInCollection":"a"})));
    let r = apply(&mut s, data, false).unwrap();
    assert!(album_named(&s, "Zero").photos.is_empty(), "{r}");
    assert_eq!(
        r["warnings"],
        json!([
            "collection “Also zero”: not imported, it has the id of collection “Zero”",
            "AgLibraryCollectionImage: 1 record added to no album; its collection is not a collection id"
        ])
    );
}
/// The search for the nearest set ends on a parent loop that got past `validate` (A in B in A, a collection in
/// itself) and on a chain of plain collections deeper than 64: the album goes to the top level, flagged as moved.
#[test]
fn the_nearest_set_search_ends_on_a_parent_loop_or_a_deep_chain() {
    let plain = |id: i64, parent: i64| row(json!({"id_local":id,"parent":parent,"name":format!("C{id}"),"creationId":"collection"}));
    let (a, b, own) = (plain(1, 2), plain(2, 1), plain(3, 3));
    let child = plain(4, 1);
    let collections: HashMap<i64, &Row> = [(1, &a), (2, &b), (3, &own), (4, &child)].into_iter().collect();
    let no_sets = HashSet::new();
    for c in [&a, &b, &own, &child] {
        assert_eq!(collection_parent(c, &collections, &no_sets), (None, true), "{c:?}");
    }
    // a set in the loop is still found
    assert_eq!(collection_parent(&child, &collections, &HashSet::from([2])), (Some(2), true));
    let chain: Vec<Row> = (100..200).map(|id| plain(id, if id == 100 { 0 } else { id - 1 })).collect();
    let collections: HashMap<i64, &Row> = chain.iter().map(|r| (number(r, "id_local"), r)).collect();
    assert_eq!(collection_parent(&chain[99], &collections, &no_sets), (None, true));
}
/// A damaged index that names one existing album for two collections gives the second an album of its own rather
/// than merging its photos into the first's.
#[test]
fn an_index_naming_one_album_for_two_collections_gives_the_second_its_own() {
    let mut s = crate::Session::new();
    let old = s.catalog.alloc_album_id();
    s.commit("New Album", Op::AddAlbum { album: Album::new(old, "Old") }).unwrap();
    let mut index = ImportIndex::default();
    for lr in [10, 11] {
        index.collections.insert(format!("{}:{lr}", key("test.lrcat")), old.0);
    }
    let r = import_indexed(&mut s, with_picks(), &mut index).unwrap();
    assert_eq!(r["collections"], 3);
    assert_eq!(s.catalog.album(old).unwrap().photos.len(), 2, "Keepers merges into the album the index names");
    let picks = album_named(&s, "Picks");
    assert_ne!(picks.id, old);
    assert_eq!(picks.photos.len(), 1);
}
/// A photo browsed and edited in Local was there before the import that promotes it: its edits count as kept.
#[test]
fn a_promoted_local_photo_reports_its_preserved_edit() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-promoted-edit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
    let tables = one_row(photo_tables((dir.to_str().unwrap(), "")));
    let source = dir.join("source.lrcat");
    std::fs::write(&source, native_catalog_rows(&tables, None)).unwrap();
    let path = read(&source).unwrap().photos[0].path.clone();
    let mut s = crate::Session::new();
    s.media.file_probe =
        Some(Arc::new(|_| Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, file_size: 8, ..Default::default() })));
    let mut browse = crate::import::ImportJob::new(&mut s, crate::import::ImportOptions { local: true, ..Default::default() }).unwrap();
    let browsed = browse.prepare_files(vec![path], &AtomicBool::new(false));
    let id = PhotoId(crate::import::commit_prepared(&mut s, &browse.opts, browse.now(), browsed).unwrap().imported[0]);
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.light.exposure = 0.5;
    s.set_develop(id, d, "Personal edit").unwrap();
    let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source, false).unwrap();
    let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
    let r = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap().report;
    assert_eq!(r["mapping"]["1"].as_u64(), Some(id.0), "{r}");
    let p = s.catalog.photo(id).unwrap();
    assert!(!p.local, "the Local record joins the library: {r}");
    assert_eq!(p.develop.light.exposure, 0.5, "{r}");
    assert_eq!(r["preservedExistingEdits"], 1, "{r}");
    std::fs::remove_dir_all(dir).unwrap();
}
/// Issue #3434 (AC-4): a photo browsed in Local and not changed since holds only what browsing read from its file's
/// XMP sidecar, so the catalog's develop settings replace it and no edit is counted as kept, whether the import
/// promotes it (its original is there) or finds its Local record with the original gone.
#[test]
fn an_untouched_browsed_photo_takes_the_catalog_develop_over_its_sidecars() {
    use SqlValue::{Integer as I, Null as N, Text as T};
    for offline in [false, true] {
        let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-3434-browsed-{offline}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Photos")).unwrap();
        std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
        std::fs::write(
            dir.join("Photos/test.xmp"),
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="+1.00"/>
</rdf:RDF></x:xmpmeta>"#,
        )
        .unwrap();
        let mut tables = one_row(photo_tables((dir.to_str().unwrap(), "")));
        tables.push((
            "Adobe_imageDevelopSettings",
            "id_local INTEGER PRIMARY KEY, image, text, hasDevelopAdjustmentsEx",
            vec![vec![N, I(1), T("s = { Exposure2012 = -0.5 }".into()), I(1)]],
        ));
        let source = dir.join("source.lrcat");
        std::fs::write(&source, native_catalog_rows(&tables, None)).unwrap();
        let path = read(&source).unwrap().photos[0].path.clone();
        let mut s = crate::Session::new();
        s.media.file_probe =
            Some(Arc::new(|_| Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, file_size: 8, ..Default::default() })));
        let mut browse = crate::import::ImportJob::new(&mut s, crate::import::ImportOptions { local: true, ..Default::default() }).unwrap();
        let browsed = browse.prepare_files(vec![path], &AtomicBool::new(false));
        let id = PhotoId(crate::import::commit_prepared(&mut s, &browse.opts, browse.now(), browsed).unwrap().imported[0]);
        assert!(s.catalog.photo(id).unwrap().develop.light.exposure > 0.0, "offline {offline}: browsing read the sidecar");
        if offline {
            std::fs::remove_dir_all(dir.join("Photos")).unwrap();
        }
        let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source, false).unwrap();
        let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
        let r = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap().report;
        assert_eq!(r["mapping"]["1"].as_u64(), Some(id.0), "offline {offline}: {r}");
        let p = s.catalog.photo(id).unwrap();
        assert!(!p.local, "offline {offline}: the Local record joins the library: {r}");
        assert!(p.develop.light.exposure < 0.0, "offline {offline}: the catalog's Exposure, not the sidecar's: {r}");
        assert_eq!(r["preservedExistingEdits"], 0, "offline {offline}: {r}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
/// A photo browsed in Local and edited after browsing has edits made in the library, even when its original is
/// offline at import, so the import doesn't promote it: they are kept over the catalog's settings and counted once.
#[test]
fn an_edited_browsed_photo_with_its_original_offline_keeps_its_edit() {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-3434-offline-edit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
    let mut tables = one_row(photo_tables((dir.to_str().unwrap(), "")));
    tables.push((
        "Adobe_imageDevelopSettings",
        "id_local INTEGER PRIMARY KEY, image, text, hasDevelopAdjustmentsEx",
        vec![vec![N, I(1), T("s = { Exposure2012 = -0.5 }".into()), I(1)]],
    ));
    let source = dir.join("source.lrcat");
    std::fs::write(&source, native_catalog_rows(&tables, None)).unwrap();
    let path = read(&source).unwrap().photos[0].path.clone();
    let mut s = crate::Session::new();
    s.media.file_probe =
        Some(Arc::new(|_| Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, file_size: 8, ..Default::default() })));
    let mut browse = crate::import::ImportJob::new(&mut s, crate::import::ImportOptions { local: true, ..Default::default() }).unwrap();
    let browsed = browse.prepare_files(vec![path], &AtomicBool::new(false));
    let id = PhotoId(crate::import::commit_prepared(&mut s, &browse.opts, browse.now(), browsed).unwrap().imported[0]);
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.light.exposure = 0.5;
    s.set_develop(id, d, "Personal edit").unwrap();
    std::fs::remove_dir_all(dir.join("Photos")).unwrap();
    let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source, false).unwrap();
    let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
    let r = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap().report;
    assert_eq!(r["mapping"]["1"].as_u64(), Some(id.0), "{r}");
    assert!(s.catalog.photo(id).unwrap().develop.light.exposure > 0.0, "the edit, not the catalog's Exposure: {r}");
    assert_eq!(r["preservedExistingEdits"], 1, "{r}");
    std::fs::remove_dir_all(dir).unwrap();
}
/// Two catalog rows that resolve to one library photo keep its edits once, so the report counts one photo.
#[test]
fn two_rows_for_one_edited_photo_report_one_preserved_edit() {
    let mut s = crate::Session::new();
    let data = sample();
    apply(&mut s, data.clone(), false).unwrap();
    let id = s.catalog.photos().find(|p| p.copy_of.is_none()).unwrap().id;
    s.set_develop(id, lightcraft_develop::DevelopSettings::default(), "Personal edit").unwrap();
    let mut again = data;
    again.photos.retain(|p| number(&p.image, "masterImage") == 0);
    let mut twin = again.photos[0].clone();
    twin.source_id = 3;
    twin.uuid = "test-twin".into();
    twin.image = row(json!({"id_local":3,"rating":5,"pick":1,"fileFormat":"ARW","fileWidth":20,"fileHeight":10}));
    again.photos.push(twin);
    let r = apply(&mut s, again, false).unwrap();
    assert_eq!(r["preservedExistingEdits"], 1);
}
#[test]
fn preserves_existing_edits_and_rejects_invalid_structure_before_mutation() {
    let mut s = crate::Session::new();
    let data = sample();
    apply(&mut s, data.clone(), false).unwrap();
    let id = s.catalog.photos().find(|p| p.copy_of.is_none()).unwrap().id;
    s.set_develop(id, lightcraft_develop::DevelopSettings::default(), "Personal edit").unwrap();
    let r = apply(&mut s, data.clone(), false).unwrap();
    assert!(r["preservedExistingEdits"].as_u64().unwrap() > 0);
    assert_eq!(s.catalog.photo(id).unwrap().develop.light.exposure, 0.0);
    let before = s.catalog.to_snapshot();
    let mut cyclic = data;
    cyclic.collections[0].insert("parent".into(), json!(10));
    assert!(apply(&mut s, cyclic, false).is_err());
    assert_eq!(s.catalog.to_snapshot(), before);
    assert!(
        mapped_settings(
            &format!("{}0{}", "{".repeat(1000), "}".repeat(1000)),
            crate::crs::Target::RawAbsolute,
            1.0,
            frame(Orientation::Normal, 1.5),
            Orientation::Normal
        )
        .is_err()
    );
}
#[test]
fn compressed_xmp_is_bounded_and_settings_are_data_only() {
    let packet = b"<x:xmpmeta>example</x:xmpmeta>";
    let mut encoded = (packet.len() as u32).to_be_bytes().to_vec();
    encoded.extend(miniz_oxide::deflate::compress_to_vec_zlib(packet, 6));
    assert_eq!(xmp(Some(&json!(encoded))).unwrap(), String::from_utf8_lossy(packet));
    encoded[0] = 0xff;
    assert!(xmp(Some(&json!(encoded))).is_err());
    let MappedSettings { partial, .. } = mapped_settings(
        "s = { Exposure2012 = 0.75, ToneCurvePV2012 = {0,0,128,150,255,255} }",
        crate::crs::Target::RawAbsolute,
        1.5,
        frame(Orientation::Normal, 1.5),
        Orientation::Normal,
    )
    .unwrap();
    assert_eq!(partial["light"]["exposure"], 0.75);
}

#[test]
fn custom_white_balance_on_relative_wb_raws_is_not_read_as_kelvin() {
    // Issue #510: a catalog keeps no as-shot white for Custom photos, so on a raw developed
    // relative to its as-shot look the edit stays As Shot and is reported; a DNG keeps the Kelvin
    let settings =
        "s = { WhiteBalance = \"Custom\", Temperature = 3578, Tint = -5, CustomTemperature = 3578.95, CustomTint = -5, Exposure2012 = 0.5 }";
    let MappedSettings { partial, unknown, .. } =
        mapped_settings(settings, crate::crs::Target::RawRelative, 1.5, frame(Orientation::Normal, 1.5), Orientation::Normal).unwrap();
    assert_eq!(partial["wb"], json!({"mode": "asShot"}), "{partial}");
    assert_eq!(partial["light"]["exposure"], 0.5);
    assert!(unknown.iter().any(|k| k.starts_with("Temperature, Tint")), "{unknown:?}");
    let MappedSettings { partial, unknown, .. } =
        mapped_settings(settings, crate::crs::Target::RawAbsolute, 1.5, frame(Orientation::Normal, 1.5), Orientation::Normal).unwrap();
    assert_eq!(
        (partial["wb"]["mode"].as_str(), partial["wb"]["temp"].as_f64(), partial["wb"]["tint"].as_f64()),
        (Some("custom"), Some(3578.0), Some(-5.0))
    );
    assert!(!unknown.iter().any(|k| k.starts_with("Temperature")), "{unknown:?}");
}

#[test]
fn catalog_crops_without_has_crop_are_imported() {
    // Lightroom Classic catalogs store crop edges and angle but never `HasCrop`
    let MappedSettings { partial, unknown, .. } = mapped_settings(
        "s = { CropConstrainAspectRatio = true, CropLeft = 0.042702, CropRight = 0.957298, CropTop = 0.1 }",
        crate::crs::Target::RawAbsolute,
        1.5,
        frame(Orientation::Normal, 1.5),
        Orientation::Normal,
    )
    .unwrap();
    let crop = &partial["crop"]["geometry"];
    assert_eq!(crop["rect"]["x0"], 0.042702);
    assert_eq!(crop["rect"]["y0"], 0.1);
    assert_eq!(crop["rect"]["x1"], 0.957298);
    assert_eq!(crop["rect"]["y1"], 1.0);
    assert_eq!(crop["angle"], 0.0);
    assert!(!unknown.iter().any(|k| k.starts_with("CropLeft")), "{unknown:?}");
    // an angle alone still means a crop (Lightroom's angle turns the other way to LightCraft's)
    let MappedSettings { partial, unknown, .. } =
        mapped_settings("s = { CropAngle = -1.5 }", crate::crs::Target::RawAbsolute, 1.5, frame(Orientation::Normal, 1.5), Orientation::Normal)
            .unwrap();
    assert_eq!(partial["crop"]["geometry"]["angle"], 1.5);
    assert!(!unknown.iter().any(|k| k.starts_with("CropAngle")), "{unknown:?}");
    // a catalog that says the photo is uncropped (full frame, angle zero) clears an existing crop
    let MappedSettings { partial, unknown, .. } = mapped_settings(
        "s = { CropLeft = 0, CropTop = 0, CropRight = 1, CropBottom = 1, CropAngle = 0 }",
        crate::crs::Target::RawAbsolute,
        1.5,
        frame(Orientation::Normal, 1.5),
        Orientation::Normal,
    )
    .unwrap();
    let crop = &partial["crop"]["geometry"];
    assert_eq!(
        (&crop["rect"]["x0"], &crop["rect"]["y0"], &crop["rect"]["x1"], &crop["rect"]["y1"]),
        (&0.0.into(), &0.0.into(), &1.0.into(), &1.0.into())
    );
    assert_eq!(crop["angle"], 0.0);
    assert!(!unknown.iter().any(|k| k.starts_with("Crop")), "{unknown:?}");
    // no crop fields: the crop stays untouched
    let MappedSettings { partial, .. } =
        mapped_settings("s = { Exposure2012 = 0.5 }", crate::crs::Target::RawAbsolute, 1.5, frame(Orientation::Normal, 1.5), Orientation::Normal)
            .unwrap();
    assert!(partial.get("crop").is_none());
}

#[test]
fn lightroom_orientation_codes() {
    // the three seen in a real catalog, checked against each file's EXIF orientation (1, 6, 8)
    assert_eq!(lightroom_orientation("AB"), Some(Orientation::Normal));
    assert_eq!(lightroom_orientation("BC"), Some(Orientation::Rotate90));
    assert_eq!(lightroom_orientation("DA"), Some(Orientation::Rotate270));
    assert_eq!(lightroom_orientation("CD"), Some(Orientation::Rotate180));
    assert_eq!(lightroom_orientation("BA"), Some(Orientation::FlipH));
    assert_eq!(lightroom_orientation("DC"), Some(Orientation::FlipV));
    assert_eq!(lightroom_orientation("AD"), Some(Orientation::Transpose));
    assert_eq!(lightroom_orientation("CB"), Some(Orientation::Transverse));
    for code in ["", "A", "ABC", "AC", "ab", "XY"] {
        assert_eq!(lightroom_orientation(code), None, "{code:?}");
    }
}

#[test]
fn catalog_crops_follow_the_photo_orientation() {
    let crop = |o: Orientation| {
        let settings = "s = { CropLeft = 0.1, CropRight = 0.6, CropTop = 0.2, CropBottom = 0.9 }";
        let MappedSettings { partial, .. } =
            mapped_settings(settings, crate::crs::Target::RawAbsolute, 1.5, frame(o, 1.5), Orientation::Normal).unwrap();
        let g = &partial["crop"]["geometry"];
        let r = &g["rect"];
        [r["x0"].as_f64(), r["y0"].as_f64(), r["x1"].as_f64(), r["y1"].as_f64(), g["angle"].as_f64()].map(|v| (v.unwrap() * 1e9).round() / 1e9)
    };
    // (x, y) of the stored image → (1 − y, x) a quarter turn clockwise, (y, 1 − x) counter-clockwise
    assert_eq!(crop(Orientation::Normal), [0.1, 0.2, 0.6, 0.9, 0.0]);
    assert_eq!(crop(Orientation::Rotate90), [0.1, 0.1, 0.8, 0.6, 0.0]);
    assert_eq!(crop(Orientation::Rotate270), [0.2, 0.4, 0.9, 0.9, 0.0]);
    assert_eq!(crop(Orientation::Rotate180), [0.4, 0.1, 0.9, 0.8, 0.0]);
    assert_eq!(crop(Orientation::FlipH), [0.4, 0.2, 0.9, 0.9, 0.0]);
    assert_eq!(crop(Orientation::FlipV), [0.1, 0.1, 0.6, 0.8, 0.0]);
    assert_eq!(crop(Orientation::Transpose), [0.2, 0.1, 0.9, 0.6, 0.0]);
    assert_eq!(crop(Orientation::Transverse), [0.1, 0.4, 0.8, 0.9, 0.0]);
    // a mirror turns the straighten the other way
    let angle = |o: Orientation| {
        let MappedSettings { partial, .. } =
            mapped_settings("s = { CropAngle = 2 }", crate::crs::Target::RawAbsolute, 1.5, frame(o, 1.5), Orientation::Normal).unwrap();
        partial["crop"]["geometry"]["angle"].as_f64().unwrap()
    };
    assert_eq!(angle(Orientation::Rotate90), -2.0);
    assert_eq!(angle(Orientation::FlipH), 2.0);
    // no crop: nothing to orient
    let MappedSettings { partial, .. } =
        mapped_settings("s = { Exposure2012 = 0.5 }", crate::crs::Target::RawAbsolute, 1.5, frame(Orientation::Rotate90, 1.5), Orientation::Normal)
            .unwrap();
    assert!(partial.get("crop").is_none());
}

#[test]
fn catalog_masks_follow_the_photo_orientation() {
    // #1806, EMY_9996 (EXIF 8, shown a quarter turn counter-clockwise): a horizon gradient along
    // the stored image's x axis runs along the shown photo's y axis
    let s = r#"s = { MaskGroupBasedCorrections = { { What = "Correction", CorrectionAmount = 1, LocalExposure2012 = -0.1, CorrectionMasks = {
        { What = "Mask/Gradient", MaskValue = 1, ZeroX = 0.362544, ZeroY = 0.481093, FullX = 0.451639, FullY = 0.480645 } } } } }"#;
    let MappedSettings { partial, .. } =
        mapped_settings(s, crate::crs::Target::RawAbsolute, 1.5, frame(Orientation::Rotate270, 1.5), Orientation::Normal).unwrap();
    let g = &partial["masks"][0]["components"][0]["shape"];
    let close = |v: &Value, want: f64| (v.as_f64().unwrap() - want).abs() < 1e-9;
    assert!(close(&g["start"]["x"], 0.480645) && close(&g["start"]["y"], 1.0 - 0.451639), "{g}");
    assert!(close(&g["end"]["x"], 0.481093) && close(&g["end"]["y"], 1.0 - 0.362544), "{g}");

    let masks = |o: Orientation| {
        let s = r#"s = {
            MaskGroupBasedCorrections = { { What = "Correction", CorrectionAmount = 1, LocalExposure2012 = 0.1, CorrectionMasks = {
                { What = "Mask/Gradient", FullX = 0.1, FullY = 0.2, ZeroX = 0.3, ZeroY = 0.6 },
                { What = "Mask/CircularGradient", Left = 0, Right = 0.2, Top = 0.1, Bottom = 0.3, Angle = 10, Feather = 50, Version = 2, Flipped = true },
                { What = "Mask/Paint", Radius = 0.05, MaskValue = 1, Dabs = { "d 0.1 0.2", "d 0.3 0.6" } } } } } }"#;
        let MappedSettings { partial, .. } = mapped_settings(s, crate::crs::Target::RawAbsolute, 1.5, frame(o, 1.5), Orientation::Normal).unwrap();
        let c = &partial["masks"][0]["components"];
        let (linear, radial, brush) = (&c[0]["shape"], &c[1]["shape"], &c[2]["shape"]["strokes"][0]["points"]);
        [
            &linear["start"]["x"],
            &linear["start"]["y"],
            &linear["end"]["x"],
            &linear["end"]["y"],
            &radial["center"]["x"],
            &radial["center"]["y"],
            &radial["rx"],
            &radial["ry"],
            &radial["angle"],
            &brush[0]["x"],
            &brush[0]["y"],
            &brush[1]["x"],
            &brush[1]["y"],
        ]
        .map(|v| (v.as_f64().unwrap() * 1e9).round() / 1e9)
    };
    // (x, y) of the stored image → (1 − y, x) a quarter turn clockwise, (y, 1 − x) counter-clockwise;
    // a radial's radii (in long-edge units) swap with the axes, and a mirror turns its angle the
    // other way
    let r = (0.1, (0.1_f64 / 1.5 * 1e9).round() / 1e9);
    assert_eq!(masks(Orientation::Normal), [0.1, 0.2, 0.3, 0.6, 0.1, 0.2, r.0, r.1, 10.0, 0.1, 0.2, 0.3, 0.6]);
    assert_eq!(masks(Orientation::Rotate90), [0.8, 0.1, 0.4, 0.3, 0.8, 0.1, r.1, r.0, 10.0, 0.8, 0.1, 0.4, 0.3]);
    assert_eq!(masks(Orientation::Rotate270), [0.2, 0.9, 0.6, 0.7, 0.2, 0.9, r.1, r.0, 10.0, 0.2, 0.9, 0.6, 0.7]);
    assert_eq!(masks(Orientation::Rotate180), [0.9, 0.8, 0.7, 0.4, 0.9, 0.8, r.0, r.1, 10.0, 0.9, 0.8, 0.7, 0.4]);
    assert_eq!(masks(Orientation::FlipH), [0.9, 0.2, 0.7, 0.6, 0.9, 0.2, r.0, r.1, -10.0, 0.9, 0.2, 0.7, 0.6]);
    assert_eq!(masks(Orientation::Transpose), [0.2, 0.1, 0.6, 0.3, 0.2, 0.1, r.1, r.0, -10.0, 0.2, 0.1, 0.6, 0.3]);
    // a photo already in the library has its shown size (portrait here), but Lightroom's edges are
    // fractions of the stored image: a circle on a 3:2 stored image stays a circle
    let s = r#"s = { MaskGroupBasedCorrections = { { What = "Correction", CorrectionAmount = 1, LocalExposure2012 = 0.1, CorrectionMasks = {
        { What = "Mask/CircularGradient", Left = 0.3, Right = 0.5, Top = 0.3, Bottom = 0.6, Version = 2, Flipped = true } } } } }"#;
    let MappedSettings { partial, .. } =
        mapped_settings(s, crate::crs::Target::RawAbsolute, 1.0 / 1.5, frame(Orientation::Rotate90, 1.5), Orientation::Normal).unwrap();
    let radial = &partial["masks"][0]["components"][0]["shape"];
    assert!(close(&radial["rx"], 0.1) && close(&radial["ry"], 0.1), "{radial}");
}

#[test]
fn inverted_radial_mask_keeps_its_inversion_on_import() {
    // #2475: an inverted radial (LocalExposure2012 applies outside the ellipse) keeps its
    // inversion when the catalog import also turns the mask for the photo's orientation
    let s = r#"s = { MaskGroupBasedCorrections = { { What = "Correction", CorrectionAmount = 1, LocalExposure2012 = 0.1, CorrectionMasks = {
        { What = "Mask/CircularGradient", Left = 0, Right = 0.2, Top = 0.1, Bottom = 0.3, Angle = 10, Feather = 50, Version = 2, Flipped = true, Inverted = true } } } } }"#;
    let MappedSettings { partial, .. } =
        mapped_settings(s, crate::crs::Target::RawAbsolute, 1.5, frame(Orientation::Rotate90, 1.5), Orientation::Normal).unwrap();
    let c = &partial["masks"][0]["components"][0];
    let close = |v: &Value, want: f64| (v.as_f64().unwrap() - want).abs() < 1e-9;
    // the orientation is applied: (x, y) → (1 − y, x), a quarter turn clockwise; the radii swap
    let shape = &c["shape"];
    assert!(close(&shape["center"]["x"], 0.8) && close(&shape["center"]["y"], 0.1), "{shape}");
    // but the effect stays outside the ellipse
    assert!(c["invert"].as_bool().unwrap_or(false) || shape["invert"].as_bool().unwrap_or(false), "{c}");
}

#[test]
fn legacy_brush_keeps_feather_flow_radius_density() {
    // An LR4 catalog's brush correction names its settings BrushRadius, BrushFeather, BrushFlow,
    // BrushDensity and BrushDabs; the values arrive in the modern Mask/Paint names.
    let s = r#"s = { PaintBasedCorrections = { { What = "Correction", CorrectionAmount = 1, LocalExposure2012 = 0.25,
        CorrectionMasks = { { What = "Mask/Paint", BrushRadius = 0.08, BrushFeather = 0.2, BrushFlow = 0.4,
            BrushDensity = 0.6, BrushDabs = { "d 0.1 0.2", "d 0.3 0.6" } } } } } }"#;
    let MappedSettings { partial, .. } =
        mapped_settings(s, crate::crs::Target::RawAbsolute, 1.5, frame(Orientation::Normal, 1.5), Orientation::Normal).unwrap();
    let stroke = &partial["masks"][0]["components"][0]["shape"]["strokes"][0];
    assert!(matches!(partial["masks"][0]["components"][0]["shape"]["kind"].as_str(), Some("brush")), "{partial}");
    assert_eq!(stroke["points"], json!([{"x": 0.1, "y": 0.2}, {"x": 0.3, "y": 0.6}]), "{partial}");
    let near = |v: &serde_json::Value, want: f64| (v.as_f64().unwrap() - want).abs() < 1e-9;
    assert!(near(&stroke["size"], 0.08) && near(&stroke["flow"], 40.0) && near(&stroke["density"], 60.0), "{partial}");
    assert!(near(&stroke["feather"], 20.0), "BrushFeather is a feather, stored as hardness 1 - 0.2: {partial}");
}

/// A usable legacy brush value must not be thrown away just because the modern
/// key is present but empty: `alias_legacy_brush` should fall back to the legacy
/// value when the modern one is unusable. Today the legacy value is dropped
/// whenever the modern key exists at all.
#[test]
fn legacy_brush_uses_legacy_when_modern_is_empty() {
    let mut v = lightcraft_meta::XmpValue::Struct(BTreeMap::from([
        ("crs:BrushFlow".into(), lightcraft_meta::XmpValue::Text("0.4".into())),
        ("crs:Flow".into(), lightcraft_meta::XmpValue::Text("".into())),
    ]));
    alias_legacy_brush(&mut v);
    assert_eq!(
        v.field("crs:Flow").and_then(lightcraft_meta::XmpValue::text),
        Some("0.4"),
        "the empty modern crs:Flow must not discard the usable legacy crs:BrushFlow"
    );
}

#[test]
fn brush_center_weight_is_hardness_not_feather_on_import() {
    // #4892: CenterWeight 0 is a fully soft brush (feather 100), 1 a fully hard one (feather 0); a
    // missing one is a 50 feather. An erase stroke (MaskValue 0) keeps its flow at full density.
    let brush = |fields: &str| {
        let s = format!(
            r#"s = {{ PaintBasedCorrections = {{ {{ What = "Correction", CorrectionAmount = 1, LocalExposure2012 = 0.25,
            CorrectionMasks = {{ {{ What = "Mask/Paint", Radius = 0.05, {fields} Dabs = {{ "d 0.1 0.2" }} }} }} }} }} }}"#
        );
        let MappedSettings { partial, .. } =
            mapped_settings(&s, crate::crs::Target::RawAbsolute, 1.5, frame(Orientation::Normal, 1.5), Orientation::Normal).unwrap();
        partial["masks"][0]["components"][0]["shape"]["strokes"][0].clone()
    };
    let feather = |s: &serde_json::Value| s["feather"].as_f64().unwrap();
    let soft = brush("CenterWeight = 0, Flow = 0.4, MaskValue = 1,");
    assert_eq!((feather(&soft), soft["flow"].as_f64(), soft["erase"].as_bool()), (100.0, Some(40.0), Some(false)), "{soft}");
    assert_eq!(feather(&brush("CenterWeight = 1, MaskValue = 1,")), 0.0);
    assert_eq!(feather(&brush("MaskValue = 1,")), 50.0);
    let erase = brush("CenterWeight = 0.5, Flow = 0.7, MaskValue = 0,");
    assert_eq!((erase["erase"].as_bool(), erase["density"].as_f64(), erase["flow"].as_f64()), (Some(true), Some(100.0), Some(70.0)), "{erase}");
}

#[test]
fn inverted_radial_with_flipped_false_is_inverted_once_on_import() {
    // #3592: Lightroom Classic 15.6 stores an inverted radial as `Inverted = true` with
    // `Flipped = false`. The catalog's `Inverted` is the component's inversion (#3862), and reading
    // `Flipped = false` as "outside" as well would cancel it out
    let s = r#"s = { MaskGroupBasedCorrections = { { What = "Correction", CorrectionAmount = 1, LocalExposure2012 = 0.1, CorrectionMasks = {
        { What = "Mask/CircularGradient", Left = 0.3, Right = 0.7, Top = 0.3, Bottom = 0.7, Feather = 38, Midpoint = 50, Roundness = 0, Version = 2, Flipped = false, Inverted = true } } } } }"#;
    let MappedSettings { partial, .. } =
        mapped_settings(s, crate::crs::Target::RawAbsolute, 1.5, frame(Orientation::Normal, 1.5), Orientation::Normal).unwrap();
    let c = &partial["masks"][0]["components"][0];
    assert_eq!(c["shape"]["kind"], "radial", "{c}");
    // the effect lands outside the ellipse: only the component is inverted, the radial is not
    assert_eq!((c["invert"].as_bool(), c["shape"]["invert"].as_bool()), (Some(true), Some(false)), "{c}");
}

/// The `crs` corners and angle Lightroom would store for LightCraft crop `g` on a stored image
/// of aspect `w` (height 1) shown with orientation `o`.
fn lightroom_crop(g: CropGeometry, o: Orientation, w: f64) -> String {
    let (ow, oh) = if o.swaps_axes() { (1.0, w) } else { (w, 1.0) };
    let to_source = Affine::rotate_about(-g.angle.to_radians(), Point::new(ow / 2.0, oh / 2.0));
    let stored = |x: f64, y: f64| {
        let p = to_source.apply(Point::new(x * ow, y * oh));
        o.inverse().map(p.x, p.y, ow, oh)
    };
    // the rectangle's corners that land top-left and bottom-right on the stored image
    let corners = [stored(g.rect.x0, g.rect.y0), stored(g.rect.x1, g.rect.y0), stored(g.rect.x1, g.rect.y1), stored(g.rect.x0, g.rect.y1)];
    let (tl, br) = (0..4).map(|i| (corners[i], corners[(i + 2) % 4])).find(|(a, b)| a.0 < b.0 && a.1 < b.1).unwrap();
    let angle = if o.to_parts().0 { g.angle } else { -g.angle };
    format!("s = {{ CropLeft = {}, CropTop = {}, CropRight = {}, CropBottom = {}, CropAngle = {angle} }}", tl.0 / w, tl.1, br.0 / w, br.1)
}

#[test]
fn straightened_catalog_crops_round_trip() {
    let g: CropGeometry = serde_json::from_value(json!({"rect": {"x0": 0.2, "y0": 0.15, "x1": 0.7, "y1": 0.8}, "angle": 6.5})).unwrap();
    for o in [
        Orientation::Normal,
        Orientation::Rotate90,
        Orientation::Rotate270,
        Orientation::Rotate180,
        Orientation::FlipH,
        Orientation::FlipV,
        Orientation::Transpose,
        Orientation::Transverse,
    ] {
        for angle in [6.5, -6.5] {
            let g = CropGeometry { angle, ..g };
            let MappedSettings { partial, .. } =
                mapped_settings(&lightroom_crop(g, o, 1.5), crate::crs::Target::RawAbsolute, 1.5, frame(o, 1.5), Orientation::Normal).unwrap();
            let got: CropGeometry = serde_json::from_value(partial["crop"]["geometry"].clone()).unwrap();
            let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
            assert!(
                close(got.angle, g.angle)
                    && [(got.rect.x0, g.rect.x0), (got.rect.y0, g.rect.y0), (got.rect.x1, g.rect.x1), (got.rect.y1, g.rect.y1)]
                        .iter()
                        .all(|&(a, b)| close(a, b)),
                "{o:?} {angle}: {got:?}"
            );
        }
    }
}

#[test]
fn straightened_catalog_crops_match_lightroom_exports() {
    // Settings and pixel sizes from a real Lightroom Classic catalog (9504 × 6336 stored) and the
    // JPEGs Lightroom exported from it at full size.
    for (settings, o, export) in [
        (
            "s = { CropAngle = -9.34444, CropBottom = 0.802034, CropLeft = 0.05499, CropRight = 0.94501, CropTop = 0.197966 }",
            Orientation::Normal,
            (7725.0, 5150.0),
        ),
        (
            "s = { CropAngle = -1.48964, CropBottom = 0.962457, CropLeft = 0.010429, CropRight = 0.989571, CropTop = 0.037543 }",
            Orientation::Rotate90,
            (6100.0, 9150.0),
        ),
    ] {
        let MappedSettings { partial, .. } =
            mapped_settings(settings, crate::crs::Target::RawAbsolute, 1.5, frame(o, 9504.0 / 6336.0), Orientation::Normal).unwrap();
        let r: Rect = serde_json::from_value(partial["crop"]["geometry"]["rect"].clone()).unwrap();
        let (ow, oh) = if o.swaps_axes() { (6336.0, 9504.0) } else { (9504.0, 6336.0) };
        let (w, h) = (r.width() * ow, r.height() * oh);
        assert!((w - export.0).abs() <= 3.0 && (h - export.1).abs() <= 3.0, "{o:?}: {w:.1} × {h:.1}, Lightroom exported {export:?}");
    }
}

#[test]
fn imported_crops_use_the_catalog_orientation() {
    let mut data = sample();
    data.photos.truncate(1);
    data.photos[0].image.remove("masterImage");
    data.photos[0].image.insert("orientation".into(), json!("BC"));
    data.photos[0].image.insert("fileWidth".into(), json!(20));
    data.photos[0].image.insert("fileHeight".into(), json!(10));
    data.photos[0].settings = "s = { CropLeft = 0.1, CropRight = 0.6, CropTop = 0.2, CropBottom = 0.9 }".into();
    data.photos[0].xmp = String::new();
    let mut s = crate::Session::new();
    apply(&mut s, data, false).unwrap();
    let g = s.catalog.photos().next().unwrap().develop.crop.geometry;
    let r = [g.rect.x0, g.rect.y0, g.rect.x1, g.rect.y1].map(|v| (v * 1e9).round() / 1e9);
    assert_eq!(r, [0.1, 0.1, 0.8, 0.6]);
}

/// Regions read as drawn on the photo as stored (the library's region-frame setting) turn by the catalog's orientation
/// when the packet states none: a half turn (`CD`) puts the box where the upright photo has the face. With detection
/// they stay as written.
#[test]
fn stored_frame_regions_turn_by_the_catalog_orientation_when_the_packet_has_none() {
    let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/" xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#">
<mwg-rs:Regions rdf:parseType="Resource"><mwg-rs:RegionList><rdf:Bag><rdf:li rdf:parseType="Resource" mwg-rs:Name="Hannah" mwg-rs:Type="Face">
<mwg-rs:Area rdf:parseType="Resource" stArea:x="0.25" stArea:y="0.4" stArea:w="0.1" stArea:h="0.15" stArea:unit="normalized"/>
</rdf:li></rdf:Bag></mwg-rs:RegionList></mwg-rs:Regions>
</rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let rect_after = |frame| {
        let mut data = sample();
        data.photos.truncate(1);
        data.photos[0].image.remove("masterImage");
        data.photos[0].image.insert("orientation".into(), json!("CD"));
        data.photos[0].xmp = packet.into();
        let mut s = crate::Session::new();
        s.xmp.region_frame = frame;
        apply(&mut s, data, false).unwrap();
        let regions = &s.catalog.photos().next().unwrap().meta.regions;
        assert_eq!(regions.len(), 1);
        let r = regions[0].rect;
        [r.x0, r.y0, r.x1, r.y1]
    };
    let close = |got: [f64; 4], want: [f64; 4]| got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-9);
    let detect = rect_after(lightcraft_meta::RegionFrame::Detect);
    assert!(close(detect, [0.2, 0.325, 0.3, 0.475]), "as written: {detect:?}");
    let stored = rect_after(lightcraft_meta::RegionFrame::Stored);
    assert!(close(stored, [0.7, 0.525, 0.8, 0.675]), "turned a half turn: {stored:?}");
}

/// Under the stored frame the catalog's orientation turns the boxes even when the packet states another one in
/// `tiff:Orientation`: a half turn in the catalog (`CD`) with a packet saying normal turns them, and a normal photo
/// (`AB`) with a packet saying a half turn leaves them as written, as a file import ignores an orientation only the XMP
/// states.
#[test]
fn stored_frame_regions_turn_by_the_catalog_orientation_not_the_packets() {
    let packet = |tiff_orientation: u8| {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:tiff="http://ns.adobe.com/tiff/1.0/" tiff:Orientation="{tiff_orientation}" xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/" xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#">
<mwg-rs:Regions rdf:parseType="Resource"><mwg-rs:RegionList><rdf:Bag><rdf:li rdf:parseType="Resource" mwg-rs:Name="Hannah" mwg-rs:Type="Face">
<mwg-rs:Area rdf:parseType="Resource" stArea:x="0.25" stArea:y="0.4" stArea:w="0.1" stArea:h="0.15" stArea:unit="normalized"/>
</rdf:li></rdf:Bag></mwg-rs:RegionList></mwg-rs:Regions>
</rdf:Description></rdf:RDF></x:xmpmeta>"#
        )
    };
    let rect_after = |catalog: &str, tiff_orientation: u8| {
        let mut data = sample();
        data.photos.truncate(1);
        data.photos[0].image.remove("masterImage");
        data.photos[0].image.insert("orientation".into(), json!(catalog));
        data.photos[0].xmp = packet(tiff_orientation);
        let mut s = crate::Session::new();
        s.xmp.region_frame = lightcraft_meta::RegionFrame::Stored;
        apply(&mut s, data, false).unwrap();
        let regions = &s.catalog.photos().next().unwrap().meta.regions;
        assert_eq!(regions.len(), 1);
        regions[0].rect
    };
    let written = lightcraft_meta::Rect { x0: 0.2, y0: 0.325, x1: 0.3, y1: 0.475 };
    let near =
        |a: lightcraft_meta::Rect, b: lightcraft_meta::Rect| [a.x0 - b.x0, a.y0 - b.y0, a.x1 - b.x1, a.y1 - b.y1].iter().all(|d| d.abs() < 1e-9);
    let half_turned = rect_after("CD", 1);
    assert!(near(half_turned, Orientation::Rotate180.map_norm_rect(written)), "the catalog's half turn: {half_turned:?}");
    let upright = rect_after("AB", 3);
    assert!(near(upright, written), "the catalog's normal photo, the packet's half turn ignored: {upright:?}");
}

/// A photo the catalog gives only a size for (its file is offline) is read as drawn on the stored photo exactly as the
/// same photo already in the library, at its shown (upright) size, is: its `fileWidth` × `fileHeight` are the stored
/// shape, not the upright one, so a quarter-turned photo's boxes turn in both cases (issue #4935).
#[test]
fn stored_frame_regions_of_an_offline_photo_turn_as_those_of_a_photo_in_the_library() {
    let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/" xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#" xmlns:stDim="http://ns.adobe.com/xap/1.0/sType/Dimensions#">
<mwg-rs:Regions rdf:parseType="Resource"><mwg-rs:AppliedToDimensions rdf:parseType="Resource" stDim:w="20" stDim:h="10" stDim:unit="pixel"/><mwg-rs:RegionList><rdf:Bag><rdf:li rdf:parseType="Resource" mwg-rs:Name="Hannah" mwg-rs:Type="Face">
<mwg-rs:Area rdf:parseType="Resource" stArea:x="0.25" stArea:y="0.4" stArea:w="0.1" stArea:h="0.15" stArea:unit="normalized"/>
</rdf:li></rdf:Bag></mwg-rs:RegionList></mwg-rs:Regions>
</rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let rect_after = |shown_in_library: bool| {
        let mut data = sample();
        data.photos.truncate(1);
        data.photos[0].image.remove("masterImage");
        data.photos[0].image.insert("orientation".into(), json!("DA"));
        data.photos[0].image.insert("fileWidth".into(), json!(20));
        data.photos[0].image.insert("fileHeight".into(), json!(10));
        data.photos[0].xmp = packet.into();
        let mut s = crate::Session::new();
        s.xmp.region_frame = lightcraft_meta::RegionFrame::Stored;
        if shown_in_library {
            let id = s.catalog.alloc_photo_id();
            let shown = Photo::new(id, Source::File { path: "/missing/test.ARW".into() }, "test.ARW", "ARW", 10, 20, "before");
            s.commit("Browse folder", Op::AddPhoto { photo: Box::new(shown) }).unwrap();
        }
        apply(&mut s, data, true).unwrap();
        let regions = &s.catalog.photos().next().unwrap().meta.regions;
        assert_eq!(regions.len(), 1);
        let r = regions[0].rect;
        [r.x0, r.y0, r.x1, r.y1]
    };
    let close = |a: [f64; 4], b: [f64; 4]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-9);
    let offline = rect_after(false);
    let in_library = rect_after(true);
    assert!(close(offline, in_library), "offline {offline:?}, in the library {in_library:?}");
    assert!(!close(offline, [0.2, 0.325, 0.3, 0.475]), "the boxes were turned: {offline:?}");
}

/// An offline photo imported again keeps its stored-frame boxes turned: the record the first import left still has the
/// file's size as stored, which the second read must not take for an upright one (issue #4935).
#[test]
fn stored_frame_regions_of_an_offline_photo_turn_again_on_reimport() {
    let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/" xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#" xmlns:stDim="http://ns.adobe.com/xap/1.0/sType/Dimensions#">
<mwg-rs:Regions rdf:parseType="Resource"><mwg-rs:AppliedToDimensions rdf:parseType="Resource" stDim:w="20" stDim:h="10" stDim:unit="pixel"/><mwg-rs:RegionList><rdf:Bag><rdf:li rdf:parseType="Resource" mwg-rs:Name="Hannah" mwg-rs:Type="Face">
<mwg-rs:Area rdf:parseType="Resource" stArea:x="0.25" stArea:y="0.4" stArea:w="0.1" stArea:h="0.15" stArea:unit="normalized"/>
</rdf:li></rdf:Bag></mwg-rs:RegionList></mwg-rs:Regions>
</rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let data = || {
        let mut data = sample();
        data.photos.truncate(1);
        data.photos[0].image.remove("masterImage");
        data.photos[0].image.insert("orientation".into(), json!("DA"));
        data.photos[0].image.insert("fileWidth".into(), json!(20));
        data.photos[0].image.insert("fileHeight".into(), json!(10));
        data.photos[0].xmp = packet.into();
        data
    };
    let mut s = crate::Session::new();
    s.xmp.region_frame = lightcraft_meta::RegionFrame::Stored;
    let rect = |s: &crate::Session| {
        let regions = &s.catalog.photos().next().unwrap().meta.regions;
        assert_eq!(regions.len(), 1);
        let r = regions[0].rect;
        [r.x0, r.y0, r.x1, r.y1]
    };
    apply(&mut s, data(), true).unwrap();
    let first = rect(&s);
    apply(&mut s, data(), true).unwrap();
    let again = rect(&s);
    assert!(first.iter().zip(again).all(|(a, b)| (a - b).abs() < 1e-9), "first {first:?}, reimport {again:?}");
}

/// Reading the boxes as drawn on the stored photo does not change the masks an offline photo gets: the radial is fitted
/// to the same size by the mask step and by the merge (issue #4935).
#[test]
fn stored_frame_does_not_reshape_the_masks_of_an_offline_photo() {
    let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/" xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#" xmlns:stDim="http://ns.adobe.com/xap/1.0/sType/Dimensions#">
<mwg-rs:Regions rdf:parseType="Resource"><mwg-rs:AppliedToDimensions rdf:parseType="Resource" stDim:w="20" stDim:h="10" stDim:unit="pixel"/><mwg-rs:RegionList><rdf:Bag><rdf:li rdf:parseType="Resource" mwg-rs:Name="Hannah" mwg-rs:Type="Face">
<mwg-rs:Area rdf:parseType="Resource" stArea:x="0.25" stArea:y="0.4" stArea:w="0.1" stArea:h="0.15" stArea:unit="normalized"/>
</rdf:li></rdf:Bag></mwg-rs:RegionList></mwg-rs:Regions>
 <crs:MaskGroupBasedCorrections><rdf:Seq>
  <rdf:li><rdf:Description crs:What="Correction" crs:CorrectionAmount="1" crs:LocalExposure2012="-0.25">
   <crs:CorrectionMasks><rdf:Seq>
    <rdf:li crs:What="Mask/CircularGradient" crs:Left="0.3" crs:Right="0.5" crs:Top="0.3" crs:Bottom="0.6" crs:Flipped="true" crs:Version="2"/>
   </rdf:Seq></crs:CorrectionMasks>
  </rdf:Description></rdf:li>
 </rdf:Seq></crs:MaskGroupBasedCorrections>
</rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let radii_after = |frame: lightcraft_meta::RegionFrame| {
        let mut data = sample();
        data.photos.truncate(1);
        data.photos[0].image.remove("masterImage");
        data.photos[0].image.insert("orientation".into(), json!("DA"));
        data.photos[0].image.insert("fileWidth".into(), json!(20));
        data.photos[0].image.insert("fileHeight".into(), json!(10));
        data.photos[0].settings = String::new();
        data.photos[0].xmp = packet.into();
        let mut s = crate::Session::new();
        s.xmp.region_frame = frame;
        apply(&mut s, data, false).unwrap();
        let p = s.catalog.photos().next().unwrap();
        let radial = serde_json::to_value(&p.develop.masks).unwrap()[0]["components"][0]["shape"].clone();
        [&radial["rx"], &radial["ry"]].map(|v| (v.as_f64().unwrap() * 1e9).round() / 1e9)
    };
    let detect = radii_after(lightcraft_meta::RegionFrame::Detect);
    let stored = radii_after(lightcraft_meta::RegionFrame::Stored);
    assert_eq!(stored, detect, "the radial keeps its shape under the stored frame");
}

/// With no develop text, the catalog’s XMP supplies the masks. They turn with the stored image
/// on a vertical shot (`DA`), and a radial keeps its shape on the 2:1 stored image even for a photo
/// already in the library at its shown 10 × 20.
#[test]
fn catalog_xmp_masks_follow_the_photo_orientation() {
    let mut data = sample();
    data.photos.truncate(1);
    data.photos[0].image.remove("masterImage");
    data.photos[0].image.insert("orientation".into(), json!("DA"));
    data.photos[0].image.insert("fileWidth".into(), json!(20));
    data.photos[0].image.insert("fileHeight".into(), json!(10));
    data.photos[0].settings.clear();
    data.photos[0].xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/">
 <crs:MaskGroupBasedCorrections><rdf:Seq>
  <rdf:li><rdf:Description crs:What="Correction" crs:CorrectionAmount="1" crs:LocalExposure2012="-0.25">
   <crs:CorrectionMasks><rdf:Seq>
    <rdf:li crs:What="Mask/Gradient" crs:FullX="0.1" crs:FullY="0.2" crs:ZeroX="0.3" crs:ZeroY="0.6"/>
    <rdf:li crs:What="Mask/CircularGradient" crs:Left="0.3" crs:Right="0.5" crs:Top="0.3" crs:Bottom="0.6" crs:Flipped="true" crs:Version="2"/>
   </rdf:Seq></crs:CorrectionMasks>
  </rdf:Description></rdf:li>
 </rdf:Seq></crs:MaskGroupBasedCorrections>
</rdf:Description></rdf:RDF></x:xmpmeta>"#
        .into();
    let mut s = crate::Session::new();
    let id = s.catalog.alloc_photo_id();
    let shown = Photo::new(id, Source::File { path: "/missing/test.ARW".into() }, "test.ARW", "ARW", 10, 20, "before");
    s.commit("Browse folder", Op::AddPhoto { photo: Box::new(shown) }).unwrap();
    apply(&mut s, data, true).unwrap();
    assert_eq!(s.catalog.len(), 1, "the catalog's photo is the one already in the library");
    let p = s.catalog.photo(id).unwrap();
    let c = &serde_json::to_value(&p.develop.masks).unwrap()[0]["components"];
    let (linear, radial) = (&c[0]["shape"], &c[1]["shape"]);
    let r = [&linear["start"]["x"], &linear["start"]["y"], &linear["end"]["x"], &linear["end"]["y"], &radial["center"]["x"], &radial["center"]["y"]]
        .map(|v| (v.as_f64().unwrap() * 1e9).round() / 1e9);
    // (x, y) → (y, 1 − x), a quarter turn counter-clockwise
    assert_eq!(r, [0.2, 0.9, 0.6, 0.7, 0.45, 0.6], "{c}");
    // 4 × 3 px of a 20 × 10 stored image, in long-edge units, with the axes swapped
    let radii = [&radial["rx"], &radial["ry"]].map(|v| (v.as_f64().unwrap() * 1e9).round() / 1e9);
    assert_eq!(radii, [0.075, 0.1], "{radial}");
}

/// A photo already in the library keeps its Rotate Left / Right on update, so the catalog's masks
/// go through it too: an upright (`AB`) photo turned right in LightCraft gets its gradient turned.
#[test]
fn updated_masks_follow_the_rotation_kept_from_the_library() {
    let mut data = sample();
    data.photos.truncate(1);
    data.photos[0].image.remove("masterImage");
    data.photos[0].image.insert("orientation".into(), json!("AB"));
    data.photos[0].settings =
        r#"s = { MaskGroupBasedCorrections = { { What = "Correction", CorrectionAmount = 1, LocalExposure2012 = 0.1, CorrectionMasks = {
        { What = "Mask/Gradient", FullX = 0.1, FullY = 0.2, ZeroX = 0.3, ZeroY = 0.6 } } } } }"#
            .into();
    data.photos[0].xmp = String::new();
    let mut s = crate::Session::new();
    apply(&mut s, data.clone(), false).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let turned = lightcraft_develop::DevelopSettings { orientation: Orientation::Rotate90, ..Default::default() };
    s.set_develop(id, turned, "Rotate Right").unwrap();
    apply(&mut s, data, true).unwrap();
    let p = s.catalog.photo(id).unwrap();
    assert_eq!(p.develop.orientation, Orientation::Rotate90, "the update keeps the photo's rotation");
    let g = &serde_json::to_value(&p.develop.masks).unwrap()[0]["components"][0]["shape"];
    let r = [&g["start"]["x"], &g["start"]["y"], &g["end"]["x"], &g["end"]["y"]].map(|v| (v.as_f64().unwrap() * 1e9).round() / 1e9);
    // (x, y) → (1 − y, x), a quarter turn clockwise
    assert_eq!(r, [0.8, 0.1, 0.4, 0.3], "{g}");
    // the catalog's orientation first, then the photo's own, for every pair
    for a in 1..=8 {
        for b in 1..=8 {
            let (a, b) = (Orientation::from_exif(a), Orientation::from_exif(b));
            for (x, y) in [(0.1, 0.2), (0.7, 0.4)] {
                let (u, v) = a.map(x, y, 1.0, 1.0);
                let ((p, q), (want_p, want_q)) = (in_photo_frame(a, b).map(x, y, 1.0, 1.0), b.map(u, v, 1.0, 1.0));
                assert!((p - want_p).abs() < 1e-9 && (q - want_q).abs() < 1e-9, "{a:?} then {b:?}: ({p}, {q}) for ({want_p}, {want_q})");
            }
        }
    }
}

/// The crop of an edited row goes through the kept rotation as its masks do: an upright (`AB`) photo
/// turned right in LightCraft gets the catalog's crop turned with it, not laid over the turned frame.
#[test]
fn updated_crops_follow_the_rotation_kept_from_the_library() {
    let mut data = sample();
    data.photos.truncate(1);
    data.photos[0].image.remove("masterImage");
    data.photos[0].image.insert("orientation".into(), json!("AB"));
    data.photos[0].image.insert("fileWidth".into(), json!(20));
    data.photos[0].image.insert("fileHeight".into(), json!(10));
    data.photos[0].settings = "s = { Exposure2012 = 0.5, CropLeft = 0.1, CropTop = 0.2, CropRight = 0.6, CropBottom = 0.9 }".into();
    data.photos[0].xmp = String::new();
    let mut s = crate::Session::new();
    apply(&mut s, data.clone(), false).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let upright = s.catalog.photo(id).unwrap().develop.crop.geometry.rect;
    let turned = lightcraft_develop::DevelopSettings { orientation: Orientation::Rotate90, ..Default::default() };
    s.set_develop(id, turned, "Rotate Right").unwrap();
    apply(&mut s, data, true).unwrap();
    let p = s.catalog.photo(id).unwrap();
    assert_eq!(p.develop.orientation, Orientation::Rotate90, "the update keeps the photo's rotation");
    let (got, want) = (p.develop.crop.geometry.rect, Orientation::Rotate90.map_norm_rect(upright));
    let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
    assert!(near(got.x0, want.x0) && near(got.y0, want.y0) && near(got.x1, want.x1) && near(got.y1, want.y1), "{got:?} for {want:?}");
}

/// A straightened crop keeps its angle under the photo's own quarter turns and its frame turns with
/// them, for a mirrored catalog orientation (`BA`) too: the same crop as turning the imported photo.
#[test]
fn straightened_catalog_crops_follow_the_photos_own_rotation() {
    let settings = "s = { CropLeft = 0.1, CropTop = 0.2, CropRight = 0.6, CropBottom = 0.9, CropAngle = 4 }";
    let crop = |catalog: Orientation, user: Orientation| {
        let MappedSettings { partial, .. } = mapped_settings(settings, crate::crs::Target::RawAbsolute, 1.5, frame(catalog, 1.5), user).unwrap();
        serde_json::from_value::<CropGeometry>(partial["crop"]["geometry"].clone()).unwrap()
    };
    let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
    for catalog in [Orientation::Normal, Orientation::Rotate90, Orientation::FlipH, Orientation::Transpose] {
        let upright = crop(catalog, Orientation::Normal);
        for user in [Orientation::Rotate90, Orientation::Rotate180, Orientation::Rotate270] {
            let (got, want) = (crop(catalog, user), user.map_norm_rect(upright.rect));
            assert!(
                near(got.angle, upright.angle)
                    && near(got.rect.x0, want.x0)
                    && near(got.rect.y0, want.y0)
                    && near(got.rect.x1, want.x1)
                    && near(got.rect.y1, want.y1),
                "{catalog:?} then {user:?}: {got:?} for {want:?} at {}",
                upright.angle
            );
        }
    }
}

#[test]
fn deferred_auto_tone_sentinels_never_become_real_slider_values() {
    let mut data = sample();
    data.photos.truncate(1);
    data.photos[0].image.remove("masterImage");
    data.photos[0].settings = "s = { AutoTone = true, Exposure2012 = -999999, Contrast2012 = -999999, Shadows2012 = 65, Temperature = 6150, PostCropVignetteStyle = 2, PerspectiveUpright = 1 }".into();
    data.photos[0].xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="-999999" crs:Contrast2012="-999999" crs:PostCropVignetteStyle="-999999" crs:PerspectiveUpright="-999999" crs:Blacks2012="-22"/></rdf:RDF></x:xmpmeta>"#.into();
    let mut s = crate::Session::new();
    let report = apply(&mut s, data.clone(), false).unwrap();
    let p = s.catalog.photos().next().unwrap();
    assert_eq!(p.develop.light.exposure, 0.0);
    assert_eq!(p.develop.light.contrast, 0.0);
    assert_eq!(p.develop.light.shadows, 65.0);
    assert_eq!(p.develop.light.blacks, 0.0, "the develop text, which leaves Blacks out, wins over the XMP");
    assert_eq!(p.develop.vignette.style, lightcraft_develop::VignetteStyle::ColorPriority);
    // code 1 is Auto in every Lightroom numbering: any mode but Off shows the deferred XMP value did not replace it
    assert_eq!(p.develop.geometry.upright, lightcraft_develop::Upright::Auto);
    assert!(report["unmapped"]["2"].as_array().unwrap().iter().any(|v| v.as_str().is_some_and(|v| v.contains("Deferred"))));
    // without develop text, the XMP's settings apply, its sentinels left out
    data.photos[0].settings = String::new();
    let mut s = crate::Session::new();
    apply(&mut s, data, false).unwrap();
    let p = s.catalog.photos().next().unwrap();
    assert_eq!((p.develop.light.exposure, p.develop.light.contrast, p.develop.light.blacks), (0.0, 0.0, -22.0));
    let MappedSettings { partial, .. } = mapped_settings(
        "s = { Exposure2012 = -5, Contrast2012 = -100 }",
        crate::crs::Target::RawAbsolute,
        1.0,
        frame(Orientation::Normal, 1.5),
        Orientation::Normal,
    )
    .unwrap();
    assert_eq!(partial["light"]["exposure"], -5.0);
    assert_eq!(partial["light"]["contrast"], -100.0);
}

/// SQLite WAL checksum (file format §4.2) for building fixtures; the reader is craft-sqlite's.
fn wal_checksum(bytes: &[u8], big: bool, mut sum: (u32, u32)) -> (u32, u32) {
    for pair in bytes.as_chunks::<8>().0 {
        let first = [pair[0], pair[1], pair[2], pair[3]];
        let second = [pair[4], pair[5], pair[6], pair[7]];
        let (first, second) =
            if big { (u32::from_be_bytes(first), u32::from_be_bytes(second)) } else { (u32::from_le_bytes(first), u32::from_le_bytes(second)) };
        sum.0 = sum.0.wrapping_add(first).wrapping_add(sum.1);
        sum.1 = sum.1.wrapping_add(second).wrapping_add(sum.0);
    }
    sum
}

#[test]
fn wal_checksums_cover_commits_without_materializing_historical_databases() {
    let mut main = vec![0; 512];
    main[16..18].copy_from_slice(&512u16.to_be_bytes());
    assert_eq!(wal_checksum(&[1, 0, 0, 0, 2, 0, 0, 0], false, (0, 0)), (1, 3));
    for big in [false, true] {
        let mut wal = vec![0; 32];
        wal[0..4].copy_from_slice(&(if big { 0x377f0683u32 } else { 0x377f0682u32 }).to_be_bytes());
        wal[4..8].copy_from_slice(&3_007_000u32.to_be_bytes());
        wal[8..12].copy_from_slice(&512u32.to_be_bytes());
        wal[16..20].copy_from_slice(&123u32.to_be_bytes());
        let mut sum = wal_checksum(&wal[..24], big, (0, 0));
        wal[24..28].copy_from_slice(&sum.0.to_be_bytes());
        wal[28..32].copy_from_slice(&sum.1.to_be_bytes());
        for _ in 0..128 {
            let mut frame = vec![0; 536];
            frame[0..4].copy_from_slice(&1u32.to_be_bytes());
            frame[4..8].copy_from_slice(&1u32.to_be_bytes());
            frame[8..12].copy_from_slice(&123u32.to_be_bytes());
            sum = wal_checksum(&frame[..8], big, sum);
            sum = wal_checksum(&frame[24..], big, sum);
            frame[16..20].copy_from_slice(&sum.0.to_be_bytes());
            frame[20..24].copy_from_slice(&sum.1.to_be_bytes());
            wal.extend(frame);
        }
        assert_eq!(committed_wal_len(&main, &wal).unwrap(), wal.len());
        let end = wal.len();
        wal[end - 1] ^= 1;
        assert_eq!(committed_wal_len(&main, &wal).unwrap(), end - 536);
        wal[24] ^= 1;
        assert!(committed_wal_len(&main, &wal).is_err());
        main[17] = 0;
        assert!(committed_wal_len(&main, &wal).is_err());
        main[16..18].copy_from_slice(&512u16.to_be_bytes());
    }
}

/// A synthetic catalog with one photo, one collection and the catalog's own id.
fn backup_catalog(catalog_id: &str) -> Vec<u8> {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let mut tables: Vec<(&str, &str, Vec<Vec<SqlValue>>)> = one_row(photo_tables(("/catalog/", "")));
    tables.push((
        "AgLibraryCollection",
        "id_local INTEGER PRIMARY KEY, creationId, name, parent, systemOnly",
        vec![vec![N, T("com.adobe.ag.library.collection".into()), T("Keepers".into()), N, I(0)]],
    ));
    tables.push(("AgLibraryCollectionImage", "id_local INTEGER PRIMARY KEY, collection, image", vec![vec![N, I(1), I(1)]]));
    tables.push((
        "Adobe_variablesTable",
        "id_local INTEGER PRIMARY KEY, id_global, name, type, value",
        vec![vec![N, T("v1".into()), T("Adobe_storeProviderID".into()), N, T(catalog_id.into())]],
    ));
    native_catalog_rows(&tables, None)
}

/// Issue #2592: a catalog in Lightroom's backup layout (`Backups/<date>/<name>.zip`).
fn backup_fixture(root: &Path, catalog_id: &str) -> (PathBuf, PathBuf) {
    let bytes = backup_catalog(catalog_id);
    let folder = root.join("Lightroom");
    let dated = folder.join("Backups").join("2023-11-07 0900");
    std::fs::create_dir_all(&dated).unwrap();
    let live = folder.join("Cat.lrcat");
    std::fs::write(&live, &bytes).unwrap();
    let zip = dated.join("Cat.zip");
    let files: [(&str, &[u8]); 2] = [("Cat.lrcat", &bytes), ("Cat.lrcat-data/CURRENT", b"MANIFEST-000005\n")];
    std::fs::write(&zip, crate::lightroom_backup::tests::zip(&files, true, false)).unwrap();
    (live, zip)
}

/// How many albums the library has.
fn albums(s: &crate::Session) -> usize {
    s.catalog.albums().count()
}

/// The zip imports the same photos and collections as its catalog, with the zip as source, no temp files and the zip unchanged.
#[test]
fn a_backup_zip_imports_like_its_catalog_and_leaves_no_temporary_files() {
    let root = std::env::temp_dir().join(format!("lightcraft-lrbackup-zip-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (live, zip) = backup_fixture(&root, "968AF29B-EEE2-481E-8AF9-55DD82965F49");
    let zip_before = std::fs::read(&zip).unwrap();
    let from_zip = read(&zip).unwrap();
    let from_live = read(&live).unwrap();
    assert_eq!(from_zip.source, zip.to_string_lossy(), "the zip is the import's source");
    assert_eq!(from_zip.catalog_id.as_deref(), Some("968AF29B-EEE2-481E-8AF9-55DD82965F49"));
    assert_eq!((from_zip.photos.len(), from_zip.collections.len()), (from_live.photos.len(), from_live.collections.len()));
    assert_eq!(from_zip.photos[0].path, from_live.photos[0].path);
    // the live catalog is gone (Lightroom uninstalled): the backup alone imports into a library
    std::fs::remove_file(&live).unwrap();
    let lib = root.join("Library");
    let mut s = crate::Session::new();
    s.open_library(&lib, false).unwrap();
    let report = import(&mut s, &zip, false).unwrap();
    assert_eq!((report["photos"].as_u64(), report["collections"].as_u64()), (Some(1), Some(1)));
    assert_eq!(report["source"], json!(zip.to_string_lossy()));
    assert_eq!(albums(&s), 1);
    let interop: Vec<_> = std::fs::read_dir(lib.join("Interop")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert!(!interop.iter().any(|n| n.starts_with("lc-lrbackup-")), "the unpacked catalog is removed: {interop:?}");
    assert_eq!(std::fs::read(&zip).unwrap(), zip_before, "the backup is only read");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_dated_backup_folder_recovers_its_unambiguous_zip64_catalog() {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("lightcraft-lrbackup-zip64-{}-{stamp}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let dated = root.join("Lightroom").join("Backups").join("2023-11-07 0900");
    std::fs::create_dir_all(&dated).unwrap();

    let catalog = backup_catalog("968AF29B-EEE2-481E-8AF9-55DD82965F49");
    let valid = crate::lightroom_backup::tests::zip(&[("Cat.lrcat", &catalog), ("Cat.lrcat-data/CURRENT", b"MANIFEST-000005\n")], true, true);
    let ambiguous = crate::lightroom_backup::tests::zip(&[("Cat.lrcat", &catalog), ("Cat.lrcat", &catalog)], true, true);
    let zip = dated.join("Cat.zip");
    // If discovery accepts duplicate catalogs, the earlier file name wins.
    std::fs::write(dated.join("00-ambiguous.zip"), ambiguous).unwrap();
    std::fs::write(&zip, &valid).unwrap();

    let mut s = crate::Session::new();
    let Err(crate::EngineError::LightroomCatalog { path, catalog: Some(discovered) }) = s.open_library(&dated, false) else {
        panic!("opening a backup folder should offer its catalog");
    };
    assert_eq!(path, dated);
    assert_eq!(discovered, zip);
    assert!(s.library.is_none());

    let lib = root.join("Library");
    s.open_library(&lib, false).unwrap();
    let report = import(&mut s, &discovered, false).unwrap();
    assert_eq!((report["photos"].as_u64(), report["collections"].as_u64()), (Some(1), Some(1)));
    assert_eq!(report["source"], json!(zip.to_string_lossy()));
    let clean = std::fs::read_dir(lib.join("Interop")).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with("lc-lrbackup-"));
    assert!(clean, "the extracted catalog should be removed");
    assert_eq!(std::fs::read(&zip).unwrap(), valid);
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

/// Issue #2606: the backup of an imported catalog matches its collections by the catalog id.
#[test]
fn importing_a_backup_after_its_catalog_adds_no_album_twice() {
    let root = std::env::temp_dir().join(format!("lightcraft-lrbackup-twice-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (live, zip) = backup_fixture(&root, "968AF29B-EEE2-481E-8AF9-55DD82965F49");
    let mut s = crate::Session::new();
    s.open_library(root.join("Library"), false).unwrap();
    import(&mut s, &live, false).unwrap();
    assert_eq!(albums(&s), 1);
    let again = import(&mut s, &zip, false).unwrap();
    assert_eq!(again["imported"], 0, "the photos are matched by their Lightroom id");
    assert_eq!(albums(&s), 1, "the collections are matched by the catalog's id, not its path");
    let _ = std::fs::remove_dir_all(&root);
}

/// A backup of a catalog that an earlier release imported (collections keyed on the live
/// `.lrcat` path, no catalog id) finds those albums through the path it was backed up from.
#[test]
fn a_backup_finds_collections_an_earlier_release_keyed_on_the_live_catalog_path() {
    let root = std::env::temp_dir().join(format!("lightcraft-lrbackup-legacy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (live, zip) = backup_fixture(&root, "968AF29B-EEE2-481E-8AF9-55DD82965F49");
    let mut s = crate::Session::new();
    s.open_library(root.join("Library"), false).unwrap();
    // an earlier release: the live catalog imported without its id (path keys only)
    let mut old = read(&live).unwrap();
    old.catalog_id = None;
    apply(&mut s, old, false).unwrap();
    assert_eq!(albums(&s), 1);
    let backup = read(&zip).unwrap();
    assert_eq!(backup.catalog_path.as_deref(), Some(live.to_string_lossy().as_ref()), "where the zip's catalog was");
    apply(&mut s, backup, false).unwrap();
    assert_eq!(albums(&s), 1, "the backup finds the albums keyed on the live catalog's path");
    let _ = std::fs::remove_dir_all(&root);
}

/// Issue #2606, the other order: a backup without a catalog id imported first, then the live
/// catalog (no id either) finds the same albums through the live path the backup recorded.
#[test]
fn the_live_catalog_after_a_backup_without_an_id_adds_no_album_twice() {
    let root = std::env::temp_dir().join(format!("lightcraft-lrbackup-noid-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (live, zip) = backup_fixture(&root, "968AF29B-EEE2-481E-8AF9-55DD82965F49");
    let mut s = crate::Session::new();
    s.open_library(root.join("Library"), false).unwrap();
    let mut backup = read(&zip).unwrap();
    backup.catalog_id = None;
    apply(&mut s, backup, false).unwrap();
    assert_eq!(albums(&s), 1);
    let mut current = read(&live).unwrap();
    current.catalog_id = None;
    apply(&mut s, current, false).unwrap();
    assert_eq!(albums(&s), 1, "the live catalog finds the albums the backup imported");
    let _ = std::fs::remove_dir_all(&root);
}

/// Issue #2606, the reviewer's second order: a backup with an id, then the live catalog read
/// without one, is rejected rather than risk matching a different catalog at the same path.
#[test]
fn the_live_catalog_without_an_id_after_a_backup_with_one_adds_no_album_twice() {
    let root = std::env::temp_dir().join(format!("lightcraft-lrbackup-idthennone-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (live, zip) = backup_fixture(&root, "968AF29B-EEE2-481E-8AF9-55DD82965F49");
    let mut s = crate::Session::new();
    s.open_library(root.join("Library"), false).unwrap();
    apply(&mut s, read(&zip).unwrap(), false).unwrap();
    let mut current = read(&live).unwrap();
    current.catalog_id = None;
    let err = apply(&mut s, current, false).unwrap_err();
    assert!(err.to_string().contains("no stable identity"));
    assert_eq!(albums(&s), 1, "an ambiguous path must not change albums");
    let _ = std::fs::remove_dir_all(&root);
}

/// Two different catalogs (different ids) that sat at the same path, one after the other (a
/// new computer's default location, a catalog recreated), keep their own albums even with the
/// same collection `id_local`.
#[test]
fn two_catalogs_at_the_same_path_keep_their_own_albums() {
    let root = std::env::temp_dir().join(format!("lightcraft-lrcat-samepath-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (live, _) = backup_fixture(&root, "AAAAAAAA-0000-0000-0000-000000000001");
    let mut s = crate::Session::new();
    s.open_library(root.join("Library"), false).unwrap();
    apply(&mut s, read(&live).unwrap(), false).unwrap();
    // another catalog, now at the same path
    let (live2, _) = backup_fixture(&root, "BBBBBBBB-0000-0000-0000-000000000002");
    assert_eq!(live, live2);
    apply(&mut s, read(&live2).unwrap(), false).unwrap();
    assert_eq!(albums(&s), 2, "the second catalog's collection is its own album");
    let _ = std::fs::remove_dir_all(&root);
}

/// A catalog whose original `Photos/test.ARW` is on disk below `photos`, with the collection “Keepers” holding it and,
/// when given, the catalog's own id; written to `path`.
fn catalog_with_original(path: &Path, photos: &Path, catalog_id: Option<&str>) {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let mut tables = one_row(photo_tables((photos.to_str().unwrap(), "")));
    tables.push((
        "AgLibraryCollection",
        "id_local INTEGER PRIMARY KEY, creationId, name, parent, systemOnly",
        vec![vec![N, T("com.adobe.ag.library.collection".into()), T("Keepers".into()), N, I(0)]],
    ));
    tables.push(("AgLibraryCollectionImage", "id_local INTEGER PRIMARY KEY, collection, image", vec![vec![N, I(1), I(1)]]));
    if let Some(id) = catalog_id {
        tables.push((
            "Adobe_variablesTable",
            "id_local INTEGER PRIMARY KEY, id_global, name, type, value",
            vec![vec![N, T("v1".into()), T("Adobe_storeProviderID".into()), N, T(id.into())]],
        ));
    }
    std::fs::create_dir_all(photos.join("Photos")).unwrap();
    std::fs::write(photos.join("Photos/test.ARW"), photos.to_string_lossy().as_bytes()).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, native_catalog_rows(&tables, None)).unwrap();
}

/// What a library holds, to compare before and after an import: each photo's id, file, rating and flag, and each
/// album's id, name and photos.
fn library_state(s: &crate::Session) -> (Vec<(u64, String, u8, Flag)>, Vec<(u64, String, Vec<PhotoId>)>) {
    let mut photos: Vec<_> = s.catalog.photos().map(|p| (p.id.0, source_path(p).unwrap_or_default().to_string(), p.rating, p.flag)).collect();
    photos.sort_by_key(|p| p.0);
    let mut albums: Vec<_> = s.catalog.albums().map(|a| (a.id.0, a.name.clone(), a.photos.clone())).collect();
    albums.sort_by_key(|a| a.0);
    (photos, albums)
}

/// An import that fails after it has added the catalog's originals takes them back: the library, its undo history,
/// its file on disk and the import index are as they were, and the error still says why. The failure here is the
/// collections' (a catalog without an id at a path an earlier catalog with one had); the originals are added before.
#[test]
fn a_failed_import_takes_back_the_originals_it_added() {
    let root = std::env::temp_dir().join(format!("lightcraft-lrcat-failed-import-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let catalog = root.join("Lightroom").join("Cat.lrcat");
    let lib = root.join("Library");
    let mut s = crate::Session::new();
    s.media.file_probe = Some(Arc::new(|_| Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, ..Default::default() })));
    s.open_library(&lib, false).unwrap();
    catalog_with_original(&catalog, &root.join("first"), Some("968AF29B-EEE2-481E-8AF9-55DD82965F49"));
    s.execute("library.importLightroom", &json!({"path": catalog})).unwrap();
    let before = library_state(&s);
    assert_eq!((before.0.len(), before.1.len()), (1, 1), "{before:?}");
    assert_eq!(s.undo.len(), 1, "an import that succeeds is one undo step, its originals' records with the rest");
    let index = std::fs::read(lib.join("Interop/lightroom-index.json")).unwrap();
    // the same path, now a catalog without an id whose original isn't in the library yet
    catalog_with_original(&catalog, &root.join("second"), None);
    let err = s.execute("library.importLightroom", &json!({"path": catalog})).unwrap_err().to_string();
    assert!(err.contains("no stable identity"), "{err}");
    assert_eq!(library_state(&s), before, "the original the import added is taken back");
    assert_eq!(s.undo.iter().map(|e| e.label.as_str()).collect::<Vec<_>>(), ["Import Lightroom Catalog"], "only the first import's step");
    assert!(s.redo.is_empty());
    assert_eq!(std::fs::read(lib.join("Interop/lightroom-index.json")).unwrap(), index);
    assert!(root.join("second/Photos/test.ARW").is_file(), "the original stays where it was");
    // and so is the library on disk (its log: closing would write a snapshot of the library in memory)
    drop(s);
    // (the log is JSON, which writes the `\` of a Windows path as `\\`)
    let log = std::fs::read_to_string(lib.join(lightcraft_catalog::journal::LOG)).unwrap().replace("\\\\", "/");
    assert!(log.contains("first/Photos/test.ARW"), "the log holds the first import");
    // neither the records nor their removal: a write cut short can't keep one without the other
    assert!(!log.contains("second/Photos/test.ARW"), "the failed import reached the log");
    let mut reopened = crate::Session::new();
    reopened.open_library(&lib, false).unwrap();
    assert_eq!(library_state(&reopened), before);
    reopened.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

/// A catalog without an id of the files `names` below `photos/Photos/` (each written there), with the collection
/// "Keepers" holding the first; written to `path`.
fn catalog_with_files(path: &Path, photos: &Path, names: &[&str]) {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let rows = |row: fn(i64, &str) -> Vec<SqlValue>| names.iter().zip(1..).map(|(&name, i)| row(i, name)).collect();
    let tables: Vec<(&str, &str, Vec<Vec<SqlValue>>)> = vec![
        (
            "AgLibraryRootFolder",
            "id_local INTEGER PRIMARY KEY, absolutePath, name, relativePathFromCatalog",
            vec![vec![N, T(photos.to_str().unwrap().into()), T("Photos".into()), T(String::new())]],
        ),
        ("AgLibraryFolder", "id_local INTEGER PRIMARY KEY, rootFolder, pathFromRoot", vec![vec![N, I(1), T("Photos/".into())]]),
        ("AgLibraryFile", "id_local INTEGER PRIMARY KEY, folder, idx_filename", rows(|_, name| vec![N, I(1), T(name.into())])),
        (
            "Adobe_images",
            "id_local INTEGER PRIMARY KEY, id_global, rootFile, fileFormat, fileWidth, fileHeight, rating, pick, captureTime",
            rows(|i, name| vec![N, T(format!("image-{name}")), I(i), T("ARW".into()), I(20), I(10), I(4), I(1), T("2001-02-03T04:05:06".into())]),
        ),
        (
            "AgLibraryCollection",
            "id_local INTEGER PRIMARY KEY, creationId, name, parent, systemOnly",
            vec![vec![N, T("com.adobe.ag.library.collection".into()), T("Keepers".into()), N, I(0)]],
        ),
        ("AgLibraryCollectionImage", "id_local INTEGER PRIMARY KEY, collection, image", vec![vec![N, I(1), I(1)]]),
    ];
    std::fs::create_dir_all(photos.join("Photos")).unwrap();
    for name in names {
        std::fs::write(photos.join("Photos").join(name), name.as_bytes()).unwrap();
    }
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, native_catalog_rows(&tables, None)).unwrap();
}

#[test]
fn complementary_file_type_imports_reuse_the_complete_recovery_archive() {
    let root = std::env::temp_dir().join(format!("lightcraft-lrcat-type-archive-{}", std::process::id()));
    let catalog = root.join("Travel.lrcat");
    catalog_with_files(&catalog, &root, &["photo.arw", "edit.psd"]);
    std::fs::remove_dir_all(root.join("Photos")).unwrap();
    let mut s = crate::Session::new().with_fs();
    s.open_library(root.join("library"), false).unwrap();
    let mut first = None;
    for kind in ["arw", "psd"] {
        let mut job =
            crate::lightroom_job::LightroomJob::new(&mut s, catalog.clone(), false).unwrap().with_file_types(Some(FileTypes::from([kind.into()])));
        let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
        assert_eq!(prepared.photo_count(), 1);
        assert!(prepared.data.photos[0].path.ends_with(kind));
        let path = prepared.archive_path.unwrap();
        let archive = crate::lightroom_fixture::read_archive(&path);
        assert_eq!(archive["photos"].as_array().unwrap().len(), 2, "the recovery copy includes excluded catalog rows");
        assert_eq!(&path, first.get_or_insert_with(|| path.clone()), "another selection must not consume a retention slot");
    }
    drop(s);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn excluded_file_types_are_never_probed_or_imported() {
    let root = std::env::temp_dir().join(format!("lightcraft-lrcat-file-types-{}", std::process::id()));
    let catalog = root.join("Travel.lrcat");
    catalog_with_files(&catalog, &root, &["photo.ArW", "edit.PSD"]);
    let mut s = crate::Session::new().with_fs();
    assert!(s.execute("library.inspectLightroom", &json!({"path":catalog, "typesOnly":"yes"})).is_err());
    let request = json!({"path":catalog, "fileTypes":[".ARW"]});
    let mut job = crate::lightroom_job::LightroomJob::new(&mut s, catalog.clone(), false)
        .unwrap()
        .with_file_types(parse_file_types(&request).unwrap())
        .with_placeholder_check(|path| {
            assert!(path.ends_with("photo.ArW"), "probed excluded original: {path:?}");
            true
        });
    let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
    assert_eq!(prepared.cloud_only.len(), 1);
    assert_eq!(prepared.photo_count(), 1);
    for bad in [json!([]), json!("arw"), json!(["*.arw"]), json!(["tif"])] {
        assert!(s.execute("library.importLightroom", &json!({"path": catalog, "fileTypes":bad})).is_err());
        assert!(s.catalog.is_empty());
    }
    // Missing originals are normally added as offline photos. Exclusions apply to these too.
    std::fs::remove_dir_all(root.join("Photos")).unwrap();
    let report = s.execute("library.importLightroom", &request).unwrap();
    assert_eq!(report["excludedImages"], 1);
    assert_eq!(s.catalog.len(), 1);
    assert_eq!(album_named(&s, "Keepers").photos.len(), 1);
    std::fs::remove_dir_all(root).unwrap();
}

/// A failed import leaves the photos its file step touched as they were: the one it added is gone, the one browsed in
/// Local is Local again, the one already in the library is unchanged; the undo and redo history are too. The failure
/// is the catalog step's refusal (a catalog without an id at a path an earlier catalog with one had), after the file
/// step.
#[test]
fn a_failed_import_leaves_the_photos_that_were_there_as_they_were() {
    let root = std::env::temp_dir().join(format!("lightcraft-lrcat-failed-capture-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let photos = root.join("photos");
    let catalog = root.join("Lightroom").join("Cat.lrcat");
    let lib = root.join("Library");
    let file = |name: &str| photos.join("Photos").join(name).to_string_lossy().into_owned();
    let mut s = crate::Session::new();
    s.media.file_probe = Some(Arc::new(|_| Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, ..Default::default() })));
    s.open_library(&lib, false).unwrap();
    // an earlier catalog with an id at this path
    catalog_with_original(&catalog, &root.join("first"), Some("3C1F5B7A-9D24-4E68-B0A1-72C4D8E96F13"));
    s.execute("library.importLightroom", &json!({"path": catalog})).unwrap();
    let add = |s: &mut crate::Session, name: &str, local: bool| {
        let mut p = Photo::new(s.catalog.alloc_photo_id(), Source::File { path: file(name) }, name, "ARW", 20, 10, "before");
        p.local = local;
        p.rating = 2;
        s.commit("Add", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    };
    add(&mut s, "local.ARW", true);
    add(&mut s, "there.ARW", false);
    let there = s.catalog.photos().find(|p| p.file_name == "there.ARW").unwrap().id;
    s.commit("Rating", Op::SetRating { id: there, rating: 5 }).unwrap();
    s.undo_step().unwrap();
    let photos_now = |s: &crate::Session| {
        let mut all: Vec<_> = s.catalog.photos().map(|p| serde_json::to_value(&**p).unwrap()).collect();
        all.sort_by_key(|p| p["id"].as_u64());
        all
    };
    let before = photos_now(&s);
    let undo: Vec<_> = s.undo.iter().map(|e| e.label.clone()).collect();
    let redo: Vec<_> = s.redo.iter().map(|e| e.label.clone()).collect();
    assert_eq!((before.len(), s.redo.len()), (3, 1), "the first import's photo, local and there");
    // the same path, now a catalog without an id, with the two photos above and a new one
    catalog_with_files(&catalog, &photos, &["local.ARW", "there.ARW", "new.ARW"]);
    let err = s.execute("library.importLightroom", &json!({"path": catalog})).unwrap_err().to_string();
    assert!(err.contains("no stable identity"), "{err}");
    assert_eq!(photos_now(&s), before, "the added photo is gone and the others are as they were (the Local one still Local)");
    assert!(s.catalog.photos().any(|p| p.file_name == "local.ARW" && p.local));
    assert_eq!(s.undo.iter().map(|e| e.label.clone()).collect::<Vec<_>>(), undo);
    assert_eq!(s.redo.iter().map(|e| e.label.clone()).collect::<Vec<_>>(), redo, "the redo history is kept");
    s.redo_step().unwrap();
    assert_eq!(s.catalog.photo(there).map(|p| p.rating), Some(5), "and can still be redone");
    drop(s);
    let mut reopened = crate::Session::new();
    reopened.open_library(&lib, false).unwrap();
    assert_eq!(reopened.catalog.len(), before.len());
    assert!(reopened.catalog.photos().all(|p| p.file_name != "new.ARW"));
    assert!(reopened.catalog.photos().any(|p| p.file_name == "local.ARW" && p.local), "still Local after reopening");
    reopened.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

/// Libraries imported by earlier releases (path keys) still find their albums.
#[test]
fn collections_imported_before_the_catalog_id_was_read_are_still_matched_by_path() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-pathkey-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = crate::Session::new();
    s.open_library(&dir, false).unwrap();
    // an import made by an earlier release: no catalog id, keys on the path
    apply(&mut s, sample(), false).unwrap();
    let before = albums(&s);
    let mut data = sample();
    data.catalog_id = Some("A-B".into());
    apply(&mut s, data, false).unwrap();
    assert_eq!(albums(&s), before, "the old path keys still find the albums");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn persistent_reimport_keeps_copy_and_collection_ids_and_capture_time() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-reimport-{}", std::process::id()));
    let mut s = crate::Session::new();
    s.open_library(&dir, false).unwrap();
    let mut data = sample();
    data.collections.reverse(); // Parent must be committed before its child regardless of row order.
    let first = apply(&mut s, data.clone(), false).unwrap();
    s.close_library().unwrap();
    s.open_library(&dir, false).unwrap();
    let id = PhotoId(first["mapping"]["1"].as_u64().unwrap());
    s.commit("Changed time", Op::SetCaptured { id, captured: None }).unwrap();
    let second = apply(&mut s, data, true).unwrap();
    assert_eq!(first["mapping"], second["mapping"]);
    assert_eq!(first["imported"], 2);
    assert_eq!(second["imported"], 0, "reimport updates records instead of adding them");
    assert_eq!(second["missing"].as_array().unwrap().len(), 1, "offline originals are reported on reimport too");
    assert_eq!(second["library"], dir.to_string_lossy().as_ref());
    assert_eq!(s.catalog.len(), 2);
    assert_eq!(s.catalog.albums().count(), 2);
    assert_eq!(s.catalog.photo(id).unwrap().captured.as_deref(), Some("2024-01-16T12:34:56"));
    s.close_library().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

/// Issue #3114: a library on exFAT (no hard links) aborted every import when saving the archive.
#[test]
fn imports_into_a_library_on_a_volume_without_hard_links() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-no-hard-links-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("source.lrcat");
    std::fs::write(&source, native_catalog(&photo_tables((dir.join("offline").to_str().unwrap(), "")))).unwrap();
    let library = dir.join("library");
    let mut s = crate::Session::new();
    s.open_library(&library, false).unwrap();
    let _no_links = lightcraft_catalog::safe_file::without_hard_links();
    let fallbacks = lightcraft_catalog::safe_file::fallback_publishes_on_this_thread;
    let before = fallbacks();
    let report = import(&mut s, &source, false).unwrap();
    assert!(fallbacks() > before, "the archive was published by the fallback, not a hard link");
    assert_eq!(report["imported"], 1);
    assert_eq!(report["warnings"], json!([]));
    let archive = Path::new(report["archive"].as_str().unwrap());
    assert_eq!(archive, library.join("Interop").join("lightroom-import-0.lca"));
    assert!(std::fs::read(archive).unwrap().starts_with(b"LC-LRARCH"));
    assert!(library.join("Interop").join("lightroom-index.json").is_file());
    let mut names: Vec<_> = std::fs::read_dir(library.join("Interop")).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    names.sort();
    assert_eq!(names, ["lightroom-import-0.lca", "lightroom-index.json"], "the writability probe leaves nothing behind");
    s.close_library().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

/// The recovery archive is best-effort: when it can't be saved (here `Interop` holds more entries
/// than the archive scans) the import still goes on, with a warning naming the folder.
#[test]
fn an_archive_that_cannot_be_saved_warns_and_the_import_proceeds() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-archive-refused-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("source.lrcat");
    std::fs::write(&source, native_catalog(&photo_tables((dir.join("offline").to_str().unwrap(), "")))).unwrap();
    let library = dir.join("library");
    let mut s = crate::Session::new();
    s.open_library(&library, false).unwrap();
    let interop = library.join("Interop");
    std::fs::create_dir_all(&interop).unwrap();
    // one more entry than the archive scans (`MAX_SCAN`)
    for i in 0..=1024 {
        std::fs::write(interop.join(format!("other-{i}")), b"").unwrap();
    }
    let report = import(&mut s, &source, false).unwrap();
    assert_eq!(report["imported"], 1);
    assert_eq!(report["archive"], Value::Null);
    let warnings = report["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().any(|w| w.as_str().unwrap().starts_with(&format!("Lightroom source archive not saved in {}", interop.display()))),
        "{warnings:?}"
    );
    assert!(interop.join("lightroom-index.json").is_file(), "re-import mapping is still saved");
    s.close_library().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

/// A linked `Interop` folder gets neither the archive nor the import index: both would land
/// outside the library. The import is refused before any photo is imported.
#[cfg(unix)]
#[test]
fn a_linked_interop_folder_gets_neither_the_archive_nor_the_index() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-interop-linked-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("elsewhere")).unwrap();
    let source = dir.join("source.lrcat");
    std::fs::write(&source, native_catalog(&photo_tables((dir.join("offline").to_str().unwrap(), "")))).unwrap();
    let library = dir.join("library");
    let mut s = crate::Session::new();
    s.open_library(&library, false).unwrap();
    let interop = library.join("Interop");
    std::os::unix::fs::symlink(dir.join("elsewhere"), &interop).unwrap();
    let e = import(&mut s, &source, false).unwrap_err();
    assert!(e.to_string().contains(&format!("{} is a link or a file, not a folder", interop.display())), "{e}");
    assert_eq!(s.catalog.photos().count(), 0, "refused before anything is imported, so a retry can't duplicate");
    assert_eq!(std::fs::read_dir(dir.join("elsewhere")).unwrap().count(), 0, "nothing is written through the link");
    s.close_library().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

/// An `Interop` folder that can't be written to would let the photos be imported and then fail
/// at the import index, after the import was saved (a retry could duplicate virtual copies). It is
/// refused before any photo is imported, with an error naming the folder.
#[cfg(unix)]
#[test]
fn an_unwritable_interop_folder_is_refused_before_anything_is_imported() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-interop-readonly-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("source.lrcat");
    std::fs::write(&source, native_catalog(&photo_tables((dir.join("offline").to_str().unwrap(), "")))).unwrap();
    let library = dir.join("library");
    let mut s = crate::Session::new();
    s.open_library(&library, false).unwrap();
    let interop = library.join("Interop");
    std::fs::create_dir_all(&interop).unwrap();
    std::fs::set_permissions(&interop, std::fs::Permissions::from_mode(0o555)).unwrap();
    // root (some containers) ignores folder permissions: there is nothing to refuse
    if std::fs::write(interop.join("root-check"), b"").is_ok() {
        std::fs::set_permissions(&interop, std::fs::Permissions::from_mode(0o755)).unwrap();
        s.close_library().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        lightcraft_testkit::skip!(System, "folder permissions are not enforced for this user (root)");
        return;
    }
    let e = import(&mut s, &source, false).unwrap_err();
    std::fs::set_permissions(&interop, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(e.to_string().contains(&format!("the Lightroom import index can't be written in {}", interop.display())), "{e}");
    assert_eq!(s.catalog.photos().count(), 0, "refused before anything is imported, so a retry can't duplicate");
    assert_eq!(std::fs::read_dir(&interop).unwrap().count(), 0, "nothing was written");
    s.close_library().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

// Construct a small SQLite fixture from public file-format records, never private media.
fn varint(mut n: u64) -> Vec<u8> {
    let mut out = vec![(n & 127) as u8];
    n >>= 7;
    while n > 0 {
        out.push((n & 127) as u8 | 128);
        n >>= 7;
    }
    out.reverse();
    out
}
fn record(values: &[SqlValue]) -> Vec<u8> {
    let mut header = Vec::new();
    let mut body = Vec::new();
    for value in values {
        let serial = match value {
            SqlValue::Null => 0,
            SqlValue::Integer(n) => {
                body.extend(n.to_be_bytes());
                6
            }
            SqlValue::Real(n) => {
                body.extend(n.to_be_bytes());
                7
            }
            SqlValue::Text(s) => {
                body.extend(s.as_bytes());
                13 + 2 * s.len() as u64
            }
            SqlValue::Blob(b) => {
                body.extend(b);
                12 + 2 * b.len() as u64
            }
        };
        header.extend(varint(serial));
    }
    let mut out = varint(1 + header.len() as u64);
    out.extend(header);
    out.extend(body);
    out
}
#[test]
fn a_reference_names_a_record_only_by_a_whole_number() {
    let r = row(json!({
        "int": 7, "zero": 0, "negative": -3, "real": 7.0, "fraction": 7.5, "text": "7", "null": null, "nan_like": "NaN",
        "past_f64": 9_007_199_254_740_993_i64, "max": i64::MAX, "edge": 9_223_372_036_854_775_808.0,
        "low_edge": -9_223_372_036_854_775_808.0, "too_big": 1e19, "too_small": -1e19
    }));
    let got: Vec<_> = [
        "int",
        "zero",
        "negative",
        "real",
        "fraction",
        "text",
        "null",
        "nan_like",
        "missing",
        "past_f64",
        "max",
        "edge",
        "low_edge",
        "too_big",
        "too_small",
    ]
    .iter()
    .map(|k| (*k, id_of(&r, k)))
    .collect();
    assert_eq!(
        got,
        [
            ("int", Some(7)),
            ("zero", Some(0)),
            ("negative", Some(-3)),
            ("real", Some(7)),
            ("fraction", None),
            ("text", None),
            ("null", None),
            ("nan_like", None),
            ("missing", None),
            // an integer rounds through f64 as `number` reads the `id_local` it names
            ("past_f64", Some(number(&r, "past_f64"))),
            ("max", Some(number(&r, "max"))),
            // 2^63, the first value past i64::MAX: a cast would saturate onto record i64::MAX
            ("edge", None),
            ("low_edge", Some(i64::MIN)),
            ("too_big", None),
            ("too_small", None),
        ]
    );
}
fn leaf(page: &mut [u8], offset: usize, rows: &[Vec<SqlValue>]) {
    let rows: Vec<_> = rows.iter().enumerate().map(|(i, values)| (i as u64 + 1, values.clone())).collect();
    leaf_with_rowids(page, offset, &rows);
}
/// A table leaf page holding `rows`, each `(rowid, values)`.
fn leaf_with_rowids(page: &mut [u8], offset: usize, rows: &[(u64, Vec<SqlValue>)]) {
    page[offset] = 13;
    page[offset + 3..offset + 5].copy_from_slice(&(rows.len() as u16).to_be_bytes());
    let mut end = page.len();
    for (i, (rowid, values)) in rows.iter().enumerate() {
        let payload = record(values);
        let mut cell = varint(payload.len() as u64);
        cell.extend(varint(*rowid));
        cell.extend(payload);
        end -= cell.len();
        page[end..end + cell.len()].copy_from_slice(&cell);
        page[offset + 8 + i * 2..offset + 10 + i * 2].copy_from_slice(&(end as u16).to_be_bytes());
    }
    page[offset + 5..offset + 7].copy_from_slice(&(end as u16).to_be_bytes());
}
/// A one-row-per-table SQLite file: `(name, columns, row)` each.
pub(crate) fn native_catalog(tables: &[(&str, &str, Vec<SqlValue>)]) -> Vec<u8> {
    native_catalog_with_last_table_page(tables, None)
}
/// [`native_catalog`] whose last table claims `last_page` as its root page.
fn native_catalog_with_last_table_page(tables: &[(&str, &str, Vec<SqlValue>)], last_page: Option<i64>) -> Vec<u8> {
    let tables: Vec<_> = tables.iter().map(|(name, columns, row)| (*name, *columns, vec![row.clone()])).collect();
    native_catalog_rows(&tables, last_page)
}
/// A SQLite file with one leaf page per table: `(name, columns, rows)` each. `last_page` overrides the last
/// table's root page.
pub(crate) fn native_catalog_rows(tables: &[(&str, &str, Vec<Vec<SqlValue>>)], last_page: Option<i64>) -> Vec<u8> {
    use SqlValue::{Integer as I, Text as T};
    // the schema page, then one page per table (at least four: the photo tables)
    let pages = (tables.len() + 1).max(5);
    let mut bytes = vec![0u8; pages * 2048];
    bytes[..16].copy_from_slice(b"SQLite format 3\0");
    bytes[16..18].copy_from_slice(&2048u16.to_be_bytes());
    bytes[18] = 1;
    bytes[19] = 1;
    bytes[21] = 64;
    bytes[22] = 32;
    bytes[23] = 32;
    bytes[28..32].copy_from_slice(&(pages as u32).to_be_bytes());
    bytes[44..48].copy_from_slice(&4u32.to_be_bytes());
    bytes[56..60].copy_from_slice(&1u32.to_be_bytes());
    let mut schema = Vec::new();
    for (i, (name, columns, rows)) in tables.iter().enumerate() {
        schema.push(vec![
            T("table".into()),
            T((*name).into()),
            T((*name).into()),
            I(if i + 1 == tables.len() { last_page.unwrap_or(i as i64 + 2) } else { i as i64 + 2 }),
            T(format!("CREATE TABLE {name} ({columns})")),
        ]);
        leaf(&mut bytes[(i + 1) * 2048..(i + 2) * 2048], 0, rows);
    }
    leaf(&mut bytes[..2048], 100, &schema);
    bytes
}

pub(crate) fn photo_tables(root: (&str, &str)) -> Vec<(&'static str, &'static str, Vec<SqlValue>)> {
    use SqlValue::{Integer as I, Null as N, Text as T};
    vec![
        (
            "AgLibraryRootFolder",
            "id_local INTEGER PRIMARY KEY, absolutePath, name, relativePathFromCatalog",
            vec![N, T(root.0.into()), T("Photos".into()), T(root.1.into())],
        ),
        ("AgLibraryFolder", "id_local INTEGER PRIMARY KEY, rootFolder, pathFromRoot", vec![N, I(1), T("Photos/".into())]),
        ("AgLibraryFile", "id_local INTEGER PRIMARY KEY, folder, idx_filename", vec![N, I(1), T("test.ARW".into())]),
        (
            "Adobe_images",
            "id_local INTEGER PRIMARY KEY, id_global, rootFile, fileFormat, fileWidth, fileHeight, rating, pick",
            vec![N, T("fixture-image".into()), I(1), T("ARW".into()), I(20), I(10), I(5), I(1)],
        ),
    ]
}

/// Issue #4043: Lightroom keeps an image's caption in its `AgLibraryIPTC` table, and the XMP packet it caches for
/// the image may not restate it. The import takes the caption from the table, over the packet's; an empty one, another
/// image's row or no table leaves the caption the packet gives.
#[test]
fn a_catalog_caption_comes_from_lightrooms_iptc_table() {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-iptc-caption-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:description><rdf:Alt><rdf:li xml:lang="x-default">From the packet</rdf:li></rdf:Alt></dc:description></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let import_with = |iptc: Option<Vec<SqlValue>>, cached: bool| {
        let path = dir.join("captions.lrcat");
        let mut tables = photo_tables((dir.to_str().unwrap(), ""));
        if cached {
            tables.push(("Adobe_AdditionalMetadata", "id_local INTEGER PRIMARY KEY, image, xmp", vec![N, I(1), T(packet.into())]));
        }
        if let Some(row) = iptc {
            tables.push(("AgLibraryIPTC", "id_local INTEGER PRIMARY KEY, caption, copyright, image", row));
        }
        std::fs::write(&path, native_catalog(&tables)).unwrap();
        // reading counts every table, the IPTC one included, and leaves one unit for the job's validation stage
        let (total, done) = (std::sync::atomic::AtomicUsize::new(0), std::sync::atomic::AtomicUsize::new(0));
        read_source(&path, None, &std::sync::atomic::AtomicBool::new(false), &total, &done).unwrap();
        assert_eq!(done.into_inner() + 1, total.into_inner(), "the progress bar fills once validation completes");
        let mut s = crate::Session::new();
        let imported = s.execute("library.importLightroom", &json!({"path": path})).unwrap();
        let id = PhotoId(imported["mapping"]["1"].as_u64().unwrap());
        s.catalog.photo(id).unwrap().meta.caption.clone()
    };
    let import = |iptc| import_with(iptc, false);
    assert_eq!(import(Some(vec![N, T("Harbour at dawn".into()), N, I(1)])), "Harbour at dawn");
    assert_eq!(import(Some(vec![N, T("  ".into()), N, I(1)])), "", "a blank caption isn't one");
    assert_eq!(import(Some(vec![N, T("Another image's".into()), N, I(2)])), "", "only the image's own row");
    assert_eq!(import(None), "", "a catalog without the table imports as before");
    let cached = |iptc| import_with(iptc, true);
    assert_eq!(cached(None), "From the packet", "the packet's caption imports as before");
    assert_eq!(cached(Some(vec![N, T("Harbour at dawn".into()), N, I(1)])), "Harbour at dawn", "the table's caption wins");
    assert_eq!(cached(Some(vec![N, T("  ".into()), N, I(1)])), "From the packet", "a blank caption keeps the packet's");
    assert_eq!(cached(Some(vec![N, T("Another image's".into()), N, I(2)])), "From the packet", "another image's row keeps it");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn native_video_import_is_visible_in_video_filter() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-video-filter-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("videos.lrcat");
    let mut tables = photo_tables((dir.to_str().unwrap(), ""));
    tables[2].2[2] = SqlValue::Text("clip.MOV".into());
    tables[3].2[3] = SqlValue::Text("VIDEO".into());
    std::fs::write(&path, native_catalog(&tables)).unwrap();
    let mut s = crate::Session::new();
    let imported = s.execute("library.importLightroom", &json!({"path": path})).unwrap();
    let id = PhotoId(imported["mapping"]["1"].as_u64().unwrap());
    assert_eq!(s.catalog.photo(id).unwrap().kind, lightcraft_catalog::MediaKind::Video);
    s.execute("library.filter", &json!({"kind": "video"})).unwrap();
    assert_eq!(s.visible(), &[id]);
    s.execute("library.filter", &json!({"kind": "image"})).unwrap();
    assert!(s.visible().is_empty());
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.is_empty());
    s.execute("edit.redo", &json!({})).unwrap();
    s.execute("library.filter", &json!({"kind": "video"})).unwrap();
    assert_eq!(s.visible(), &[id]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn native_video_reimport_repairs_kind_without_losing_edits_or_memberships() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-video-reimport-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("videos.lrcat");
    let mut tables = photo_tables((dir.to_str().unwrap(), ""));
    tables[2].2[2] = SqlValue::Text("clip.MOV".into());
    tables[3].2[3] = SqlValue::Text("VIDEO".into());
    std::fs::write(&path, native_catalog(&tables)).unwrap();
    let mut s = crate::Session::new();
    let id = s.catalog.alloc_photo_id();
    let mut photo =
        Photo::new(id, Source::File { path: dir.join("Photos/clip.MOV").to_string_lossy().into() }, "clip.MOV", "VIDEO", 1920, 1080, "before");
    photo.rating = 5;
    photo.flag = Flag::Pick;
    photo.file_size = 1234;
    photo.content_hash = Some("existing-content".into());
    s.commit("Previous import", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let mut settings = lightcraft_develop::DevelopSettings::default();
    settings.light.exposure = 0.75;
    s.set_develop(id, settings, "Personal edit").unwrap();
    let peer_id = s.catalog.alloc_photo_id();
    let peer = Photo::new(peer_id, Source::File { path: "/missing/peer.jpg".into() }, "peer.jpg", "JPEG", 20, 10, "before");
    s.commit("Peer", Op::AddPhoto { photo: Box::new(peer) }).unwrap();
    let mut album = Album::new(s.catalog.alloc_album_id(), "Personal album");
    album.photos = vec![id, peer_id];
    s.commit("Album", Op::AddAlbum { album: album.clone() }).unwrap();
    let stack = lightcraft_catalog::Stack { id: s.catalog.alloc_stack_id(), photos: vec![id, peer_id], collapsed: false };
    s.commit("Stack", Op::AddStack { stack: stack.clone() }).unwrap();
    let before = s.catalog.to_snapshot();
    let mut expected = (**s.catalog.photo(id).unwrap()).clone();
    expected.kind = lightcraft_catalog::MediaKind::Video;
    s.execute("library.filter", &json!({"kind": "video"})).unwrap();
    assert!(s.visible().is_empty());
    let result = s.execute("library.importLightroom", &json!({"path": path})).unwrap();
    assert_eq!(result["mapping"]["1"], id.0);
    assert_eq!(result["imported"], 0);
    assert_eq!(result["preservedExistingEdits"], 1);
    assert_eq!(s.catalog.photo(id).unwrap().as_ref(), &expected);
    assert_eq!(s.visible(), &[id]);
    let after = s.catalog.to_snapshot();
    assert_eq!(s.catalog.album(album.id), Some(&album));
    assert_eq!(s.catalog.stack(stack.id), Some(&stack));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.to_snapshot(), before);
    assert!(s.visible().is_empty());
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.catalog.to_snapshot(), after);
    assert_eq!(s.visible(), &[id]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
#[cfg(any(target_os = "linux", windows))]
fn catalog_import_finds_the_wal_for_a_non_unicode_filename() {
    #[cfg(target_os = "linux")]
    let mut name = {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(vec![0xff])
    };
    #[cfg(windows)]
    let mut name = {
        use std::os::windows::ffi::OsStringExt;
        std::ffi::OsString::from_wide(&[0xd800])
    };
    name.push(format!("-lightcraft-catalog-wal-{}.lrcat", std::process::id()));
    let path = std::env::temp_dir().join(&name);
    name.push("-wal");
    let wal_path = std::env::temp_dir().join(&name);

    let mut tables = photo_tables(("/catalog/", ""));
    let main = native_catalog(&tables);
    tables[3].2[6] = SqlValue::Integer(3);
    let updated = native_catalog(&tables);

    // The fixture's fifth page holds Adobe_images. Commit its new rating in the WAL.
    const PAGE_SIZE: usize = 2048;
    let mut wal = vec![0; 32 + 24];
    wal[..4].copy_from_slice(&0x377f0682u32.to_be_bytes());
    wal[4..8].copy_from_slice(&3_007_000u32.to_be_bytes());
    wal[8..12].copy_from_slice(&(PAGE_SIZE as u32).to_be_bytes());
    let header_sum = wal_checksum(&wal[..24], false, (0, 0));
    wal[24..28].copy_from_slice(&header_sum.0.to_be_bytes());
    wal[28..32].copy_from_slice(&header_sum.1.to_be_bytes());
    wal.extend_from_slice(&updated[4 * PAGE_SIZE..5 * PAGE_SIZE]);
    let frame = &mut wal[32..];
    frame[..4].copy_from_slice(&5u32.to_be_bytes());
    frame[4..8].copy_from_slice(&5u32.to_be_bytes());
    let frame_sum = wal_checksum(&frame[24..], false, wal_checksum(&frame[..8], false, header_sum));
    frame[16..20].copy_from_slice(&frame_sum.0.to_be_bytes());
    frame[20..24].copy_from_slice(&frame_sum.1.to_be_bytes());

    std::fs::write(&path, main).unwrap();
    let before = read(&path).unwrap();
    std::fs::write(&wal_path, wal).unwrap();
    let after = read(&path);
    std::fs::remove_file(wal_path).unwrap();
    std::fs::remove_file(path).unwrap();
    assert_eq!(number(&before.photos[0].image, "rating"), 5);
    assert_eq!(number(&after.unwrap().photos[0].image, "rating"), 3);
}

#[test]
fn reads_native_sqlite_tables_without_lightroom_or_external_processes() {
    let bytes = native_catalog(&photo_tables(("/catalog/", "")));
    let path = std::env::temp_dir().join(format!("lightcraft-native-catalog-{}.lrcat", std::process::id()));
    std::fs::write(&path, &bytes).unwrap();
    let catalog = read(&path).unwrap();
    assert_eq!(catalog.photos.len(), 1);
    assert_eq!(catalog.photos[0].uuid, "fixture-image");
    assert_eq!(number(&catalog.photos[0].image, "rating"), 5);
    assert!(catalog.photos[0].path.ends_with("test.ARW"));
    // Put the required image table beyond the old 1 GiB cutoff without allocating it.
    // A main-file-sized allocation would defeat the purpose of the page-backed reader.
    // The large fixture relies on Unix sparse-file behavior; small parity runs everywhere.
    #[cfg(unix)]
    {
        let far_offset = 1u64 << 30;
        let bytes = native_catalog_with_last_table_page(&photo_tables(("/catalog/", "")), Some((far_offset / 2048 + 1) as i64));
        use std::io::{Seek, SeekFrom, Write};
        let mut sparse = std::fs::OpenOptions::new().write(true).truncate(true).open(&path).unwrap();
        sparse.write_all(&bytes).unwrap();
        sparse.set_len(far_offset + 2048).unwrap();
        sparse.seek(SeekFrom::Start(far_offset)).unwrap();
        sparse.write_all(&bytes[4 * 2048..5 * 2048]).unwrap();
        drop(sparse);
        let large = read(&path).unwrap();
        assert_eq!(serde_json::to_value(&large.photos).unwrap(), serde_json::to_value(&catalog.photos).unwrap());
        let mut session = crate::Session::new();
        session.execute("library.importLightroom", &json!({"path": path.to_string_lossy()})).unwrap();
        assert_eq!(session.catalog.len(), 1);
        assert_eq!(session.catalog.photos().next().unwrap().rating, 5);
        session.execute("edit.undo", &json!({})).unwrap();
        assert!(session.catalog.is_empty());
    }
    std::fs::write(&path, b"bad catalog").unwrap();
    assert!(read(&path).is_err());
    std::fs::remove_file(path).unwrap();
}

/// Reads `tables` as a catalog file and returns what the reader made of it.
fn read_tables(tables: &[(&str, &str, Vec<Vec<SqlValue>>)], name: &str) -> CatalogImport {
    let path = std::env::temp_dir().join(format!("lightcraft-{name}-{}.lrcat", std::process::id()));
    std::fs::write(&path, native_catalog_rows(tables, None)).unwrap();
    let catalog = read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    catalog
}

/// `tables` with each row as a one-row table, for [`native_catalog_rows`].
fn one_row(tables: Vec<(&'static str, &'static str, Vec<SqlValue>)>) -> Vec<(&'static str, &'static str, Vec<Vec<SqlValue>>)> {
    tables.into_iter().map(|(name, columns, row)| (name, columns, vec![row])).collect()
}

/// A catalog's keywords or captions count as read when their tables are there, also empty ones.
#[test]
fn the_reader_tells_empty_keyword_and_caption_tables_from_missing_ones() {
    let names = ("AgLibraryKeyword", "id_local INTEGER PRIMARY KEY, name, parent", Vec::new());
    let assignments = ("AgLibraryKeywordImage", "id_local INTEGER PRIMARY KEY, image, tag", Vec::new());
    let captions = ("AgLibraryIPTC", "id_local INTEGER PRIMARY KEY, caption, image", Vec::new());
    let read = |more: Vec<(&'static str, &'static str, Vec<Vec<SqlValue>>)>| {
        let mut tables = one_row(photo_tables(("/photos/", "")));
        tables.extend(more);
        let catalog = read_tables(&tables, "text-tables-read");
        (catalog.keywords_read, catalog.captions_read)
    };
    assert_eq!(read(Vec::new()), (false, false));
    assert_eq!(read(vec![captions.clone()]), (false, true));
    assert_eq!(read(vec![names.clone()]), (false, false), "keywords without their assignments say nothing of a photo");
    assert_eq!(read(vec![names.clone(), assignments.clone()]), (true, false));
    // a table without a column it is read for says nothing either
    for (table, columns) in [
        ("AgLibraryIPTC", "id_local INTEGER PRIMARY KEY, image"),
        ("AgLibraryIPTC", "id_local INTEGER PRIMARY KEY, caption"),
        ("AgLibraryKeyword", "id_local INTEGER PRIMARY KEY, parent"),
        ("AgLibraryKeywordImage", "id_local INTEGER PRIMARY KEY, image"),
        ("AgLibraryKeywordImage", "id_local INTEGER PRIMARY KEY, tag"),
    ] {
        let mut tables: Vec<_> = [&names, &assignments, &captions].into_iter().filter(|t| t.0 != table).cloned().collect();
        tables.push((table, columns, Vec::new()));
        let captions = table == "AgLibraryIPTC";
        assert_eq!(read(tables), (captions, !captions), "{table} ({columns})");
    }
}

#[test]
fn images_with_incomplete_records_are_skipped_not_fatal() {
    use SqlValue::{Integer as I, Text as T};
    // (table, column, value): the record that breaks, and the reason the import gives
    let cases = [
        (3, 2, I(2), SkipReason::MissingFile),                // Adobe_images.rootFile → no such file
        (2, 1, I(2), SkipReason::MissingFolder),              // AgLibraryFile.folder → no such folder
        (1, 1, I(2), SkipReason::MissingRoot),                // AgLibraryFolder.rootFolder → no such root
        (2, 2, T(String::new()), SkipReason::IncompletePath), // AgLibraryFile.idx_filename empty
    ];
    for (table, column, value, reason) in cases {
        let mut tables = one_row(photo_tables(("/catalog/", "")));
        tables[table].2[0][column] = value;
        let catalog = read_tables(&tables, &format!("skipped-{reason:?}"));
        assert!(catalog.photos.is_empty(), "{reason:?}");
        assert_eq!(catalog.skipped, [SkippedImage { image: 1, reason }]);
        assert!(catalog.warnings.is_empty(), "{reason:?}: {:?}", catalog.warnings);
    }
}

/// [`native_catalog_rows`] with each table's rows stored as SQLite stores a rowid alias: a row whose first value is a
/// whole number `n` (in an `id_local INTEGER PRIMARY KEY` table) gets rowid `n` and NULL in its place in the record,
/// so a record with id 0 has rowid 0. Rows must come in rowid order, ids in `0..2^56` (the test `varint`'s range).
fn native_catalog_by_rowid(tables: &[(&str, &str, Vec<Vec<SqlValue>>)]) -> Vec<u8> {
    let mut bytes = native_catalog_rows(tables, None);
    for (i, (name, columns, rows)) in tables.iter().enumerate() {
        assert!(columns.starts_with("id_local INTEGER PRIMARY KEY"), "{name}: no rowid alias");
        let mut last = None;
        let rows: Vec<_> = rows
            .iter()
            .enumerate()
            .map(|(at, values)| {
                let mut values = values.clone();
                let rowid = match values[0] {
                    SqlValue::Integer(id) => u64::try_from(id).ok().filter(|id| *id < 1 << 56).expect("an id in 0..2^56"),
                    // a NULL alias takes the next rowid, as in [`leaf`]
                    _ => last.map_or(at as u64 + 1, |r: u64| r + 1),
                };
                assert!(last.is_none_or(|r| r < rowid), "{name}: rows out of rowid order");
                last = Some(rowid);
                values[0] = SqlValue::Null;
                (rowid, values)
            })
            .collect();
        let page = &mut bytes[(i + 1) * 2048..(i + 2) * 2048];
        page.fill(0);
        leaf_with_rowids(page, 0, &rows);
    }
    bytes
}

/// A `rootFile`, `folder` or `rootFolder` that is NULL, text or a fraction names no record. It used to read as 0 (and
/// 1.5 as 1), so the image took the path of the record with that id; now it is skipped like an image whose record is
/// gone.
#[test]
fn an_image_whose_path_reference_is_not_a_whole_number_is_skipped() {
    use SqlValue::{Integer as I, Null as N, Real as R, Text as T};
    // (table, column, reason): the reference that is bad, and the reason the import gives
    let links = [(3, 2, SkipReason::MissingFile), (2, 1, SkipReason::MissingFolder), (1, 1, SkipReason::MissingRoot)];
    let mut wrong = Vec::new();
    for (table, column, reason) in links {
        for bad in [N, T("x".into()), R(0.5), R(1.5)] {
            let mut tables = one_row(photo_tables(("/catalog/", "")));
            // a record with id 0 (rowid 0, as SQLite stores it) before each step of the chain, where a reference
            // read as 0 would land
            tables[0].2.insert(0, vec![I(0), T("/zero/".into()), T("Zero".into()), T(String::new())]);
            tables[1].2.insert(0, vec![I(0), I(1), T("Zero/".into())]);
            tables[2].2.insert(0, vec![I(0), I(1), T("zero.ARW".into())]);
            let at = usize::from(table < 3);
            tables[table].2[at][column] = bad.clone();
            let path = std::env::temp_dir().join(format!("lightcraft-bad-link-{reason:?}-{}.lrcat", std::process::id()));
            std::fs::write(&path, native_catalog_by_rowid(&tables)).unwrap();
            let catalog = read(&path).unwrap();
            std::fs::remove_file(path).unwrap();
            let got = (catalog.photos.iter().map(|p| p.path.clone()).collect::<Vec<_>>(), catalog.skipped);
            if got != (Vec::new(), vec![SkippedImage { image: 1, reason }]) {
                wrong.push(format!("{} = {bad:?}: {got:?}", tables[table].0));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// What a person sees: an image whose `rootFile` is NULL used to import as the file whose id is 0, merging into that
/// file's photo and replacing its rating. It is skipped now, and the photo keeps its own rating.
#[test]
fn an_image_naming_no_file_does_not_merge_into_the_photo_of_file_0() {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-null-root-file-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
    let mut tables = one_row(photo_tables((dir.to_str().unwrap(), "")));
    tables[2].2[0][0] = I(0); // the file's id is 0 (its rowid, as SQLite stores it) …
    tables[3].2[0][2] = I(0); // … and photo 1 (rating 5) is that file's
    tables[3].2.push(vec![N, T("stray".into()), N, T("ARW".into()), I(20), I(10), I(1), I(0)]);
    let source = dir.join("source.lrcat");
    std::fs::write(&source, native_catalog_by_rowid(&tables)).unwrap();
    let mut s = crate::Session::new();
    s.media.file_probe = Some(Arc::new(|_| Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, ..Default::default() })));
    let r = s.execute("library.importLightroom", &json!({"path": source})).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let photos: Vec<_> = s.catalog.photos().map(|p| (p.file_name.clone(), p.rating)).collect();
    assert_eq!(photos, [("test.ARW".to_string(), 5)], "{r}");
    assert_eq!(r["mapping"].as_object().map(|m| m.keys().cloned().collect::<Vec<_>>()), Some(vec!["1".to_string()]), "{r}");
    assert_eq!(r["skipped"], json!([{"image": 2, "reason": "missingFile"}]), "{r}");
}

#[test]
fn a_virtual_copy_of_a_skipped_master_is_skipped_too() {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let mut tables = one_row(photo_tables(("/catalog/", "")));
    tables[3] = (
        "Adobe_images",
        "id_local INTEGER PRIMARY KEY, id_global, rootFile, masterImage, fileFormat, fileWidth, fileHeight, rating, pick",
        vec![
            // the master's file record is gone, so it is skipped …
            vec![N, T("master".into()), I(2), N, T("ARW".into()), I(20), I(10), I(5), I(1)],
            // … and its virtual copy goes with it, although its own file record is there
            vec![N, T("copy".into()), I(1), I(1), T("ARW".into()), I(20), I(10), I(3), I(0)],
        ],
    );
    let catalog = read_tables(&tables, "skipped-copy");
    assert!(catalog.photos.is_empty());
    assert_eq!(
        catalog.skipped,
        [SkippedImage { image: 1, reason: SkipReason::MissingFile }, SkippedImage { image: 2, reason: SkipReason::MasterSkipped }]
    );
    validate(&catalog).unwrap();
}

#[test]
fn skipped_images_are_in_the_import_report() {
    let mut data = sample();
    data.photos.retain(|p| p.source_id != 1);
    drop_copies_of(&mut data, &HashSet::from([1]));
    data.skipped.insert(0, SkippedImage { image: 1, reason: SkipReason::MissingFile });
    let mut s = crate::Session::new();
    let report = apply(&mut s, data, false).unwrap();
    assert_eq!(report["photos"], 0);
    assert_eq!(report["skipped"], json!([{"image": 1, "reason": "missingFile"}, {"image": 2, "reason": "masterSkipped"}]));
    assert_eq!(report["warnings"], json!([]));
}

#[test]
fn preparation_skips_missing_original_probes_but_keeps_catalog_records() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-offline-probes-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("source.lrcat");
    let root = dir.join("offline");
    let tables = photo_tables((root.to_str().unwrap(), ""));
    std::fs::write(&source, native_catalog(&tables)).unwrap();
    let mut s = crate::Session::new();
    let probes = Arc::new(AtomicUsize::new(0));
    let calls = probes.clone();
    s.media.file_probe = Some(Arc::new(move |_| {
        calls.fetch_add(1, Ordering::Relaxed);
        Err("a known-missing original must not be probed".into())
    }));
    let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source, false).unwrap();
    let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
    assert_eq!(probes.load(Ordering::Relaxed), 0);
    let result = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap();
    assert_eq!(result.report["imported"], 1);
    assert_eq!(result.report["failed"], json!([]));
    assert_eq!(result.report["missing"].as_array().unwrap().len(), 1);
    let photo = s.catalog.photos().next().unwrap();
    assert_eq!(photo.rating, 5);
    assert_eq!((photo.width, photo.height), (20, 10));
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn probed_original_is_counted_once_and_reimport_adds_nothing() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-present-probes-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    let source = dir.join("source.lrcat");
    std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
    std::fs::write(&source, native_catalog(&photo_tables((dir.to_str().unwrap(), "")))).unwrap();
    let mut s = crate::Session::new();
    let probes = Arc::new(AtomicUsize::new(0));
    let calls = probes.clone();
    s.media.file_probe = Some(Arc::new(move |_| {
        calls.fetch_add(1, Ordering::Relaxed);
        Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, ..Default::default() })
    }));
    for expected in [1, 0] {
        let mut job = crate::lightroom_job::LightroomJob::new(&mut s, source.clone(), false).unwrap();
        let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
        let completion = crate::lightroom_job::commit_prepared(&mut s, prepared).unwrap();
        assert_eq!(completion.report["imported"], expected);
        assert_eq!(completion.report["missing"], json!([]));
        assert_eq!(completion.report["failed"], json!([]));
        assert_eq!(s.catalog.len(), 1);
    }
    assert_eq!(probes.load(Ordering::Relaxed), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_root_missing_here_is_found_relative_to_the_catalog() {
    let dir = std::env::temp_dir().join(format!("lightcraft-relocated-catalog-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Lightroom")).unwrap();
    std::fs::create_dir_all(dir.join("RAW")).unwrap();
    let path = dir.join("Lightroom").join("Lightroom.lrcat");
    std::fs::write(&path, native_catalog(&photo_tables(("C:/Users/me/Project/RAW/", "../RAW/")))).unwrap();
    let catalog = read(&path).unwrap();
    assert_eq!(Path::new(&catalog.photos[0].path), dir.join("RAW").join("Photos").join("test.ARW"));
    assert!(catalog.warnings.iter().any(|w| w.contains("relative to the catalog")), "{:?}", catalog.warnings);
    // a relative path that leads nowhere keeps the recorded one
    std::fs::write(&path, native_catalog(&photo_tables(("C:/Users/me/Project/RAW/", "../Elsewhere/")))).unwrap();
    let catalog = read(&path).unwrap();
    assert!(Path::new(&catalog.photos[0].path).starts_with("C:/Users/me/Project/RAW/"), "{}", catalog.photos[0].path);
    assert!(catalog.warnings.is_empty(), "{:?}", catalog.warnings);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn originals_on_other_computers_are_never_looked_at_or_added() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-remote-roots-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
    let source = dir.join("source.lrcat");
    let mut roots = vec![r"\\192.0.2.1\share\".to_string(), "file://192.0.2.1/s/".to_string()];
    if cfg!(unix) {
        // `//<local folder>/` is a local folder to Linux, but a network path to the resolver.
        roots.push(format!("/{}/", dir.display()));
    }
    for root in &roots {
        std::fs::write(&source, native_catalog(&photo_tables((root, "")))).unwrap();
        let catalog = read(&source).unwrap();
        assert!(matches!(catalog.photos[0].original, Original::Refused(_)), "{root}: {:?}", catalog.photos[0]);
        assert!(catalog.warnings.iter().any(|w| w.contains("not opened")), "{root}: {:?}", catalog.warnings);
        let mut s = crate::Session::new();
        let probes = Arc::new(AtomicUsize::new(0));
        let calls = probes.clone();
        s.media.file_probe = Some(Arc::new(move |_| {
            calls.fetch_add(1, Ordering::Relaxed);
            Err("a refused original must not be probed".into())
        }));
        let report = import(&mut s, &source, false).unwrap();
        assert_eq!(probes.load(Ordering::Relaxed), 0, "{root}");
        assert_eq!(report["missing"].as_array().map(Vec::len), Some(1), "{root}: {report}");
        assert!(s.catalog.is_empty(), "{root}");
    }
    // An absolute folder path would replace the root.
    let mut tables = photo_tables((dir.to_str().unwrap(), ""));
    tables[1].2[2] = SqlValue::Text(format!("{}/Photos/", dir.display()));
    std::fs::write(&source, native_catalog(&tables)).unwrap();
    assert!(matches!(read(&source).unwrap().photos[0].original, Original::Refused(_)));
    // A root beside the catalog is followed.
    std::fs::write(&source, native_catalog(&photo_tables((dir.to_str().unwrap(), "")))).unwrap();
    let catalog = read(&source).unwrap();
    assert_eq!(catalog.photos[0].original, Original::Local);
    assert!(catalog.photos[0].original_is_file());
    // A root that moved is found through its path relative to the catalog.
    std::fs::write(&source, native_catalog(&photo_tables((r"\\192.0.2.1\share\", "./")))).unwrap();
    let catalog = read(&source).unwrap();
    assert!(catalog.photos[0].original_is_file(), "{:?}", catalog.photos[0]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn oversized_optional_table_warns_and_is_skipped() {
    let mut main = vec![0u8; 2 * 512];
    main[..16].copy_from_slice(b"SQLite format 3\0");
    main[16..18].copy_from_slice(&512u16.to_be_bytes());
    main[18] = 1;
    main[19] = 1;
    main[21] = 64;
    main[22] = 32;
    main[23] = 32;
    main[28..32].copy_from_slice(&2u32.to_be_bytes());
    main[44..48].copy_from_slice(&4u32.to_be_bytes());
    main[56..60].copy_from_slice(&1u32.to_be_bytes());
    main[100] = 0x0d;
    let page = &mut main[512..];
    page[0] = 0x0d;
    page[3..5].copy_from_slice(&1u16.to_be_bytes());
    let mut cell = varint((64 * 1024 * 1024 + 1) as u64);
    cell.extend(varint(1));
    let start = 500 - cell.len();
    page[start..start + cell.len()].copy_from_slice(&cell);
    page[8..10].copy_from_slice(&u16::try_from(start).unwrap_or(0).to_be_bytes());
    page[5..7].copy_from_slice(&u16::try_from(start).unwrap_or(0).to_be_bytes());
    let db = Database::open_with_wal(main, &[]).unwrap();
    let reader = Reader { db, tables: vec![LiveTable { name: "optional_history".into(), rootpage: 2, column_names: Some(vec!["payload".into()]) }] };
    let mut warnings = Vec::new();
    assert!(reader.table_if_read("optional_history", &[], &mut warnings).is_none(), "skipped, not read as empty");
    assert!(reader.optional_table("optional_history", &mut Vec::new()).is_empty());
    assert!(warnings.iter().any(|warning| warning.contains("optional_history")));
}

#[test]
fn an_xmp_packet_past_the_per_image_cap_is_left_out_without_dropping_later_ones() {
    use SqlValue::{Blob as B, Integer as I, Null as N};
    let zip = |packet: &[u8]| {
        let mut encoded = (packet.len() as u32).to_be_bytes().to_vec();
        encoded.extend(miniz_oxide::deflate::compress_to_vec_zlib(packet, 6));
        encoded
    };
    let small = b"<x:xmpmeta>example</x:xmpmeta>";
    let big = vec![b'x'; 100];
    // past the cap, a packet is not inflated at all: its body (not valid zlib) is never read
    let mut unread = 100u32.to_be_bytes().to_vec();
    unread.extend([0xff; 8]);
    // small packets after the oversized ones: each is under the cap on its own, so all are kept
    let mut rows = vec![vec![N, I(1), B(zip(small))], vec![N, I(2), B(zip(&big))], vec![N, I(3), B(unread)]];
    rows.extend((4..11).map(|i| vec![N, I(i), B(zip(small))]));
    let bytes = native_catalog_rows(&[("Adobe_AdditionalMetadata", "id_local INTEGER PRIMARY KEY, image, xmp", rows)], None);
    let path = std::env::temp_dir().join(format!("lightcraft-xmp-total-{}.lrcat", std::process::id()));
    std::fs::write(&path, bytes).unwrap();
    let db = Database::open_file_with_wal(FileSource::open(&path).unwrap(), &[]).unwrap();
    std::fs::remove_file(&path).unwrap();
    let reader = Reader { tables: db.live_tables().unwrap(), db };
    let (rows, warnings) = reader.xmp_table_within(small.len() + 1, MAX_XMP_TOTAL, &AtomicBool::new(false)).unwrap();
    assert_eq!(rows.len(), 10);
    assert_eq!(rows.iter().filter(|r| r.contains_key("xmp")).count(), 8, "only the two oversized packets are dropped");
    assert!(!rows[1].contains_key("xmp") && !rows[2].contains_key("xmp") && rows[2]["image"] == 3);
    assert_eq!(warnings.len(), 2);
    assert!(warnings[0].starts_with("image 2:") && warnings[1].starts_with("image 3:") && warnings[1].contains("exceeds"), "{warnings:?}");
}

/// The row maps of a table are charged for each entry's column name, so a huge name (cloned into every row) or
/// thousands of columns can't turn compact records into gigabytes; padded NULLs are no entries at all.
#[test]
fn row_entries_are_charged_against_a_per_table_budget() {
    let mut used = 0;
    let name = "x".repeat(100);
    let each = name.len() + ROW_ENTRY_OVERHEAD;
    assert!(charge_entry(&mut used, &name, 3 * each, "T").is_ok());
    assert!(charge_entry(&mut used, &name, 3 * each, "T").is_ok());
    assert!(charge_entry(&mut used, &name, 3 * each, "T").is_ok());
    let err = charge_entry(&mut used, &name, 3 * each, "T").unwrap_err();
    assert!(err.starts_with("T: "), "{err}");

    use SqlValue::{Integer as I, Null as N};
    let columns = (0..200).map(|i| format!("c{i}")).collect::<Vec<_>>().join(", ");
    let bytes = native_catalog_rows(&[("AgLibraryRootFolder", &format!("id_local INTEGER PRIMARY KEY, {columns}"), vec![vec![N, I(7)]])], None);
    let path = std::env::temp_dir().join(format!("lightcraft-padded-{}.lrcat", std::process::id()));
    std::fs::write(&path, bytes).unwrap();
    let db = Database::open_file_with_wal(FileSource::open(&path).unwrap(), &[]).unwrap();
    std::fs::remove_file(&path).unwrap();
    let reader = Reader { tables: db.live_tables().unwrap(), db };
    let rows = reader.table("AgLibraryRootFolder", true, &mut Vec::new()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].len(), 2, "{:?}", rows[0]);
}

#[test]
fn a_text_xmp_past_the_per_image_cap_is_left_out_alone() {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let rows = vec![
        vec![N, I(1), T("<x:xmpmeta/>".into())],
        vec![N, I(2), T("<x:xmpmeta>too long</x:xmpmeta>".into())],
        vec![N, I(3), T("<x:xmpmeta/>".into())],
    ];
    let bytes = native_catalog_rows(&[("Adobe_AdditionalMetadata", "id_local INTEGER PRIMARY KEY, image, xmp", rows)], None);
    let path = std::env::temp_dir().join(format!("lightcraft-xmp-text-{}.lrcat", std::process::id()));
    std::fs::write(&path, bytes).unwrap();
    let db = Database::open_file_with_wal(FileSource::open(&path).unwrap(), &[]).unwrap();
    std::fs::remove_file(&path).unwrap();
    let reader = Reader { tables: db.live_tables().unwrap(), db };
    let (rows, warnings) = reader.xmp_table_within(12, MAX_XMP_TOTAL, &AtomicBool::new(false)).unwrap();
    assert_eq!(rows.iter().filter(|r| r.contains_key("xmp")).count(), 2);
    assert!(!rows[1].contains_key("xmp") && warnings.len() == 1 && warnings[0].starts_with("image 2:"), "{warnings:?}");
}

/// Decoded XMP across `Adobe_AdditionalMetadata` is bounded in total: packets past the catalog-wide budget
/// are left out without inflating them (reported once), a later packet that still fits is kept, and
/// cancellation stops the loop immediately.
#[test]
fn xmp_packets_past_the_total_budget_are_left_out_with_one_warning_and_respect_cancel() {
    use SqlValue::{Blob as B, Integer as I, Null as N};
    let zip = |text: &str| {
        let mut out = (text.len() as u32).to_be_bytes().to_vec();
        out.extend(miniz_oxide::deflate::compress_to_vec_zlib(text.as_bytes(), 6));
        out
    };
    let big = "x".repeat(512 << 10);
    let bigger = "x".repeat(768 << 10);
    let small = "<x:xmpmeta/>";
    // row 4 has invalid zlib bytes: if the loop tried to inflate a packet that doesn't fit, it would warn per-image
    let mut unread = (512u32 << 10).to_be_bytes().to_vec();
    unread.extend([0xff; 8]);
    // row 2 overflows what is left after row 1; row 3 is small and still fits; row 4 no longer fits
    let rows = vec![vec![N, I(1), B(zip(&big))], vec![N, I(2), B(zip(&bigger))], vec![N, I(3), B(zip(small))], vec![N, I(4), B(unread)]];
    let bytes = native_catalog_rows(&[("Adobe_AdditionalMetadata", "id_local INTEGER PRIMARY KEY, image, xmp", rows)], None);
    let path = std::env::temp_dir().join(format!("lightcraft-xmp-budget-{}.lrcat", std::process::id()));
    std::fs::write(&path, bytes).unwrap();
    let db = Database::open_file_with_wal(FileSource::open(&path).unwrap(), &[]).unwrap();
    std::fs::remove_file(&path).unwrap();
    let reader = Reader { tables: db.live_tables().unwrap(), db };
    let (rows, warnings) = reader.xmp_table_within(MAX_XMP_PACKET, 1 << 20, &AtomicBool::new(false)).unwrap();
    assert_eq!(rows.len(), 4, "every row is still read");
    let kept = rows.iter().map(|r| r.contains_key("xmp")).collect::<Vec<_>>();
    assert_eq!(kept, [true, false, true, false], "the packets that fit are kept, even after one that didn't");
    let left_out = rows.iter().filter(|r| !r.contains_key("xmp")).count();
    assert_eq!(warnings.len(), 1, "one summary warning, not one per packet: {warnings:?}");
    assert!(warnings[0].starts_with(&left_out.to_string()), "the warning leads with the number of packets left out: {warnings:?}");
    assert!(warnings[0].contains("Adobe_AdditionalMetadata"), "the warning names the table: {warnings:?}");
    assert!(warnings[0].contains("more than 1 MiB"), "the warning names the budget that was exceeded: {warnings:?}");
    assert_eq!(reader.xmp_table_within(MAX_XMP_PACKET, 1 << 20, &AtomicBool::new(true)).unwrap_err(), "Lightroom import cancelled");
}

/// A catalog whose settings decode to more than the budget keeps every row, archives the settings that fit, and
/// says once how many it left out, instead of allocating whatever its BLOBs inflate to.
#[test]
fn settings_past_the_decode_budget_are_left_out_with_one_warning() {
    use crate::lightroom_fixture::{self as fixture, Field, Table};
    let dir = fixture::dir("history-budget");
    let catalog = dir.join("test.lrcat");
    let big = "x".repeat(512 << 10);
    let rows = (1..=4).map(|id| fixture::history_step(id, 1, id as f64, "Step", Field::Blob(fixture::compressed(&big)))).collect();
    fixture::write(&catalog, &[Table { name: "Adobe_libraryImageDevelopHistoryStep", columns: fixture::HISTORY_COLUMNS, rows }]);
    let db = Database::open_file_with_wal(FileSource::open(&catalog).unwrap(), &[]).unwrap();
    let reader = Reader { tables: db.live_tables().unwrap(), db };
    let mut warnings = Vec::new();
    let rows = reader.table_within("Adobe_libraryImageDevelopHistoryStep", true, 1 << 20, &mut warnings).unwrap();
    assert_eq!(rows.len(), 4, "every step is still read");
    assert_eq!(rows.iter().filter(|r| r.contains_key("text")).count(), 2, "the two steps within 1 MiB keep their settings");
    assert_eq!(warnings, ["2 history steps archived without their settings: more than 1 MiB of settings in Adobe_libraryImageDevelopHistoryStep"]);
    let _ = std::fs::remove_dir_all(dir);
}

/// A stream that inflates past the length its header declares is stopped there, not inflated up to 16 MiB first.
#[test]
fn a_stream_longer_than_its_declared_length_is_stopped_at_that_length() {
    let mut bytes = 10u32.to_be_bytes().to_vec();
    bytes.extend(miniz_oxide::deflate::compress_to_vec_zlib(&[b'x'; 1024], 6));
    assert_eq!(decode_compressed(&bytes, "settings"), Err("invalid compressed settings".to_string()));
    let mut exact = 1024u32.to_be_bytes().to_vec();
    exact.extend(miniz_oxide::deflate::compress_to_vec_zlib(&[b'x'; 1024], 6));
    assert_eq!(decode_compressed(&exact, "settings").map(|text| text.len()), Ok(1024), "exactly its length decodes");
}

/// Settings that fail to decode still cost their declared length, so a catalog of damaged rows can't make the
/// reader inflate without bound: past the budget, the rest are left out without being inflated.
#[test]
fn settings_that_fail_to_decode_still_count_against_the_budget() {
    use crate::lightroom_fixture::{self as fixture, Field, Table};
    let dir = fixture::dir("history-budget-bad");
    let catalog = dir.join("test.lrcat");
    let mut damaged = (512u32 << 10).to_be_bytes().to_vec();
    damaged.extend([1, 2, 3]);
    let rows = (1..=4).map(|id| fixture::history_step(id, 1, id as f64, "Step", Field::Blob(damaged.clone()))).collect();
    fixture::write(&catalog, &[Table { name: "Adobe_libraryImageDevelopHistoryStep", columns: fixture::HISTORY_COLUMNS, rows }]);
    let db = Database::open_file_with_wal(FileSource::open(&catalog).unwrap(), &[]).unwrap();
    let reader = Reader { tables: db.live_tables().unwrap(), db };
    let mut warnings = Vec::new();
    let rows = reader.table_within("Adobe_libraryImageDevelopHistoryStep", true, 1 << 20, &mut warnings).unwrap();
    assert_eq!(rows.len(), 4, "every step is still read");
    assert_eq!(
        warnings,
        [
            "image 1: history step 1: invalid compressed settings; archived without its settings",
            "image 1: history step 2: invalid compressed settings; archived without its settings",
            "2 history steps archived without their settings: more than 1 MiB of settings in Adobe_libraryImageDevelopHistoryStep",
        ],
        "the two damaged steps within 1 MiB are tried; the other two aren't"
    );
    let _ = std::fs::remove_dir_all(dir);
}
/// Lightroom stores `0000-00-00T00:00:00` for an "Unknown Date" photo. Importing it twice used to fail the whole
/// batch on the second import, when `SetCaptured` refused the value (#5001); now the date is skipped with a warning.
#[test]
fn a_zeroed_capture_date_is_skipped_with_a_warning_instead_of_failing_the_import() {
    const ZERO: &str = "0000-00-00T00:00:00";
    let mut data = sample();
    data.photos[1].image.insert("captureTime".into(), json!(ZERO));
    let mut s = crate::Session::new();
    let mut index = ImportIndex::default();
    let first = import_indexed(&mut s, data.clone(), &mut index).unwrap();
    // the second import finds the photos in the library and sets their capture time again
    let second = import_indexed(&mut s, data, &mut index).unwrap();
    assert_eq!(second["mapping"], first["mapping"], "{second}");
    assert!(s.catalog.photos().count() >= 2);
    assert!(s.catalog.photos().all(|p| p.captured.as_deref() != Some(ZERO)));
    for r in [&first, &second] {
        let warned = r["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).any(|w| w.contains(ZERO));
        assert!(warned, "{r}");
    }
}

/// A library record that an earlier release stored with the zeroed date (#5001) imports again: the
/// unreadable date is cleared with a warning instead of `SetCaptured` refusing the whole batch.
#[test]
fn a_zeroed_capture_date_already_in_the_library_is_cleared_on_reimport() {
    const ZERO: &str = "0000-00-00T00:00:00";
    let mut data = sample();
    let mut s = crate::Session::new();
    let mut index = ImportIndex::default();
    let first = import_indexed(&mut s, data.clone(), &mut index).unwrap();
    // what an earlier release left: the zeroed value stored unchecked on the photo record
    let id = s.catalog.photos().next().map(|p| p.id).unwrap();
    let mut legacy = (**s.catalog.photo(id).unwrap()).clone();
    legacy.captured = Some(ZERO.into());
    s.commit("legacy record", Op::Batch { ops: vec![Op::RemovePhoto { id }, Op::AddPhoto { photo: Box::new(legacy) }] }).unwrap();
    for photo in &mut data.photos {
        photo.image.insert("captureTime".into(), json!(ZERO));
    }
    let second = import_indexed(&mut s, data, &mut index).unwrap();
    assert_eq!(second["mapping"], first["mapping"], "{second}");
    assert!(s.catalog.photo(id).is_some_and(|p| p.captured.is_none()), "the unreadable date is cleared");
    assert!(s.catalog.photos().all(|p| p.captured.as_deref() != Some(ZERO)));
    let warned = second["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).any(|w| w.contains("library capture time"));
    assert!(warned, "{second}");
}

/// A new virtual copy of a library master that an earlier release stored with the zeroed date (#5001) is cloned
/// from that master. The copy must not inherit the unreadable date: `AddPhoto` doesn't check dates, so it would
/// be stored as is.
#[test]
fn a_new_virtual_copy_does_not_inherit_its_masters_zeroed_capture_date() {
    const ZERO: &str = "0000-00-00T00:00:00";
    let mut s = crate::Session::new();
    let mut index = ImportIndex::default();
    // the master alone is in the library first
    let mut masters = sample();
    masters.photos.retain(|p| number(&p.image, "masterImage") == 0);
    import_indexed(&mut s, masters, &mut index).unwrap();
    let id = s.catalog.photos().next().map(|p| p.id).unwrap();
    let mut legacy = (**s.catalog.photo(id).unwrap()).clone();
    legacy.captured = Some(ZERO.into());
    s.commit("legacy record", Op::Batch { ops: vec![Op::RemovePhoto { id }, Op::AddPhoto { photo: Box::new(legacy) }] }).unwrap();
    // the catalog now also has a virtual copy; neither has a readable capture time
    let mut data = sample();
    for photo in &mut data.photos {
        photo.image.insert("captureTime".into(), json!(ZERO));
    }
    let r = import_indexed(&mut s, data, &mut index).unwrap();
    let copy = s.catalog.photos().find(|p| p.copy_of == Some(id)).expect("the virtual copy was imported");
    assert_eq!(copy.captured, None, "the copy inherited the zeroed date: {r}");
    assert!(s.catalog.photos().all(|p| p.captured.as_deref() != Some(ZERO)), "{r}");
}

/// A side-table row whose `image` is missing, NULL, text or not a whole number names no photo. It used to read as
/// photo 0 (or 2.5 as photo 2), so a catalog with a photo whose `id_local` is 0 gave that photo other rows' keywords,
/// develop settings, XMP, history, snapshots and album membership. Such rows are left out with a warning per table;
/// the rows that name photo 0 still go to it. Every table is checked before the test fails, so each one shows.
#[test]
fn side_table_rows_without_a_photo_id_go_to_no_photo() {
    use SqlValue::{Integer as I, Null as N, Real as R, Text as T};
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-side-image-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("side.lrcat");
    let mut tables = one_row(photo_tables(("/catalog/", "")));
    tables[2].2.push(vec![I(2), I(1), T("two.ARW".into())]);
    tables[3].2 = vec![
        vec![I(0), T("zero".into()), I(1), T("ARW".into()), I(20), I(10), I(1), I(0)],
        vec![I(2), T("two".into()), I(2), T("ARW".into()), I(20), I(10), I(2), I(0)],
    ];
    let xmp = |title: &str| {
        T(format!(
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
             <rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:title><rdf:Alt>\
             <rdf:li xml:lang=\"x-default\">{title}</rdf:li></rdf:Alt></dc:title></rdf:Description></rdf:RDF></x:xmpmeta>"
        ))
    };
    // each table: photo 0's own row first, then rows that name no photo (a later row for the same key used to win)
    tables.extend([
        (
            "Adobe_imageDevelopSettings",
            "id_local INTEGER PRIMARY KEY, image, text",
            vec![vec![N, I(0), T("s = { Exposure2012 = 0.5 }".into())], vec![N, N, T("s = { Exposure2012 = 1.75 }".into())]],
        ),
        (
            "Adobe_AdditionalMetadata",
            "id_local INTEGER PRIMARY KEY, image, xmp",
            vec![vec![N, I(0), xmp("Own title")], vec![N, T("x".into()), xmp("Stray title")]],
        ),
        (
            "AgLibraryKeyword",
            "id_local INTEGER PRIMARY KEY, name",
            ["Own", "Two", "StrayNull", "StrayText", "StrayReal"].iter().map(|k| vec![N, T((*k).into())]).collect(),
        ),
        (
            "AgLibraryKeywordImage",
            "id_local INTEGER PRIMARY KEY, image, tag",
            vec![vec![N, I(0), I(1)], vec![N, I(2), I(2)], vec![N, N, I(3)], vec![N, T("abc".into()), I(4)], vec![N, R(2.5), I(5)]],
        ),
        (
            "Adobe_libraryImageDevelopHistoryStep",
            "id_local INTEGER PRIMARY KEY, image, name",
            vec![vec![N, I(0), T("Own step".into())], vec![N, N, T("Stray step".into())]],
        ),
        (
            "Adobe_libraryImageDevelopSnapshot",
            "id_local INTEGER PRIMARY KEY, image, name",
            vec![vec![N, I(0), T("Own snapshot".into())], vec![N, N, T("Stray snapshot".into())]],
        ),
        ("AgLibraryCollection", "id_local INTEGER PRIMARY KEY, name", vec![vec![N, T("Own album".into())], vec![N, T("Stray album".into())]]),
        ("AgLibraryCollectionImage", "id_local INTEGER PRIMARY KEY, collection, image", vec![vec![N, I(1), I(0)], vec![N, I(2), N]]),
    ]);
    std::fs::write(&path, native_catalog_rows(&tables, None)).unwrap();
    let catalog = read(&path).unwrap();
    let photo = |id: i64| catalog.photos.iter().find(|p| p.source_id == id).unwrap();
    let names = |rows: &[Row]| rows.iter().map(|r| text(r, "name").to_string()).collect::<Vec<_>>();
    let mut wrong = Vec::new();
    let mut check = |what: &str, ok: bool, got: String| {
        if !ok {
            wrong.push(format!("{what}: {got}"));
        }
    };
    check("photo 0 keywords", photo(0).keywords == ["Own"], format!("{:?}", photo(0).keywords));
    check("photo 0 develop", photo(0).settings == "s = { Exposure2012 = 0.5 }", photo(0).settings.clone());
    check("photo 0 XMP", photo(0).xmp.contains("Own title") && !photo(0).xmp.contains("Stray"), photo(0).xmp.clone());
    check("photo 0 history", names(&photo(0).history) == ["Own step"], format!("{:?}", names(&photo(0).history)));
    check("photo 0 snapshots", names(&photo(0).snapshots) == ["Own snapshot"], format!("{:?}", names(&photo(0).snapshots)));
    check("photo 2 keywords", photo(2).keywords == ["Two"], format!("{:?}", photo(2).keywords));
    let expected = [
        "Adobe_imageDevelopSettings: 1 record skipped; its image is not a photo id",
        "Adobe_AdditionalMetadata: 1 record skipped; its image is not a photo id",
        "AgLibraryKeywordImage: 3 records skipped; their image is not a photo id",
        "Adobe_libraryImageDevelopHistoryStep: 1 record skipped; its image is not a photo id",
        "Adobe_libraryImageDevelopSnapshot: 1 record skipped; its image is not a photo id",
        "AgLibraryCollectionImage: 1 record added to no album; its image is not a photo id",
    ];
    check("warnings", catalog.warnings == expected, format!("{:?}", catalog.warnings));
    let mut s = crate::Session::new();
    let report = s.execute("library.importLightroom", &json!({"path": path})).unwrap();
    let zero = PhotoId(report["mapping"]["0"].as_u64().unwrap());
    check("Own album", album_named(&s, "Own album").photos == [zero], format!("{:?}", album_named(&s, "Own album").photos));
    check("Stray album", album_named(&s, "Stray album").photos.is_empty(), format!("{:?}", album_named(&s, "Stray album").photos));
    let keywords = &s.catalog.photo(zero).unwrap().meta.keywords;
    check("imported photo 0 keywords", *keywords == ["Own"], format!("{keywords:?}"));
    std::fs::remove_dir_all(dir).unwrap();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Issue #6850: caption rows in `AgLibraryIPTC` whose `image` is missing, NULL, text or fractional name no photo.
/// They used to read as photo 0 (or 2.5 as photo 2), overwriting another photo's caption; `image_of` rejects them
/// and reports them like the other side tables.
#[test]
fn caption_rows_without_a_photo_id_go_to_no_photo() {
    use SqlValue::{Integer as I, Null as N, Real as R, Text as T};
    let with_iptc = |columns: &'static str, rows: Vec<Vec<SqlValue>>| {
        let mut tables = one_row(photo_tables(("/catalog/", "")));
        tables[2].2.push(vec![I(2), I(1), T("two.ARW".into())]);
        tables[3].2 = vec![
            vec![I(0), T("zero".into()), I(1), T("ARW".into()), I(20), I(10), I(1), I(0)],
            vec![I(2), T("two".into()), I(2), T("ARW".into()), I(20), I(10), I(2), I(0)],
        ];
        tables.push(("AgLibraryIPTC", columns, rows));
        read_tables(&tables, "lrcat-caption-image")
    };
    let caption = |catalog: &CatalogImport, id: i64| catalog.photos.iter().find(|p| p.source_id == id).unwrap().caption.clone();

    // valid rows first so stray rows placed after them would overwrite them if `number` were still used
    let catalog = with_iptc(
        "id_local INTEGER PRIMARY KEY, caption, copyright, image",
        vec![
            vec![N, T("Own zero".into()), N, I(0)],
            vec![N, T("Own two".into()), N, I(2)],
            vec![N, T("Stray real".into()), N, R(2.5)],
            vec![N, T("Stray null".into()), N, N],
            vec![N, T("Stray text".into()), N, T("2".into())],
        ],
    );
    assert!(catalog.captions_read);
    assert_eq!(caption(&catalog, 0), "Own zero");
    assert_eq!(caption(&catalog, 2), "Own two");
    assert_eq!(catalog.warnings, ["AgLibraryIPTC: 3 records skipped; their image is not a photo id"]);

    // a single invalid image cell in a complete schema reports the singular warning
    let single = with_iptc("id_local INTEGER PRIMARY KEY, caption, image", vec![vec![N, T("Stray null".into()), N]]);
    assert!(single.captions_read);
    assert_eq!(caption(&single, 0), "");
    assert_eq!(caption(&single, 2), "");
    assert_eq!(single.warnings, ["AgLibraryIPTC: 1 record skipped; its image is not a photo id"]);

    // missing `image` column leaves the table unreadable so inherited captions survive
    let missing = with_iptc("id_local INTEGER PRIMARY KEY, caption", vec![vec![N, T("Stray missing".into())]]);
    assert!(!missing.captions_read);
    assert_eq!(caption(&missing, 0), "");
    assert_eq!(caption(&missing, 2), "");
    assert_eq!(missing.warnings, ["skipping optional Lightroom table AgLibraryIPTC: it has no image column"]);
}

/// A photo's `id_local` is read through f64 ([`number`]), so past 2^53 it is rounded. Its side-table rows are rounded
/// the same way and still find it, with no warning, as before this check existed.
#[test]
fn side_table_rows_find_a_photo_whose_id_is_past_f64_precision() {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-large-image-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("large.lrcat");
    for id in [9_007_199_254_740_993_i64, 1_152_921_504_606_846_977, i64::MAX] {
        let mut tables = one_row(photo_tables(("/catalog/", "")));
        tables[3].2 = vec![vec![I(id), T("big".into()), I(1), T("ARW".into()), I(20), I(10), I(1), I(0)]];
        tables.extend([
            ("Adobe_imageDevelopSettings", "id_local INTEGER PRIMARY KEY, image, text", vec![vec![N, I(id), T("s = { Exposure2012 = 0.5 }".into())]]),
            ("AgLibraryKeyword", "id_local INTEGER PRIMARY KEY, name", vec![vec![N, T("Own".into())]]),
            ("AgLibraryKeywordImage", "id_local INTEGER PRIMARY KEY, image, tag", vec![vec![N, I(id), I(1)]]),
            ("Adobe_libraryImageDevelopSnapshot", "id_local INTEGER PRIMARY KEY, image, name", vec![vec![N, I(id), T("Own snapshot".into())]]),
            ("AgLibraryCollection", "id_local INTEGER PRIMARY KEY, name", vec![vec![N, T("Own album".into())]]),
            ("AgLibraryCollectionImage", "id_local INTEGER PRIMARY KEY, collection, image", vec![vec![N, I(1), I(id)]]),
        ]);
        std::fs::write(&path, native_catalog_rows(&tables, None)).unwrap();
        let catalog = read(&path).unwrap();
        let photo = &catalog.photos[0];
        assert_eq!(
            (photo.keywords.as_slice(), photo.settings.as_str(), photo.snapshots.len()),
            (&["Own".to_string()][..], "s = { Exposure2012 = 0.5 }", 1),
            "{id}"
        );
        assert!(catalog.warnings.is_empty(), "{id}: {:?}", catalog.warnings);
        let mut s = crate::Session::new();
        s.execute("library.importLightroom", &json!({"path": path})).unwrap();
        assert_eq!(album_named(&s, "Own album").photos.len(), 1, "{id}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// An XMP packet that can't be decoded is reported under its photo's id; a row that names no photo is reported under
/// its table, not as photo 0's.
#[test]
fn an_undecodable_xmp_packet_is_reported_under_its_own_image() {
    use SqlValue::{Blob as B, Integer as I, Null as N};
    let mut tables = one_row(photo_tables(("/catalog/", "")));
    tables.push((
        "Adobe_AdditionalMetadata",
        "id_local INTEGER PRIMARY KEY, image, xmp",
        vec![vec![N, I(1), B(b"bad".to_vec())], vec![N, N, B(b"bad".to_vec())]],
    ));
    let catalog = read_tables(&tables, "xmp-label");
    assert_eq!(
        catalog.warnings,
        [
            "image 1: truncated XMP header",
            "Adobe_AdditionalMetadata: truncated XMP header",
            "Adobe_AdditionalMetadata: 1 record skipped; its image is not a photo id"
        ]
    );
}

/// History-step and snapshot settings that can't be decoded are reported under their photo's id; a row whose image
/// is not a photo id (NULL, or 2.5, which `number` reads as photo 2) is reported under its table instead.
#[test]
fn undecodable_settings_are_reported_under_their_own_image() {
    use SqlValue::{Blob as B, Integer as I, Null as N, Real as R};
    let bad = || B(b"bad".to_vec());
    let mut tables = one_row(photo_tables(("/catalog/", "")));
    for table in ["Adobe_libraryImageDevelopHistoryStep", "Adobe_libraryImageDevelopSnapshot"] {
        tables.push((table, "id_local INTEGER PRIMARY KEY, image, text", vec![vec![N, I(1), bad()], vec![N, N, bad()], vec![N, R(2.5), bad()]]));
    }
    let catalog = read_tables(&tables, "settings-label");
    assert_eq!(
        catalog.warnings,
        [
            "image 1: history step 1: truncated settings header; archived without its settings",
            "Adobe_libraryImageDevelopHistoryStep: history step 2: truncated settings header; skipped",
            "Adobe_libraryImageDevelopHistoryStep: history step 3: truncated settings header; skipped",
            "Adobe_libraryImageDevelopHistoryStep: 2 records skipped; their image is not a photo id",
            "image 1: snapshot 1: truncated settings header; archived without its settings",
            "Adobe_libraryImageDevelopSnapshot: snapshot 2: truncated settings header; skipped",
            "Adobe_libraryImageDevelopSnapshot: snapshot 3: truncated settings header; skipped",
            "Adobe_libraryImageDevelopSnapshot: 2 records skipped; their image is not a photo id",
        ]
    );
}

#[test]
fn a_side_table_row_names_a_photo_only_by_a_whole_number() {
    let image = |v: Value| image_of(&row(json!({"image": v})));
    assert_eq!(image(json!(2)), Some(2));
    assert_eq!(image(json!(0)), Some(0));
    assert_eq!(image(json!(2.0)), Some(2));
    assert_eq!(image(json!(-3)), Some(-3));
    // as `number` reads a photo's `id_local`: rounded through f64, saturating at i64::MAX
    assert_eq!(image(json!(9_007_199_254_740_993_i64)), Some(9_007_199_254_740_992));
    assert_eq!(image(json!(i64::MAX)), Some(i64::MAX));
    for bad in [json!(null), json!(2.5), json!("2"), json!(1e19), json!(-1e19), json!(u64::MAX)] {
        assert_eq!(image(bad.clone()), None, "{bad}");
    }
    assert_eq!(image_of(&row(json!({"tag": 1}))), None);
}

/// A catalogue photo whose XMP names a profile made for one camera: an offline record (its file isn't read, so its
/// camera isn't known) keeps the profile, since a camera that isn't known is not another camera; a photo of the library
/// from another camera keeps its own profile, and the import says how many photos did (`keptOwnProfile`), as a file
/// import does. Before, the offline record lost the catalogue's profile (data loss), counted as kept.
#[test]
fn a_catalog_photo_keeping_its_own_profile_is_reported() {
    let restricted = || crate::cmd::lut_profiles::LutProfile {
        id: "lut:catalog-kept-s1".into(),
        name: "Catalog Kept S1".into(),
        group: "Catalog Kept".into(),
        file: String::new(),
        look: Some(crate::cmd::lut_profiles::LookInfo { camera_model: "Synthetic S1".into(), ..Default::default() }),
        imported_as: None,
    };
    let data_naming = |s: &crate::Session| {
        let mut data = sample();
        data.photos.retain(|p| number(&p.image, "masterImage") == 0);
        data.members.retain(|m| number(m, "image") != 2);
        let mut named = Photo::new(PhotoId(0), lightcraft_catalog::Source::File { path: "/missing/test.ARW".into() }, "test.ARW", "ARW", 20, 10, "t");
        let mut d = lightcraft_develop::DevelopSettings::default();
        d.profile.id = "lut:catalog-kept-s1".into();
        named.develop = Arc::new(d);
        data.photos[0].settings = String::new();
        data.photos[0].xmp = crate::sidecar::sidecar_packet(&named, &s.catalog);
        data
    };
    // an offline record: its camera isn't known, and it keeps what the catalogue gives it
    let mut s = crate::Session::new();
    s.lut_profiles.push(restricted());
    let data = data_naming(&s);
    let r = apply(&mut s, data, false).unwrap();
    let photo = s.catalog.photo(PhotoId(r["mapping"]["1"].as_u64().unwrap())).unwrap();
    assert_eq!(photo.develop.profile.id, "lut:catalog-kept-s1", "the catalogue's profile is kept: {r}");
    assert!(r.get("keptOwnProfile").is_none(), "{r}");
    // the library's photo of that file, from another camera: it keeps its own
    let mut s = crate::Session::new();
    s.lut_profiles.push(restricted());
    let other = library_photo(&mut s, "/missing/test.ARW", |p| {
        p.format = "ARW".into();
        p.kind = lightcraft_catalog::MediaKind::Raw;
        p.meta.camera = "Testmaker Synthetic X2".into();
    });
    let data = data_naming(&s);
    let r = apply(&mut s, data, true).unwrap();
    assert_eq!(r["mapping"]["1"].as_u64(), Some(other.0), "{r}");
    assert_ne!(s.catalog.photo(other).unwrap().develop.profile.id, "lut:catalog-kept-s1", "keeps its own profile: {r}");
    assert_eq!(r["keptOwnProfile"], 1, "{r}");
    // two catalogue rows of that file resolve to the one photo: it is counted once
    let mut s = crate::Session::new();
    s.lut_profiles.push(restricted());
    let other = library_photo(&mut s, "/missing/test.ARW", |p| {
        p.format = "ARW".into();
        p.kind = lightcraft_catalog::MediaKind::Raw;
        p.meta.camera = "Testmaker Synthetic X2".into();
    });
    let mut data = data_naming(&s);
    let mut twin = data.photos[0].clone();
    twin.source_id = 9001;
    twin.uuid = "twin-of-the-first-row".into();
    data.photos.push(twin);
    let r = apply(&mut s, data, true).unwrap();
    assert_eq!((r["mapping"]["1"].as_u64(), r["mapping"]["9001"].as_u64()), (Some(other.0), Some(other.0)), "{r}");
    assert_eq!(r["keptOwnProfile"], 1, "one photo kept its own profile: {r}");
    // the second row names no profile (no XMP, no settings): the photo still kept its own over the first row's. Before,
    // the second row started over and the import said nothing kept
    let twin_of = |s: &crate::Session, xmp: String| {
        let mut data = data_naming(s);
        let mut twin = data.photos[0].clone();
        (twin.source_id, twin.uuid, twin.xmp, twin.settings) = (9002, "a-twin-without-a-profile".into(), xmp, String::new());
        data.photos.push(twin);
        data
    };
    let library = || {
        let mut s = crate::Session::new();
        s.lut_profiles.push(restricted());
        let other = library_photo(&mut s, "/missing/test.ARW", |p| {
            p.format = "ARW".into();
            p.kind = lightcraft_catalog::MediaKind::Raw;
            p.meta.camera = "Testmaker Synthetic X2".into();
        });
        (s, other)
    };
    let (mut s, other) = library();
    let data = twin_of(&s, String::new());
    let r = apply(&mut s, data, true).unwrap();
    assert_eq!(r["mapping"]["9002"].as_u64(), Some(other.0), "{r}");
    assert_eq!(r["keptOwnProfile"], 1, "the first row's retention stays: {r}");
    // the second row gives it another profile, which fits: nothing kept
    let (mut s, _) = library();
    let mut vivid = Photo::new(PhotoId(0), lightcraft_catalog::Source::File { path: "/missing/test.ARW".into() }, "test.ARW", "ARW", 20, 10, "t");
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.profile.id = "lc.vivid".into();
    vivid.develop = Arc::new(d);
    let data = twin_of(&s, crate::sidecar::sidecar_packet(&vivid, &s.catalog));
    let r = apply(&mut s, data, true).unwrap();
    assert!(r.get("keptOwnProfile").is_none(), "another profile that fits: {r}");
}

/// Two catalogue rows that resolve to one library photo compose in order: the second row starts from what the first
/// staged, not from the stored photo. Before, a second row naming no profile (and no keywords) started over from the
/// library's record and its ops put back the stored profile and keywords over the first row's.
#[test]
fn a_repeated_catalog_row_starts_from_what_the_earlier_row_staged() {
    let mut s = crate::Session::new();
    let id = library_photo(&mut s, "/missing/test.ARW", |p| {
        p.format = "ARW".into();
        p.kind = lightcraft_catalog::MediaKind::Raw;
        p.meta.camera = "Testmaker Synthetic X2".into();
    });
    let stored_profile = s.catalog.photo(id).unwrap().develop.profile.id.clone();
    assert_ne!(stored_profile, "lc.vivid");
    let mut data = sample();
    data.photos.retain(|p| number(&p.image, "masterImage") == 0);
    data.members.retain(|m| number(m, "image") != 2);
    // the first row gives the photo a profile that fits it, and keywords
    let mut vivid = Photo::new(PhotoId(0), Source::File { path: "/missing/test.ARW".into() }, "test.ARW", "ARW", 20, 10, "t");
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.profile.id = "lc.vivid".into();
    vivid.develop = Arc::new(d);
    data.photos[0].settings = String::new();
    data.photos[0].xmp = crate::sidecar::sidecar_packet(&vivid, &s.catalog);
    data.photos[0].keywords = vec!["first-row-keyword".into()];
    // the second row of the same file names no profile, no settings and no keywords
    let mut twin = data.photos[0].clone();
    (twin.source_id, twin.uuid, twin.xmp, twin.settings, twin.keywords) =
        (9004, "a-twin-naming-nothing".into(), String::new(), String::new(), Vec::new());
    data.photos.push(twin);
    let r = apply(&mut s, data, true).unwrap();
    assert_eq!((r["mapping"]["1"].as_u64(), r["mapping"]["9004"].as_u64()), (Some(id.0), Some(id.0)), "{r}");
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!(photo.develop.profile.id, "lc.vivid", "the first row's profile stays: {r}");
    assert_eq!(photo.meta.keywords, vec!["first-row-keyword".to_string()], "the first row's keywords stay: {r}");
    assert!(r.get("keptOwnProfile").is_none(), "{r}");
}

/// Two edited catalogue rows of one library photo, with `updateExisting`: each row is a whole edit of the file, so the
/// photo's settings are the last row's alone, not the last row's on top of the earlier row's; its metadata still
/// composes. Before, a second row whose packet set only Contrast kept the first row's Exposure under it (#6298).
#[test]
fn a_later_edited_catalog_row_replaces_the_earlier_rows_settings() {
    let packet = |setting: &str| {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" {setting}/>
</rdf:RDF></x:xmpmeta>"#
        )
    };
    let import = |rows: &dyn Fn(&mut CatalogImport)| {
        let mut s = crate::Session::new();
        let id = library_photo(&mut s, "/missing/test.ARW", |p| {
            p.format = "ARW".into();
            p.kind = lightcraft_catalog::MediaKind::Raw;
        });
        let mut data = sample();
        data.photos.retain(|p| number(&p.image, "masterImage") == 0);
        data.members.retain(|m| number(m, "image") != 2);
        data.photos[0].settings = String::new();
        data.photos[0].xmp = packet(r#"crs:Exposure2012="-0.75""#);
        data.photos[0].keywords = vec!["first-row-keyword".into()];
        let mut twin = data.photos[0].clone();
        (twin.source_id, twin.uuid, twin.xmp, twin.keywords) = (9010, "a-twin-with-contrast".into(), packet(r#"crs:Contrast2012="+20""#), Vec::new());
        data.photos.push(twin);
        rows(&mut data);
        let r = apply(&mut s, data, true).unwrap();
        s.catalog.photo(id).map(|p| ((*p.develop).clone(), p.meta.keywords.clone())).unwrap_or_else(|| panic!("{r}"))
    };
    let (both, keywords) = import(&|_| {});
    let (second_alone, _) = import(&|data| {
        data.photos.remove(0);
    });
    assert_ne!(second_alone.light.contrast, lightcraft_develop::DevelopSettings::default().light.contrast, "the second row sets Contrast");
    assert_eq!(both, second_alone, "the photo's settings are the second row's alone");
    assert_eq!(keywords, vec!["first-row-keyword".to_string()], "the first row's keywords stay");
}

/// A later row of the same library photo whose packet carries only metadata (a caption, no develop values) is no edit
/// of its own: the photo keeps the earlier row's settings, and gets the later row's caption. A digest beside the caption
/// (`crs:AutoToneDigest`, bookkeeping that cannot change the render) is no edit either; an adjustment no setting maps
/// (an Upright transform) is one.
#[test]
fn a_later_catalog_row_with_only_metadata_in_its_packet_keeps_the_earlier_rows_settings() {
    // (a slider left at Lightroom's deferred value names no setting either, nor does a slider, curve or crop holding
    // an invalid value)
    for extra in [
        "",
        r#"crs:AutoToneDigest="0123456789ABCDEF""#,
        r#"crs:Contrast2012="-999999""#,
        r#"crs:Contrast2012="abc""#,
        r#"crs:Contrast2012="NaN""#,
        r#"crs:Contrast2012="1/0""#,
        r#"crs:Contrast2012="""#,
        r#"crs:Temperature="abc" crs:Tint="abc""#,
        r#"crs:Tint="inf""#,
        r#"crs:ToneCurvePV2012="abc""#,
        r#"crs:ToneCurvePV2012Red="0, NaN""#,
        r#"crs:CropLeft="abc" crs:CropTop="0.1" crs:CropWidth="100""#,
        r#"crs:HasCrop="True" crs:CropLeft="0.8" crs:CropRight="0.2""#,
    ] {
        let extra = if extra.is_empty() { String::new() } else { format!(r#"xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" {extra}"#) };
        assert_eq!(later_row_exposure(&extra), -0.75, "{extra:?}: the first row's exposure stays");
    }
    // (a packet with only an Upright transform is an edit, though no setting maps it: the row is the whole edit, as
    // alone, and starts from the stored settings)
    assert_eq!(later_row_exposure(r#"xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:UprightTransform_0="1,0,0.1,0,1,0,0,0,1""#), 0.0);
    // (and stays one beside a slider holding no number)
    assert_eq!(
        later_row_exposure(
            r#"xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Contrast2012="abc" crs:UprightTransform_0="1,0,0.1,0,1,0,0,0,1""#
        ),
        0.0
    );
}

/// A later row of the same library photo whose settings text can't be read and that has no packet is still an edited
/// row: the photo goes back to the stored settings with a warning, as that row imported alone leaves it, not to the
/// earlier row's. This is not the metadata-only row above, which has no settings text at all.
#[test]
fn a_later_catalog_row_with_unreadable_settings_gives_what_it_gives_alone() {
    let import = |with_first_row: bool| {
        let mut s = crate::Session::new();
        let id = library_photo(&mut s, "/missing/test.ARW", |p| {
            p.format = "ARW".into();
            p.kind = lightcraft_catalog::MediaKind::Raw;
        });
        let mut data = sample();
        data.photos.retain(|p| number(&p.image, "masterImage") == 0);
        data.members.retain(|m| number(m, "image") != 2);
        data.photos[0].settings = String::new();
        data.photos[0].xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="-0.75"/>
</rdf:RDF></x:xmpmeta>"#
            .into();
        let mut twin = data.photos[0].clone();
        (twin.source_id, twin.uuid, twin.xmp, twin.settings) =
            (9012, "a-twin-with-unreadable-settings".into(), String::new(), "s = { Exposure2012 = ".into());
        data.photos.push(twin);
        if !with_first_row {
            data.photos.remove(0);
        }
        let r = apply(&mut s, data, true).unwrap();
        let warned = r["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).any(|w| w.starts_with("image 9012 settings:"));
        assert!(warned, "the unreadable settings are warned of: {r}");
        s.catalog.photo(id).map(|p| (*p.develop).clone()).unwrap_or_else(|| panic!("{r}"))
    };
    let both = import(true);
    let alone = import(false);
    assert_eq!(alone.light.exposure, 0.0, "the row alone leaves the stored settings");
    assert_eq!(both, alone, "the photo is as the unreadable row alone leaves it");
}

/// Imports a library photo's two rows, the first with Exposure -0.75 and the second with no settings text and a
/// packet with a caption and `extra` (attributes of its description): the photo's exposure.
fn later_row_exposure(extra: &str) -> f64 {
    let mut s = crate::Session::new();
    let id = library_photo(&mut s, "/missing/test.ARW", |p| {
        p.format = "ARW".into();
        p.kind = lightcraft_catalog::MediaKind::Raw;
    });
    let mut data = sample();
    data.photos.retain(|p| number(&p.image, "masterImage") == 0);
    data.members.retain(|m| number(m, "image") != 2);
    data.photos[0].settings = String::new();
    data.photos[0].caption = String::new();
    data.photos[0].xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="-0.75"/>
</rdf:RDF></x:xmpmeta>"#
        .into();
    let mut twin = data.photos[0].clone();
    (twin.source_id, twin.uuid) = (9011, "a-twin-with-a-caption".into());
    twin.xmp = format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/" {extra}><dc:description><rdf:Alt><rdf:li xml:lang="x-default">a caption from the packet</rdf:li></rdf:Alt></dc:description></rdf:Description>
</rdf:RDF></x:xmpmeta>"#
    );
    data.photos.push(twin);
    let r = apply(&mut s, data, true).unwrap();
    let p = s.catalog.photo(id).unwrap_or_else(|| panic!("{r}"));
    assert_eq!(p.meta.caption, "a caption from the packet", "{extra:?}: the second row's caption is read");
    p.develop.light.exposure
}

/// Every before/after comparison of a repeated catalogue row is with the photo as the earlier row staged it. Here the
/// first row carries a partial packet from the other app (only an exposure value), which records the profile at that
/// read; the second row of the same file carries our own full sidecar packet, which reads none. Before, the second
/// row's empty marker was compared with the stored record's (also empty), no op cleared it, and the photo ended with
/// the second row's settings but the first row's marker, so a later sidecar save took its profile as read from the
/// other app's sidecar.
#[test]
fn a_repeated_catalog_row_compares_the_sidecar_read_profile_with_the_earlier_row() {
    let mut s = crate::Session::new();
    let id = library_photo(&mut s, "/missing/test.ARW", |p| {
        p.format = "ARW".into();
        p.kind = lightcraft_catalog::MediaKind::Raw;
    });
    assert_eq!(s.catalog.photo(id).unwrap().sidecar_read_profile, None);
    let mut data = sample();
    data.photos.retain(|p| number(&p.image, "masterImage") == 0);
    data.members.retain(|m| number(m, "image") != 2);
    data.photos[0].settings = String::new();
    data.photos[0].xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="+1.00"/>
</rdf:RDF></x:xmpmeta>"#
        .into();
    // the second row of the same file carries our own full packet
    let mut ours = Photo::new(PhotoId(0), Source::File { path: "/missing/test.ARW".into() }, "test.ARW", "ARW", 20, 10, "t");
    let mut d = lightcraft_develop::DevelopSettings::default();
    d.light.exposure = -0.5;
    ours.develop = Arc::new(d);
    let mut twin = data.photos[0].clone();
    (twin.source_id, twin.uuid, twin.xmp) = (9005, "a-twin-with-our-packet".into(), crate::sidecar::sidecar_packet(&ours, &s.catalog));
    data.photos.push(twin);
    // (the first row alone records the profile at that read)
    let mut first_only = data.clone();
    first_only.photos.truncate(1);
    let mut alone = crate::Session::new();
    let alone_id = library_photo(&mut alone, "/missing/test.ARW", |p| {
        p.format = "ARW".into();
        p.kind = lightcraft_catalog::MediaKind::Raw;
    });
    apply(&mut alone, first_only, true).unwrap();
    assert!(alone.catalog.photo(alone_id).unwrap().sidecar_read_profile.is_some(), "the first row's read is recorded");
    let r = apply(&mut s, data, true).unwrap();
    assert_eq!((r["mapping"]["1"].as_u64(), r["mapping"]["9005"].as_u64()), (Some(id.0), Some(id.0)), "{r}");
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!(photo.develop.light.exposure, -0.5, "the second row's settings: {r}");
    assert_eq!(photo.sidecar_read_profile, None, "the second row read our own packet: {r}");
}

/// An untouched later row of a library photo puts it back to its file import look, and with it the profile recorded
/// when a sidecar was read: the photo ends as that row alone leaves it. Before, it kept the record of the earlier
/// row's packet next to settings that packet never gave it, so a later save judged the wrong profile.
#[test]
fn an_untouched_later_row_puts_back_the_sidecar_read_profile() {
    for stored in [None, Some("lc.vivid".to_string())] {
        let import = |rows: std::ops::Range<usize>| {
            let mut s = crate::Session::new();
            let id = library_photo(&mut s, "/missing/test.ARW", |p| {
                p.format = "ARW".into();
                p.kind = lightcraft_catalog::MediaKind::Raw;
                p.sidecar_read_profile = stored.clone();
            });
            let mut data = sample();
            data.photos.retain(|p| number(&p.image, "masterImage") == 0);
            data.members.retain(|m| number(m, "image") != 2);
            data.photos.truncate(1);
            data.photos[0].settings = String::new();
            data.photos[0].xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="+1.00"/>
</rdf:RDF></x:xmpmeta>"#
                .into();
            let mut twin = data.photos[0].clone();
            (twin.source_id, twin.uuid, twin.xmp, twin.untouched) = (9006, "an-untouched-twin".into(), String::new(), true);
            data.photos.push(twin);
            data.photos = data.photos.drain(rows).collect();
            apply(&mut s, data, true).unwrap();
            let photo = s.catalog.photo(id).unwrap();
            (photo.sidecar_read_profile.clone(), photo.develop.light.exposure)
        };
        let (edited, untouched, both) = (import(0..1), import(1..2), import(0..2));
        assert_ne!(edited, untouched, "the first row's packet is read: {edited:?}");
        assert_eq!(untouched.0, stored, "an untouched row reads no packet");
        assert_eq!(both, untouched, "the untouched row comes last");
    }
}

/// A catalogue photo the other app marks untouched keeps a file import's settings, and that meets the profile a photo
/// keeps over one made for another camera: the untouched row's own profile is no edit and isn't carried, so it isn't
/// counted as kept; a photo this import's file step made, which kept its own profile over its default preset's, is
/// still counted (the untouched row leaves it as that step gave it); and `updateExisting` putting a library photo back
/// to its import look ends what an earlier row of the same import kept on it.
#[test]
fn an_untouched_catalog_photo_and_a_kept_own_profile() {
    let restricted = || crate::cmd::lut_profiles::LutProfile {
        id: "lut:untouched-kept-s1".into(),
        name: "Untouched Kept S1".into(),
        group: "Untouched Kept".into(),
        file: String::new(),
        look: Some(crate::cmd::lut_profiles::LookInfo { camera_model: "Synthetic S1".into(), ..Default::default() }),
        imported_as: None,
    };
    let library = || {
        let mut s = crate::Session::new();
        s.lut_profiles.push(restricted());
        let id = library_photo(&mut s, "/missing/test.ARW", |p| {
            p.format = "ARW".into();
            p.kind = lightcraft_catalog::MediaKind::Raw;
            p.meta.camera = "Testmaker Synthetic X2".into();
        });
        (s, id)
    };
    // one catalogue row of the library's photo naming the profile made for the other camera; `untouched` as marked
    let row = |s: &crate::Session, untouched: bool| {
        let mut data = sample();
        data.photos.retain(|p| number(&p.image, "masterImage") == 0);
        data.members.retain(|m| number(m, "image") != 2);
        let mut named = Photo::new(PhotoId(0), lightcraft_catalog::Source::File { path: "/missing/test.ARW".into() }, "test.ARW", "ARW", 20, 10, "t");
        let mut d = lightcraft_develop::DevelopSettings::default();
        d.profile.id = "lut:untouched-kept-s1".into();
        named.develop = Arc::new(d);
        data.photos[0].settings = String::new();
        data.photos[0].xmp = crate::sidecar::sidecar_packet(&named, &s.catalog);
        data.photos[0].untouched = untouched;
        data
    };
    // the untouched row's profile is not carried: nothing kept
    let (mut s, id) = library();
    let data = row(&s, true);
    let r = apply(&mut s, data, true).unwrap();
    assert_eq!(r["mapping"]["1"].as_u64(), Some(id.0), "{r}");
    assert_ne!(s.catalog.photo(id).unwrap().develop.profile.id, "lut:untouched-kept-s1", "{r}");
    assert!(r.get("keptOwnProfile").is_none(), "an untouched row carries no profile: {r}");
    // the photo this import's file step made and that kept its own profile there: the untouched row leaves it so
    for update_existing in [false, true] {
        let (mut s, id) = library();
        let data = row(&s, true);
        let mut files = crate::import::ImportReport { imported: vec![id.0], ..Default::default() };
        files.kept_own_profile_photos.insert(id.0);
        let mut index = ImportIndex::default();
        let missing_sources = HashSet::new();
        let undo0 = s.undo.len();
        let context = ApplyPrepared { update_existing, files, index: &mut index, archive_path: None, missing_sources: &missing_sources, undo0 };
        let r = apply_prepared(&mut s, data, context).unwrap().report;
        assert_eq!(r["mapping"]["1"].as_u64(), Some(id.0), "{r}");
        assert_eq!(r["keptOwnProfile"], 1, "the file step's retention stays (updateExisting {update_existing}): {r}");
    }
    // a touched row keeps the photo's own profile, then an untouched row of the same photo puts it back to its import
    // look: nothing it carried is left on it
    let (mut s, id) = library();
    let mut data = row(&s, false);
    let mut twin = row(&s, true).photos.remove(0);
    (twin.source_id, twin.uuid) = (9003, "an-untouched-twin".into());
    data.photos.push(twin);
    let r = apply(&mut s, data, true).unwrap();
    assert_eq!((r["mapping"]["1"].as_u64(), r["mapping"]["9003"].as_u64()), (Some(id.0), Some(id.0)), "{r}");
    assert!(r.get("keptOwnProfile").is_none(), "the untouched row's import look ends it: {r}");
    // the same rows the other way round: the touched row comes last and keeps the photo's own profile
    let (mut s, id) = library();
    let mut data = row(&s, true);
    let mut twin = row(&s, false).photos.remove(0);
    (twin.source_id, twin.uuid) = (9004, "a-touched-twin".into());
    data.photos.push(twin);
    let r = apply(&mut s, data, true).unwrap();
    assert_eq!(r["mapping"]["9004"].as_u64(), Some(id.0), "{r}");
    assert_eq!(r["keptOwnProfile"], 1, "{r}");
}

/// Two catalogue rows for one file that isn't in the library yet (here offline) make one record, as two rows for a
/// library photo do: the second row composes onto what the first staged and its settings win. Before, the second row
/// found the first row's record by its path, but not in the library (it was only staged), and added a second record
/// for the same file, starting from the first one's state.
#[test]
fn two_rows_for_a_file_not_in_the_library_make_one_record() {
    let mut s = crate::Session::new();
    let mut data = sample();
    data.photos.retain(|p| number(&p.image, "masterImage") == 0);
    data.members.retain(|m| number(m, "image") != 2);
    let mut twin = data.photos[0].clone();
    (twin.source_id, twin.uuid) = (9007, "a-twin-of-a-new-file".into());
    twin.image = row(json!({"id_local":9007,"rating":2,"fileFormat":"ARW","fileWidth":20,"fileHeight":10}));
    twin.settings = "s = { Exposure2012 = -0.75 }".into();
    data.photos.push(twin);
    let r = apply(&mut s, data, true).unwrap();
    assert_eq!(s.catalog.len(), 1, "one record for the file: {r}");
    assert_eq!(r["imported"], 1, "{r}");
    let id = s.catalog.photos().next().unwrap().id;
    assert_eq!((r["mapping"]["1"].as_u64(), r["mapping"]["9007"].as_u64()), (Some(id.0), Some(id.0)), "{r}");
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!(photo.develop.light.exposure, -0.75, "the last row's settings: {r}");
    assert_eq!(photo.rating, 2, "the last row's rating: {r}");
    // (one undo takes the record back out)
    s.undo_step().unwrap();
    assert_eq!(s.catalog.len(), 0);
}

/// The develop state of a record (its settings, import look, edit time, the profile a sidecar read recorded) and
/// whether the import counted it as keeping its own profile: what a later untouched row of a file not in the library
/// decides, as the row alone would.
fn develop_state(s: &crate::Session, r: &Value, source: u64) -> (lightcraft_develop::DevelopSettings, bool, Option<String>, Option<String>, bool) {
    let p = s.catalog.photo(PhotoId(r["mapping"][source.to_string()].as_u64().unwrap())).unwrap();
    let kept = r.get("keptOwnProfile").is_some();
    ((*p.develop).clone(), p.import_look.is_some(), p.edited.clone(), p.sidecar_read_profile.clone(), kept)
}

/// A later catalogue row that the other app marks untouched, of a file not in the library that an earlier row of the
/// same import added (offline here), gives the record the develop state the untouched row alone gives it, however the
/// earlier row left it: not the earlier row's edit time (a later import would take the record for an edited one and
/// skip the catalogue's settings), nor the earlier row's own profile kept over one made for another camera (the report
/// would count a photo that no longer has it), nor the profile the earlier row's packet was read beside. With
/// `updateExisting` too: the record is this import's own, not a library photo put back to its import look.
#[test]
fn an_untouched_later_row_of_a_staged_record_gives_it_the_rows_own_develop_state() {
    let restricted = crate::cmd::lut_profiles::LutProfile {
        id: "lut:staged-kept-s1".into(),
        name: "Staged Kept S1".into(),
        group: "Staged Kept".into(),
        file: String::new(),
        look: Some(crate::cmd::lut_profiles::LookInfo { camera_model: "Synthetic S1".into(), ..Default::default() }),
        imported_as: None,
    };
    let session = |preset: bool| {
        let mut s = crate::Session::new();
        s.lut_profiles.push(restricted.clone());
        if preset {
            // a default preset for raws naming the profile made for the other camera: the import look keeps the
            // record's own profile
            s.presets.push(lightcraft_develop::Preset {
                id: "user.1.staged-kept".into(),
                name: "Staged Kept".into(),
                group: "User".into(),
                settings: json!({"profile": {"id": "lut:staged-kept-s1"}, "detail": {"sharpen_amount": 61.0}}),
                favorite: false,
                builtin: false,
            });
            s.import_defaults.raw_preset = Some("user.1.staged-kept".into());
        }
        s
    };
    // (a packet names the camera of a file a film camera's scan made, `lc:scanCamera`: the record made from the
    // catalog's row alone has no other)
    let with_camera = |packet: String| {
        let lc = format!("xmlns:lc=\"{}\"", lightcraft_meta::LC_NS);
        let camera = "lc:scanCamera=\"Testmaker Synthetic X2\"";
        let out = if packet.contains(&lc) {
            packet.replacen(&lc, &format!("{lc} {camera}"), 1)
        } else {
            packet.replacen("<rdf:Description rdf:about=\"\"", &format!("<rdf:Description rdf:about=\"\" {lc} {camera}"), 1)
        };
        assert_ne!(out, packet);
        out
    };
    // two offline rows of the file: the first edited (its settings, and either our own packet naming the profile made
    // for another camera than the file's, which it keeps its own profile over, or the other app's partial packet, whose
    // read it records), the second untouched (with our packet, one naming the file's camera only: as the record has it
    // from the first, so whether it keeps its own profile over the default preset's is told by the same camera)
    let rows = |s: &crate::Session, ours: bool| {
        let mut data = sample();
        data.photos.retain(|p| number(&p.image, "masterImage") == 0);
        data.members.retain(|m| number(m, "image") != 2);
        let mut named = Photo::new(PhotoId(0), lightcraft_catalog::Source::File { path: "/missing/test.ARW".into() }, "test.ARW", "ARW", 20, 10, "t");
        let mut d = lightcraft_develop::DevelopSettings::default();
        d.profile.id = "lut:staged-kept-s1".into();
        named.develop = Arc::new(d);
        data.photos[0].xmp = if ours {
            with_camera(crate::sidecar::sidecar_packet(&named, &s.catalog))
        } else {
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="+1.00"/>
</rdf:RDF></x:xmpmeta>"#
                .into()
        };
        let mut twin = data.photos[0].clone();
        (twin.source_id, twin.uuid) = (9008, "an-untouched-twin-of-a-new-file".into());
        twin.image = row(json!({"id_local":9008,"rating":2,"fileFormat":"ARW","fileWidth":20,"fileHeight":10}));
        (twin.settings, twin.untouched) = (String::new(), true);
        twin.xmp = if ours {
            with_camera(
                r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about=""/>
</rdf:RDF></x:xmpmeta>"#
                    .into(),
            )
        } else {
            String::new()
        };
        data.photos.push(twin);
        data
    };
    let mut failures = Vec::new();
    for (ours, preset, update_existing) in (0..8).map(|i| (i & 4 != 0, i & 2 != 0, i & 1 != 0)) {
        {
            let case = format!("our packet {ours}, default preset {preset}, updateExisting {update_existing}");
            // the untouched row alone
            let mut alone = session(preset);
            let mut data = rows(&alone, ours);
            data.photos.remove(0);
            let r = apply(&mut alone, data, update_existing).unwrap();
            let expected = develop_state(&alone, &r, 9008);
            assert!(expected.2.is_none(), "{case}: an untouched record is unedited: {r}");
            // the edited row first: the record it stages carries its edit, kept profile and read
            let mut first = session(preset);
            let mut data = rows(&first, ours);
            data.photos.pop();
            let r = apply(&mut first, data, update_existing).unwrap();
            let edited = develop_state(&first, &r, 1);
            assert!(edited.2.is_some(), "{case}: the first row edits the record: {r}");
            if ours {
                assert!(edited.4, "{case}: the first row keeps the record's own profile: {r}");
            } else {
                assert!(edited.3.is_some(), "{case}: the first row records its packet's read: {r}");
            }
            // both rows: one record, as the untouched row alone leaves it
            let mut s = session(preset);
            let data = rows(&s, ours);
            let r = apply(&mut s, data, update_existing).unwrap();
            assert_eq!(s.catalog.len(), 1, "{case}: {r}");
            let got = develop_state(&s, &r, 9008);
            let mut wrong = |ok: bool, what: &str| {
                if !ok {
                    failures.push(format!("{case}: {what}"));
                }
            };
            // (the import look a record of the file's camera, as the first row's packet named it, gets: the default
            // preset's profile is made for another camera, so the record keeps its own)
            let mut look = (**s.catalog.photo(PhotoId(r["mapping"]["9008"].as_u64().unwrap())).unwrap()).clone();
            let look_kept = crate::import::apply_import_look(&s, &mut look);
            assert_eq!(look_kept, preset && ours, "{case}: kept over the default preset's profile on the camera's file only");
            wrong(got.2.is_none(), "the earlier row's edit time stays");
            wrong(got.4 == look_kept, "kept own profile is not what the untouched row's import look keeps");
            // (the untouched row's own packet, read: the profile the record ends with, as the import records it)
            let read = if ours { Some(got.0.profile.id.clone()) } else { expected.3.clone() };
            wrong(got.3 == read, "the earlier row's packet read stays");
            wrong(got.1 == look.import_look.is_some(), "the import look is not the untouched row's");
            wrong(got.0 == *look.develop, "the settings are not the untouched row's import look");
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// An edited later catalogue row of a file not in the library, after an untouched row of it that added the record
/// (offline here), supplies the mapped settings. The record keeps its import look and metadata from both rows.
/// Importing the same catalogue again with `updateExisting` leaves the record as it was.
#[test]
fn an_edited_later_row_after_an_untouched_one_gives_the_record_the_rows_own_develop_state() {
    let restricted = crate::cmd::lut_profiles::LutProfile {
        id: "lut:edited-later-s1".into(),
        name: "Edited Later S1".into(),
        group: "Edited Later".into(),
        file: String::new(),
        look: Some(crate::cmd::lut_profiles::LookInfo { camera_model: "Synthetic S1".into(), ..Default::default() }),
        imported_as: None,
    };
    let session = |preset: bool| {
        let mut s = crate::Session::new();
        s.lut_profiles.push(restricted.clone());
        if preset {
            s.presets.push(lightcraft_develop::Preset {
                id: "user.1.edited-later".into(),
                name: "Edited Later".into(),
                group: "User".into(),
                settings: json!({"profile": {"id": "lut:edited-later-s1"}, "detail": {"sharpen_amount": 61.0}}),
                favorite: false,
                builtin: false,
            });
            s.import_defaults.raw_preset = Some("user.1.edited-later".into());
        }
        s
    };
    // (a packet naming the camera of the file, `lc:scanCamera`, which a record made from the row alone has no other)
    let with_camera = |packet: String| {
        let lc = format!("xmlns:lc=\"{}\"", lightcraft_meta::LC_NS);
        let camera = "lc:scanCamera=\"Testmaker Synthetic X2\"";
        let out = if packet.contains(&lc) {
            packet.replacen(&lc, &format!("{lc} {camera}"), 1)
        } else {
            packet.replacen("<rdf:Description rdf:about=\"\"", &format!("<rdf:Description rdf:about=\"\" {lc} {camera}"), 1)
        };
        assert_ne!(out, packet);
        out
    };
    // two offline rows of the file: the first untouched (with our packet naming the camera only, or none), the second
    // edited (Exposure -0.75, with our packet naming the camera and the profile made for another camera, or the other
    // app's partial packet)
    let rows = |s: &crate::Session, ours: bool| {
        let mut data = sample();
        data.photos.retain(|p| number(&p.image, "masterImage") == 0);
        data.members.retain(|m| number(m, "image") != 2);
        data.photos[0].keywords = vec!["First".into()];
        (data.photos[0].settings, data.photos[0].untouched) = (String::new(), true);
        data.photos[0].xmp = if ours {
            with_camera(
                r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about=""/>
</rdf:RDF></x:xmpmeta>"#
                    .into(),
            )
        } else {
            String::new()
        };
        let mut twin = data.photos[0].clone();
        (twin.source_id, twin.uuid) = (9010, "an-edited-twin-of-a-new-file".into());
        twin.image = row(json!({"id_local":9010,"rating":2,"fileFormat":"ARW","fileWidth":20,"fileHeight":10}));
        (twin.settings, twin.untouched) = ("s = { Exposure2012 = -0.75 }".into(), false);
        twin.keywords = Vec::new();
        let mut named = Photo::new(PhotoId(0), lightcraft_catalog::Source::File { path: "/missing/test.ARW".into() }, "test.ARW", "ARW", 20, 10, "t");
        let mut d = lightcraft_develop::DevelopSettings::default();
        d.profile.id = "lut:edited-later-s1".into();
        named.develop = Arc::new(d);
        twin.xmp = if ours {
            with_camera(crate::sidecar::sidecar_packet(&named, &s.catalog))
        } else {
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="+1.00"/>
</rdf:RDF></x:xmpmeta>"#
                .into()
        };
        data.photos.push(twin);
        data
    };
    let mut failures = Vec::new();
    for (ours, preset, update_existing) in (0..8).map(|i| (i & 4 != 0, i & 2 != 0, i & 1 != 0)) {
        let case = format!("our packet {ours}, default preset {preset}, updateExisting {update_existing}");
        // Both rows resolve to one record. The edited row resets omitted mapped settings.
        let mut s = session(preset);
        let data = rows(&s, ours);
        let mut index = ImportIndex::default();
        let missing_sources = HashSet::new();
        let mut run = |s: &mut crate::Session, update_existing: bool| {
            let undo0 = s.undo.len();
            let files = crate::import::ImportReport::default();
            let context = ApplyPrepared { update_existing, files, index: &mut index, archive_path: None, missing_sources: &missing_sources, undo0 };
            apply_prepared(s, data.clone(), context).unwrap().report
        };
        let r = run(&mut s, update_existing);
        assert_eq!(s.catalog.len(), 1, "{case}: {r}");
        let got = develop_state(&s, &r, 9010);
        assert_eq!(got.0.light.exposure, -0.75, "{case}: the edited row's settings: {r}");
        assert!(got.2.is_some(), "{case}: the edited row edits the record: {r}");
        let p = s.catalog.photo(PhotoId(r["mapping"]["9010"].as_u64().unwrap())).unwrap();
        assert_eq!(got.0.detail.sharpen_amount, p.camera_defaults().detail.sharpen_amount, "{case}: omitted sharpening resets: {r}");
        if preset {
            assert_eq!(p.import_look.as_ref().unwrap().detail.sharpen_amount, 61.0, "{case}: the file import look is preserved: {r}");
        }
        assert_eq!(p.meta.keywords, vec!["First".to_string()], "{case}: the first row's keywords stay: {r}");
        assert_eq!(p.rating, 2, "{case}: the last row's rating: {r}");
        // the same catalogue again with `updateExisting`: the record is as the first import left it
        let r = run(&mut s, true);
        assert_eq!(s.catalog.len(), 1, "{case}: {r}");
        let again = develop_state(&s, &r, 9010);
        if again != got {
            failures.push(format!("{case}: the reimport changed the record: {again:?} != {got:?}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// The last row of a staged record decides the mapped settings when it has develop text.
/// A later row with no text retains the earlier settings. Both results survive reimport.
#[test]
fn a_reimport_of_two_rows_of_one_new_file_leaves_the_record_as_it_was() {
    for (text, exposure, contrast) in [("s = { Exposure2012 = -0.75 }", -0.75, 0.0), ("", 1.25, 17.0)] {
        let mut data = sample();
        data.photos.retain(|p| number(&p.image, "masterImage") == 0);
        data.members.retain(|m| number(m, "image") != 2);
        data.photos[0].settings = "s = { Exposure2012 = 1.25, Contrast2012 = 17 }".into();
        let mut twin = data.photos[0].clone();
        (twin.source_id, twin.uuid) = (9013, "a-second-row".into());
        twin.image = row(json!({"id_local":9013,"fileFormat":"ARW","fileWidth":20,"fileHeight":10}));
        twin.settings = text.into();
        data.photos.push(twin);
        let mut s = crate::Session::new();
        let mut index = ImportIndex::default();
        let missing_sources = HashSet::new();
        let mut run = |s: &mut crate::Session, update_existing: bool| {
            let undo0 = s.undo.len();
            let files = crate::import::ImportReport::default();
            let context = ApplyPrepared { update_existing, files, index: &mut index, archive_path: None, missing_sources: &missing_sources, undo0 };
            apply_prepared(s, data.clone(), context).unwrap().report
        };
        let r = run(&mut s, false);
        assert_eq!(s.catalog.len(), 1, "{r}");
        let first = develop_state(&s, &r, 9013);
        assert_eq!((first.0.light.exposure, first.0.light.contrast), (exposure, contrast), "{text:?}: {r}");
        let r = run(&mut s, true);
        assert_eq!(s.catalog.len(), 1, "{r}");
        assert_eq!(develop_state(&s, &r, 9013), first, "{text:?}: {r}");
    }
}

/// Two master rows of one file share a destination. A copy with no settings of its own inherits
/// the settings of the particular source row it names.
#[test]
fn virtual_copies_of_two_master_rows_of_a_new_file_keep_their_source_rows_settings() {
    let mut data = sample();
    let first_master = data.photos.iter_mut().find(|p| p.source_id == 1).unwrap();
    first_master.settings = "s = { Exposure2012 = 1.25 }".into();
    let mut second_master = first_master.clone();
    (second_master.source_id, second_master.uuid) = (9014, "a-second-master-row".into());
    second_master.image = row(json!({"id_local":9014,"fileFormat":"ARW","fileWidth":20,"fileHeight":10}));
    second_master.settings = "s = { Exposure2012 = -0.75 }".into();
    let first_copy = data.photos.iter_mut().find(|p| p.source_id == 2).unwrap();
    first_copy.settings.clear();
    first_copy.xmp.clear();
    let mut second_copy = first_copy.clone();
    (second_copy.source_id, second_copy.uuid) = (9015, "a-copy-of-the-second-row".into());
    second_copy.image = row(json!({"id_local":9015,"masterImage":9014,"copyName":"Second copy"}));
    data.photos.extend([second_master, second_copy]);

    let mut s = crate::Session::new();
    let r = apply(&mut s, data, true).unwrap();
    assert_eq!(s.catalog.len(), 3, "one shared destination and two copies: {r}");
    let master = s.catalog.photo(PhotoId(r["mapping"]["1"].as_u64().unwrap())).unwrap();
    assert_eq!(r["mapping"]["9014"], r["mapping"]["1"], "{r}");
    assert_eq!(master.develop.light.exposure, -0.75, "the last master row wins: {r}");
    for (id, exposure) in [("2", 1.25), ("9015", -0.75)] {
        let copy = s.catalog.photo(PhotoId(r["mapping"][id].as_u64().unwrap())).unwrap();
        assert_eq!(copy.copy_of, Some(master.id), "{r}");
        assert_eq!(copy.develop.light.exposure, exposure, "copy {id} inherits its own source row: {r}");
    }
}

/// Two catalogue rows of one file are one photo, and an album lists it once (in collection order): a new album, and
/// photos added to an album an earlier import made. Both for a file not in the library (offline here), whose rows now
/// make one record, and for a library photo both rows resolve to.
#[test]
fn two_rows_of_one_file_in_a_collection_make_one_album_member() {
    let rows = || {
        let mut data = sample();
        data.photos.retain(|p| number(&p.image, "masterImage") == 0);
        data.members.retain(|m| number(m, "image") != 2);
        let mut twin = data.photos[0].clone();
        (twin.source_id, twin.uuid) = (9011, "a-twin-in-a-collection".into());
        twin.image = row(json!({"id_local":9011,"fileFormat":"ARW","fileWidth":20,"fileHeight":10}));
        data.photos.push(twin);
        data.members.push(row(json!({"collection":10,"image":9011,"positionInCollection":"c"})));
        data
    };
    let keepers = |s: &crate::Session| s.catalog.albums().find(|a| a.name == "Keepers").unwrap().photos.clone();
    // a file not in the library: one record, once in the new album
    let mut s = crate::Session::new();
    let r = apply(&mut s, rows(), true).unwrap();
    assert_eq!(s.catalog.len(), 1, "{r}");
    let id = PhotoId(r["mapping"]["1"].as_u64().unwrap());
    assert_eq!(keepers(&s), vec![id], "{r}");
    // a library photo both rows resolve to: once in the new album
    let mut s = crate::Session::new();
    let id = library_photo(&mut s, "/missing/test.ARW", |_| {});
    let r = apply(&mut s, rows(), true).unwrap();
    assert_eq!((r["mapping"]["1"].as_u64(), r["mapping"]["9011"].as_u64()), (Some(id.0), Some(id.0)), "{r}");
    assert_eq!(keepers(&s), vec![id], "{r}");
    // the album an earlier import made without the photo: the reimport adds it once
    let mut s = crate::Session::new();
    let id = library_photo(&mut s, "/missing/test.ARW", |_| {});
    let mut data = rows();
    data.members.retain(|m| number(m, "collection") != 10);
    // (one import index for both runs, as a library on disk keeps it: the reimport finds the album again)
    let mut index = ImportIndex::default();
    let missing_sources = HashSet::new();
    let mut run = |s: &mut crate::Session, data| {
        let undo0 = s.undo.len();
        let files = crate::import::ImportReport::default();
        let context = ApplyPrepared { update_existing: true, files, index: &mut index, archive_path: None, missing_sources: &missing_sources, undo0 };
        apply_prepared(s, data, context).unwrap().report
    };
    let r = run(&mut s, data);
    assert_eq!(keepers(&s), Vec::<PhotoId>::new(), "{r}");
    let r = run(&mut s, rows());
    assert_eq!(s.catalog.albums().filter(|a| a.name == "Keepers").count(), 1, "{r}");
    assert_eq!(keepers(&s), vec![id], "{r}");
}

/// The report's missing files list a file once however many catalogue rows name it (two rows of one file make one
/// record).
#[test]
fn two_rows_of_one_missing_file_list_it_once() {
    let mut s = crate::Session::new();
    let mut data = sample();
    data.photos.retain(|p| number(&p.image, "masterImage") == 0);
    data.members.retain(|m| number(m, "image") != 2);
    let mut twin = data.photos[0].clone();
    (twin.source_id, twin.uuid) = (9012, "a-twin-of-a-missing-file".into());
    twin.image = row(json!({"id_local":9012,"fileFormat":"ARW","fileWidth":20,"fileHeight":10}));
    data.photos.push(twin);
    let r = apply(&mut s, data, true).unwrap();
    assert_eq!(s.catalog.len(), 1, "{r}");
    assert_eq!(r["missing"], json!(["/missing/test.ARW"]), "{r}");
}

/// With `updateExisting` off, a library photo with edits of its own keeps them, and with them the record of the
/// profile its settings had when another app's sidecar was read: the row's packet (the other app's) is not what the
/// photo's settings came from. Before, the row's read recorded its profile over the kept settings, so a later save
/// compared the library's own profile with one no read had given it.
#[test]
fn a_kept_library_edit_keeps_its_sidecar_read_profile() {
    let mut s = crate::Session::new();
    let id = library_photo(&mut s, "/missing/test.ARW", |p| {
        p.format = "ARW".into();
        p.kind = lightcraft_catalog::MediaKind::Raw;
        Arc::make_mut(&mut p.develop).light.exposure = 0.3;
        edited_here(p);
    });
    assert_eq!(s.catalog.photo(id).unwrap().sidecar_read_profile, None);
    let mut data = sample();
    data.photos.retain(|p| number(&p.image, "masterImage") == 0);
    data.members.retain(|m| number(m, "image") != 2);
    data.photos[0].xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="+1.00"/>
</rdf:RDF></x:xmpmeta>"#
        .into();
    let r = apply(&mut s, data, false).unwrap();
    assert_eq!(r["preservedExistingEdits"], 1, "{r}");
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!(photo.develop.light.exposure, 0.3, "the library's own edit stays: {r}");
    assert_eq!(photo.sidecar_read_profile, None, "no read of the row's packet is recorded over the kept edit: {r}");
}

/// A catalog XMP packet older than the develop text: settings Lightroom has since set back to zero
/// (and so leaves out of the text) still at their old values, a mask, a spot (which only the XMP
/// gives the import: the text's `RetouchAreas` isn't read), and metadata.
const STALE_XMP: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmlns:dc="http://purl.org/dc/elements/1.1/"
 xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4" crs:Exposure2012="+2" crs:Clarity2012="+30" crs:Texture="+12" crs:LuminanceSmoothing="25">
 <dc:title><rdf:Alt><rdf:li xml:lang="x-default">Harbour at dawn</rdf:li></rdf:Alt></dc:title>
 <dc:creator><rdf:Seq><rdf:li>Example Photographer</rdf:li></rdf:Seq></dc:creator>
 <crs:MaskGroupBasedCorrections><rdf:Seq>
  <rdf:li><rdf:Description crs:What="Correction" crs:CorrectionAmount="1" crs:LocalExposure2012="-0.25">
   <crs:CorrectionMasks><rdf:Seq><rdf:li crs:What="Mask/Gradient" crs:FullX="0.1" crs:FullY="0.2" crs:ZeroX="0.3" crs:ZeroY="0.6"/></rdf:Seq></crs:CorrectionMasks>
  </rdf:Description></rdf:li>
 </rdf:Seq></crs:MaskGroupBasedCorrections>
 <crs:RetouchAreas><rdf:Seq>
  <rdf:li><rdf:Description crs:SpotType="heal" crs:SourceState="sourceSetExplicitly" crs:SourceX="0.45" crs:OffsetY="0.3" crs:Opacity="1" crs:Feather="0">
   <crs:Masks><rdf:Seq><rdf:li crs:What="Mask/Ellipse" crs:X="0.4" crs:Y="0.3" crs:SizeX="0.01" crs:SizeY="0.015"/></rdf:Seq></crs:Masks>
  </rdf:Description></rdf:li>
 </rdf:Seq></crs:RetouchAreas>
</rdf:Description></rdf:RDF></x:xmpmeta>"#;

/// One catalog photo (offline original) with `settings` as its develop text and [`STALE_XMP`].
fn stale_xmp_catalog(settings: &str) -> CatalogImport {
    let mut data = sample();
    data.photos.truncate(1);
    data.photos[0].image.remove("masterImage");
    // crop edges are read only against the stored image the row describes
    data.photos[0].image.insert("orientation".into(), json!("AB"));
    data.photos[0].image.insert("fileWidth".into(), json!(20));
    data.photos[0].image.insert("fileHeight".into(), json!(10));
    data.photos[0].settings = settings.into();
    data.photos[0].xmp = STALE_XMP.into();
    data
}

/// (exposure, clarity, texture, luminance noise reduction, masks, spots) of `p`'s develop settings.
fn stale_xmp_develop(p: &Photo) -> (f64, f64, f64, f64, usize, usize) {
    let d = &p.develop;
    (d.light.exposure, d.effects.clarity, d.effects.texture, d.detail.nr_luminance, d.masks.len(), d.spots.len())
}

/// Lightroom leaves settings at their defaults out of a photo's develop text, and the catalog's
/// XMP can be older than the text: the text decides every setting it can carry, so one it leaves
/// out is at its default, not the XMP's value nor what the record had. The XMP still gives the
/// photo its metadata and what the import can't read from the text (spots). For a record the
/// import makes (here an offline original) and for every record found before it whose develop
/// settings take the catalog's.
#[test]
fn the_catalog_develop_text_wins_over_its_xmp() {
    let text = "s = { Exposure2012 = 0.5 }";
    let mut got = Vec::new();
    // a record the import makes
    let mut s = crate::Session::new();
    apply(&mut s, stale_xmp_catalog(text), false).unwrap();
    let p = s.catalog.photos().next().unwrap();
    got.push(("new record", stale_xmp_develop(p), p.meta.title.clone()));
    assert_eq!(p.meta.creator, "Example Photographer");
    assert_eq!(p.rating, 2, "the catalog's rating, over the XMP's");
    // records there before, each with settings of its own the text leaves out (Clarity 15,
    // Texture 5, a mask): in the library unedited (Existing), browsed in Local and changed since
    // (Promoted), and either with an edit made in LightCraft, which "update existing" replaces
    // with the catalog's settings
    let cases: [(&str, bool, bool, bool); 4] = [
        ("library, unedited", false, false, false),
        ("Local, changed", true, false, false),
        ("library, edited", false, true, true),
        ("Local, edited", true, true, true),
    ];
    for (case, local, edited, update_existing) in cases {
        let mut s = crate::Session::new();
        let id = library_photo(&mut s, "/missing/test.ARW", |p| {
            p.local = local;
            p.rating = 3;
            let mask = json!({"masks": [{"name": "Sky", "components": [{"shape": {"kind": "linear", "start": {"x": 0.5, "y": 0.0}, "end": {"x": 0.5, "y": 0.5}}}]}]});
            let mut d = p.develop.merged(&mask).unwrap();
            d.effects.clarity = 15.0;
            d.effects.texture = 5.0;
            if edited {
                d.light.exposure = -1.0;
                edited_here(p);
            }
            p.develop = Arc::new(d);
        });
        assert_eq!(s.catalog.photo(id).unwrap().develop.masks.len(), 1, "{case}: the record's own mask");
        let r = apply(&mut s, stale_xmp_catalog(text), update_existing).unwrap();
        assert_eq!(r["preservedExistingEdits"], 0, "{case}");
        let p = s.catalog.photo(id).unwrap();
        got.push((case, stale_xmp_develop(p), p.meta.title.clone()));
    }
    let want = ["new record", "library, unedited", "Local, changed", "library, edited", "Local, edited"]
        .map(|case| (case, (0.5, 0.0, 0.0, 0.0, 0, 1), "Harbour at dawn".to_string()));
    assert_eq!(got, want);
}

#[test]
fn catalog_develop_text_resets_omitted_crop_and_preserves_unusable_crop() {
    let cached = CropGeometry { rect: Rect::new(0.125, 0.25, 0.75, 0.875), angle: 0.0 };
    let changed = CropGeometry { rect: Rect::new(0.25, 0.0, 0.875, 1.0), angle: 0.0 };
    let full = CropGeometry::default();
    for (crop, want) in [
        ("CropLeft = 0.875, CropRight = 0.25,", cached),
        ("CropLeft = 'invalid', CropRight = 0.875,", cached),
        ("CropLeft = -999999, CropRight = 0.875,", cached),
        ("CropAngle = -999999,", cached),
        ("CropLeft = {}, CropRight = 0.875,", cached),
        ("CropLeft = nil, CropRight = 0.875,", cached),
        ("HasCrop = 'invalid', CropRight = 0.875,", cached),
        ("HasCrop = false, CropLeft = -999999,", full),
        ("CropLeft = 0.25, CropRight = 0.875,", changed),
        ("", full),
    ] {
        let mut s = crate::Session::new();
        let mut data = stale_xmp_catalog(&format!("s = {{ {crop} Exposure2012 = 0.5 }}"));
        data.photos[0].xmp = STALE_XMP.replace(
            r#"crs:Exposure2012="+2""#,
            r#"crs:Exposure2012="+2" crs:HasCrop="True" crs:CropLeft="0.125" crs:CropTop="0.25" crs:CropRight="0.75" crs:CropBottom="0.875""#,
        );
        let report = apply(&mut s, data, false).unwrap();
        let p = s.catalog.photos().next().unwrap();
        assert_eq!(p.develop.crop.geometry, want, "{crop:?}: {report}");
        assert_eq!(p.develop.light.exposure, 0.5, "{crop:?}: {report}");
        // an unusable crop field is no field LightCraft failed to map: the deferred note covers a
        // sentinel and a nil or empty one was never reported
        let unmapped: Vec<&str> = report["unmapped"]["2"].as_array().map_or_else(Vec::new, |a| a.iter().filter_map(|v| v.as_str()).collect());
        let unusable = ["-999999", "{}", "nil"].iter().any(|v| crop.contains(v));
        for field in ["CropLeft", "CropAngle"] {
            assert!(!(unusable && crop.contains(&format!("{field} = ")) && unmapped.contains(&field)), "{crop:?}: {report}");
        }
        assert_eq!(unmapped.iter().any(|k| k.contains("Deferred")), crop.contains("-999999"), "{crop:?}: {report}");
    }
}

/// A LightCraft edit an import keeps stays whole: neither the catalog's text nor its XMP changes
/// it; the XMP's metadata still arrives.
#[test]
fn a_kept_edit_takes_neither_the_catalog_text_nor_its_xmp() {
    let mut s = crate::Session::new();
    let id = library_photo(&mut s, "/missing/test.ARW", |p| {
        let mut d = (*p.develop).clone();
        d.light.exposure = -1.0;
        d.effects.clarity = 15.0;
        p.develop = Arc::new(d);
        edited_here(p);
    });
    let r = apply(&mut s, stale_xmp_catalog("s = { Exposure2012 = 0.5 }"), false).unwrap();
    assert_eq!(r["preservedExistingEdits"], 1);
    let p = s.catalog.photo(id).unwrap();
    assert_eq!(stale_xmp_develop(p), (-1.0, 15.0, 0.0, 0.0, 0, 0));
    assert_eq!(p.meta.title, "Harbour at dawn");
}

/// Without develop text the catalog can read, its XMP is all there is: its settings apply, masks
/// included, as before.
#[test]
fn without_readable_develop_text_the_catalog_xmp_develops_the_photo() {
    for text in ["", "s = {"] {
        let mut s = crate::Session::new();
        apply(&mut s, stale_xmp_catalog(text), false).unwrap();
        let p = s.catalog.photos().next().unwrap();
        assert_eq!(stale_xmp_develop(p), (2.0, 30.0, 12.0, 25.0, 1, 1), "text {text:?}");
        assert_eq!(p.meta.title, "Harbour at dawn", "text {text:?}");
    }
}

/// LightCraft's own settings in the catalog's XMP (`lc:settings`, kept there from a sidecar
/// LightCraft wrote) are older than the text too: the text decides what it carries (Clarity, at
/// its default), and the rest of them (a spot) stays.
#[test]
fn the_catalog_develop_text_wins_over_lightcraft_settings_in_its_xmp() {
    let spot = json!({"effects": {"clarity": 30.0}, "spots": [{"mode": "heal", "points": [{"x": 0.4, "y": 0.3}], "size": 0.01, "feather": 0.0, "opacity": 100.0, "source_offset": null}]});
    let old = lightcraft_develop::DevelopSettings::default().merged(&spot).unwrap();
    assert_eq!((old.effects.clarity, old.spots.len()), (30.0, 1));
    let meta = lightcraft_meta::Metadata { title: Some("Harbour at dawn".into()), ..Default::default() };
    let packet = lightcraft_meta::write_xmp(&meta, Some(&serde_json::to_string(&old).unwrap()));
    for (text, want) in [("s = { Exposure2012 = 0.5 }", (0.5, 0.0, 1)), ("", (0.0, 30.0, 1))] {
        let mut data = stale_xmp_catalog(text);
        data.photos[0].xmp = packet.clone();
        let mut s = crate::Session::new();
        apply(&mut s, data, false).unwrap();
        let p = s.catalog.photos().next().unwrap();
        assert_eq!((p.develop.light.exposure, p.develop.effects.clarity, p.develop.spots.len()), want, "text {text:?}");
        assert_eq!(p.meta.title, "Harbour at dawn", "text {text:?}");
    }
}

/// A catalog XMP packet marked `crs:AlreadyApplied` (its settings are in the pixels) develops
/// nothing, with or without develop text.
#[test]
fn an_already_applied_catalog_xmp_develops_nothing() {
    for text in ["s = { Exposure2012 = 0.5 }", ""] {
        let mut data = stale_xmp_catalog(text);
        data.photos[0].xmp = STALE_XMP.replace(r#"xmp:Rating="4""#, r#"xmp:Rating="4" crs:AlreadyApplied="True""#);
        let mut s = crate::Session::new();
        apply(&mut s, data, false).unwrap();
        let p = s.catalog.photos().next().unwrap();
        let exposure = if text.is_empty() { 0.0 } else { 0.5 };
        assert_eq!(stale_xmp_develop(p), (exposure, 0.0, 0.0, 0.0, 0, 0), "text {text:?}");
        assert_eq!(p.meta.title, "Harbour at dawn", "text {text:?}");
    }
}

/// What the develop text can write is what the import starts at the camera's defaults: every
/// setting a text with each kind of field maps to (masks included) is among them, and a spot,
/// which the text reader doesn't read, isn't written. If it ever is, `text_defaults` must name it.
#[test]
fn the_text_defaults_cover_everything_the_text_writes() {
    let text = r#"s = { Exposure2012 = 0.5, Clarity2012 = 10, WhiteBalance = "Custom", Temperature = 5000, Tint = 3,
        ConvertToGrayscale = true, HueAdjustmentRed = 4, GrayMixerBlue = 5, ParametricShadows = 6, CurveRefineSaturation = 35, ToneCurvePV2012 = {0,0,128,150,255,255},
        ToneCurvePV2012Red = {0,0,255,255}, ToneCurvePV2012Green = {0,0,255,255}, ToneCurvePV2012Blue = {0,0,255,255},
        ColorGradeMidtoneHue = 30, Sharpness = 40, PostCropVignetteAmount = -10, PostCropVignetteStyle = 2, GrainAmount = 5,
        LensProfileEnable = 1, AutoLateralCA = 1, DefringePurpleAmount = 2, RedHue = 3, PerspectiveVertical = 4, PerspectiveUpright = 2,
        HDREditMode = true, CropLeft = 0.1, CropTop = 0.1, CropRight = 0.9, CropBottom = 0.9, CropAngle = 2,
        MaskGroupBasedCorrections = { { What = "Correction", CorrectionAmount = 1, LocalExposure2012 = 0.1, CorrectionMasks = {
            { What = "Mask/Gradient", FullX = 0.1, FullY = 0.2, ZeroX = 0.3, ZeroY = 0.6 } } } },
        RetouchAreas = { { SpotType = "heal", Masks = { { What = "Mask/Ellipse", X = 0.4, Y = 0.3, SizeX = 0.01, SizeY = 0.01 } } } } }"#;
    let MappedSettings { partial, .. } =
        mapped_settings(text, crate::crs::Target::RawAbsolute, 1.5, frame(Orientation::Normal, 1.5), Orientation::Normal).unwrap();
    assert!(partial.get("masks").is_some() && partial.get("spots").is_none(), "{partial}");
    assert!(partial.pointer("/light/exposure").is_some() && partial.pointer("/crop/geometry").is_some() && partial.pointer("/curve/red").is_some());
    let paths: Vec<&str> = text_paths().collect();
    fn uncovered(v: &Value, at: &str, paths: &[&str], out: &mut Vec<String>) {
        match v {
            _ if paths.contains(&at) => {}
            Value::Object(m) => m.iter().for_each(|(k, v)| uncovered(v, &if at.is_empty() { k.clone() } else { format!("{at}.{k}") }, paths, out)),
            _ => out.push(at.to_string()),
        }
    }
    let mut out = Vec::new();
    uncovered(&partial, "", &paths, &mut out);
    assert!(out.is_empty(), "the text writes {out:?}, which the import doesn't start at its default");
    // The camera defaults cover every mapped value and preserve the photo's spot and rotation.
    let mut p = Photo::new(PhotoId(1), Source::File { path: "/a.dng".into() }, "a.dng", "DNG", 30, 20, "now");
    p.kind = lightcraft_catalog::MediaKind::Raw;
    p.as_shot_wb = Some((5200.0, 4.0));
    p.develop = Arc::new(p.camera_defaults());
    let others = json!({"orientation": Orientation::Rotate90, "spots": [{"mode": "heal", "points": [{"x": 0.4, "y": 0.3}], "size": 0.01, "feather": 0.0, "opacity": 100.0, "source_offset": null}]});
    let start = p.develop.merged(&others).unwrap();
    assert_eq!((start.spots.len(), start.orientation), (1, Orientation::Rotate90));
    p.develop = Arc::new(start.merged(&partial).unwrap());
    assert_ne!(*p.develop, start);
    assert_eq!(at_text_defaults(&p, false).unwrap(), start);
}

/// A catalog in `dir` naming `Photos/<name>`, edited there to Exposure `exposure`; `copy` adds a virtual copy of it
/// whose cached packet says `copy` instead.
fn catalog_naming(dir: &Path, name: &str, exposure: f64, copy: Option<f64>) -> std::path::PathBuf {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let mut tables = one_row(photo_tables((dir.to_str().unwrap(), "")));
    tables[2].2[0][2] = T(name.into());
    tables.push((
        "Adobe_imageDevelopSettings",
        "id_local INTEGER PRIMARY KEY, image, text, hasDevelopAdjustmentsEx",
        vec![vec![N, I(1), T(format!("s = {{ Exposure2012 = {exposure} }}")), I(1)]],
    ));
    if let Some(copy) = copy {
        tables[3].1 = "id_local INTEGER PRIMARY KEY, id_global, rootFile, fileFormat, fileWidth, fileHeight, rating, pick, masterImage, copyName";
        let mut master = tables[3].2[0].clone();
        master.extend([N, N]);
        let row = vec![N, T("fixture-copy".into()), I(1), T("ARW".into()), I(20), I(10), I(0), I(0), I(1), T("Copy 1".into())];
        tables[3].2 = vec![master, row];
        let packet = format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="{copy:+.2}"/>
</rdf:RDF></x:xmpmeta>"#
        );
        tables.push(("Adobe_AdditionalMetadata", "id_local INTEGER PRIMARY KEY, image, xmp", vec![vec![N, I(2), T(packet)]]));
        // (the catalog's own id: a reimport finds the copy it added by it)
        tables.push((
            "Adobe_variablesTable",
            "id_local INTEGER PRIMARY KEY, id_global, name, type, value",
            vec![vec![N, T("v1".into()), T("Adobe_storeProviderID".into()), N, T("catalog-6885".into())]],
        ));
    }
    let source = dir.join("source.lrcat");
    std::fs::write(&source, native_catalog_rows(&tables, None)).unwrap();
    source
}
/// A session whose probe reads every file as a small ARW.
fn arw_session() -> crate::Session {
    let mut s = crate::Session::new();
    s.media.file_probe =
        Some(Arc::new(|_| Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, file_size: 8, ..Default::default() })));
    s
}
/// `path` imported into `s` (browsed in Local with `local`), as the import dialog adds it.
fn import_file(s: &mut crate::Session, path: &str, local: bool) -> PhotoId {
    let mut job = crate::import::ImportJob::new(s, crate::import::ImportOptions { local, ..Default::default() }).unwrap();
    let prepared = job.prepare_files(vec![path.to_string()], &AtomicBool::new(false));
    PhotoId(crate::import::commit_prepared(s, &job.opts, job.now(), prepared).unwrap().imported[0])
}
/// Imports the catalog at `source` into `s` without updating existing photos; returns the report.
fn import_catalog(s: &mut crate::Session, source: &Path) -> Value {
    let mut job = crate::lightroom_job::LightroomJob::new(s, source.to_path_buf(), false).unwrap();
    let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
    let done = crate::lightroom_job::commit_prepared(s, prepared).unwrap();
    // (the import index, which a reimport finds the records it added by, in a library on disk)
    done.finalization.finish().unwrap();
    done.report
}
fn labels(p: &Photo) -> Vec<&str> {
    p.history.iter().map(|h| h.label.as_str()).collect()
}
/// Rewrites library photo `id` as an earlier version wrote it: no History and no word of who made its settings, after
/// `edit`.
fn as_an_earlier_version_wrote(s: &mut crate::Session, id: PhotoId, edit: impl FnOnce(&mut Photo)) {
    let mut p = (**s.catalog.photo(id).unwrap()).clone();
    (p.history, p.history_cursor, p.settings_by_no_one) = (Vec::new(), None, false);
    edit(&mut p);
    s.catalog.apply(Op::Batch { ops: vec![Op::RemovePhoto { id }, Op::AddPhoto { photo: Box::new(p) }] }).unwrap();
}

/// Where a photo's settings came from, for [`who_made_a_photos_settings_decides_what_a_catalog_import_keeps`].
#[derive(Clone, Copy, Debug, PartialEq)]
enum Origin {
    /// Another app's XMP sidecar (Exposure +1).
    TheirSidecar,
    /// Another app's sidecar, browsed in Local.
    TheirSidecarBrowsed,
    /// A sidecar LightCraft saved after a person set Exposure +1 (`lc:edited` True).
    OurSidecarEdited,
    /// A sidecar LightCraft saved over another app's (Exposure +1) for a photo nobody edited, after a rating
    /// (`lc:edited` False): review finding 1.
    OurSidecarNotEdited,
    /// [`Origin::OurSidecarEdited`] as an earlier version saved it, without `lc:edited`.
    OurSidecarUnsaid,
    /// An earlier import of the same catalog (Exposure +1 there then).
    Catalog,
    /// A record an earlier version wrote: Exposure +1, an edit time and no History: review finding 2.
    OlderRecord,
    /// A person here, on a photo imported with no sidecar.
    Person,
    /// Nobody: a photo imported with no sidecar, which has its import look.
    ImportLook,
}

/// Review of #6885 (issue #3434): who made a photo's settings is written down where they are written, and what isn't is
/// unknown. A catalog import (Exposure -0.5, without "update existing") keeps and counts settings a person made here or
/// that the record can't tell, and gives every other photo the catalog's. Each origin is tried with the catalog import
/// alone into a new library (where its file step reads the file) and after the file was imported first, as an
/// interrupted import that is run again, or a browse, leaves it.
#[test]
fn who_made_a_photos_settings_decides_what_a_catalog_import_keeps() {
    use Origin::*;
    for (origin, kept) in [
        (TheirSidecar, false),
        (TheirSidecarBrowsed, false),
        (OurSidecarEdited, true),
        (OurSidecarNotEdited, false),
        (OurSidecarUnsaid, true),
        (Catalog, false),
        (OlderRecord, true),
        (Person, true),
        (ImportLook, false),
    ] {
        for file_first in [false, true] {
            if !file_first && matches!(origin, TheirSidecarBrowsed | Catalog | OlderRecord | Person) {
                continue; // (these are records the library already has)
            }
            let case = format!("{origin:?}, file imported first {file_first}");
            let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-6885-origin-{origin:?}-{file_first}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("Photos")).unwrap();
            std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
            let path = dir.join("Photos/test.ARW").to_string_lossy().into_owned();
            origin_sidecar(origin, &path, &dir.join("Photos/test.xmp"), &case);
            let mut s = arw_session();
            let id = file_first.then(|| import_file(&mut s, &path, origin == TheirSidecarBrowsed));
            origin_record(&mut s, origin, id, &dir, &case);
            if let Some(id) = id {
                let p = s.catalog.photo(id).unwrap();
                assert!(p.develop.light.exposure > 0.0 || matches!(origin, Catalog | ImportLook), "{case}: the settings before the import");
                if !kept {
                    // History is empty, as for any photo nobody edited, and the record says nobody made its settings
                    assert!(p.history.is_empty() && p.settings_by_no_one, "{case}: {:?}", labels(p));
                }
                assert_eq!(p.settings_by() != lightcraft_catalog::SettingsBy::NoOne, kept, "{case}: {:?}", labels(p));
            }
            let r = import_catalog(&mut s, &catalog_naming(&dir, "test.ARW", -0.5, None));
            let p = s.catalog.photos().find(|p| p.file_name == "test.ARW").unwrap();
            assert_eq!(p.develop.light.exposure > 0.0, kept, "{case}: whose settings: {} {r}", p.develop.light.exposure);
            assert_eq!(r["preservedExistingEdits"], u64::from(kept), "{case}: counted: {r}");
            if !kept {
                // the catalog's settings, which nobody here made: History is empty, and a first edit lists them as Import
                assert!(p.history.is_empty() && p.settings_by() == lightcraft_catalog::SettingsBy::NoOne, "{case}: {:?}", labels(p));
            }
            if matches!(origin, OurSidecarEdited) {
                assert_eq!(labels(p), [lightcraft_catalog::IMPORT_STEP, crate::sidecar::SETTINGS_FROM_XMP], "{case}");
                assert!(p.history[0].settings.light.exposure <= 0.0, "{case}: the Import step holds the import look");
            }
            if matches!(origin, OurSidecarUnsaid | OlderRecord) {
                assert_eq!(p.settings_by(), lightcraft_catalog::SettingsBy::Unknown, "{case}: still doesn't say: {:?}", labels(p));
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

/// Review of #6885: who made a photo's settings is a word on its record, not a step in its History. A photo imported
/// without a sidecar has no History, as before ("No edits yet."): the first edit lists Import (the settings it had then)
/// and the edit, undo takes both back and the photo is nobody's again, redo makes it the person's. Clear History keeps
/// a photo nobody edited nobody's, and a person's the person's.
#[test]
fn a_new_photos_history_stays_empty_until_a_person_edits_it() {
    use lightcraft_catalog::SettingsBy::{NoOne, Person};
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-6885-history-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("test.ARW"), b"original").unwrap();
    let mut s = arw_session();
    let id = import_file(&mut s, dir.join("test.ARW").to_str().unwrap(), false);
    s.selection = crate::Selection { ids: vec![id], active: Some(id) };
    let state = |s: &crate::Session| {
        let p = s.catalog.photo(id).unwrap();
        (labels(p).into_iter().map(String::from).collect::<Vec<_>>(), p.settings_by())
    };
    let listed = |s: &mut crate::Session| s.execute("history.list", &json!({})).unwrap()["history"].clone();
    assert_eq!(state(&s), (vec![], NoOne));
    assert_eq!(listed(&mut s), json!([]));
    assert_eq!(s.execute("photo.inspect", &json!({})).unwrap()["history"], json!([]));
    let mut d = (*s.catalog.photo(id).unwrap().develop).clone();
    d.light.exposure = 0.5;
    s.set_develop(id, d, "Exposure").unwrap();
    let edited = (vec![lightcraft_catalog::IMPORT_STEP.to_string(), "Exposure".to_string()], Person);
    assert_eq!(state(&s), edited);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(state(&s), (vec![], NoOne));
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(state(&s), edited);
    s.execute("history.clear", &json!({})).unwrap();
    assert_eq!(state(&s), (vec!["Cleared History".to_string()], Person));
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(state(&s), (vec![], NoOne));
    s.execute("history.clear", &json!({})).unwrap();
    assert_eq!(state(&s), (vec![], NoOne), "nothing to clear");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Review of #6885: a record an earlier version wrote, never edited (no History, no edit time, no word), is nobody's; a
/// catalog import gives it the catalog's settings and an edit time, and the record then says nobody made them, so a
/// later import gives it the catalog's newer settings again. Undo takes the word back with the import.
#[test]
fn an_older_unedited_record_says_who_made_a_catalogs_settings() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-6885-older-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
    let mut s = arw_session();
    let id = library_photo(&mut s, dir.join("Photos/test.ARW").to_str().unwrap(), |p| p.content_hash = None);
    assert!(!s.catalog.photo(id).unwrap().settings_by_no_one);
    let r = import_catalog(&mut s, &catalog_naming(&dir, "test.ARW", 1.0, None));
    let p = s.catalog.photo(id).unwrap();
    assert!(p.develop.light.exposure > 0.0 && p.edited.is_some() && p.settings_by_no_one, "{r}");
    assert_eq!(r["preservedExistingEdits"], 0, "{r}");
    let r = import_catalog(&mut s, &catalog_naming(&dir, "test.ARW", -0.5, None));
    assert!(s.catalog.photo(id).unwrap().develop.light.exposure < 0.0, "the catalog's newer settings: {r}");
    assert_eq!(r["preservedExistingEdits"], 0, "{r}");
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    let p = s.catalog.photo(id).unwrap();
    assert!(!p.settings_by_no_one && p.edited.is_none() && p.develop.light.exposure == 0.0, "as it was");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Review of #6885: the import repairs an older record's word that nobody made its settings by removing the record
/// and adding it back. Its albums with their manual order, its stack, versions, keywords and flag and the selection
/// come out as an import of the same library with the word already said gives them (no repair), and its undo gives
/// back the library as it was.
#[test]
fn repairing_an_older_records_word_keeps_its_albums_stack_versions_and_selection() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-6885-repair-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
    let source = catalog_naming(&dir, "test.ARW", 1.0, None);
    let path = dir.join("Photos/test.ARW").to_string_lossy().to_string();
    // the same library twice: the photo's record an earlier version wrote (no word), and one that says it
    let library = |said: bool| {
        let mut s = arw_session();
        let id = library_photo(&mut s, &path, |p| {
            p.content_hash = None;
            p.settings_by_no_one = said;
            p.flag = Flag::Reject;
            p.meta.keywords = vec!["harbour".into(), "boats".into()];
            let settings = Arc::new(lightcraft_develop::DevelopSettings::default());
            p.versions = vec![lightcraft_catalog::Version { name: "Kept".into(), created: "before".into(), settings, auto: false }];
        });
        let peer = library_photo(&mut s, "/missing/peer.ARW", |p| p.content_hash = None);
        let mut album = Album::new(s.catalog.alloc_album_id(), "Harbour");
        album.photos = vec![id, peer];
        s.commit("Album", Op::AddAlbum { album: album.clone() }).unwrap();
        // a manual order that differs from the members' order
        s.commit("Order", Op::SetAlbumPhotoOrder { id: album.id, order: vec![peer, id] }).unwrap();
        let stack = lightcraft_catalog::Stack { id: s.catalog.alloc_stack_id(), photos: vec![peer, id], collapsed: true };
        s.commit("Stack", Op::AddStack { stack }).unwrap();
        s.selection = crate::Selection { ids: vec![peer, id], active: Some(id) };
        (s, id)
    };
    let state = |s: &crate::Session| {
        let photos: Vec<Photo> = s
            .catalog
            .photos()
            .map(|p| {
                let mut p = (**p).clone();
                p.settings_by_no_one = false;
                p
            })
            .collect();
        (photos, s.catalog.albums().cloned().collect::<Vec<_>>(), s.catalog.stacks().cloned().collect::<Vec<_>>(), s.selection.clone())
    };
    let (mut repaired, id) = library(false);
    let (mut said, _) = library(true);
    let before = repaired.catalog.to_snapshot();
    let (_, albums, stacks, selection) = state(&repaired);
    let r = import_catalog(&mut repaired, &source);
    import_catalog(&mut said, &source);
    assert!(repaired.catalog.photo(id).unwrap().settings_by_no_one, "the word is repaired: {r}");
    assert!(repaired.catalog.photo(id).unwrap().develop.light.exposure > 0.0, "the catalog's settings: {r}");
    assert_eq!(state(&repaired), state(&said), "as an import that needs no repair: {r}");
    let (photos, after_albums, after_stacks, after_selection) = state(&repaired);
    assert_eq!((after_albums, after_stacks, after_selection), (albums, stacks, selection), "{r}");
    let p = photos.iter().find(|p| p.id == id).unwrap();
    assert_eq!((p.versions.len(), p.meta.keywords.len()), (1, 2), "its versions and keywords: {r}");
    repaired.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(repaired.catalog.to_snapshot(), before, "undo gives back the library as it was");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Writes the sidecar of `origin` beside the photo at `path` (to `xmp`), as the app that wrote it left it.
fn origin_sidecar(origin: Origin, path: &str, xmp: &Path, case: &str) {
    use Origin::*;
    let their_sidecar = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="+1.00"/>
</rdf:RDF></x:xmpmeta>"#;
    // the sidecar, as the app that wrote it left it
    if matches!(origin, TheirSidecar | TheirSidecarBrowsed | OurSidecarNotEdited) {
        std::fs::write(xmp, their_sidecar).unwrap();
    }
    if matches!(origin, OurSidecarEdited | OurSidecarNotEdited | OurSidecarUnsaid) {
        let mut old = arw_session();
        let first = import_file(&mut old, path, false);
        if origin == OurSidecarNotEdited {
            assert!(old.catalog.photo(first).unwrap().develop.light.exposure > 0.0, "{case}: the other app's settings");
            old.selection = crate::Selection { ids: vec![first], active: Some(first) };
            old.execute("photo.rate", &json!({"rating": 3})).unwrap();
        } else {
            let mut d = (*old.catalog.photo(first).unwrap().develop).clone();
            d.light.exposure = 1.0;
            old.set_develop(first, d, "Exposure").unwrap();
        }
        old.save_sidecar(first).unwrap();
        let text = std::fs::read_to_string(xmp).unwrap();
        let said = crate::sidecar::parse_sidecar(&text, crate::crs::Target::RawAbsolute).unwrap().settings_edited;
        assert_eq!(said, Some(origin != OurSidecarNotEdited), "{case}: {text}");
        if origin == OurSidecarUnsaid {
            let unsaid = text.replace("<lc:edited>True</lc:edited>", "");
            assert_ne!(unsaid, text);
            std::fs::write(xmp, unsaid).unwrap();
        }
    }
}

/// Gives library photo `id` (the file imported first, if it was) the settings `origin` stands for.
fn origin_record(s: &mut crate::Session, origin: Origin, id: Option<PhotoId>, dir: &Path, case: &str) {
    use Origin::*;
    match (origin, id) {
        (Catalog, _) => {
            let r = import_catalog(s, &catalog_naming(dir, "test.ARW", 1.0, None));
            assert_eq!(r["preservedExistingEdits"], 0, "{case}: {r}");
        }
        (OlderRecord, Some(id)) => as_an_earlier_version_wrote(s, id, |p| {
            Arc::make_mut(&mut p.develop).light.exposure = 1.0;
            p.edited = Some("before".into());
        }),
        (Person, Some(id)) => {
            let mut d = (*s.catalog.photo(id).unwrap().develop).clone();
            d.light.exposure = 1.0;
            s.set_develop(id, d, "Exposure").unwrap();
        }
        _ => {}
    }
}

/// Review of #6885: a person's Reset to the import look, saved to the photo's sidecar (`lc:edited` true), is a person's
/// settings in a fresh library with the same defaults, though they equal the import look there: History lists them, so
/// a later catalogue import keeps them. A sidecar that doesn't say who made such settings, or says nobody did, stays
/// nobody's.
#[test]
fn a_reset_saved_to_the_sidecar_is_a_persons_settings_on_import() {
    use lightcraft_catalog::SettingsBy;
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-6885-reset-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("test.ARW");
    std::fs::write(&file, b"original").unwrap();
    let path = file.to_str().unwrap();
    let xmp = dir.join("test.xmp");
    let mut old = arw_session();
    let id = import_file(&mut old, path, false);
    let mut d = (*old.catalog.photo(id).unwrap().develop).clone();
    d.light.exposure = 1.0;
    old.set_develop(id, d, "Exposure").unwrap();
    old.selection = crate::Selection { ids: vec![id], active: Some(id) };
    old.execute("develop.reset", &json!({})).unwrap();
    let reset = old.catalog.photo(id).unwrap();
    assert!(!reset.is_edited(), "the Reset gives back the import look");
    assert_eq!(reset.settings_by(), SettingsBy::Person);
    old.save_sidecar(id).unwrap();
    let text = std::fs::read_to_string(&xmp).unwrap();
    assert_eq!(crate::sidecar::parse_sidecar(&text, crate::crs::Target::RawAbsolute).unwrap().settings_edited, Some(true), "{text}");
    for (said, want) in [("True", SettingsBy::Person), ("", SettingsBy::NoOne), ("False", SettingsBy::NoOne)] {
        let marked = if said == "True" {
            text.clone()
        } else {
            text.replace("<lc:edited>True</lc:edited>", &if said.is_empty() { String::new() } else { format!("<lc:edited>{said}</lc:edited>") })
        };
        assert!(said == "True" || marked != text, "{said:?}: {text}");
        std::fs::write(&xmp, &marked).unwrap();
        let mut s = arw_session();
        let id = import_file(&mut s, path, false);
        let p = s.catalog.photo(id).unwrap();
        assert!(!p.is_edited(), "{said:?}: the settings are the import look");
        assert_eq!(p.settings_by(), want, "{said:?}: {:?}", labels(p));
        if want == SettingsBy::Person {
            assert_eq!(labels(p).last().copied(), Some(crate::sidecar::SETTINGS_FROM_XMP));
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Review of #6885: a sidecar LightCraft saves says whether a person made the settings beside them, at every save and
/// over another app's sidecar, whose own properties stay. A photo whose record doesn't say leaves it unsaid, and a save
/// that doesn't write the word (as an earlier version's) removes it with the settings it was written beside.
#[test]
fn a_saved_sidecar_says_who_made_its_settings() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-6885-mark-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("test.ARW"), b"original").unwrap();
    let xmp = dir.join("test.xmp");
    std::fs::write(
        &xmp,
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmlns:lc="{}" crs:Exposure2012="+1.00" crs:Clarity2012="+7" lc:edited="True"/>
</rdf:RDF></x:xmpmeta>"#,
            lightcraft_meta::LC_NS
        ),
    )
    .unwrap();
    let mut s = arw_session();
    let id = import_file(&mut s, dir.join("test.ARW").to_str().unwrap(), false);
    let mark = |s: &crate::Session| {
        let text = std::fs::read_to_string(&xmp).unwrap();
        assert!(text.contains("crs:Clarity2012"), "the other app's properties stay: {text}");
        crate::sidecar::parse_sidecar(&text, crate::crs::Target::RawAbsolute)
            .unwrap()
            .settings_edited
            .map(|e| (e, s.catalog.photo(id).unwrap().settings_by()))
    };
    // (a stray mark beside no settings of ours: another app's settings, read as nobody's)
    assert_eq!(s.catalog.photo(id).unwrap().settings_by(), lightcraft_catalog::SettingsBy::NoOne);
    s.save_sidecar(id).unwrap();
    assert_eq!(mark(&s), Some((false, lightcraft_catalog::SettingsBy::NoOne)));
    let mut d = (*s.catalog.photo(id).unwrap().develop).clone();
    d.light.exposure = 0.3;
    s.set_develop(id, d, "Exposure").unwrap();
    s.save_sidecar(id).unwrap();
    assert_eq!(mark(&s), Some((true, lightcraft_catalog::SettingsBy::Person)));
    // a record that doesn't say (as an earlier version wrote it) writes nothing about it
    as_an_earlier_version_wrote(&mut s, id, |_| {});
    s.save_sidecar(id).unwrap();
    assert_eq!(mark(&s), None);
    // an earlier version's save (no mark among its own properties, `lc:*`) leaves none behind
    s.catalog
        .apply(Op::SetHistory {
            id,
            history: vec![lightcraft_catalog::HistoryStep {
                label: "Edit".into(),
                settings: s.catalog.photo(id).unwrap().develop.clone(),
                start: false,
                by_no_one: false,
            }],
        })
        .unwrap();
    s.save_sidecar(id).unwrap();
    let marked = std::fs::read_to_string(&xmp).unwrap();
    let fresh = lightcraft_meta::write_xmp_lc(&lightcraft_meta::Metadata { rating: Some(2), ..Default::default() }, &[("settings", "{}")]);
    let merged =
        lightcraft_meta::merge_xmp(&marked, &fresh, lightcraft_meta::MergeRules { owned: crate::sidecar::OWNED, owned_if_present: &[] }).unwrap();
    assert!(marked.contains("lc:edited") && !merged.contains("lc:edited"), "{merged}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Review of #6885: Duplicate makes a photo of its own with the original's settings. An edited original's settings stay
/// a person's on the copy (a "Duplicate" step, as a virtual copy has one), so a catalog naming the new file doesn't
/// replace them unannounced; a Duplicate of a photo nobody edited has no step, says so as its original does, and takes
/// the catalog's.
#[test]
fn a_duplicates_edits_stay_a_persons_at_a_catalog_import() {
    for edit in [true, false] {
        let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-6885-dup-{edit}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Photos")).unwrap();
        std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
        let source = catalog_naming(&dir, "test-copy.ARW", -0.5, None);
        let mut s = arw_session();
        let original = import_file(&mut s, dir.join("Photos/test.ARW").to_str().unwrap(), false);
        if edit {
            let mut d = (*s.catalog.photo(original).unwrap().develop).clone();
            d.light.exposure = 1.0;
            s.set_develop(original, d, "Exposure").unwrap();
        }
        s.selection = crate::Selection { ids: vec![original], active: Some(original) };
        let made = s.execute("photo.duplicate", &serde_json::json!({})).unwrap();
        let copy = PhotoId(made["ids"][0].as_u64().unwrap());
        let p = s.catalog.photo(copy).unwrap();
        assert_eq!(p.file_name, "test-copy.ARW");
        assert_eq!(p.history_cursor, None, "edit {edit}");
        if edit {
            assert_eq!(labels(p), ["Duplicate"]);
        } else {
            assert!(p.history.is_empty() && p.settings_by() == lightcraft_catalog::SettingsBy::NoOne, "nothing to keep: {:?}", labels(p));
        }
        let r = import_catalog(&mut s, &source);
        let p = s.catalog.photo(copy).unwrap();
        assert_eq!(r["mapping"]["1"].as_u64(), Some(copy.0), "edit {edit}: {r}");
        assert_eq!(p.develop.light.exposure > 0.0, edit, "edit {edit}: {r}");
        assert_eq!(r["preservedExistingEdits"], u64::from(edit), "edit {edit}: {r}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Review of #6885: a virtual copy a catalog import adds doesn't take its master's History, which describes the master:
/// edited in LightCraft or not, the master keeps its edits, and a later import of the catalog without "update existing"
/// gives the copy the catalog's newer settings and doesn't count it kept. Before, the copy listed the master's steps,
/// kept its first settings and was reported as a preserved edit.
#[test]
fn a_catalog_copy_of_an_edited_master_takes_a_reimport() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-6885-copy-history-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
    let mut s = arw_session();
    // (a library on disk: a reimport finds the copy it added by the identity kept there)
    s.open_library(dir.join("library"), false).unwrap();
    let master = import_file(&mut s, dir.join("Photos/test.ARW").to_str().unwrap(), false);
    let mut d = (*s.catalog.photo(master).unwrap().develop).clone();
    d.light.contrast = 40.0;
    s.set_develop(master, d.clone(), "Contrast").unwrap();
    d.light.exposure = 0.7;
    s.set_develop(master, d, "Exposure").unwrap();
    // back a step: the master's History has a cursor
    s.selection = crate::Selection { ids: vec![master], active: Some(master) };
    s.execute("history.previous", &serde_json::json!({})).unwrap();
    assert!(s.catalog.photo(master).unwrap().history_cursor.is_some());
    let r = import_catalog(&mut s, &catalog_naming(&dir, "test.ARW", 0.3, Some(-0.5)));
    let copy = s.catalog.photos().find(|p| p.copy_of == Some(master)).unwrap_or_else(|| panic!("a virtual copy: {r}")).id;
    let p = s.catalog.photo(copy).unwrap();
    assert!(p.history.is_empty() && p.history_cursor.is_none(), "not the master's steps: {:?}", labels(p));
    assert_eq!(p.settings_by(), lightcraft_catalog::SettingsBy::NoOne, "nobody here made the catalog's settings");
    assert!(p.develop.light.exposure < 0.0, "{r}");
    assert_eq!(s.catalog.photo(master).unwrap().develop.light.contrast, 40.0, "{r}");
    // edited again in the other app
    let r = import_catalog(&mut s, &catalog_naming(&dir, "test.ARW", 0.3, Some(-1.5)));
    assert!(s.catalog.photo(copy).unwrap().develop.light.exposure < -1.0, "the catalog's newer edit: {r}");
    assert_eq!(s.catalog.photo(master).unwrap().develop.light.contrast, 40.0, "{r}");
    assert_eq!(r["preservedExistingEdits"], 1, "the master alone: {r}");
    assert_eq!(r["imported"], 0, "the same copy: {r}");
    s.close_library().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

/// Review of #6885: a lens profile chosen by hand with a build from before choosing one added a History step is still a
/// person's edit: a catalog import without "update existing" keeps the photo's settings and counts them.
#[test]
fn a_lens_chosen_before_it_added_a_step_is_kept() {
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-6885-lens-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
    let source = catalog_naming(&dir, "test.ARW", -0.5, None);
    let mut s = arw_session();
    let id = library_photo(&mut s, dir.join("Photos/test.ARW").to_str().unwrap(), |p| {
        p.content_hash = None;
        p.embedded_lens = Some(Box::new(lightcraft_develop::EmbeddedLens { source: lightcraft_develop::LensSource::Chosen, ..Default::default() }));
        Arc::make_mut(&mut p.develop).optics.lens_profile = true;
        p.edited = Some("before".into());
    });
    assert!(s.catalog.photo(id).unwrap().history.is_empty());
    let r = import_catalog(&mut s, &source);
    let p = s.catalog.photo(id).unwrap();
    assert!(p.develop.optics.lens_profile && p.develop.light.exposure == 0.0, "{r}");
    assert_eq!(r["preservedExistingEdits"], 1, "{r}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Lightroom's saved Upright isn't read from catalogs until a real catalog verifies how it is
/// stored there (issue #205): whatever form the fields take, the mode is solved again (no
/// transform is kept) and the report names what was lost. Upright Off loses nothing.
#[test]
fn catalog_upright_falls_back_to_solving_and_is_reported() {
    let auto = "1.010477639,-0.008540717,-0.006124940,0.014938050,1.011645918,-0.015359712,-0.007190889,-0.003396748,1.000000000";
    for settings in [
        format!(r#"s = {{ PerspectiveUpright = 1, UprightVersion = 151388160, UprightTransformCount = 6, UprightTransform_1 = "{auto}" }}"#),
        "s = { PerspectiveUpright = 3, UprightVersion = 151388160, UprightTransform_3 = { 1, 0, 0, 0, 1, 0, 0, 0, 1 } }".to_string(),
        r#"s = { PerspectiveUpright = 5, UprightFourSegmentsCount = 2, UprightFourSegments_0 = "0.2, 0.1, 0.25, 0.9" }"#.to_string(),
    ] {
        for o in [Orientation::Normal, Orientation::Rotate90] {
            let MappedSettings { partial, unknown, .. } =
                mapped_settings(&settings, crate::crs::Target::RawAbsolute, 1.5, frame(o, 1.5), Orientation::Normal).unwrap();
            assert!(partial["geometry"]["upright_transform"].is_null(), "{settings}: {partial}");
            assert_eq!(unknown.iter().filter(|u| u.starts_with("Upright")).count(), 1, "{settings}: {unknown:?}");
        }
    }
    let off = format!(r#"s = {{ PerspectiveUpright = 0, UprightVersion = 151388160, UprightTransform_1 = "{auto}" }}"#);
    let MappedSettings { unknown, .. } =
        mapped_settings(&off, crate::crs::Target::RawAbsolute, 1.5, frame(Orientation::Normal, 1.5), Orientation::Normal).unwrap();
    assert!(unknown.iter().all(|u| !u.starts_with("Upright")), "{unknown:?}");
}

/// The catalog's XMP column reports what it can't carry over too: Guided guides there used
/// to import as Guided without guides and no word; a saved Upright in both the XMP and the
/// develop settings is reported once.
#[test]
fn catalog_xmp_upright_and_guides_are_reported() {
    let xmp = |fields: &str| {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="+0.30" {fields}/></rdf:RDF></x:xmpmeta>"#
        )
    };
    let guides = xmp(
        r#"crs:PerspectiveUpright="5" crs:UprightFourSegmentsCount="2" crs:UprightFourSegments_0="0.2, 0.1, 0.25, 0.9" crs:UprightFourSegments_1="0.8, 0.1, 0.75, 0.9""#,
    );
    let auto = "1.010477639,-0.008540717,-0.006124940,0.014938050,1.011645918,-0.015359712,-0.007190889,-0.003396748,1.000000000";
    let matrix =
        xmp(&format!(r#"crs:PerspectiveUpright="1" crs:UprightVersion="151388160" crs:UprightTransformCount="6" crs:UprightTransform_1="{auto}""#));
    let lua = format!(r#"s = {{ PerspectiveUpright = 1, UprightVersion = 151388160, UprightTransformCount = 6, UprightTransform_1 = "{auto}" }}"#);
    for (packet, settings, mode) in [(guides, String::new(), lightcraft_develop::Upright::Guided), (matrix, lua, lightcraft_develop::Upright::Auto)] {
        let mut data = sample();
        data.photos.truncate(1);
        data.photos[0].image.remove("masterImage");
        data.photos[0].xmp = packet;
        data.photos[0].settings = settings;
        let mut s = crate::Session::new();
        let r = apply(&mut s, data, false).unwrap();
        let p = s.catalog.photos().next().unwrap();
        assert_eq!((p.develop.geometry.upright, p.develop.geometry.upright_transform), (mode, None));
        let notes: Vec<String> = r["unmapped"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.values())
            .filter_map(Value::as_array)
            .flatten()
            .filter_map(|v| v.as_str())
            .filter(|v| v.starts_with("Upright"))
            .map(String::from)
            .collect();
        assert_eq!(notes.len(), 1, "{mode:?}: {r}");
    }
}

#[test]
fn review_catalog_xmp_crop_is_framed_without_a_develop_crop() {
    for settings in ["", "not valid Lua", "s = { Exposure2012 = 0.5 }"] {
        let mut data = sample();
        data.photos.truncate(1);
        let photo = &mut data.photos[0];
        photo.image = row(json!({"id_local":2,"fileFormat":"ARW","fileWidth":20,"fileHeight":10,"orientation":"BC"}));
        photo.settings = settings.into();
        photo.xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:HasCrop="True" crs:CropLeft="0.1" crs:CropRight="0.6" crs:CropTop="0.2" crs:CropBottom="0.9"/></rdf:RDF></x:xmpmeta>"#.into();
        let mut session = crate::Session::new();
        apply(&mut session, data, false).unwrap();
        let crop = session.catalog.photos().next().unwrap().develop.crop.geometry;
        // readable develop text that leaves the crop out wins over the XMP's: no crop
        let want = if settings.starts_with("s = ") { [0.0, 0.0, 1.0, 1.0] } else { [0.1, 0.1, 0.8, 0.6] };
        let edges = [crop.rect.x0, crop.rect.y0, crop.rect.x1, crop.rect.y1].map(|v| (v * 1e9).round() / 1e9);
        assert_eq!(edges, want, "settings: {settings}");
    }
}

#[test]
fn review_catalog_develop_crop_without_a_valid_frame_is_held() {
    let settings = |angle: &str| format!("s = {{ CropLeft = 0.1, CropRight = 0.6, CropTop = 0.2, CropBottom = 0.9, {angle}Exposure2012 = 0.5 }}");
    let import = |orientation: &str, width: i64, height: i64, settings: String| {
        let mut data = sample();
        data.photos.retain(|p| p.source_id == 1);
        let photo = &mut data.photos[0];
        photo.image = row(json!({"id_local":1,"fileFormat":"ARW","fileWidth":width,"fileHeight":height,"orientation":orientation}));
        photo.settings = settings;
        let mut session = crate::Session::new();
        let report = apply(&mut session, data, false).unwrap();
        let develop = (*session.catalog.photos().next().unwrap().develop).clone();
        (develop, report)
    };
    // an orientation that can't be read leaves the crop out, whatever the size
    for orientation in ["", "unknown"] {
        let (develop, report) = import(orientation, 20, 10, settings(""));
        assert_eq!(develop.crop, lightcraft_develop::DevelopSettings::default().crop, "{orientation}");
        assert_eq!(develop.light.exposure, 0.5);
        let notes = report["unmapped"]["1"].as_array().unwrap();
        assert!(notes.iter().any(|n| n == "Crop (the file's orientation couldn't be read)"), "{report}");
    }
    // a known orientation without a usable size: the aspect cancels out of a crop that isn't straightened, so
    // it is placed as it is with the size
    let (sized, _) = import("BC", 20, 10, settings(""));
    assert_ne!(sized.crop, lightcraft_develop::DevelopSettings::default().crop);
    for (width, height) in [(0, 10), (20, 0), (0, 0), (-20, -10)] {
        let (develop, report) = import("BC", width, height, settings(""));
        assert_eq!(develop.crop, sized.crop, "{width}x{height}");
        assert_eq!(develop.light.exposure, 0.5);
        assert!(report["unmapped"].get("1").is_none_or(|n| !n.to_string().contains("Crop")), "{report}");
        // a straightened one turns with the aspect: it is left out, and the note says the size is the cause
        let (develop, report) = import("BC", width, height, settings("CropAngle = 1.5, "));
        assert_eq!(develop.crop, lightcraft_develop::DevelopSettings::default().crop, "{width}x{height}");
        assert_eq!(develop.light.exposure, 0.5);
        let notes = report["unmapped"]["1"].as_array().unwrap();
        assert!(notes.iter().any(|n| n == "Crop (straightened, and the file's size couldn't be read)"), "{report}");
        assert!(!notes.iter().any(|n| n.as_str().is_some_and(|n| n.contains("orientation"))), "{report}");
    }
}

#[test]
fn review_catalog_update_keeps_the_users_crop_rotation() {
    let mut data = sample();
    data.photos.retain(|p| p.source_id == 1);
    data.photos[0].image.insert("orientation".into(), json!("AB"));
    data.photos[0].settings = "s = { CropLeft = 0.1, CropRight = 0.6, CropTop = 0.2, CropBottom = 0.9 }".into();
    let mut s = crate::Session::new();
    apply(&mut s, data.clone(), false).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let before = s.catalog.photo(id).unwrap().develop.crop;
    apply(&mut s, data, true).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().develop.crop, before);
}

/// An unknown crop frame keeps the crop, while masks retain main's catalog mapping.
#[test]
fn unknown_catalog_frame_keeps_crop_and_main_mask_mapping() {
    let mut data = sample();
    data.photos.truncate(1);
    data.photos[0].image.remove("masterImage");
    data.photos[0].image.insert("orientation".into(), json!("unknown"));
    data.photos[0].image.insert("fileWidth".into(), json!(20));
    data.photos[0].image.insert("fileHeight".into(), json!(10));
    data.photos[0].xmp.clear();
    data.photos[0].settings = r#"s = {
        CropLeft = 0.2, CropRight = 0.8, CropTop = 0.2, CropBottom = 0.8,
        MaskGroupBasedCorrections = { { What = "Correction", CorrectionAmount = 1, LocalExposure2012 = 0.1, CorrectionMasks = {
            { What = "Mask/Gradient", FullX = 0.1, FullY = 0.2, ZeroX = 0.3, ZeroY = 0.6 },
            { What = "Mask/CircularGradient", Left = 0.3, Right = 0.5, Top = 0.3, Bottom = 0.6, Flipped = true, Version = 2 }
        } } }
    }"#
    .into();
    let mut s = crate::Session::new();
    let id = s.catalog.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: "/missing/test.ARW".into() }, "test.ARW", "ARW", 10, 20, "before");
    let mut settings = lightcraft_develop::DevelopSettings { orientation: Orientation::Rotate90, ..Default::default() };
    settings.crop.geometry.rect = lightcraft_geom::Rect::new(0.05, 0.1, 0.7, 0.9);
    let crop = settings.crop;
    p.develop = Arc::new(settings);
    s.commit("Browse folder", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    apply(&mut s, data, true).unwrap();
    let p = s.catalog.photo(id).unwrap();
    assert_eq!(p.develop.crop, crop, "the unknown stored frame holds the existing crop");
    assert_eq!(p.develop.orientation, Orientation::Rotate90);
    let c = &serde_json::to_value(&p.develop.masks).unwrap()[0]["components"];
    let (linear, radial) = (&c[0]["shape"], &c[1]["shape"]);
    let points =
        [&linear["start"]["x"], &linear["start"]["y"], &linear["end"]["x"], &linear["end"]["y"]].map(|v| (v.as_f64().unwrap() * 1e9).round() / 1e9);
    assert_eq!(points, [0.8, 0.1, 0.4, 0.3], "main's normal-orientation fallback followed by the photo's rotation: {c}");
    let radii = [&radial["rx"], &radial["ry"]].map(|v| (v.as_f64().unwrap() * 1e9).round() / 1e9);
    assert_eq!(radii, [0.075, 0.1], "the catalog's stored aspect still determines mask radii: {radial}");
}

/// Review of #6885: an `updateExisting` import that replaces a person's settings records that the catalogue made the
/// current ones, with the person's History kept below to go back to: a later default import gives the photo the
/// catalogue's newer settings and keeps nothing, and the saved sidecar says nobody made them. Undoing the update makes
/// the settings the person's again, which a default import then keeps. Before, the person's History step outranked the
/// catalogue's settings: the default import kept them as the person's and counted them, and the sidecar said edited.
#[test]
fn a_forced_update_says_the_catalogue_made_the_settings() {
    use lightcraft_catalog::SettingsBy::{NoOne, Person};
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-6885-forced-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
    let mut s = arw_session();
    let id = library_photo(&mut s, dir.join("Photos/test.ARW").to_str().unwrap(), |p| p.content_hash = None);
    let forced = |s: &mut crate::Session, exposure: f64| {
        let mut job = crate::lightroom_job::LightroomJob::new(s, catalog_naming(&dir, "test.ARW", exposure, None), true).unwrap();
        let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
        let done = crate::lightroom_job::commit_prepared(s, prepared).unwrap();
        done.finalization.finish().unwrap();
        done.report
    };
    // what the photo's saved sidecar says of who made its settings
    let marker = |s: &mut crate::Session| {
        let saved = s.save_sidecar(id).unwrap();
        let text = std::fs::read_to_string(saved.path).unwrap();
        crate::sidecar::parse_sidecar(&text, crate::crs::Target::RawAbsolute).unwrap().settings_edited
    };
    let exposure = |s: &crate::Session| s.catalog.photo(id).unwrap().develop.light.exposure;
    let by = |s: &crate::Session| s.catalog.photo(id).unwrap().settings_by();
    let mut d = (*s.catalog.photo(id).unwrap().develop).clone();
    d.light.exposure = 1.0;
    s.set_develop(id, d, "Exposure").unwrap();
    assert_eq!((by(&s), marker(&mut s)), (Person, Some(true)));
    let r = forced(&mut s, -0.5);
    assert!(exposure(&s) < 0.0, "the catalogue's settings: {r}");
    assert_eq!(r["preservedExistingEdits"], 0, "{r}");
    let labels: Vec<String> = s.catalog.photo(id).unwrap().history.iter().map(|h| h.label.clone()).collect();
    assert!(labels.iter().any(|l| l == "Exposure"), "the person's History stays: {labels:?}");
    assert_eq!((by(&s), marker(&mut s)), (NoOne, Some(false)), "{labels:?}");
    let r = import_catalog(&mut s, &catalog_naming(&dir, "test.ARW", 0.7, None));
    assert!(exposure(&s) > 0.0 && exposure(&s) < 1.0, "the catalogue's newer settings follow: {r}");
    assert_eq!(r["preservedExistingEdits"], 0, "{r}");
    assert_eq!(by(&s), NoOne);
    // the photo's later edit is the person's again
    let mut d = (*s.catalog.photo(id).unwrap().develop).clone();
    d.light.exposure = 2.0;
    s.set_develop(id, d, "Exposure").unwrap();
    assert_eq!(by(&s), Person);
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(exposure(&s) < 0.0, "before the default import");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((exposure(&s), by(&s)), (1.0, Person), "undoing the update gives the person's settings back");
    let r = import_catalog(&mut s, &catalog_naming(&dir, "test.ARW", 0.7, None));
    assert_eq!(exposure(&s), 1.0, "the person's settings are kept: {r}");
    assert_eq!(r["preservedExistingEdits"], 1, "{r}");
    // History's current step answers: going back to the person's step makes them the person's, and up to the
    // catalogue's step nobody's again
    forced(&mut s, -0.5);
    let steps = s.catalog.photo(id).unwrap().history.len();
    s.selection = crate::Selection { ids: vec![id], active: Some(id) };
    s.execute("history.restore", &json!({"index": steps - 2})).unwrap();
    assert_eq!((exposure(&s), by(&s)), (1.0, Person));
    s.execute("history.restore", &json!({"index": steps - 1})).unwrap();
    assert!(exposure(&s) < 0.0 && by(&s) == NoOne, "{:?}", s.catalog.photo(id).unwrap().history_cursor);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Review of #6885: `photo.inspect` says nobody made a photo's settings as the record answers it: a person's later edit
/// makes them the person's though the stored word stays.
#[test]
fn inspect_says_who_made_the_current_settings() {
    let mut s = arw_session();
    let id = library_photo(&mut s, "/nowhere/inspect.ARW", |p| p.settings_by_no_one = true);
    let said = |s: &mut crate::Session| s.execute("photo.inspect", &json!({"id": id.0})).unwrap()["settings_by_no_one"].clone();
    assert_eq!(said(&mut s), json!(true));
    let mut d = (*s.catalog.photo(id).unwrap().develop).clone();
    d.light.exposure = 1.0;
    s.set_develop(id, d, "Exposure").unwrap();
    assert!(s.catalog.photo(id).unwrap().settings_by_no_one, "the stored word stays");
    assert_eq!(said(&mut s), Value::Null, "a person made them");
}

/// A catalog of one photo `name` in `dir`'s `Photos` whose develop settings text is `text` (empty: none).
fn catalog_settings_text(dir: &Path, name: &str, text: &str) -> std::path::PathBuf {
    use SqlValue::{Integer as I, Null as N, Text as T};
    let mut tables = one_row(photo_tables((dir.to_str().unwrap(), "")));
    tables[2].2[0][2] = T(name.into());
    tables.push((
        "Adobe_imageDevelopSettings",
        "id_local INTEGER PRIMARY KEY, image, text, hasDevelopAdjustmentsEx",
        vec![vec![N, I(1), T(text.into()), I(1)]],
    ));
    let source = dir.join("source.lrcat");
    std::fs::write(&source, native_catalog_rows(&tables, None)).unwrap();
    source
}
fn forced_import(s: &mut crate::Session, source: &Path) -> Value {
    let mut job = crate::lightroom_job::LightroomJob::new(s, source.to_path_buf(), true).unwrap();
    let prepared = job.prepare(&AtomicBool::new(false)).unwrap();
    let done = crate::lightroom_job::commit_prepared(s, prepared).unwrap();
    done.finalization.finish().unwrap();
    done.report
}

/// Review of #6885: a forced update writes one History step per photo to the library's log, not the photo's whole
/// History (nor the whole record to flip its word): what it logs doesn't grow with the length of the person's History.
/// Forcing the same settings again writes no step.
#[test]
fn a_forced_update_logs_one_step_whatever_the_history() {
    let logged = |edits: usize| {
        let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-6885-log-{edits}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Photos")).unwrap();
        std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
        let files = lightcraft_catalog::MemStore::new();
        let mut s = arw_session();
        let stores = crate::library::LibraryStores {
            dir: "in-memory".into(),
            catalog: Box::new(files.clone()),
            files: Box::new(lightcraft_catalog::MemStore::new()),
            on_disk: false,
        };
        s.open_library_in(stores, false).unwrap();
        let id = library_photo(&mut s, dir.join("Photos/test.ARW").to_str().unwrap(), |p| p.content_hash = None);
        for i in 0..edits {
            let mut d = (*s.catalog.photo(id).unwrap().develop).clone();
            d.light.exposure = 0.01 * (i + 1) as f64;
            d.light.contrast = i as f64;
            s.set_develop(id, d, "Exposure").unwrap();
        }
        let size = |s: &mut crate::Session| {
            s.persist().unwrap();
            s.flush_log().unwrap();
            files.files.lock().unwrap().get(lightcraft_catalog::journal::LOG).map_or(0, Vec::len)
        };
        let before = size(&mut s);
        let source = catalog_naming(&dir, "test.ARW", -0.5, None);
        forced_import(&mut s, &source);
        let once = size(&mut s);
        let steps = s.catalog.photo(id).unwrap().history.len();
        assert_eq!(s.catalog.photo(id).unwrap().settings_by(), lightcraft_catalog::SettingsBy::NoOne);
        forced_import(&mut s, &source);
        assert_eq!(s.catalog.photo(id).unwrap().history.len(), steps, "the same settings again add no step");
        std::fs::remove_dir_all(dir).unwrap();
        assert!(once > before, "the log grew: {before} -> {once}");
        once - before
    };
    let (short, long) = (logged(2), logged(60));
    assert!(long < short + short / 4, "a forced update logged {short} bytes over 2 steps, {long} over 60");
}

/// Review of #6885: a forced update whose row gives the photo nothing of the catalogue's (settings text that can't be
/// read, or none) leaves a person's settings the person's: no catalogue step, the sidecar still says edited, and a
/// default import keeps them and counts them.
#[test]
fn a_forced_row_without_settings_leaves_the_persons() {
    use lightcraft_catalog::SettingsBy::Person;
    for (case, text) in [("unreadable", "s = { Exposure2012 = "), ("none", "")] {
        let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-6885-nothing-{case}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Photos")).unwrap();
        std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
        let mut s = arw_session();
        let id = library_photo(&mut s, dir.join("Photos/test.ARW").to_str().unwrap(), |p| p.content_hash = None);
        let mut d = (*s.catalog.photo(id).unwrap().develop).clone();
        d.light.exposure = 1.0;
        s.set_develop(id, d, "Exposure").unwrap();
        let steps = s.catalog.photo(id).unwrap().history.clone();
        let r = forced_import(&mut s, &catalog_settings_text(&dir, "test.ARW", text));
        let p = s.catalog.photo(id).unwrap().clone();
        assert_eq!((p.develop.light.exposure, p.settings_by()), (1.0, Person), "{case}: {r}");
        assert_eq!(p.history, steps, "{case}: no catalogue step: {r}");
        let saved = s.save_sidecar(id).unwrap();
        let sidecar = std::fs::read_to_string(saved.path).unwrap();
        let marker = crate::sidecar::parse_sidecar(&sidecar, crate::crs::Target::RawAbsolute).unwrap().settings_edited;
        assert_eq!(marker, Some(true), "{case}");
        let r = import_catalog(&mut s, &catalog_naming(&dir, "test.ARW", 0.7, None));
        assert_eq!(s.catalog.photo(id).unwrap().develop.light.exposure, 1.0, "{case}: kept: {r}");
        assert_eq!(r["preservedExistingEdits"], 1, "{case}: {r}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Review of #6885: a forced update over a person who went back to an earlier History step drops the steps after it,
/// as an edit would, and undoing the import gives back the person's History, step and settings. Clear History after a
/// forced update leaves the settings nobody's, so a default import still follows the catalogue.
#[test]
fn undoing_a_forced_update_gives_back_the_persons_history_step() {
    use lightcraft_catalog::SettingsBy::{NoOne, Person};
    let dir = std::env::temp_dir().join(format!("lightcraft-lrcat-6885-cursor-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Photos")).unwrap();
    std::fs::write(dir.join("Photos/test.ARW"), b"original").unwrap();
    let mut s = arw_session();
    let id = library_photo(&mut s, dir.join("Photos/test.ARW").to_str().unwrap(), |p| p.content_hash = None);
    s.selection = crate::Selection { ids: vec![id], active: Some(id) };
    for exposure in [0.5, 1.0, 1.5] {
        let mut d = (*s.catalog.photo(id).unwrap().develop).clone();
        d.light.exposure = exposure;
        s.set_develop(id, d, "Exposure").unwrap();
    }
    let at = s.catalog.photo(id).unwrap().history.len() - 2;
    s.execute("history.restore", &json!({"index": at})).unwrap();
    let person = s.catalog.photo(id).unwrap().clone();
    assert_eq!((person.develop.light.exposure, person.history_cursor, person.settings_by()), (1.0, Some(at), Person));
    let r = forced_import(&mut s, &catalog_naming(&dir, "test.ARW", -0.5, None));
    let p = s.catalog.photo(id).unwrap().clone();
    assert!(p.develop.light.exposure < 0.0 && p.settings_by() == NoOne, "{r}");
    assert_eq!(p.history.len(), at + 2, "the steps after the person's go, the catalogue's on top: {:?}", labels(&p));
    assert_eq!(p.history[..=at], person.history[..=at]);
    s.execute("edit.undo", &json!({})).unwrap();
    let back = s.catalog.photo(id).unwrap();
    assert_eq!((&back.history, back.history_cursor, &back.develop), (&person.history, person.history_cursor, &person.develop));
    assert_eq!(back.settings_by(), Person);
    s.execute("edit.redo", &json!({})).unwrap();
    s.execute("history.clear", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().settings_by(), NoOne, "Clear History leaves them nobody's");
    let r = import_catalog(&mut s, &catalog_naming(&dir, "test.ARW", 0.7, None));
    assert!(s.catalog.photo(id).unwrap().develop.light.exposure > 0.0, "the catalogue's newer settings follow: {r}");
    assert_eq!(r["preservedExistingEdits"], 0, "{r}");
    std::fs::remove_dir_all(dir).unwrap();
}
