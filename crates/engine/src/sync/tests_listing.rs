//! Synchronize Folder answers "is the photo's file there" and "has it a sidecar" from the
//! listing of the folder its scan has just made, instead of asking the disk about every photo.
//!
//! On a network share each question is a round trip (about 5 ms a file on a hard disk over SMB,
//! measured), and a photo without a sidecar took five of them; the listing has every name.
//! The listing answers only what it can be sure of on any file system: where a name could match
//! another way (case, letters outside ASCII, a link), the disk is asked as before.
use super::*;
use crate::walk::EntryKind::{File, Folder, Other};

/// The lookup of a photo that owns its stem sidecar, as every photo in these listings does.
fn owner(naming: SidecarNaming) -> SidecarLookup {
    SidecarLookup { naming, owns_stem: true, region_frame: Default::default() }
}

fn listing(folders: &[(&str, &[(&str, crate::walk::EntryKind)], bool)]) -> Listing {
    let mut l = Listing::default();
    for (dir, names, complete) in folders {
        l.note(Path::new(dir), names.iter().map(|(n, k)| (std::ffi::OsString::from(n), *k)).collect(), *complete, || false);
    }
    l
}

/// Given the listing of a folder, when it is asked about a name, then it says "there" for a
/// name it lists, "not there" for one nothing in the folder could be taken for, and nothing
/// (ask the disk) wherever a file system could see it otherwise.
#[test]
fn the_listing_answers_only_what_it_is_sure_of() {
    let l = listing(&[
        (
            "/pics/trip",
            &[
                ("IMG_1.CR3", File(None)),
                ("IMG_1.xmp", File(None)),
                ("img_2.jpg", File(None)),
                ("sub", Folder),
                ("link.jpg", Other),
                (".hidden.xmp", File(None)),
            ],
            true,
        ),
        ("/pics/cut", &[("IMG_1.CR3", File(None))], false),
        ("/pics/names", &[("IMG_1.CR3", File(None)), ("Größe.JPG", File(None))], true),
        // (the capital sharp s, which a file system that folds case takes for `SS`)
        ("/pics/sharp", &[("IMG_1.CR3", File(None)), ("STRA\u{1e9e}E.jpg", File(None))], true),
        ("/pics/devices", &[("aux.jpg", File(None)), ("COM\u{b9}.jpg", File(None)), ("IMG_1.CR3", File(None))], true),
    ]);
    let (there, gone, ask) = (Some(true), Some(false), None);
    for (path, exists, is_file) in [
        ("/pics/trip/IMG_1.CR3", there, there),
        ("/pics/trip/IMG_1.xmp", there, there),
        ("/pics/trip/.hidden.xmp", there, there),
        ("/pics/trip/sub", there, gone),
        ("/pics/trip/IMG_9.CR3", gone, gone),
        ("/pics/trip/IMG_1.XMP", ask, ask),
        ("/pics/trip/IMG_2.JPG", ask, ask),
        ("/pics/trip/link.jpg", ask, ask),
        ("/pics/trip/SUB", ask, ask),
        // a folder the walk did not list to its end, or not at all
        ("/pics/cut/IMG_1.CR3", there, there),
        ("/pics/cut/IMG_2.CR3", ask, ask),
        ("/pics/other/IMG_1.CR3", ask, ask),
        // a folder that holds a name outside ASCII: what it lists is there, and nothing is surely not there (file
        // systems hold such names equal in more ways than one)
        ("/pics/names/IMG_1.CR3", there, there),
        ("/pics/names/Größe.JPG", there, there),
        ("/pics/names/IMG_2.CR3", ask, ask),
        ("/pics/names/größe.JPG", ask, ask),
        ("/pics/trip/Größe.JPG", ask, ask),
        ("/pics/sharp/strasse.jpg", ask, ask),
        ("/pics/sharp/STRASSE.xmp", ask, ask),
        ("/pics/sharp/IMG_2.CR3", ask, ask),
        // names Windows resolves another way: a short name, a stream, dots or spaces at the end, a device
        ("/pics/trip/IMG_10~1.CR3", ask, ask),
        ("/pics/trip/IMG_1.CR3::$DATA", ask, ask),
        ("/pics/trip/IMG_1.CR3.", ask, ask),
        ("/pics/trip/IMG_1.CR3 ", ask, ask),
        ("/pics/devices/aux.jpg", ask, ask),
        ("/pics/devices/NUL", ask, ask),
        ("/pics/devices/nul.xmp", ask, ask),
        ("/pics/devices/COM1 .jpg", ask, ask),
        ("/pics/devices/COM\u{b9}.jpg", ask, ask),
        ("/pics/trip/con", ask, ask),
        ("/pics/trip/PRN.txt", ask, ask),
        ("/pics/trip/com2.jpg", ask, ask),
        ("/pics/trip/LPT9.xmp", ask, ask),
        ("/pics/trip/lpt0", ask, ask),
        ("/pics/trip/nul.tar.gz", ask, ask),
        ("/pics/trip/CONIN$", ask, ask),
        ("/pics/trip/com10.jpg", gone, gone),
        ("/pics/trip/computer.jpg", gone, gone),
        ("/pics/devices/IMG_1.CR3", there, there),
        ("/pics/devices/auxiliary.jpg", ask, ask),
        ("/pics/trip/auxiliary.jpg", gone, gone),
        // a path that does not end in its file's name is the disk's to resolve
        ("/pics/trip/IMG_1.CR3/", ask, ask),
        ("/pics/trip/IMG_1.CR3/.", ask, ask),
        ("/pics/trip/", ask, ask),
        ("", ask, ask),
    ] {
        assert_eq!((l.exists(Path::new(path)), l.is_file(Path::new(path))), (exists, is_file), "{path:?}");
    }
    // a name that is no text: nothing in its folder is surely not there
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let mut l = Listing::default();
        l.note(
            Path::new("/pics/raw"),
            vec![(std::ffi::OsString::from("IMG_1.CR3"), File(None)), (std::ffi::OsString::from_vec(vec![0x66, 0xff, 0x6f]), File(None))],
            true,
            || false,
        );
        assert_eq!((l.exists(Path::new("/pics/raw/IMG_1.CR3")), l.exists(Path::new("/pics/raw/IMG_2.CR3"))), (there, ask));
    }
}

fn photo(c: &mut Catalog, path: &Path) -> Arc<Photo> {
    let id = c.alloc_photo_id();
    let name = path.file_name().unwrap().to_string_lossy().to_string();
    c.apply(lightcraft_catalog::Op::AddPhoto {
        photo: Box::new(Photo::new(id, Source::File { path: path.to_string_lossy().to_string() }, &name, "JPEG", 6, 4, "2020-01-01T00:00:00")),
    })
    .unwrap();
    Arc::clone(c.photo(id).unwrap())
}

/// Given a folder on disk whose photos are there or gone, with sidecars under every name a
/// sidecar can have, when each photo is checked with the folder's listing, then the answer is
/// the one the disk gives; and for photos with plain names the disk was asked nothing but the
/// sidecars' dates.
#[test]
fn a_check_from_the_listing_is_the_check_from_the_disk() {
    let dir = std::env::temp_dir().join(format!("lc-listing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    let news = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="5"/></rdf:RDF></x:xmpmeta>"#;
    for name in [
        "plain.jpg",
        "stem.jpg",
        "stem.xmp",
        "full.jpg",
        "full.jpg.xmp",
        "upper.jpg",
        "upper.XMP",
        "sub/deep.jpg",
        "sub/deep.xmp",
        "Größe.jpg",
        "Größe.xmp",
        "dir.jpg.xmp",
    ] {
        std::fs::write(dir.join(name), if name.ends_with("mp") || name.ends_with("MP") { news.as_bytes() } else { b"jpeg" }).unwrap();
    }
    let mut c = Catalog::new();
    let photos: Vec<Arc<Photo>> =
        ["plain.jpg", "stem.jpg", "full.jpg", "upper.jpg", "sub/deep.jpg", "Größe.jpg", "gone.jpg", "sub/gone.jpg", "dir.jpg"]
            .iter()
            .map(|n| photo(&mut c, &dir.join(n)))
            .collect();
    // (`dir.jpg` is gone, though a sidecar of its name is there)
    let mut l = Listing::default();
    let walked = crate::walk::files_in_noting(&dir, None, crate::walk::Limits::default(), |_| true, &mut |d, names, complete, _| {
        l.note(d, names, complete, || false)
    });
    assert_eq!(walked.files.len(), 12);
    let nothing = Listing::default();
    for naming in [SidecarNaming::Stem, SidecarNaming::Full] {
        for p in &photos {
            let from_disk = check_photo(p, owner(naming), (&c, &[]), &nothing, None, &FrameProbes::default());
            assert_eq!(check_photo(p, owner(naming), (&c, &[]), &l, None, &FrameProbes::default()), from_disk, "{:?} {naming:?}", p.file_name);
        }
    }
    let expected = [Check::Nothing, Check::News, Check::News, Check::News, Check::News, Check::News, Check::Missing, Check::Missing, Check::Missing];
    assert_eq!(
        photos.iter().map(|p| check_photo(p, owner(SidecarNaming::Stem), (&c, &[]), &l, None, &FrameProbes::default())).collect::<Vec<_>>(),
        expected
    );

    // what the disk was asked about the same photos, with the listing and without: fewer questions with it
    let asked = |l: &Listing| {
        for p in &photos {
            check_photo(p, owner(SidecarNaming::Stem), (&c, &[]), l, None, &FrameProbes::default());
        }
        l.asked.load(std::sync::atomic::Ordering::Relaxed)
    };
    let mut with = Listing::default();
    crate::walk::files_in_noting(&dir, None, crate::walk::Limits::default(), |_| true, &mut |d, names, complete, _| {
        with.note(d, names, complete, || false)
    });
    let (with, without) = (asked(&with), asked(&Listing::default()));
    // (without: each photo's file, and the names of its sidecar up to the one that is there: 20 questions where
    // names are found in any case, 21 where they are not)
    assert!(without >= 20, "{without}");
    // (with: this folder holds `Größe.*`, so what it does not list is still asked about: the nine names of the
    // sidecar `plain.jpg` has not (`.xmp`, `.XMP` and `.Xmp` of `plain`, `plain.jpg` and `plain.JPG`), the three
    // `full.jpg` has not, `upper.xmp`, and the two photos that are gone. What it lists is not asked about, nor
    // anything in `sub`, whose names are all ASCII)
    assert_eq!(with, 15, "asked {with} times with the listing, {without} without");

    // a folder of plain names only: the disk is asked nothing at all
    let sub = dir.join("sub");
    let mut only_plain = Listing::default();
    crate::walk::files_in_noting(&sub, None, crate::walk::Limits::default(), |_| true, &mut |d, names, complete, _| {
        only_plain.note(d, names, complete, || false)
    });
    let mut c2 = Catalog::new();
    for (name, expected) in [("deep.jpg", Check::News), ("gone.jpg", Check::Missing), ("gone.jpg.xmp", Check::Missing)] {
        let p = photo(&mut c2, &sub.join(name));
        assert_eq!(check_photo(&p, owner(SidecarNaming::Stem), (&c2, &[]), &only_plain, None, &FrameProbes::default()), expected, "{name}");
    }
    assert_eq!(only_plain.asked.load(std::sync::atomic::Ordering::Relaxed), 0, "every answer came from the listing");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn review_unverified_crop_is_news_even_when_its_numbers_match() {
    let dir = std::env::temp_dir().join(format!("lc-unverified-crop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("photo.jpg");
    std::fs::write(&path, b"synthetic photo").unwrap();
    let text = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:HasCrop="True" crs:CropLeft="0.1" crs:CropRight="0.6" crs:CropTop="0.2" crs:CropBottom="0.9"/></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(path.with_extension("xmp"), text).unwrap();
    let mut catalog = Catalog::new();
    let mut p = (*photo(&mut catalog, &path)).clone();
    let sc = crate::sidecar::parse_sidecar(text, crate::crs::Target::for_photo(&p)).unwrap();
    crate::sidecar::merge_into(&mut p, &sc, &[], "2020-01-01T00:00:00");
    let before = p.develop.clone();
    let failed: crate::media::FileProbe = Arc::new(|_| Err("file probe failed".into()));
    assert!(sidecar_has_news((&catalog, &[]), &p, owner(SidecarNaming::Stem), &Listing::default(), Some(&failed), &FrameProbes::default()));
    let (sc, _) = read_sidecar(path.to_str().unwrap(), owner(SidecarNaming::Stem), crate::crs::Target::for_photo(&p), Some(&failed)).unwrap();
    assert!(sc.warnings.iter().any(|w| w.fields.iter().any(|f| f.starts_with("Crop ("))));
    crate::sidecar::merge_into(&mut p, &sc, &[], "");
    assert_eq!(p.develop, before);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn fast_sync_uses_listed_names_even_without_sizes_or_access_to_the_sidecar() {
    let mut c = Catalog::new();
    let mut known = photo(&mut c, Path::new("/trip/a.jpg"));
    Arc::make_mut(&mut known).file_size = 100;
    let missing = photo(&mut c, Path::new("/trip/b.jpg"));
    let mut l = listing(&[("/trip", &[("a.jpg", File(None)), ("a.xmp", File(None))], true)]);
    l.mode = SyncMode::Fast;
    let naming = owner(SidecarNaming::Stem);
    let checked = check_photos(&[(known, naming), (missing, naming)], (&c, &[]), &l, None, &FrameProbes::default(), &SyncProgress::default());
    assert_eq!(checked, [(Check::Sidecar, false), (Check::Missing, false)]);
    assert_eq!(l.asked.load(std::sync::atomic::Ordering::Relaxed), 0);
}

#[test]
fn recorded_sizes_survive_an_offline_folder_and_unknown_sizes_count_the_lookup() {
    let dir = crate::tests_xmp::temp_dir("sync-offline-listing");
    let contents = b"original photo";
    // A dot-prefixed original also exercises a listing without hidden-attribute metadata on macOS and Windows.
    for name in ["known.jpg", ".hidden.jpg"] {
        std::fs::write(dir.join(name), contents).unwrap();
    }
    let folder = dir.to_string_lossy().into_owned();
    let mut l = Listing::default();
    crate::import::expand_noting(
        std::slice::from_ref(&folder),
        None,
        crate::walk::Limits::default(),
        Some(&mut |d, entries, complete, _| l.note(d, entries, complete, || false)),
        None,
    );
    std::fs::remove_dir_all(&dir).unwrap();
    let recorded = contents.len() as u64;
    for name in ["known.jpg", ".hidden.jpg"] {
        let path = Path::new(&folder).join(name);
        assert!(l.size_changed(&path, recorded - 1));
        assert!(!l.size_changed(&path, recorded));
    }
    assert_eq!(l.asked.load(std::sync::atomic::Ordering::Relaxed), 0);

    let unknown = listing(&[(&folder, &[("unknown.jpg", File(None))], true)]);
    assert!(!unknown.size_changed(&Path::new(&folder).join("unknown.jpg"), recorded));
    assert_eq!(unknown.asked.load(std::sync::atomic::Ordering::Relaxed), 1);
}

/// Stop during the last look at the files: what was not looked at is left as it is, and not counted as done.
#[test]
fn a_cancel_while_files_are_looked_at_leaves_the_rest() {
    let (cancel, done) = (std::sync::atomic::AtomicBool::new(false), std::cell::Cell::new(0));
    let still = |n: &i32| {
        cancel.store(*n == 2, std::sync::atomic::Ordering::Relaxed);
        true
    };
    assert_eq!(looked_at(vec![1, 2, 3, 4], &cancel, |n| done.set(done.get() + n), still), [1, 2]);
    assert_eq!(done.get(), 2);
}

#[test]
fn cancelling_during_a_sync_listing_stops_before_the_folder_is_recorded() {
    let dir = crate::tests_xmp::temp_dir("cancel-size-listing");
    for name in ["a.jpg", "b.jpg", "c.jpg"] {
        std::fs::write(dir.join(name), b"photo").unwrap();
    }
    let mut listing = Listing::default();
    let mut checked_first = false;
    let walked = crate::walk::files_in_noting(&dir, None, crate::walk::Limits::default(), |_| true, &mut |folder, entries, complete, _| {
        listing.note(folder, entries, complete, || std::mem::replace(&mut checked_first, true))
    });
    assert!(walked.files.is_empty(), "the walk stops in the cancelled folder");
    assert_eq!(listing.is_file(&dir.join("a.jpg")), None, "a partial listing cannot answer later checks");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Given a missing photo and an unknown file of its size, when the scan is cancelled while it
/// looks for the missing photos' files, then no file is asked about and none is handed on.
#[test]
fn a_cancelled_scan_for_missing_photos_asks_the_disk_about_no_file() {
    use std::sync::atomic::AtomicBool;
    let dir = std::env::temp_dir().join(format!("lc-sync-cancel-sizes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let moved = dir.join("moved.jpg").to_string_lossy().to_string();
    std::fs::write(&moved, b"12345").unwrap();
    let mut c = Catalog::new();
    let id = c.alloc_photo_id();
    let mut gone =
        Photo::new(id, Source::File { path: dir.join("gone.jpg").to_string_lossy().to_string() }, "gone.jpg", "JPEG", 6, 4, "2020-01-01T00:00:00");
    gone.file_size = 5;
    c.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(gone) }).unwrap();
    let photos = vec![(Arc::clone(c.photo(id).unwrap()), owner(SidecarNaming::Stem))];
    let ask =
        |cancel: bool| same_size_as_missing(vec![moved.clone()], &photos, &[(Check::Missing, false)], &Listing::default(), &AtomicBool::new(cancel));
    assert_eq!(ask(false).first(), Some(&moved), "uncancelled, the file of that size is kept");
    assert!(ask(true).is_empty(), "cancelled, nothing is asked about");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Given a present photo whose library path is spelled with a doubled separator, when the files
/// of the folder are filtered for those of a missing photo's size, then its file is left out
/// without being asked about (as `library_files` takes both spellings for one path).
#[test]
fn a_present_photo_is_known_by_its_path_however_the_separators_are_spelled() {
    use std::sync::atomic::AtomicBool;
    let dir = std::env::temp_dir().join(format!("lc-sync-known-spelling-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let walked = dir.join("here.jpg").to_string_lossy().to_string();
    std::fs::write(&walked, b"12345").unwrap();
    let mut c = Catalog::new();
    let mut add = |path: String, name: &str| {
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path }, name, "JPEG", 6, 4, "2020-01-01T00:00:00");
        p.file_size = 5;
        c.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    let (gone, here) = (add(dir.join("gone.jpg").to_string_lossy().to_string(), "gone.jpg"), add(format!("{}//here.jpg", dir.display()), "here.jpg"));
    let photos: Vec<_> = [gone, here].iter().map(|id| (Arc::clone(c.photo(*id).unwrap()), owner(SidecarNaming::Stem))).collect();
    let kept = same_size_as_missing(
        vec![walked],
        &photos,
        &[(Check::Missing, false), (Check::Nothing, false)],
        &Listing::default(),
        &AtomicBool::new(false),
    );
    assert!(kept.is_empty(), "the present photo's file is not a candidate: {kept:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
