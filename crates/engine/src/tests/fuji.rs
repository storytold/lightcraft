//! `photo.fujiRecipe` reads a Fujifilm MakerNote from a JPEG, or from a RAF's embedded JPEG only.

use craft_tiff::tags;
use craft_tiff::{ByteOrder, IfdBuilder, TiffWriter, Value};
use lightcraft_catalog::{Op, Photo, Source};
use serde_json::json;

use crate::Session;

fn inline(tag: u16, ty: u16, count: u32, val: [u8; 4]) -> [u8; 12] {
    let mut e = [0u8; 12];
    e[0..2].copy_from_slice(&tag.to_le_bytes());
    e[2..4].copy_from_slice(&ty.to_le_bytes());
    e[4..8].copy_from_slice(&count.to_le_bytes());
    e[8..12].copy_from_slice(&val);
    e
}

fn u16_inline(tag: u16, v: u16) -> [u8; 12] {
    let mut val = [0u8; 4];
    val[..2].copy_from_slice(&v.to_le_bytes());
    inline(tag, 3, 1, val)
}

fn i32_inline(tag: u16, v: i32) -> [u8; 12] {
    inline(tag, 9, 1, v.to_le_bytes())
}

fn recipe_ifd() -> IfdBuilder {
    let mut entries = vec![
        inline(0x100a, 9, 2, [0, 0, 0, 0]),
        i32_inline(0x1040, -32),
        i32_inline(0x1041, -16),
        i32_inline(0x1047, 32),
        i32_inline(0x1048, 64),
        u16_inline(0x104c, 16),
        u16_inline(0x1401, 0x600),
        u16_inline(0x1402, 0x200),
    ];
    let data_at = 12 + 2 + entries.len() * 12 + 4;
    entries[0][8..12].copy_from_slice(&(data_at as u32).to_le_bytes());
    let mut note = b"FUJIFILM".to_vec();
    note.extend_from_slice(&12u32.to_le_bytes());
    note.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for e in &entries {
        note.extend_from_slice(e);
    }
    note.extend_from_slice(&0u32.to_le_bytes());
    note.extend_from_slice(&40i32.to_le_bytes());
    note.extend_from_slice(&(-80i32).to_le_bytes());

    let mut exif = IfdBuilder::new();
    exif.set(tags::MAKER_NOTE, Value::Undefined(note));
    let mut ifd0 = IfdBuilder::new();
    ifd0.set(tags::MAKE, Value::Ascii("FUJIFILM".into()));
    ifd0.set_child(tags::EXIF_IFD, exif);
    ifd0
}

fn sample_raf() -> Vec<u8> {
    let tiff = TiffWriter::new(ByteOrder::Little, false).write(&[recipe_ifd()]).unwrap();
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend_from_slice(&tiff);
    let len = (payload.len() + 2) as u16;
    let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe1];
    jpeg.extend_from_slice(&len.to_be_bytes());
    jpeg.extend_from_slice(&payload);
    jpeg.extend_from_slice(&[0xff, 0xd9]);

    let mut raf = b"FUJIFILMCCD-RAW ".to_vec();
    raf.resize(120, 0);
    raf[84..88].copy_from_slice(&120u32.to_be_bytes());
    raf[88..92].copy_from_slice(&(jpeg.len() as u32).to_be_bytes());
    raf.extend_from_slice(&jpeg);
    raf.extend(std::iter::repeat_n(0x33, 200_000));
    raf
}

fn add(s: &mut Session, path: &str, name: &str) -> u64 {
    let id = s.catalog.alloc_photo_id();
    s.catalog
        .apply(Op::AddPhoto { photo: Box::new(Photo::new(id, Source::File { path: path.to_string() }, name, "RAF", 100, 100, "2026-10-12")) })
        .unwrap();
    id.0
}

#[test]
fn legacy_dng_without_a_camera_name_reads_the_retained_maker_note() {
    let dir = super::TestDir::new("fuji-dng");
    let file = dir.join("legacy.dng");
    let mut ifd = recipe_ifd();
    ifd.set(tags::DNG_VERSION, Value::Byte(vec![1, 4, 0, 0]));
    std::fs::write(&file, TiffWriter::new(ByteOrder::Little, false).write(&[ifd]).unwrap()).unwrap();

    let mut s = Session::new().with_fs();
    let id = s.catalog.alloc_photo_id();
    let photo = Photo::new(id, Source::File { path: file.to_string_lossy().into_owned() }, "legacy.dng", "DNG", 100, 100, "");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let result = s.execute("photo.fujiRecipe", &json!({"id": id.0})).unwrap();
    assert!(result["text"].as_str().unwrap().contains("Classic Chrome"));
}

#[test]
fn fuji_recipe_reads_a_raf_without_importing_the_sensor() {
    let dir = std::env::temp_dir().join(format!("lc-fuji-cmd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let raf = dir.join("dscf0001.raf");
    std::fs::write(&raf, sample_raf()).unwrap();
    let plain = dir.join("note.txt");
    std::fs::write(&plain, b"hello").unwrap();

    let mut s = Session::new().with_fs();
    let id = add(&mut s, &raf.to_string_lossy(), "dscf0001.raf");
    let r = s.execute("photo.fujiRecipe", &json!({"id": id})).unwrap();
    assert_eq!(r["present"], true, "{r}");
    assert_eq!(r["text"].as_str().unwrap().lines().next(), Some("Film simulation: Classic Chrome"));
    assert!(r["text"].as_str().unwrap().contains("Dynamic range: DR200"), "{r}");
    assert!(r["text"].as_str().unwrap().contains("Highlight / Shadow: +1 / +2"), "{r}");
    assert!(r["text"].as_str().unwrap().contains("White balance shift: R +2 / B −4"), "{r}");

    let metadata = s.execute("photo.allMetadata", &json!({"id": id})).unwrap();
    let mut film = metadata["exif"].as_array().unwrap().iter().filter(|row| row["group"] == "Fujifilm" && row["name"] == "Film simulation");
    assert_eq!(film.next().map(|row| &row["value"]), Some(&json!("Classic Chrome")));
    assert!(film.next().is_none(), "{metadata}");

    let other = add(&mut s, &plain.to_string_lossy(), "note.txt");
    assert_eq!(s.execute("photo.fujiRecipe", &json!({"id": other})).unwrap()["present"], false);

    let demo = s.catalog.alloc_photo_id();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(Photo::new(demo, Source::Demo { scene: 1 }, "demo", "JPEG", 1, 1, "t")) }).unwrap();
    assert_eq!(s.execute("photo.fujiRecipe", &json!({"id": demo.0})).unwrap()["present"], false);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fuji_recipe_uses_the_stored_note_without_the_file() {
    let mut s = Session::new();
    let id = s.catalog.alloc_photo_id();
    let mut photo = Photo::new(id, Source::File { path: "Z:/missing/no-such.raf".into() }, "no-such.raf", "RAF", 100, 100, "2026-10-12");
    photo.meta.camera = "FUJIFILM X-T5".into();
    photo.meta.fuji_recipe_known = true;
    photo.meta.fuji_recipe = Some(lightcraft_meta::FujiRecipe {
        rows: vec![lightcraft_meta::FujiRow { tag: 0x1401, label: "Film simulation".into(), value: "Eterna".into() }],
    });
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let r = s.execute("photo.fujiRecipe", &json!({"id": id.0})).unwrap();
    assert_eq!(r["present"], true, "{r}");
    assert_eq!(r["text"].as_str().unwrap().lines().next(), Some("Film simulation: Eterna"));
}

#[test]
fn fuji_recipe_does_not_open_a_non_fuji_raw() {
    let mut s = Session::new();
    let id = s.catalog.alloc_photo_id();
    let mut photo = Photo::new(id, Source::File { path: "Z:/missing/DSC_0001.NEF".into() }, "DSC_0001.NEF", "NEF", 100, 100, "2026-10-12");
    photo.meta.camera = "NIKON Z 9".into();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let r = s.execute("photo.fujiRecipe", &json!({"id": id.0})).expect("a Nikon raw is not read");
    assert_eq!(r["present"], false, "{r}");

    let jpeg = s.catalog.alloc_photo_id();
    let photo = Photo::new(jpeg, Source::File { path: "Z:/missing/DSCF0001.JPG".into() }, "DSCF0001.JPG", "JPEG", 100, 100, "2026-10-12");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    assert!(s.execute("photo.fujiRecipe", &json!({"id": jpeg.0})).is_err(), "an unknown JPEG is still opened");
}

fn film(value: &str) -> lightcraft_meta::FujiRecipe {
    lightcraft_meta::FujiRecipe { rows: vec![lightcraft_meta::FujiRow { tag: 0x1401, label: "Film simulation".into(), value: value.into() }] }
}

fn probe_with(hash: &str, recipe: Option<lightcraft_meta::FujiRecipe>) -> crate::media::FileProbe {
    let hash = hash.to_string();
    std::sync::Arc::new(move |_| {
        Ok(crate::media::ProbeInfo {
            width: 100,
            height: 100,
            file_size: 1,
            content_hash: Some(hash.clone()),
            meta: lightcraft_catalog::Meta { fuji_recipe: recipe.clone(), fuji_recipe_known: true, ..Default::default() },
            ..Default::default()
        })
    })
}

#[test]
fn redo_relink_reads_replacement_bytes_instead_of_replaying_a_recipe_or_known_absence() {
    let dir = super::TestDir::new("fuji-redo");
    let file = dir.join("replacement.raf");
    let path = file.to_string_lossy().into_owned();
    for previous in [Some(film("Eterna")), None] {
        std::fs::write(&file, b"old").unwrap();
        let mut s = Session::new();
        let id = s.catalog.alloc_photo_id();
        let mut original = Photo::new(id, Source::File { path: "old.raf".into() }, "old.raf", "RAF", 100, 100, "");
        original.meta.title = "My title".into();
        let mut copy = original.clone();
        copy.id = s.catalog.alloc_photo_id();
        copy.copy_of = Some(id);
        copy.source = Source::File { path: path.clone() };
        // The copy already had the probed answer, so relinking did not record a SetMeta for it.
        copy.meta.fuji_recipe = previous.clone();
        copy.meta.fuji_recipe_known = true;
        let copy_id = copy.id;
        for photo in [original, copy] {
            s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        s.media.file_probe = Some(probe_with("old", previous));
        s.execute("photo.relink", &json!({"id": id.0, "path": path})).unwrap();
        s.execute("edit.undo", &json!({})).unwrap();
        std::fs::write(&file, sample_raf()).unwrap();
        s.execute("edit.redo", &json!({})).unwrap();
        for target in [id, copy_id] {
            let meta = &s.catalog.photo(target).unwrap().meta;
            assert_eq!(meta.title, "My title");
            assert!(!meta.fuji_recipe_known && meta.fuji_recipe.is_none());
            let answer = s.execute("photo.fujiRecipe", &json!({"id": target.0})).unwrap();
            assert!(answer["text"].as_str().unwrap().contains("Classic Chrome"));
        }
    }
}

#[test]
fn redo_relink_checks_a_replacement_dng_despite_the_previous_camera() {
    let dir = super::TestDir::new("fuji-redo-dng");
    let file = dir.join("replacement.dng");
    std::fs::write(&file, b"old").unwrap();
    let mut s = Session::new();
    let id = s.catalog.alloc_photo_id();
    let photo = Photo::new(id, Source::File { path: "old.dng".into() }, "old.dng", "DNG", 100, 100, "");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let probe = probe_with("old", None);
    s.media.file_probe = Some(std::sync::Arc::new(move |path| {
        let mut info = probe(path)?;
        info.meta.camera = "NIKON Z 9".into();
        Ok(info)
    }));
    s.execute("photo.relink", &json!({"id": id.0, "path": file.to_string_lossy()})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().meta.camera, "NIKON Z 9");
    s.execute("edit.undo", &json!({})).unwrap();
    let mut ifd = recipe_ifd();
    ifd.set(tags::DNG_VERSION, Value::Byte(vec![1, 4, 0, 0]));
    std::fs::write(&file, TiffWriter::new(ByteOrder::Little, false).write(&[ifd]).unwrap()).unwrap();
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().meta.camera, "NIKON Z 9");
    let result = s.execute("photo.fujiRecipe", &json!({"id": id.0})).unwrap();
    assert!(result["text"].as_str().unwrap().contains("Classic Chrome"));
}

#[test]
fn relink_refreshes_recipes_for_family_members_at_the_destination() {
    let dir = super::TestDir::new("fuji-relink");
    let file = dir.join("other.jpg");
    std::fs::write(&file, b"x").unwrap();
    let alias = dir.join("alias.jpg");
    std::fs::hard_link(&file, &alias).unwrap();
    let path = file.to_string_lossy().to_string();

    let mut s = Session::new();
    let id = s.catalog.alloc_photo_id();
    let mut photo = Photo::new(id, Source::File { path: "Z:/old/DSCF0001.JPG".into() }, "DSCF0001.JPG", "JPEG", 100, 100, "2026-10-12");
    photo.content_hash = Some("old".into());
    photo.meta.fuji_recipe = Some(film("Classic Chrome"));
    photo.meta.fuji_recipe_known = true;
    photo.meta.title = "Mine".into();
    let mut same_file = photo.clone();
    same_file.id = s.catalog.alloc_photo_id();
    same_file.copy_of = Some(id);
    same_file.source = Source::File { path: path.clone() };
    same_file.meta.title = "Copy title".into();
    same_file.meta.camera = "Copy camera".into();
    let mut aliased_copy = same_file.clone();
    aliased_copy.id = s.catalog.alloc_photo_id();
    aliased_copy.source = Source::File { path: alias.to_string_lossy().into_owned() };
    let mut unrelated = aliased_copy.clone();
    unrelated.id = s.catalog.alloc_photo_id();
    unrelated.copy_of = None;
    let mut old_file = photo.clone();
    old_file.id = s.catalog.alloc_photo_id();
    old_file.copy_of = Some(id);
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    for copy in [&same_file, &aliased_copy, &old_file, &unrelated] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(copy.clone()) }).unwrap();
    }

    let assert_copies = |s: &Session, recipe: Option<lightcraft_meta::FujiRecipe>, known, hash: &str| {
        for copy in [&same_file, &aliased_copy] {
            let mut expected = copy.clone();
            expected.content_hash = Some(hash.into());
            expected.file_size = s.catalog.photo(id).unwrap().file_size;
            expected.meta.fuji_recipe = recipe.clone();
            expected.meta.fuji_recipe_known = known;
            assert_eq!(s.catalog.photo(copy.id).unwrap().as_ref(), &expected);
        }
        assert_eq!(s.catalog.photo(old_file.id).unwrap().as_ref(), &old_file);
        assert_eq!(s.catalog.photo(unrelated.id).unwrap().as_ref(), &unrelated);
    };
    s.execute("photo.relink", &json!({"id": id.0, "path": path})).unwrap();
    let ph = s.catalog.photo(id).unwrap();
    assert!(ph.meta.fuji_recipe.is_none() && !ph.meta.fuji_recipe_known, "no probe: the old recipe is not kept");
    assert_eq!(ph.meta.title, "Mine");
    assert_copies(&s, None, false, "old");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().meta.fuji_recipe.as_ref().map(|r| r.rows[0].value.as_str()), Some("Classic Chrome"));
    assert_copies(&s, Some(film("Classic Chrome")), true, "old");

    s.media.file_probe = Some(probe_with("new", Some(film("Eterna"))));
    s.execute("photo.relink", &json!({"id": id.0, "path": path})).unwrap();
    let ph = s.catalog.photo(id).unwrap();
    assert_eq!(ph.meta.fuji_recipe.as_ref().map(|r| r.rows[0].value.as_str()), Some("Eterna"));
    assert!(ph.meta.fuji_recipe_known);
    assert_eq!(ph.meta.title, "Mine");
    assert_copies(&s, Some(film("Eterna")), true, "new");

    s.media.file_probe = Some(probe_with("newer", None));
    s.execute("photo.relink", &json!({"id": id.0, "path": path})).unwrap();
    let ph = s.catalog.photo(id).unwrap();
    assert!(ph.meta.fuji_recipe.is_none() && ph.meta.fuji_recipe_known, "a probed file with no recipe stays empty");
    assert_copies(&s, None, true, "newer");
}

#[test]
fn relink_refreshes_source_corrections_for_copies_with_a_recipe() {
    use lightcraft_catalog::MediaKind;
    use lightcraft_develop::{EmbeddedLens, LensSource, WbMode};

    let dir = super::TestDir::new("fuji-relink-corrections");
    let file = dir.join("moved.dng");
    std::fs::write(&file, b"x").unwrap();
    let path = file.to_string_lossy().into_owned();
    let recipe = film("Eterna");
    let mut s = Session::new();
    let id = s.catalog.alloc_photo_id();
    let mut photo = Photo::new(id, Source::File { path: "Z:/old/original.dng".into() }, "original.dng", "DNG", 100, 100, "");
    photo.kind = MediaKind::Raw;
    photo.file_size = 1;
    photo.content_hash = Some("current".into());
    photo.embedded_lens = Some(Box::default());

    let mut copy = photo.clone();
    copy.id = s.catalog.alloc_photo_id();
    copy.copy_of = Some(id);
    copy.source = Source::File { path: path.clone() };
    copy.content_hash = Some("old".into());
    copy.as_shot_wb = Some((4400.0, 7.0));
    copy.embedded_lens = Some(Box::new(EmbeddedLens { source: LensSource::Database, ..Default::default() }));
    copy.lens_checked = "replacement-pending:1:queued|1:old".into();
    copy.meta.title = "Copy title".into();
    std::sync::Arc::make_mut(&mut copy.develop).wb.mode = WbMode::Custom;

    let mut chosen = copy.clone();
    chosen.id = s.catalog.alloc_photo_id();
    chosen.embedded_lens = Some(Box::new(EmbeddedLens { source: LensSource::Chosen, ..Default::default() }));
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    for before in [&copy, &chosen] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(before.clone()) }).unwrap();
    }
    let probe = probe_with("current", Some(recipe.clone()));
    s.media.file_probe = Some(std::sync::Arc::new(move |path| {
        Ok(crate::media::ProbeInfo { kind: MediaKind::Raw, format: "DNG".into(), embedded_lens: Some(EmbeddedLens::default()), ..probe(path)? })
    }));

    s.execute("photo.relink", &json!({"id": id.0, "path": path})).unwrap();
    for before in [&copy, &chosen] {
        let mut expected = before.clone();
        expected.content_hash = Some("current".into());
        expected.meta.fuji_recipe = Some(recipe.clone());
        expected.meta.fuji_recipe_known = true;
        expected.as_shot_wb = None;
        expected.lens_checked = "replacement-pending:1:queued".into();
        if before.id == copy.id {
            expected.embedded_lens = Some(Box::default());
        }
        assert_eq!(s.catalog.photo(before.id).unwrap().as_ref(), &expected);
    }
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(copy.id).unwrap().as_ref(), &copy);
    assert_eq!(s.catalog.photo(chosen.id).unwrap().as_ref(), &chosen);
}
