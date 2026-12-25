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
