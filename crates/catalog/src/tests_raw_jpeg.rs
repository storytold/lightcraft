//! RAW+JPEG pairs ([`crate::raw_jpeg`]).

use super::*;

fn add(c: &mut Catalog, path: &str, raw: bool) -> PhotoId {
    let id = c.alloc_photo_id();
    let name = path.rsplit('/').next().unwrap_or(path);
    let format = if raw { "NEF" } else { "JPEG" };
    let mut p = Photo::new(id, Source::File { path: path.into() }, name, format, 6000, 4000, "2026-11-05T10:00:00");
    p.kind = if raw { MediaKind::Raw } else { MediaKind::Image };
    if raw {
        p.set_preview_only(None);
    }
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

fn pairs(c: &Catalog, ids: &[PhotoId]) -> Vec<(PhotoId, PhotoId)> {
    c.raw_jpeg_pairs(ids).into_iter().map(|p| (p.raw, p.jpeg)).collect()
}

#[test]
fn same_folder_and_stem_pair_whatever_the_letter_case() {
    let mut c = Catalog::new();
    let raw = add(&mut c, "/card/DCIM/dsc_0001.nef", true);
    let jpg = add(&mut c, "/card/DCIM/DSC_0001.JPG", false);
    let other = add(&mut c, "/card/DCIM/DSC_0002.JPG", false);
    assert_eq!(pairs(&c, &[raw, jpg, other]), vec![(raw, jpg)], "one pair, listed once");
    assert_eq!(pairs(&c, &[jpg]), vec![(raw, jpg)], "the partner is found outside `ids`");
    assert!(pairs(&c, &[other]).is_empty());
}

#[test]
fn jpeg_and_heif_extensions_are_companions() {
    let mut c = Catalog::new();
    for (i, ext) in ["jpeg", "HIF", "heic", "heif"].iter().enumerate() {
        let raw = add(&mut c, &format!("/s/IMG_{i}.CR3"), true);
        let jpg = add(&mut c, &format!("/s/IMG_{i}.{ext}"), false);
        assert_eq!(pairs(&c, &[raw]), vec![(raw, jpg)], "{ext}");
    }
    let raw = add(&mut c, "/s/IMG_9.CR3", true);
    add(&mut c, "/s/IMG_9.png", false);
    add(&mut c, "/s/IMG_9.tif", false);
    add(&mut c, "/s/IMG_9.jpe", false);
    assert!(pairs(&c, &[raw]).is_empty(), "PNG, TIFF and JPE are not camera companions");
}

#[test]
fn different_folders_never_pair() {
    let mut c = Catalog::new();
    let raw = add(&mut c, "/shoot/DSC_0001.NEF", true);
    let jpg = add(&mut c, "/shoot/exported/DSC_0001.JPG", false);
    assert!(pairs(&c, &[raw, jpg]).is_empty());
    // a `\\` is part of a name on Unix, and a separator on Windows
    let raw = add(&mut c, "/photos/a\\b/X.NEF", true);
    add(&mut c, "/photos/a/b/X.JPG", false);
    assert_eq!(pairs(&c, &[raw]).is_empty(), !cfg!(windows));
}

#[test]
fn a_raw_or_jpeg_without_its_partner_stays_alone() {
    let mut c = Catalog::new();
    let raw = add(&mut c, "/s/DSC_0001.NEF", true);
    let jpg = add(&mut c, "/s/DSC_0002.JPG", false);
    let two = add(&mut c, "/s/DSC_0002.NEF.JPG", false);
    assert!(pairs(&c, &[raw, jpg, two]).is_empty());
}

#[test]
fn ambiguous_groups_stay_apart_but_other_files_do_not_block() {
    let mut c = Catalog::new();
    // two JPEGs for one raw: which is the camera's?
    let raw = add(&mut c, "/s/A.NEF", true);
    add(&mut c, "/s/A.JPG", false);
    add(&mut c, "/s/a.jpeg", false);
    assert!(pairs(&c, &[raw]).is_empty());
    // two raws (a NEF and a DNG made from it) for one JPEG
    let raw_b = add(&mut c, "/s/B.NEF", true);
    add(&mut c, "/s/B.dng", true);
    add(&mut c, "/s/B.JPG", false);
    assert!(pairs(&c, &[raw_b]).is_empty());
    // a TIFF edited elsewhere doesn't stop the pair and stays outside it
    let raw_c = add(&mut c, "/s/C.NEF", true);
    let jpg_c = add(&mut c, "/s/C.JPG", false);
    add(&mut c, "/s/C.tif", false);
    assert_eq!(pairs(&c, &[raw_c]), vec![(raw_c, jpg_c)]);
}

#[test]
fn deleted_copies_stacked_and_demo_photos_are_left_out() {
    let mut c = Catalog::new();
    let raw = add(&mut c, "/s/D.NEF", true);
    let jpg = add(&mut c, "/s/D.JPG", false);
    c.apply(Op::SetDeleted { id: jpg, deleted: true, deleted_at: None }).unwrap();
    assert!(pairs(&c, &[raw]).is_empty(), "a JPEG in Recently Deleted");
    c.apply(Op::SetDeleted { id: jpg, deleted: false, deleted_at: None }).unwrap();
    assert_eq!(pairs(&c, &[raw]), vec![(raw, jpg)]);
    // already stacked with a burst: left alone
    let other = add(&mut c, "/s/E.NEF", true);
    let op = c.group_ops(raw, &[other], true).unwrap();
    c.apply(op).unwrap();
    assert!(pairs(&c, &[raw, jpg]).is_empty());
    // demo photos have no folder
    let mut d = Catalog::new();
    let id = d.alloc_photo_id();
    let mut p = Photo::new(id, Source::Demo { scene: 1 }, "X.NEF", "NEF", 4, 3, "2026-01-01");
    p.kind = MediaKind::Raw;
    d.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let id2 = d.alloc_photo_id();
    d.apply(Op::AddPhoto { photo: Box::new(Photo::new(id2, Source::Demo { scene: 2 }, "X.JPG", "JPEG", 4, 3, "2026-01-01")) }).unwrap();
    assert!(pairs(&d, &[id, id2]).is_empty());
}

#[test]
fn stack_ops_put_the_raw_on_top_collapsed_and_undo_in_one_step() {
    let mut c = Catalog::new();
    let raw = add(&mut c, "/s/DSC_0001.NEF", true);
    let jpg = add(&mut c, "/s/DSC_0001.JPG", false);
    let before = c.clone();
    let found = c.raw_jpeg_pairs(&[raw]);
    let ops = c.raw_jpeg_stack_ops(&found);
    let batch = Op::Batch { ops };
    let inverse = c.apply(batch).unwrap();
    let st = c.stack_of(raw).unwrap();
    assert_eq!(st.photos, vec![raw, jpg]);
    assert!(st.collapsed);
    assert_eq!(c.arrange_stacks(&[raw, jpg]), vec![raw], "the grid shows one photo");
    assert!(c.raw_jpeg_stack_ops(&found).is_empty(), "pairing twice changes nothing");
    c.apply(inverse).unwrap();
    assert_eq!(c.stacks().count(), before.stacks().count());
    assert!(c.stack_of(raw).is_none());
}

#[test]
fn a_raw_shown_only_from_its_preview_puts_the_jpeg_on_top() {
    let mut c = Catalog::new();
    let raw = add(&mut c, "/s/DSC_0001.NEF", true);
    let jpg = add(&mut c, "/s/DSC_0001.JPG", false);
    let mut p = Photo::clone(c.photo(raw).unwrap());
    p.set_preview_only(Some("Nikon High Efficiency NEF".into()));
    c.apply(Op::RemovePhoto { id: raw }).unwrap();
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let found = c.raw_jpeg_pairs(&[raw]);
    let ops = c.raw_jpeg_stack_ops(&found);
    c.apply(Op::Batch { ops }).unwrap();
    assert_eq!(c.stack_of(raw).unwrap().photos, vec![jpg, raw]);
}

#[test]
fn local_photos_never_pair() {
    let mut c = Catalog::new();
    // a library raw and a JPEG only browsed in Local
    let raw = add(&mut c, "/s/F.NEF", true);
    let jpg = add(&mut c, "/s/F.JPG", false);
    c.apply(Op::SetLocal { id: jpg, local: true }).unwrap();
    assert!(pairs(&c, &[raw, jpg]).is_empty());
    // both only browsed in Local: a stack would keep the records from being forgotten
    let raw_g = add(&mut c, "/s/G.NEF", true);
    let jpg_g = add(&mut c, "/s/G.JPG", false);
    c.apply(Op::SetLocal { id: raw_g, local: true }).unwrap();
    c.apply(Op::SetLocal { id: jpg_g, local: true }).unwrap();
    assert!(pairs(&c, &[raw_g, jpg_g]).is_empty());
}

#[test]
fn a_stacked_second_member_still_makes_the_name_ambiguous() {
    let mut c = Catalog::new();
    // A.JPG is in a burst stack; A.NEF + a.jpeg would look like a pair if A.JPG were not counted
    let raw = add(&mut c, "/s/A.NEF", true);
    let stacked_jpg = add(&mut c, "/s/A.JPG", false);
    let jpeg = add(&mut c, "/s/a.jpeg", false);
    let other = add(&mut c, "/s/Z.JPG", false);
    let op = c.group_ops(stacked_jpg, &[other], true).unwrap();
    c.apply(op).unwrap();
    assert!(pairs(&c, &[raw, jpeg]).is_empty());
    // B.NEF + B.dng + B.JPG: two raws
    let b = add(&mut c, "/s/B.NEF", true);
    let b_dng = add(&mut c, "/s/B.dng", true);
    let b_jpg = add(&mut c, "/s/B.JPG", false);
    assert!(pairs(&c, &[b, b_dng, b_jpg]).is_empty());
}

#[test]
fn the_stem_is_everything_before_the_last_dot() {
    let mut c = Catalog::new();
    let raw = add(&mut c, "/s/IMG_1.NEF", true);
    let edit = add(&mut c, "/s/IMG_1.edit.jpg", false);
    assert!(pairs(&c, &[raw, edit]).is_empty());
    let raw2 = add(&mut c, "/s/IMG.2.NEF", true);
    let jpg2 = add(&mut c, "/s/img.2.JPG", false);
    assert_eq!(pairs(&c, &[raw2]), vec![(raw2, jpg2)]);
}

#[test]
fn many_stems_at_once_use_the_set_lookup() {
    let mut c = Catalog::new();
    let mut raws = Vec::new();
    for i in 0..80 {
        raws.push(add(&mut c, &format!("/s/DSC_{i:04}.NEF"), true));
        add(&mut c, &format!("/s/dsc_{i:04}.jpg"), false);
    }
    assert_eq!(c.raw_jpeg_pairs(&raws).len(), 80);
}

#[test]
fn retop_follows_a_raw_that_starts_or_stops_decoding() {
    let mut c = Catalog::new();
    let raw = add(&mut c, "/s/DSC_0001.NEF", true);
    let jpg = add(&mut c, "/s/DSC_0001.JPG", false);
    let found = c.raw_jpeg_pairs(&[raw]);
    let ops = c.raw_jpeg_stack_ops(&found);
    c.apply(Op::Batch { ops }).unwrap();
    assert!(c.raw_jpeg_retop_ops(&[raw]).is_empty(), "already right");
    // the raw turns out to be preview only: the JPEG goes on top
    c.apply(Op::SetContent {
        id: raw,
        width: 6000,
        height: 4000,
        file_size: 0,
        content_hash: None,
        preview_only: Some("Nikon High Efficiency NEF".into()),
        preview_checked: String::new(),
    })
    .unwrap();
    let ops = c.raw_jpeg_retop_ops(&[raw]);
    c.apply(Op::Batch { ops }).unwrap();
    assert_eq!(c.stack_of(raw).unwrap().photos, vec![jpg, raw]);
    // other stacks are never re-ordered
    let a = add(&mut c, "/s/X.NEF", true);
    let b = add(&mut c, "/s/Y.JPG", false);
    let op = c.group_ops(b, &[a], true).unwrap();
    c.apply(op).unwrap();
    assert!(c.raw_jpeg_retop_ops(&[a]).is_empty());
}

/// A collapsed stack is one photo in each folder, day, month and year that holds some of it, and in the ones above.
#[test]
fn a_stack_across_folders_and_days_counts_once_at_every_level() {
    let mut c = Catalog::new();
    let ids = [add(&mut c, "/pics/a/1.NEF", true), add(&mut c, "/pics/a/2.JPG", false), add(&mut c, "/pics/b/3.JPG", false)];
    let alone = add(&mut c, "/pics/b/4.JPG", false);
    for (id, day) in ids.iter().zip(["2026-05-01", "2026-05-02", "2026-06-01"]).chain([(&alone, "2026-06-01")]) {
        c.apply(Op::SetCaptured { id: *id, captured: Some(format!("{day}T10:00:00")) }).unwrap();
    }
    let op = c.group_ops(ids[0], &ids[1..], true).unwrap();
    c.apply(op).unwrap();
    fn counts(nodes: &[crate::FolderNode], out: &mut Vec<(String, usize)>) {
        for n in nodes {
            out.push((n.name.clone(), n.count));
            counts(&n.children, out);
        }
    }
    let mut folders = Vec::new();
    counts(&c.folder_tree(), &mut folders);
    let of = |name: &str| folders.iter().find(|(n, _)| n == name).unwrap().1;
    assert_eq!((of("pics"), of("a"), of("b")), (2, 1, 2), "{folders:?}");
    let year = c.date_groups().remove(0);
    assert_eq!(year.count, 2);
    assert_eq!(year.months, vec![("2026-06".to_string(), 2), ("2026-05".to_string(), 1)]);
    assert!(year.days.contains(&("2026-05-01".to_string(), 1)) && year.days.contains(&("2026-05-02".to_string(), 1)));
}

fn collapse(c: &mut Catalog, raw: PhotoId) {
    let found = c.raw_jpeg_pairs(&[raw]);
    let ops = c.raw_jpeg_stack_ops(&found);
    c.apply(Op::Batch { ops }).unwrap();
}

/// What the sidebar lists under a day, a keyword or an album holds is found there, also when it is the JPEG under its
/// raw, and by an Album rule as by the album; what is asked about the picture (a rating) is still asked of the raw.
#[test]
fn a_jpeg_under_its_raw_is_found_where_the_sidebar_counts_it() {
    let mut c = Catalog::new();
    let raw = add(&mut c, "/s/DSC_0001.NEF", true);
    let jpg = add(&mut c, "/s/DSC_0001.JPG", false);
    c.apply(Op::SetCaptured { id: raw, captured: Some("2026-05-01T23:59:59".into()) }).unwrap();
    c.apply(Op::SetCaptured { id: jpg, captured: Some("2026-05-02T00:00:00".into()) }).unwrap();
    c.apply(Op::SetRating { id: raw, rating: 4 }).unwrap();
    let mut meta = c.photo(jpg).unwrap().meta.clone();
    meta.keywords = vec!["harbor".into()];
    c.apply(Op::SetMeta { id: jpg, meta: Box::new(meta) }).unwrap();
    let mut album = Album::new(AlbumId(1), "Prints".to_string());
    album.photos = vec![jpg];
    c.apply(Op::AddAlbum { album }).unwrap();
    collapse(&mut c, raw);

    for (day, count) in &c.date_groups().remove(0).days {
        assert_eq!(c.count(&Filter { date: Some(day.clone()), ..Default::default() }), *count, "{day}");
    }
    assert_eq!(c.query(&Filter { keyword: Some("harbor".into()), ..Default::default() }, &Sort::default()), vec![jpg]);
    let by_rules = |rules: serde_json::Value| {
        c.query(&Filter { rule_set: Some(serde_json::from_value(rules).unwrap()), ..Default::default() }, &Sort::default())
    };
    let in_album = serde_json::json!({"field": "album", "op": "is", "value": 1});
    let group = serde_json::json!({"group": {"match": "all", "rules": [in_album]}});
    assert_eq!(by_rules(serde_json::json!({"match": "all", "rules": [in_album]})), vec![jpg]);
    assert_eq!(by_rules(serde_json::json!({"match": "all", "rules": [group]})), vec![jpg], "in a nested group");
    let unrated = serde_json::json!({"field": "rating", "op": "is", "value": 0});
    assert!(by_rules(serde_json::json!({"match": "all", "rules": [in_album, unrated]})).is_empty());
}

/// A rename or a deletion that ends a pair is followed for the photo that was not touched too: it is judged on its own now.
#[test]
fn ending_a_pair_asks_its_other_photo_again() {
    for deleted in [false, true] {
        let mut c = Catalog::new();
        let raw = add(&mut c, "/s/DSC_0001.NEF", true);
        let jpg = add(&mut c, "/s/DSC_0001.JPG", false);
        c.apply(Op::SetRating { id: raw, rating: 4 }).unwrap();
        collapse(&mut c, raw);
        let unrated = Filter { rating_op: RatingOp::Exactly, ..Default::default() };
        let sort = Sort::default();
        let was = c.query(&unrated, &sort);
        assert!(was.is_empty());
        let revision = c.revision;
        c.apply(if deleted {
            Op::SetDeleted { id: raw, deleted: true, deleted_at: None }
        } else {
            Op::SetFile { id: raw, file_name: "Pier.NEF".into(), source: Source::File { path: "/s/Pier.NEF".into() } }
        })
        .unwrap();
        let touched = c.touched_since(revision).unwrap();
        let followed = c.follow(&was, &touched, &unrated, &sort, None);
        assert_eq!(followed, vec![jpg], "deleted: {deleted}");
        assert_eq!(followed, c.query(&unrated, &sort));
    }
}

/// Delete takes both files of a collapsed pair: of one LightCraft stacked, also once the capture time of one file is
/// corrected and the library reopened; of a raw and a JPEG grouped by hand only while they are found to be a pair.
#[test]
fn only_a_stack_that_is_surely_a_pair_goes_whole() {
    let date = |c: &mut Catalog, id: PhotoId, hour: u8| {
        c.apply(Op::SetCaptured { id, captured: Some(format!("2026-11-05T{hour}:00:00")) }).unwrap();
    };
    let whole = |c: &Catalog, id: PhotoId| c.raw_jpeg_pairs_going_whole(&[id]).contains_key(&id);
    let by_hand = |c: &mut Catalog, raw: PhotoId, jpg: PhotoId| {
        let op = c.group_ops(raw, &[jpg], true).unwrap();
        c.apply(op).unwrap()
    };
    let mut c = Catalog::new();
    let (raw, jpg) = (add(&mut c, "/s/A.NEF", true), add(&mut c, "/s/A.JPG", false));
    date(&mut c, raw, 10);
    date(&mut c, jpg, 10);
    collapse(&mut c, raw);
    date(&mut c, raw, 11);
    let reopened = Catalog::from_snapshot(&c.to_snapshot()).unwrap();
    for c in [&c, &reopened] {
        assert!(whole(c, raw) && whole(c, jpg));
        assert!(!c.raw_jpeg_pairs_stacked_or_not(&[jpg]).is_empty(), "Delete JPEGs, Keep Raws finds it too");
    }

    // the note goes with the stack: grouped again by hand, they are two photos dated an hour apart
    let ungroup = c.ungroup_ops(&[raw]);
    let undo = c.apply(Op::Batch { ops: ungroup }).unwrap();
    let regroup = by_hand(&mut c, raw, jpg);
    assert!(!whole(&c, raw) && c.raw_jpeg_unstack_ops().is_empty());
    c.apply(regroup).unwrap();
    c.apply(undo).unwrap();
    assert!(whole(&c, raw), "undo brings the pair back");

    let (raw, jpg) = (add(&mut c, "/s/B.NEF", true), add(&mut c, "/s/B.JPG", false));
    by_hand(&mut c, raw, jpg);
    date(&mut c, raw, 10);
    assert!(!whole(&c, raw), "the JPEG is not dated");
    date(&mut c, jpg, 10);
    assert!(whole(&c, raw));
    add(&mut c, "/s/B.jpeg", false);
    assert!(!whole(&c, raw), "which of the two JPEGs is the raw's?");
}
