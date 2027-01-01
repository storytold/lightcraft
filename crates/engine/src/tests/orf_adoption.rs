//! Shared ORF adoption at the app boundary: import, develop, offline proxies and damaged-sensor fallback.
//! Sensor known answers and the 23-file reference manifest live with craft-raw in craft-libs#2356.

use std::path::{Path, PathBuf};

use lightcraft_catalog::PhotoId;
use serde_json::json;

use crate::Session;
use crate::export::{ExportFormat, ExportOptions, Resize, export_photo};
use crate::files::tests::{compressed_orf, sensor_orf};
use crate::media::SourceLevel;

fn corpus(name: &str) -> Option<PathBuf> {
    let root = std::env::var_os("LIGHTCRAFT_CORPUS").map(PathBuf::from).unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus"));
    let file = root.join("raw").join(name);
    if !file.is_file() {
        lightcraft_testkit::skip!(Corpus, "{} absent; cargo xtask corpus --download", file.display());
        return None;
    }
    Some(file)
}

#[test]
fn folder_import_keeps_same_stem_orf_and_ori_as_separate_sensor_originals() {
    let dir = super::TestDir::new("orf-ori-import");
    let originals = [("camera.ORF", sensor_orf()), ("camera.ORI", compressed_orf())];
    for (name, bytes) in &originals {
        std::fs::write(dir.join(name), bytes).unwrap();
    }

    let mut s = Session::new().with_fs();
    let imported = s.execute("library.import", &json!({"paths": [dir.to_string_lossy()]})).unwrap();
    assert_eq!(imported["imported"].as_array().unwrap().len(), originals.len(), "{imported}");
    assert!(imported["failed"].as_array().unwrap().is_empty(), "{imported}");
    for (name, _) in originals {
        let photo = s.catalog.photos().find(|p| p.file_name == name).unwrap_or_else(|| panic!("{name} missing"));
        assert_eq!(photo.format, "ORF", "{name}");
        assert!(photo.develops_raw(), "{name}");
        let source = s.media.source_ref(photo, SourceLevel::Thumb).load_source().unwrap();
        assert!(source.info.unwrap().raw && !source.from_proxy, "{name}");
    }
}

#[test]
fn shared_orfs_import_render_and_keep_sensor_facts_while_offline() {
    for name in ["orf-olympus-epl7.orf", "orf-olympus-em1.orf", "orf-olympus-em10iii.orf"] {
        let Some(original) = corpus(name) else { continue };
        let dir = super::TestDir::new(&format!("orf-app-{name}"));
        let file = dir.join(name);
        std::fs::copy(original, &file).unwrap();
        let mut s = Session::new().with_fs();
        s.media.smart_dir = Some(dir.join("proxies"));
        let imported = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        assert!(imported["failed"].as_array().unwrap().is_empty(), "{imported}");
        let id = PhotoId(imported["imported"][0].as_u64().unwrap());
        let photo = s.catalog.photo(id).unwrap().clone();
        assert_eq!(photo.format, "ORF");
        assert!(photo.develops_raw() && photo.preview_only.is_none());
        if name == "orf-olympus-epl7.orf" {
            assert_eq!((photo.width.max(photo.height), photo.width.min(photo.height)), (4608, 3456), "the E-PL7 active image");
        }
        let source = s.media.source_ref(&photo, SourceLevel::Thumb).load_source().unwrap();
        assert!(source.info.unwrap().raw && !source.from_proxy);
        assert!(source.image.data.iter().flatten().all(|v| v.is_finite()));
        let (low, high) = source.image.data.iter().flatten().fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
        assert!(high - low > 0.01, "the app produced image detail");
        s.execute("develop.set", &json!({"id": id.0, "control": "light.exposure", "value": 0.4})).unwrap();
        let edited = s.catalog.photo(id).unwrap().clone();
        s.execute("photo.reload", &json!({"id": id.0})).unwrap();
        let reloaded = s.catalog.photo(id).unwrap();
        assert!(reloaded.develops_raw() && reloaded.preview_only.is_none());
        assert_eq!(reloaded.develop, edited.develop);
        let options = ExportOptions { format: ExportFormat::Png, resize: Some(Resize::long_edge(320)), ..Default::default() };
        let online = export_photo(&mut s, id, &options, 1).unwrap();
        assert_eq!(online.width.max(online.height), 320);
        assert!(lightcraft_codecs::decode(&online.bytes, Default::default()).is_ok());
        assert_eq!(s.execute("library.smartPreviews", &json!({"id": id.0})).unwrap()["built"], 1);
        std::fs::remove_file(&file).unwrap();
        s.media.forget(id);
        let source = s.media.source_ref(&edited, SourceLevel::Preview).load_source().unwrap();
        assert!(source.from_proxy && source.info.unwrap().raw);
        let offline = export_photo(&mut s, id, &options, 1).unwrap();
        assert_eq!((offline.width, offline.height), (online.width, online.height));
        assert!(lightcraft_codecs::decode(&offline.bytes, Default::default()).is_ok());
        assert_eq!(s.catalog.photo(id).unwrap().develop, edited.develop);
    }
}

#[test]
fn a_damaged_orf_sensor_still_imports_and_renders_its_embedded_preview() {
    let Some(original) = corpus("orf-olympus-em1.orf") else { return };
    let mut bytes = std::fs::read(original).unwrap();
    let tiff = craft_tiff::Tiff::parse(&bytes).unwrap();
    let width = tiff.ifds.first().unwrap().get(craft_tiff::tags::IMAGE_WIDTH).unwrap();
    assert_eq!(width.count(), 1);
    let at = usize::try_from(width.offset).unwrap();
    // Damage only the raw geometry; the camera's preview and its references remain intact.
    bytes[at..at + width.field_type().size()].fill(0);
    let dir = super::TestDir::new("orf-app-damaged-sensor");
    let file = dir.join("damaged.orf");
    std::fs::write(&file, bytes).unwrap();
    let mut s = Session::new().with_fs();
    let imported = s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    assert!(imported["failed"].as_array().unwrap().is_empty(), "{imported}");
    let id = PhotoId(imported["imported"][0].as_u64().unwrap());
    let photo = s.catalog.photo(id).unwrap().clone();
    assert_eq!(photo.format, "ORF");
    assert!(photo.preview_only.is_some() && !photo.develops_raw());
    let source = s.media.source_ref(&photo, SourceLevel::Thumb).load_source().unwrap();
    assert!(!source.info.unwrap().raw, "camera JPEG pixels retain rendered-image semantics");
    let options = ExportOptions { format: ExportFormat::Png, resize: Some(Resize::long_edge(320)), ..Default::default() };
    assert!(export_photo(&mut s, id, &options, 1).is_err(), "an export from the preview needs permission");
    let rendered = export_photo(&mut s, id, &ExportOptions { allow_preview_only: true, ..options }, 1).unwrap();
    assert_eq!(rendered.width.max(rendered.height), 320);
    assert!(lightcraft_codecs::decode(&rendered.bytes, Default::default()).is_ok());
}

fn mark_local_preview_only(s: &mut Session, id: PhotoId) {
    use lightcraft_catalog::{APP_VERSION, Op};
    let p = s.catalog.photo(id).unwrap();
    assert!(p.local && p.develops_raw());
    s.apply_system(Op::SetContent {
        id,
        width: p.width / 2,
        height: p.height / 2,
        file_size: p.file_size,
        content_hash: p.content_hash.clone(),
        preview_only: Some("Olympus compressed ORF".into()),
        preview_checked: APP_VERSION.into(),
    })
    .unwrap();
}

/// Restoring a saved Local view does not run another folder scan.
#[test]
fn reopening_a_local_folder_rechecks_only_its_stale_orfs() {
    let dir = super::TestDir::new("orf-local-reopen");
    let lib = dir.join("library");
    let folder = dir.join("photos");
    let nested = folder.join("trip");
    std::fs::create_dir_all(&nested).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let mut browse = |path: &Path| {
        std::fs::write(path.join("camera.ORF"), compressed_orf()).unwrap();
        s.execute("library.browse", &json!({"path": path, "subfolders": false})).unwrap();
        let id = s.active().unwrap();
        mark_local_preview_only(&mut s, id);
        id
    };
    let child = browse(&nested);
    let id = browse(&folder);
    s.close_library().unwrap();
    s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();

    let result = s.execute("library.recheckPreviewOnly", &json!({})).unwrap();
    assert_eq!(result["cleared"], json!([id.0]));
    let photo = s.catalog.photo(id).unwrap();
    assert!(photo.local && photo.develops_raw());
    assert!(crate::cmd::recheck::stale(&mut s, false).is_empty());
    s.browse.as_mut().unwrap().subfolders = true;
    s.source = crate::LibrarySource::All;
    assert!(crate::cmd::recheck::stale(&mut s, false).is_empty(), "a remembered folder is out of scope in My Photos");
    s.source = crate::LibrarySource::Folder;
    assert_eq!(s.execute("library.recheckPreviewOnly", &json!({})).unwrap()["cleared"], json!([child.0]));
}

/// A folder that Local already knows skips import. Recover just its listed, stale ORFs
/// without importing them again or reusing the Smart Preview of the embedded JPEG.
#[test]
fn revisiting_a_local_folder_recovers_compressed_orfs_in_place() {
    let dir = super::TestDir::new("orf-local-upgrade");
    let file = dir.join("camera.ORF");
    std::fs::write(&file, compressed_orf()).unwrap();
    let mut s = Session::new().with_fs();
    let browse = json!({"path": file.parent().unwrap()});
    assert_eq!(s.execute("library.browse", &browse).unwrap()["new"], 1);
    let id = s.active().unwrap();
    let p = s.catalog.photo(id).unwrap().clone();
    mark_local_preview_only(&mut s, id);
    let before = s.catalog.photo(id).unwrap().clone();
    let proxies = dir.join("proxies");
    s.media.smart_dir = Some(proxies.clone());
    assert!(crate::cmd::recheck::browsed_orfs(&mut s, &["elsewhere.ORF".into()]).is_empty());
    let premature = s.execute("library.smartPreviews", &json!({"id": id.0})).unwrap();
    assert_eq!(premature["built"], 0, "sensor pixels cannot be saved as a preview-only proxy");
    let old = crate::smart::sharded_file_path(&proxies, &before);
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    let proxy = crate::smart::encode(&lightcraft_raster::Rgb32f::filled(8, 8, [0.2; 3]), Some(&Default::default())).unwrap();
    std::fs::write(&old, &proxy).unwrap();
    let loader = s.media.file_loader.take();
    let failed = s.execute("library.browse", &browse).unwrap();
    assert_eq!(failed["deferred"][0][0], id.0);
    assert!(s.catalog.photo(id).unwrap().preview_only_stale());
    s.media.file_loader = loader;
    assert_eq!(s.execute("library.browse", &browse).unwrap()["new"], 0);
    let current = s.catalog.photo(id).unwrap();
    assert!(current.local && current.develops_raw() && !current.preview_only_stale());
    assert_eq!((current.width, current.height), (p.width, p.height));
    assert_eq!(current.content_hash, before.content_hash);
    assert_ne!(crate::smart::sharded_file_path(&proxies, current), old);
    assert_eq!(std::fs::read(old).unwrap(), proxy);
    std::fs::remove_file(file).unwrap();
    s.media.forget(id);
    let offline = s.media.source_ref(s.catalog.photo(id).unwrap(), SourceLevel::Preview).load_source().unwrap();
    assert!(offline.from_proxy && offline.info.unwrap().raw);
}
