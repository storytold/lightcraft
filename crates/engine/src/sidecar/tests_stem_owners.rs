//! Who owns a stem sidecar, worked out for the photos asked about only (`StemOwners::among`), and
//! for the files an import is adding (`ImportStems`).
//!
//! A library can hold millions of photos; a sidecar that is written for one of them, or a folder
//! that is synchronized, must not cost a table of them all.
use super::*;
use lightcraft_catalog::{Catalog, Op, Photo, Source};

/// Paths that try the key: case in folders, names and endings, no ending, a dot file, endings
/// inside folder names, non-ASCII letters (one that lower-cases to ASCII: the Kelvin sign).
const PATHS: [&str; 26] = [
    "/pics/trip/IMG_1.CR3",
    "/pics/trip/IMG_1.JPG",
    "/pics/trip/img_1.jpeg",
    "/Pics/Trip/IMG_1.tif",
    "/pics/trip/IMG_2.JPG",
    "/pics/trip/IMG_3.CR3",
    "/pics/trip/IMG_3.cr3.JPG",
    "/pics/trip/IMG_3.cr3",
    "/pics/other/IMG_1.JPG",
    "/pics/other/IMG_1",
    "/pics/other/.hidden",
    "/pics/other/.hidden.jpg",
    "/pics/v1.2/a.b.JPG",
    "/pics/v1.2/a.b.cr3",
    "/pics/v1.2/a",
    "/pics/straße/Größe.JPG",
    "/pics/STRASSE/GRÖSSE.cr3",
    "/pics/straße/größe.CR3",
    "/pics/kelvin/\u{212a}1.JPG",
    "/pics/kelvin/k1.cr3",
    "/pics/ΟΔΟΣ/ΟΔΟΣ.JPG",
    "/pics/οδος/οδος.CR3",
    // (names that are all dots before their ending: the ending is no extension to replace)
    "/pics/dots/..cr3",
    "/pics/dots/..jpg",
    "/pics/dots/a./.",
    "/pics/dots/a.jpg",
];

/// The kind a file of this name is catalogued as: the `.cr3` ones are raws.
fn kind_of(path: &str) -> MediaKind {
    if path.to_lowercase().ends_with("cr3") { MediaKind::Raw } else { MediaKind::Image }
}

fn library() -> (Catalog, Vec<PhotoId>) {
    let mut c = Catalog::new();
    let mut ids = Vec::new();
    for path in PATHS {
        let id = c.alloc_photo_id();
        let name = path.rsplit('/').next().unwrap_or(path);
        let mut p = Photo::new(id, Source::File { path: path.to_string() }, name, "X", 6, 4, "2026-01-01");
        p.kind = kind_of(path);
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        ids.push(id);
    }
    // a virtual copy of the first (it owns nothing) and a photo that is no file
    let copy = c.alloc_photo_id();
    let mut p = Photo::new(copy, Source::File { path: PATHS[0].to_string() }, "IMG_1.CR3", "X", 6, 4, "2026-01-01");
    p.copy_of = Some(ids[0]);
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    ids.push(copy);
    let demo = c.alloc_photo_id();
    c.apply(Op::AddPhoto { photo: Box::new(Photo::new(demo, Source::Demo { scene: 1 }, "demo", "X", 6, 4, "2026-01-01")) }).unwrap();
    ids.push(demo);
    (c, ids)
}

fn namings(owners: &StemOwners, c: &Catalog, ids: &[PhotoId]) -> Vec<SidecarNaming> {
    ids.iter().map(|id| owners.naming(c.photo(*id).unwrap(), SidecarNaming::Stem)).collect()
}

/// Given a library where files share stems in every way a name can, when the owners are worked
/// out for some of its photos only, then each of those photos is named exactly as the table of
/// the whole library names it: whichever photos are asked about, alone or together.
#[test]
fn owners_among_some_photos_name_them_as_the_whole_library_does() {
    let (c, ids) = library();
    let whole = StemOwners::of(&c);
    let expected = namings(&whole, &c, &ids);
    assert!(expected.contains(&SidecarNaming::Full) && expected.contains(&SidecarNaming::Stem), "both cases are there: {expected:?}");
    // all at once
    assert_eq!(namings(&StemOwners::among(&c, &ids), &c, &ids), expected);
    // one at a time, and every pair
    for (i, a) in ids.iter().enumerate() {
        assert_eq!(namings(&StemOwners::among(&c, &[*a]), &c, &[*a]), [expected[i]], "{:?}", PATHS.get(i));
        for (j, b) in ids.iter().enumerate() {
            assert_eq!(namings(&StemOwners::among(&c, &[*a, *b]), &c, &[*a, *b]), [expected[i], expected[j]]);
        }
    }
    // an id that is not in the library is passed over
    assert_eq!(StemOwners::among(&c, &[PhotoId(9_999)]).0.len(), 0);
}

/// Given a library of many folders, when the owners are worked out for the photos of one, then
/// the table holds that folder's shared stems and nothing of the others: what it costs follows
/// the photos asked about, not the library.
#[test]
fn owners_among_some_photos_hold_nothing_of_the_rest() {
    let mut c = Catalog::new();
    let mut first = Vec::new();
    for folder in 0..200 {
        for name in ["IMG_1.CR3", "IMG_1.JPG", "IMG_2.JPG"] {
            let id = c.alloc_photo_id();
            let mut p = Photo::new(id, Source::File { path: format!("/pics/{folder:03}/{name}") }, name, "X", 6, 4, "2026-01-01");
            if name.ends_with("CR3") {
                p.kind = MediaKind::Raw;
            }
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            if folder == 0 {
                first.push(id);
            }
        }
    }
    assert_eq!(StemOwners::of(&c).0.len(), 200, "one shared stem a folder");
    let some = StemOwners::among(&c, &first);
    assert_eq!(some.0.len(), 1, "the one shared stem of the folder asked about");
    assert_eq!(namings(&some, &c, &first), [SidecarNaming::Stem, SidecarNaming::Full, SidecarNaming::Stem]);
}

/// Given a library where files share stems in every way a name can, when files arrive in an
/// import, then each of them may read the shared stem sidecar exactly when it would own it once
/// it is catalogued: the arriving files are ranked against the library's files and against each
/// other, as the write rule ranks them (issue #1905).
#[test]
fn an_arriving_file_owns_the_stem_sidecar_exactly_when_it_would_once_catalogued() {
    let (c, _) = library();
    // the arrivals: the same names in the other letter case, so each shares its stem with the
    // library's files without being one of them (a name without letters goes in an upper-case folder)
    let incoming: Vec<(String, MediaKind)> = PATHS
        .iter()
        .map(|p| {
            let (dir, name) = p.rsplit_once('/').unwrap_or(("", p));
            let other: String = name.chars().map(|c| if c.is_ascii_lowercase() { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() }).collect();
            let dir = if other == name { dir.to_uppercase() } else { dir.to_string() };
            (format!("{dir}/{other}"), kind_of(p))
        })
        .collect();
    // the library with these arrivals in it, the ids drawn in the order they arrive
    let arriving_in = |base: &Catalog, add: &[usize]| -> Catalog {
        let mut cat = base.clone();
        for &k in add {
            let (path, kind) = &incoming[k];
            let id = cat.alloc_photo_id();
            let name = path.rsplit('/').next().unwrap_or(path);
            let mut p = Photo::new(id, Source::File { path: path.clone() }, name, "X", 6, 4, "2026-01-01");
            p.kind = *kind;
            cat.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        cat
    };
    let owns_once_catalogued = |cat: &Catalog, k: usize| -> bool {
        let path = &incoming[k].0;
        let p = cat.photos().find(|p| matches!(&p.source, Source::File { path: x } if x == path)).unwrap();
        StemOwners::of(cat).naming(p, SidecarNaming::Stem) == SidecarNaming::Stem
    };
    let as_arriving = |ks: &[usize]| -> Vec<(&str, MediaKind)> { ks.iter().map(|k| (incoming[*k].0.as_str(), incoming[*k].1)).collect() };
    let all: Vec<usize> = (0..incoming.len()).collect();
    for i in 0..incoming.len() {
        let alone = ImportStems::for_import(Some(&c), as_arriving(&[i]).into_iter());
        assert_eq!(alone.owns(&incoming[i].0), owns_once_catalogued(&arriving_in(&c, &[i]), i), "{} alone", incoming[i].0);
        for j in 0..incoming.len() {
            // every pair arriving together
            if i == j {
                continue;
            }
            let pair = ImportStems::for_import(Some(&c), as_arriving(&[i, j]).into_iter());
            let cat = arriving_in(&c, &[i, j]);
            for k in [i, j] {
                assert_eq!(
                    pair.owns(&incoming[k].0),
                    owns_once_catalogued(&cat, k),
                    "{} with {}",
                    incoming[k].0,
                    incoming[if k == i { j } else { i }].0
                );
            }
        }
    }
    // a job prepared twice (a library already looked over) has nothing to rank against: every
    // one of them is ranked among the arrivals alone, as it would be in a library of just them
    let alone = ImportStems::for_import(None, as_arriving(&all).into_iter());
    let only_arrivals = arriving_in(&Catalog::new(), &all);
    for k in &all {
        assert_eq!(alone.owns(&incoming[*k].0), owns_once_catalogued(&only_arrivals, *k), "{} without a library", incoming[*k].0);
    }
}

/// Given a raw in `dcim` and a JPEG of the same name in `DCIM`, when those can be two folders, then each has its own
/// stem sidecar. Names in one folder share it in any letter case.
#[test]
fn folders_that_differ_in_letter_case_have_their_own_stems_where_they_can_be_two() {
    let folded = |path: &str, folders: bool| {
        let mut key = path.to_string();
        fold_key_case(&mut key, folders);
        key
    };
    for (upper, lower, same_folder) in
        [("/card/DCIM/IMG.xmp", "/card/dcim/IMG.xmp", "/card/DCIM/img.xmp"), ("/card/ÉTÉ/É.xmp", "/card/été/É.xmp", "/card/ÉTÉ/é.xmp")]
    {
        assert_ne!(folded(upper, false), folded(lower, false), "two folders");
        assert_eq!(folded(upper, false), folded(same_folder, false), "two names in one folder");
        assert_eq!(folded(upper, true), folded(lower, true), "one folder in any case");
    }

    // arriving together, and the raw in an earlier batch
    let (raw, jpeg) = ("/card/dcim/IMG.NEF", "/card/DCIM/IMG.JPG");
    let together = ImportStems::for_import(None, [(raw, MediaKind::Raw), (jpeg, MediaKind::Image)].into_iter());
    assert!(together.owns(raw));
    assert_eq!(together.owns(jpeg), !ONE_FOLDER_IN_ANY_CASE);
    let mut earlier = StemRivals::default();
    earlier.add([(raw, MediaKind::Raw)].into_iter());
    assert_eq!(ImportStems::against(&earlier, [(jpeg, MediaKind::Image)].into_iter()).owns(jpeg), !ONE_FOLDER_IN_ANY_CASE);
    // (a Windows path names one folder in any case, wherever the library is opened)
    assert!(same_stem("C:\\DCIM\\IMG.NEF", "C:/dcim/IMG.JPG"));
}

/// The key written into a buffer (no allocation for a plain path) is the key: for every path
/// above, for shapes a path from a file can have, and for every string of up to six of the
/// characters that decide a key (a letter in each case, a dot, both separators, a letter that is
/// not ASCII).
#[test]
fn the_key_in_a_buffer_is_the_key() {
    let odd = [
        "",
        "/",
        "a",
        "a.",
        ".a",
        "..a",
        "...a",
        "a.b",
        "a/b.c/",
        "a/b.c//",
        "a/.b",
        "a/..b",
        "a/b.",
        "a/b..c",
        "a./.",
        "a\\b.c",
        "C:\\x\\y.JPG",
        "a/b.c/.",
        "a/b.c/..",
        "x.JPG ",
        "É.JPG",
    ];
    let mut buf = String::new();
    for path in PATHS.iter().chain(&odd) {
        stem_key_into(&mut buf, path);
        assert_eq!(buf, stem_key(path), "{path:?}");
    }
    let letters = ['a', 'B', '.', '/', '\\', 'é'];
    let mut tried = 0usize;
    let mut todo: Vec<String> = vec![String::new()];
    while let Some(path) = todo.pop() {
        stem_key_into(&mut buf, &path);
        assert_eq!(buf, stem_key(&path), "{path:?}");
        tried += 1;
        if path.chars().count() < 6 {
            todo.extend(letters.iter().map(|c| format!("{path}{c}")));
        }
    }
    assert_eq!(tried, (0..=6).map(|n| 6usize.pow(n)).sum::<usize>());
}

/// Given a raw and a JPEG that share a stem in a folder spelled two ways (the raw's path from an
/// import, all `\`; the JPEG's from a folder synchronization, the root with `/`), when their
/// sidecars are named, then the raw owns the stem sidecar and the JPEG writes its own, as for any
/// pair: the JPEG never writes over the raw's settings in `P6650.xmp` (issue #4466).
#[test]
fn files_sharing_a_stem_share_it_whatever_the_separators() {
    let mut c = Catalog::new();
    let mut ids = Vec::new();
    for (path, kind) in [
        ("S:\\Photos\\Lightroom\\2025\\12\\2025-12-29-P6650.DNG", MediaKind::Raw),
        ("S:/Photos/Lightroom\\2025\\12\\2025-12-29-P6650.JPG", MediaKind::Image),
        ("S:/Photos/Lightroom/2025/12/2025-12-29-P6651.JPG", MediaKind::Image),
    ] {
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: path.to_string() }, "P", "X", 6, 4, "2026-01-01");
        p.kind = kind;
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        ids.push(id);
    }
    let expected = [SidecarNaming::Stem, SidecarNaming::Full, SidecarNaming::Stem];
    assert_eq!(namings(&StemOwners::of(&c), &c, &ids), expected);
    assert_eq!(namings(&StemOwners::among(&c, &ids[1..2]), &c, &ids[1..2]), [SidecarNaming::Full], "the JPEG alone");
    assert_eq!(namings(&StemOwners::among(&c, &ids), &c, &ids), expected);
}

/// Given a raw the library holds under one spelling of its folder, when the same file arrives in an
/// import under the other spelling (a trashed photo imported again), then it owns the stem sidecar
/// as it would arriving under its own spelling: its own record is no rival, and a JPEG of its stem
/// in the library still isn't one (issue #4466).
#[test]
fn an_arriving_file_is_no_rival_of_its_own_record_spelled_with_other_separators() {
    let mut c = Catalog::new();
    for (path, kind) in [("S:/Photos/2025/P6650.DNG", MediaKind::Raw), ("S:/Photos/2025/P6650.JPG", MediaKind::Image)] {
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: path.to_string() }, "P", "X", 6, 4, "2026-01-01");
        p.kind = kind;
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    for arriving in ["S:/Photos/2025/P6650.DNG", "S:\\Photos\\2025\\P6650.DNG", "S:/Photos\\2025\\P6650.DNG"] {
        let stems = ImportStems::for_import(Some(&c), [(arriving, MediaKind::Raw)].into_iter());
        assert!(stems.owns(arriving), "{arriving:?}");
    }
    // the JPEG of that stem, arriving under another spelling, still gives way to the library's raw
    let jpeg = "S:\\Photos\\2025\\P6650.JPG";
    assert!(!ImportStems::for_import(Some(&c), [(jpeg, MediaKind::Image)].into_iter()).owns(jpeg));
}

/// A UNC share written with `\\` and the same share written with `//` as its root and `\` below (a Windows import and
/// a folder synchronization) are one folder: a raw and a JPEG of one stem there share a stem sidecar, so the raw owns it
/// and the JPEG writes its own, however each path is spelled.
#[test]
fn files_of_a_unc_share_share_a_stem_whatever_the_root_separators() {
    let mut c = Catalog::new();
    let mut ids = Vec::new();
    for (path, kind) in [("\\\\server\\share\\IMG.CR3", MediaKind::Raw), ("//server/share\\IMG.JPG", MediaKind::Image)] {
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: path.to_string() }, "P", "X", 6, 4, "2026-01-01");
        p.kind = kind;
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        ids.push(id);
    }
    assert_eq!(namings(&StemOwners::of(&c), &c, &ids), [SidecarNaming::Stem, SidecarNaming::Full]);
}

/// Review of #4467: on a POSIX path a `\\` is part of a name, not a separator. A raw named `a\\b.CR2` and a JPEG
/// `b.JPG` in a folder `a` are separate files with separate stem sidecars, so both keep their own stem sidecar.
#[test]
fn a_backslash_in_a_posix_name_is_no_separator() {
    let mut c = Catalog::new();
    let mut ids = Vec::new();
    for (path, kind) in [("/photos/a\\b.CR2", MediaKind::Raw), ("/photos/a/b.JPG", MediaKind::Image)] {
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: path.to_string() }, "P", "X", 6, 4, "2026-01-01");
        p.kind = kind;
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        ids.push(id);
    }
    assert_eq!(namings(&StemOwners::of(&c), &c, &ids), [SidecarNaming::Stem, SidecarNaming::Stem], "two stems, one each");
    // and arriving, the JPEG is no rival of the raw's record, nor the raw of the JPEG's
    let jpeg = "/photos/a/b.JPG";
    assert!(ImportStems::for_import(Some(&c), [(jpeg, MediaKind::Image)].into_iter()).owns(jpeg));
}

/// Review of #4467: a file ranks by the same folded path as its stem key, so catalog and import ownership agree on
/// which of two files sharing a stem comes first, whichever way each path is spelled.
#[test]
fn files_rank_the_same_whatever_the_separators() {
    assert_eq!(rank_of("C:\\photos\\IMG.JPG", MediaKind::Image, 1).1, rank_of("C:/photos/IMG.JPG", MediaKind::Image, 1).1);
    let mut c = Catalog::new();
    let mut ids = Vec::new();
    for (path, kind) in [("C:\\photos\\IMG.JPG", MediaKind::Image), ("C:/photos/IMG.PNG", MediaKind::Image)] {
        let id = c.alloc_photo_id();
        ids.push(id);
        let mut p = Photo::new(id, Source::File { path: path.to_string() }, "P", "X", 6, 4, "2026-01-01");
        p.kind = kind;
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    // the JPEG (`jpg` before `png`) owns the shared stem in the catalog, and so arriving under the other spelling it still owns it
    assert_eq!(namings(&StemOwners::of(&c), &c, &ids), [SidecarNaming::Stem, SidecarNaming::Full]);
    let jpeg = "C:/photos/IMG.JPG";
    assert!(ImportStems::for_import(Some(&c), [(jpeg, MediaKind::Image)].into_iter()).owns(jpeg));
}

/// Review of #4467: `C:` and `c:` are one drive, so a file arriving under another drive-letter case and other
/// separators is still no rival of its own record.
#[test]
fn an_arriving_file_is_no_rival_of_its_own_record_spelled_with_another_drive_letter_case() {
    let mut c = Catalog::new();
    let id = c.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: "C:/photos/IMG.CR3".to_string() }, "P", "X", 6, 4, "2026-01-01");
    p.kind = MediaKind::Raw;
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    for arriving in ["c:\\photos\\IMG.CR3", "c:/photos/IMG.CR3"] {
        let stems = ImportStems::for_import(Some(&c), [(arriving, MediaKind::Raw)].into_iter());
        assert!(stems.owns(arriving), "{arriving:?}");
    }
}

/// Given a raw that owns a stem and leaves it in the same batch, when a file arrives at that stem, then it is
/// no longer ranked below the raw: it owns the stem sidecar, as it does when the raw never was there (issue #4713).
#[test]
fn a_file_leaving_a_stem_is_no_rival_for_a_file_arriving_at_it() {
    let mut c = Catalog::new();
    let id = c.alloc_photo_id();
    let mut raw = Photo::new(id, Source::File { path: "/pics/b.dng".into() }, "b.dng", "X", 6, 4, "2026-01-01");
    raw.kind = MediaKind::Raw;
    c.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
    let arriving = || [("/pics/b.jpg", MediaKind::Image)].into_iter();
    assert!(!ImportStems::for_moves(Some(&c), arriving(), &std::collections::HashSet::new()).owns("/pics/b.jpg"), "the raw stays: it owns the stem");
    assert!(ImportStems::for_moves(Some(&c), arriving(), &std::collections::HashSet::from(["/pics/b.dng"])).owns("/pics/b.jpg"), "the raw leaves");
}
