//! Scanning a folder without its subfolders.
use super::*;

/// A shallow scan lists the photos of the folder itself, a normal one those of its subfolders too.
#[test]
fn a_shallow_scan_stays_out_of_subfolders() {
    let dir = std::env::temp_dir().join(format!("lc-import-shallow-{}-{}", std::process::id(), lightcraft_preview::next_tick()));
    std::fs::create_dir_all(dir.join("deep")).unwrap();
    for (name, v) in [("a.png", 10u8), ("b.png", 50), ("deep/c.png", 90)] {
        let image = lightcraft_raster::Rgba8 { width: 8, height: 6, data: vec![[v, 81, 19, 255]; 48] };
        let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &Default::default()).unwrap();
        std::fs::write(dir.join(name), bytes).unwrap();
    }
    let mut s = Session::new().with_fs();
    let paths = vec![dir.to_string_lossy().into_owned()];
    let names = |out: ScanOutput| {
        let mut names: Vec<String> = out.candidates.into_iter().map(|c| c.name).collect();
        names.sort();
        names
    };
    let (input, _) = ScanInput::new(&mut s, &paths);
    assert_eq!(names(scan_shallow(input, &paths, &ScanProgress::default())), ["a.png", "b.png"]);
    let (input, paths) = ScanInput::new(&mut s, &paths);
    assert_eq!(names(scan_with(input, &paths, &ScanProgress::default())), ["a.png", "b.png", "c.png"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `link/..` is the folder above where the link leads, not the one the link is in: the photo there is another one.
#[cfg(unix)]
#[test]
fn a_shallow_listing_keeps_a_photo_named_through_a_link() {
    let dir = std::env::temp_dir().join(format!("lc-import-shallow-link-{}-{}", std::process::id(), lightcraft_preview::next_tick()));
    std::fs::create_dir_all(dir.join("here")).unwrap();
    std::fs::create_dir_all(dir.join("there/deep")).unwrap();
    std::fs::write(dir.join("here/a.png"), b"x").unwrap();
    std::fs::write(dir.join("there/a.png"), b"y").unwrap();
    std::os::unix::fs::symlink(dir.join("there/deep"), dir.join("here/link")).unwrap();
    let paths = [dir.join("here"), dir.join("here/link/../a.png")].map(|p| p.to_string_lossy().into_owned());
    let found = files::expand_shallow(&paths, None, crate::walk::Limits::default());
    assert_eq!(found.files.len(), 2, "{found:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file named beside its folder is looked at once, also when the two paths are written differently, and a folder with
/// more entries than the limit says it was cut short.
#[test]
fn a_shallow_listing_counts_files_once_and_says_when_it_stopped() {
    let dir = std::env::temp_dir().join(format!("lc-import-shallow-list-{}-{}", std::process::id(), lightcraft_preview::next_tick()));
    std::fs::create_dir_all(dir.join("deep")).unwrap();
    for name in ["a.png", "b.png", "notes.txt", "deep/c.png"] {
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    let folder = dir.to_string_lossy().into_owned();
    let paths = [dir.join("deep/../a.png").to_string_lossy().into_owned(), folder.clone()];
    let limits = crate::walk::Limits::default();
    let found = files::expand_shallow(&paths, None, limits);
    assert_eq!((found.files.len(), found.unsupported, found.truncated), (2, 1, false), "{found:?}");
    let found = files::expand_shallow(&[folder], None, crate::walk::Limits { max_entries: 1, ..limits });
    assert!(found.truncated && found.files.len() < 2, "{found:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
