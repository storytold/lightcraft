//! Folders in cloud storage (#4857): an online-only file is described from its file-system
//! metadata, so browsing or importing its folder never reads (downloads) it.

use serde_json::json;

use crate::Session;

/// A session whose file probe describes every file as an online-only one: what the native probe
/// does for a placeholder of a cloud folder (`files::fs::online_only_probe`). Linux has no such
/// mark, so the test stands in for the system's answer.
fn online_only_session() -> Session {
    let mut s = Session::new().with_fs();
    s.media.file_probe = Some(std::sync::Arc::new(|path: &str| {
        let meta = std::fs::metadata(path).map_err(|e| format!("{path}: {e}"))?;
        Ok(crate::files::described_by_metadata(path, &meta))
    }));
    s
}

#[test]
fn browsing_a_cloud_folder_lists_online_only_files_without_reading_them() {
    let dir = std::env::temp_dir().join(format!("lc-cloud-only-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // bytes no decoder reads: had the browse read them, the photos would have failed
    std::fs::write(dir.join("beach.jpg"), b"not downloaded yet").unwrap();
    std::fs::write(dir.join("IMG_0001.CR3"), vec![0u8; 4096]).unwrap();
    let mut s = online_only_session();
    let r = s.execute("library.browse", &json!({"path": dir.to_string_lossy()})).unwrap();
    assert_eq!((r["photos"].clone(), r["failed"].clone()), (json!(2), json!(0)), "{r}");
    let photos: Vec<_> = s.catalog.photos().cloned().collect();
    let jpg = photos.iter().find(|p| p.file_name == "beach.jpg").unwrap();
    let raw = photos.iter().find(|p| p.file_name == "IMG_0001.CR3").unwrap();
    assert_eq!((jpg.format.as_str(), jpg.kind), ("JPG", lightcraft_catalog::MediaKind::Image));
    assert_eq!((raw.format.as_str(), raw.kind), ("CR3", lightcraft_catalog::MediaKind::Raw));
    assert_eq!(raw.file_size, 4096, "the size comes from the file system");
    assert!(jpg.captured.is_some(), "dated by the file's modification time, as a file without metadata is");
    let _ = std::fs::remove_dir_all(&dir);
}
