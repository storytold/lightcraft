//! Auto Import with subfolders (issue #1109): off by default (the watched folder's top level
//! only); on, its subfolders' photos too, never hidden folders, the library's own folder or
//! folder links, within bounds that end in a warning.

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::Session;
use crate::cmd::library::{AutoImportWalk, AutoImportWarning};
use crate::walk::Limits;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-autoimport-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A small procedural PNG (distinct per seed).
fn write_png(path: &Path, seed: u8) {
    let (w, h) = (24usize, 16usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 5) as u8, (i / w * 7) as u8, seed, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// Two scans: a file is imported once its size held between them.
fn scan_twice(s: &mut Session) -> serde_json::Value {
    s.execute("library.autoImportScan", &json!({})).unwrap();
    s.execute("library.autoImportScan", &json!({})).unwrap()
}

fn names(files: &[(String, u64)], root: &Path) -> Vec<String> {
    let mut v: Vec<String> = files.iter().map(|(p, _)| Path::new(p).strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/")).collect();
    v.sort();
    v
}

#[test]
fn nested_photos_are_imported_only_with_subfolders_on() {
    let dir = temp_dir("nested");
    write_png(&dir.join("top.png"), 1);
    write_png(&dir.join("2026").join("10").join("deep.png"), 2);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.autoImport", &json!({"folder": dir.to_string_lossy()})).unwrap();
    assert_eq!(r["subfolders"], false, "off by default: {r}");
    let r = scan_twice(&mut s);
    assert_eq!(r["subfolders"], false, "{r}");
    assert_eq!(s.catalog.len(), 1, "the top level only: {r}");
    for _ in 0..2 {
        assert_eq!(s.execute("library.autoImportScan", &json!({})).unwrap()["imported"], json!([]));
    }
    let r = s.execute("library.autoImport", &json!({"subfolders": true})).unwrap();
    assert_eq!(r["subfolders"], true, "{r}");
    let r = scan_twice(&mut s);
    assert_eq!(r["subfolders"], true, "{r}");
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "the nested photo: {r}");
    assert_eq!(s.catalog.len(), 2);
    // a file still growing in a subfolder waits, as at the top level
    write_png(&dir.join("2026").join("11").join("new.png"), 3);
    assert_eq!(s.execute("library.autoImportScan", &json!({})).unwrap()["imported"], json!([]));
    assert_eq!(s.execute("library.autoImportScan", &json!({})).unwrap()["imported"].as_array().map(Vec::len), Some(1));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_setting_persists_with_the_library() {
    let dir = temp_dir("persist");
    let lib = dir.join("lib");
    let watched = dir.join("watched");
    std::fs::create_dir_all(&watched).unwrap();
    {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        assert!(!s.import_defaults.auto_subfolders, "off by default");
        s.execute("library.autoImport", &json!({"folder": watched.to_string_lossy(), "subfolders": true})).unwrap();
    }
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.import_defaults.auto_subfolders);
    assert_eq!(s.execute("library.autoImportScan", &json!({})).unwrap()["subfolders"], true);
    // other settings leave it alone; turning it off sticks too
    let r = s.execute("library.autoImport", &json!({"copy": true})).unwrap();
    assert_eq!(r["subfolders"], true, "{r}");
    s.execute("library.autoImport", &json!({"subfolders": false})).unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(!s.import_defaults.auto_subfolders);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Hidden folders and the library's own folder (where copy-mode arrivals go) are never listed,
/// so copies are never imported again.
#[test]
fn hidden_folders_and_the_library_are_skipped() {
    let dir = temp_dir("skip");
    let lib = dir.join("Library");
    write_png(&dir.join("shoot").join("a.png"), 1);
    write_png(&dir.join(".cache").join("h.png"), 2);
    write_png(&dir.join("shoot").join(".h.png"), 3);
    std::fs::write(dir.join("shoot").join("notes.txt"), "not a photo").unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.autoImport", &json!({"folder": dir.to_string_lossy(), "copy": true, "subfolders": true})).unwrap();
    let r = scan_twice(&mut s);
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    assert!(lib.join("Originals").is_dir(), "copied into the library inside the watched folder");
    let listed = AutoImportWalk::of(&s).unwrap().list().unwrap();
    assert_eq!(names(&listed.files, &dir), ["shoot/a.png"], "{listed:?}");
    assert!(listed.warnings.is_empty(), "{listed:?}");
    for _ in 0..3 {
        assert_eq!(s.execute("library.autoImportScan", &json!({})).unwrap()["imported"], json!([]));
    }
    assert_eq!(s.catalog.len(), 1, "the copy isn't imported again");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The depth and entry bounds hold, each with a warning, so a huge tree can't stall the scan.
#[test]
fn bounds_stop_the_listing_with_a_warning() {
    let dir = temp_dir("bounds");
    let mut deep = dir.clone();
    for i in 0..5 {
        deep = deep.join(format!("l{i}"));
        write_png(&deep.join(format!("p{i}.png")), i);
    }
    let mut w = AutoImportWalk::new(&dir.to_string_lossy(), true, None);
    let all = w.list().unwrap();
    assert_eq!(all.files.len(), 5);
    assert!(all.warnings.is_empty(), "{all:?}");
    w.limits = Limits { max_depth: 3, ..w.limits };
    let l = w.list().unwrap();
    assert_eq!(names(&l.files, &dir), ["l0/l1/p1.png", "l0/p0.png"], "three levels of entries listed");
    assert!(matches!(l.warnings[..], [AutoImportWarning::Stopped { levels: 3, .. }]), "{l:?}");
    w.limits = Limits { max_depth: 16, max_entries: 4 };
    let l = w.list().unwrap();
    assert!(l.files.len() < 5, "{l:?}");
    assert!(matches!(l.warnings[..], [AutoImportWarning::Stopped { entries: 4, .. }]), "{l:?}");
    // the warnings reach the scan's result
    std::fs::create_dir_all(dir.join(["d"; 17].join("/"))).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.autoImport", &json!({"folder": dir.to_string_lossy(), "subfolders": true})).unwrap();
    let r = s.execute("library.autoImportScan", &json!({})).unwrap();
    assert_eq!(r["listingWarnings"].as_array().map(Vec::len), Some(1), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A watched folder that's gone is an error for the scan (as before); a subfolder that can't be
/// read is skipped with a warning.
#[test]
fn a_missing_folder_errs_and_an_unreadable_subfolder_warns() {
    let dir = temp_dir("unreadable");
    let w = AutoImportWalk::new(&dir.join("gone").to_string_lossy(), true, None);
    assert!(w.list().is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        write_png(&dir.join("ok").join("a.png"), 1);
        let locked = dir.join("locked");
        write_png(&locked.join("b.png"), 2);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let l = AutoImportWalk::new(&dir.to_string_lossy(), true, None).list().unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        // (root reads it anyway)
        if !names(&l.files, &dir).contains(&"locked/b.png".to_string()) {
            assert_eq!(names(&l.files, &dir), ["ok/a.png"]);
            assert!(l.warnings.iter().any(|w| w.to_string().contains("locked")), "{l:?}");
        }
        // a folder that can be listed but not looked into: said once, and the folders beside it go on
        write_png(&locked.join("c.png"), 3);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o444)).unwrap();
        let l = AutoImportWalk::new(&dir.to_string_lossy(), true, None).list().unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !names(&l.files, &dir).contains(&"locked/b.png".to_string()) {
            assert_eq!(names(&l.files, &dir), ["ok/a.png"]);
            assert_eq!(l.warnings.iter().filter(|w| w.to_string().contains("locked")).count(), 1, "{l:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Lets nobody list `folder`, or lets them again. Returns whether that holds (not for root).
#[cfg(any(unix, windows))]
fn refuse_listing(folder: &Path, refuse: bool) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(if refuse { 0o000 } else { 0o755 })).unwrap();
    }
    #[cfg(windows)]
    {
        // (S-1-1-0: everyone, under any language's name)
        let args: &[&str] = if refuse { &["/deny", "*S-1-1-0:(RD)"] } else { &["/remove:d", "*S-1-1-0"] };
        assert!(std::process::Command::new("icacls").arg(folder).args(args).output().unwrap().status.success());
    }
    std::fs::read_dir(folder).is_err() == refuse
}

/// One more folder refused than can be named: the names stay the same, so the count has to tell.
#[cfg(any(unix, windows))]
#[test]
fn a_folder_refused_beyond_the_named_ones_changes_the_warnings() {
    let dir = temp_dir("many-refused");
    write_png(&dir.join("readable").join("a.png"), 1);
    let refused: Vec<PathBuf> = (0..21).map(|n| dir.join(format!("closed-{n:02}"))).collect();
    for folder in &refused {
        std::fs::create_dir_all(folder).unwrap();
    }
    let held = refused[..20].iter().all(|folder| refuse_listing(folder, true));
    let list = || AutoImportWalk::new(&dir.to_string_lossy(), true, None).list().unwrap();
    let named = list();
    let more = refuse_listing(&refused[20], true).then(list);
    for folder in &refused {
        refuse_listing(folder, false);
    }
    let _ = std::fs::remove_dir_all(&dir);
    let Some(more) = more.filter(|_| held) else {
        // root reads any folder
        return;
    };
    assert_eq!(named.warnings.len(), 20, "{named:?}");
    assert!(named.warnings.iter().all(|w| matches!(w, AutoImportWarning::Unreadable { .. })), "{named:?}");
    assert_eq!(more.warnings[0], AutoImportWarning::ManyUnreadable { count: 21 }, "said first");
    assert_eq!(more.warnings[1..], named.warnings, "the same folders are named");
    assert_eq!((named.files.len(), more.files.len()), (1, 1), "the readable folder's photo is listed");
}

/// Links to folders (on Windows, junctions) aren't followed: one back up would loop, and one to a photo's folder would
/// add the photo twice. Links to files are files.
#[test]
fn folder_links_are_not_followed() {
    let dir = temp_dir("links");
    let outside = temp_dir("links-outside");
    write_png(&outside.join("o.png"), 1);
    write_png(&dir.join("sub").join("a.png"), 2);
    let link = |to: &Path, at: PathBuf| {
        #[cfg(unix)]
        std::os::unix::fs::symlink(to, at).unwrap();
        // (a symbolic link needs a permission most Windows users don't have)
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(at).arg(to).output().unwrap().status.success());
    };
    link(&outside, dir.join("sub").join("elsewhere"));
    link(&dir, dir.join("sub").join("loop"));
    let mut expected = vec!["sub/a.png"];
    if cfg!(unix) {
        link(&outside.join("o.png"), dir.join("sub").join("linked.png"));
        expected.push("sub/linked.png");
    }
    let l = AutoImportWalk::new(&dir.to_string_lossy(), true, None).list().unwrap();
    assert_eq!(names(&l.files, &dir), expected, "{l:?}");
    assert!(l.warnings.is_empty(), "{l:?}");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&outside);
}

/// A folder with the system's hidden attribute has an ordinary name: neither it nor what is in it is listed.
#[cfg(any(windows, target_os = "macos"))]
#[test]
fn folders_the_system_hides_are_not_entered() {
    let dir = temp_dir("hidden");
    write_png(&dir.join("shown").join("a.png"), 1);
    write_png(&dir.join("cache").join("visible").join("h.png"), 2);
    let (tool, flag) = if cfg!(windows) { ("attrib", "+h") } else { ("chflags", "hidden") };
    assert!(std::process::Command::new(tool).arg(flag).arg(dir.join("cache")).status().unwrap().success());
    let l = AutoImportWalk::new(&dir.to_string_lossy(), true, None).list().unwrap();
    assert_eq!(names(&l.files, &dir), ["shown/a.png"], "{l:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Watching the library's own Originals, or a folder in it, would take the photos copied there for arrivals.
#[test]
fn a_watched_folder_inside_the_librarys_own_is_refused() {
    let dir = temp_dir("inside");
    let lib = dir.join("Library");
    let watched = lib.join("Originals").join("2026");
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    write_png(&watched.join("10").join("a.png"), 1);
    for folder in [&watched, &lib.join("Originals")] {
        s.execute("library.autoImport", &json!({"folder": folder.to_string_lossy(), "subfolders": true})).unwrap();
        let e = s.execute("library.autoImportScan", &json!({})).unwrap_err().to_string();
        assert!(e.contains("its own files"), "{e}");
    }
    assert!(s.catalog.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The app scans every few seconds with every file of the folder: the command journal keeps neither the scans that
/// find nothing nor the list of files of one that does.
#[test]
fn scans_leave_no_listing_in_the_journal() {
    let dir = temp_dir("journal");
    write_png(&dir.join("sub").join("a.png"), 1);
    let mut s = Session::new().with_fs();
    s.execute("library.autoImport", &json!({"folder": dir.to_string_lossy(), "subfolders": true})).unwrap();
    let before = s.journal.len();
    let listing = json!({"listing": AutoImportWalk::of(&s).unwrap().list().unwrap().files});
    for _ in 0..5 {
        s.execute("library.autoImportScan", &listing).unwrap();
    }
    assert_eq!(s.catalog.len(), 1);
    assert_eq!(s.journal[before..], [("library.autoImportScan".to_string(), json!({}))], "the scan that found the photo");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A name that isn't valid Unicode is skipped with a warning, not a crash or a mangled path.
#[cfg(target_os = "linux")]
#[test]
fn non_unicode_names_are_skipped() {
    use std::os::unix::ffi::OsStrExt;
    let dir = temp_dir("names");
    write_png(&dir.join("sub").join("a.png"), 1);
    let odd = dir.join("sub").join(std::ffi::OsStr::from_bytes(b"bad\xff.png"));
    if std::fs::write(&odd, b"x").is_err() {
        return; // a file system that refuses such names
    }
    let l = AutoImportWalk::new(&dir.to_string_lossy(), true, None).list().unwrap();
    assert_eq!(names(&l.files, &dir), ["sub/a.png"], "{l:?}");
    assert!(l.warnings == [AutoImportWarning::NotUnicode { count: 1 }], "{l:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
