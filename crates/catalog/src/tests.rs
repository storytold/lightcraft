pub(crate) mod dedup;

use std::sync::Arc;

use lightcraft_develop::DevelopSettings;

use super::*;

fn photo(c: &mut Catalog, name: &str, date: &str) -> PhotoId {
    let id = c.alloc_photo_id();
    let mut p = Photo::new(id, Source::Demo { scene: 1 }, name, "JPEG", 6000, 4000, "2026-09-30T10:00:00");
    p.captured = Some(date.to_string());
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

#[test]
fn capture_histogram_skips_bad_dates_and_keeps_leap_days_in_the_cameras_month() {
    let mut c = Catalog::new();
    let last = photo(&mut c, "last.jpg", "2023-12-31T23:59:59");
    let first = photo(&mut c, "first.jpg", "2024-01-01T00:00:00");
    let leap = photo(&mut c, "leap.jpg", "2024-02-29T23:59:59-05:00");
    let morning = photo(&mut c, "morning.jpg", "2024-02-29T00:00:00.250");
    let invalid = photo(&mut c, "invalid.jpg", "2023-02-29T12:00:00");
    let short = photo(&mut c, "short.jpg", "2024-02-日");
    let bad_time = photo(&mut c, "bad-time.jpg", "2024-01-01T33:00:00");
    let unknown = c.alloc_photo_id();
    let p = Photo::new(unknown, Source::Demo { scene: 1 }, "unknown.jpg", "JPEG", 80, 60, "2024-03-01T00:00:00");
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let ids = [leap, last, first, unknown, invalid, morning, short, bad_time];
    let years = c.date_histogram(&ids, GroupBy::Year);
    assert_eq!(years.undated, 4);
    assert_eq!(years.counts["2023"], 1);
    assert_eq!(years.counts["2024"], 3);
    let mut months = c.date_histogram(&ids[..3], GroupBy::Month);
    months.extend(&c, &ids[3..]);
    assert_eq!(months.counts["2024-02"], 2);
    assert_eq!(months.counts.len(), 3);
    assert_eq!(c.date_histogram(&[morning, leap], GroupBy::Day).counts["2024-02-29"], 2);
}

#[test]
fn capture_histogram_distinguishes_the_first_iso_year_from_an_unknown_date() {
    let mut c = Catalog::new();
    let leap = photo(&mut c, "leap.jpg", "0000-02-29T23:59:59-05:00");
    let unknown = photo(&mut c, "unknown.jpg", "0000-00-00T00:00:00");
    for by in [GroupBy::Year, GroupBy::Month, GroupBy::Day] {
        let group = c.date_group(leap, SortKey::CaptureDate, by);
        assert!(!group.is_empty());
        let histogram = c.date_histogram(&[unknown, leap], by);
        assert_eq!(histogram.counts.get(&group), Some(&1));
        assert_eq!(histogram.undated, 1);
    }
}

#[test]
fn capture_histogram_counts_every_time_shape_the_catalog_stores_and_refuses_signed_years() {
    let mut c = Catalog::new();
    let stored = [
        "2024-02-29T12:00",
        "2024-02-29 12:00:00",
        "2024-02-29T12:00:00+0200",
        "2024-02-29T12:00+02:00",
        "2024-02-29T12:00:00+02",
        "2024-02-29t12:00:00Z",
        "2024-02-29T12:00:00z",
    ]
    .map(|date| photo(&mut c, "stored.jpg", date));
    let signed = photo(&mut c, "signed.jpg", "+024-02-29T12:00:00");
    let ids = [&stored[..], &[signed]].concat();
    let days = c.date_histogram(&ids, GroupBy::Day);
    assert_eq!(days.counts["2024-02-29"], stored.len());
    assert_eq!(days.counts.len(), 1);
    assert_eq!(days.undated, 1);
}

/// ORF probes record both supported and preview-only outcomes, without changing other formats.
#[test]
fn orf_support_checks_keep_a_stamp_even_when_sensor_data_decodes() {
    let mut p = Photo::new(PhotoId(1), Source::File { path: "a.orf".into() }, "a.orf", "ORF", 4, 3, "2026-01-01");
    p.kind = MediaKind::Raw;
    assert!(p.preview_only_stale(), "legacy supported ORF needs the withdrawal recheck");
    p.set_preview_only(None);
    let checked = p.preview_checked.clone();
    assert_ne!(checked, APP_VERSION, "the shared decoder must invalidate legacy app-only stamps");
    assert!(!p.preview_only_stale());
    assert!(p.develops_raw(), "supported uncompressed ORF remains sensor-decodable");
    p.preview_checked = APP_VERSION.into();
    assert!(p.preview_only_stale(), "even a supported ORF needs checking after a same-version decoder change");
    p.set_preview_only(Some("Olympus compressed ORF".into()));
    assert_eq!(p.preview_checked, checked, "both outcomes record the same decoder identity");
    assert!(!p.preview_only_stale());
    assert!(!p.develops_raw());
    p.format = "DNG".into();
    p.set_preview_only(None);
    assert!(p.preview_checked.is_empty(), "other supported formats keep their existing semantics");
    assert!(!p.preview_only_stale());
}

#[test]
fn date_token_matches_time_part_case_insensitively() {
    let mut c = Catalog::new();
    let a = photo(&mut c, "a.jpg", "2026-05-01T10:00:00");
    let q = |c: &Catalog, text: &str| c.query(&Filter { text: text.into(), ..Default::default() }, &Sort::default());
    assert_eq!(q(&c, "date:2026-05-01T10"), vec![a]);
    assert_eq!(q(&c, "date:2026-05-01t10"), vec![a]);
    assert_eq!(q(&c, "date:2026-05"), vec![a]);
    assert!(q(&c, "date:2026-05-01T11").is_empty());
}

#[test]
fn apply_and_inverse_roundtrip() {
    let mut c = Catalog::new();
    let a = photo(&mut c, "a.jpg", "2026-04-01T10:00:00");
    let before = c.clone();
    let ops = vec![
        Op::SetRating { id: a, rating: 4 },
        Op::SetFlag { id: a, flag: Flag::Pick },
        Op::SetLabel { id: a, label: Some(ColorLabel::Red) },
        Op::SetDevelop {
            id: a,
            settings: Arc::new(DevelopSettings { treatment: lightcraft_develop::Treatment::Bw, ..Default::default() }),
            label: "B&W".into(),
            edited: Some("x".into()),
        },
    ];
    let mut invs = Vec::new();
    for op in ops {
        invs.push(c.apply(op).unwrap());
    }
    assert_eq!(c.photo(a).unwrap().rating, 4);
    for inv in invs.into_iter().rev() {
        c.apply(inv).unwrap();
    }
    assert_eq!(c.photos().collect::<Vec<_>>(), before.photos().collect::<Vec<_>>());
}

#[test]
fn invalid_ops_change_nothing() {
    let mut c = Catalog::new();
    let a = photo(&mut c, "a.jpg", "2026-04-01");
    let snap = c.to_snapshot();
    assert!(c.apply(Op::SetRating { id: a, rating: 9 }).is_err());
    assert!(c.apply(Op::SetRating { id: PhotoId(999), rating: 1 }).is_err());
    // batch with a failing op rolls back
    let r = c.apply(Op::Batch { ops: vec![Op::SetRating { id: a, rating: 2 }, Op::SetFlag { id: PhotoId(77), flag: Flag::Pick }] });
    assert!(r.is_err());
    assert_eq!(c.to_snapshot(), snap);
}

#[test]
fn albums_and_folders() {
    let mut c = Catalog::new();
    let a = photo(&mut c, "a.jpg", "2026-04-01");
    let f = c.alloc_album_id();
    c.apply(Op::AddAlbum {
        album: Album {
            id: f,
            name: "Trips".into(),
            parent: None,
            folder: true,
            photos: vec![],
            cover: None,
            smart: None,
            quick: false,
            order: None,
            photo_order: vec![],
        },
    })
    .unwrap();
    let al = c.alloc_album_id();
    c.apply(Op::AddAlbum {
        album: Album {
            id: al,
            name: "Alps".into(),
            parent: Some(f),
            folder: false,
            photos: vec![a],
            cover: None,
            smart: None,
            quick: false,
            order: None,
            photo_order: vec![],
        },
    })
    .unwrap();
    assert_eq!(c.albums_of(a), vec![al]);
    assert!(c.apply(Op::RemoveAlbum { id: f }).is_err(), "non-empty folder");
    assert!(c.apply(Op::SetAlbumPhotos { id: f, photos: vec![a] }).is_err(), "folders hold no photos");
    assert!(c.apply(Op::MoveAlbum { id: f, parent: Some(f) }).is_err());
    let del = c.delete_permanently_ops(a);
    let inv = c.apply(del).unwrap();
    assert!(c.photo(a).is_none() && c.album(al).unwrap().photos.is_empty());
    c.apply(inv).unwrap();
    assert!(c.photo(a).is_some() && c.album(al).unwrap().photos == vec![a]);
}

/// Issue #6868: deleting an original photo permanently promotes its oldest surviving virtual copy
/// (preferring a live copy over one in Recently Deleted) and points the remaining copies at it,
/// all in one undoable batch.
#[test]
fn deleting_an_original_promotes_its_oldest_surviving_virtual_copy_and_undoes() {
    let mut c = Catalog::new();
    let add_copy = |c: &mut Catalog, src: PhotoId, name: &str, deleted: bool| {
        let id = c.alloc_photo_id();
        let mut v = (**c.photo(src).unwrap()).clone();
        v.id = id;
        v.copy_of = Some(src);
        v.copy_name = Some(name.into());
        v.deleted = deleted;
        c.apply(Op::AddPhoto { photo: Box::new(v) }).unwrap();
        id
    };
    let orig = photo(&mut c, "orig.jpg", "2026-05-01T10:00:00");
    let c1 = add_copy(&mut c, orig, "Copy 1", false);
    let c2 = add_copy(&mut c, orig, "Copy 2", false);
    let other = photo(&mut c, "other.jpg", "2026-05-02T10:00:00");
    let other_copy = add_copy(&mut c, other, "Copy 1", false);

    // Single permanent delete: oldest copy (c1) becomes the photo; c2 points at c1.
    let before = c.to_snapshot();
    let inv = c.apply(c.delete_permanently_ops(orig)).unwrap();
    assert!(c.photo(orig).is_none());
    let p1 = c.photo(c1).unwrap();
    assert_eq!((p1.copy_of, p1.copy_name.as_deref()), (None, None));
    let p2 = c.photo(c2).unwrap();
    assert_eq!((p2.copy_of, p2.copy_name.as_deref()), (Some(c1), Some("Copy 2")));
    let po = c.photo(other_copy).unwrap();
    assert_eq!((po.copy_of, po.copy_name.as_deref()), (Some(other), Some("Copy 1")));
    c.apply(inv).unwrap();
    assert_eq!(c.to_snapshot(), before);

    // Batch permanent delete of orig + c1 when c2 is trashed and c3 is live: c2 is promoted.
    let c3 = add_copy(&mut c, orig, "Copy 3", false);
    c.apply(Op::SetDeleted { id: c2, deleted: true, deleted_at: None }).unwrap();
    let before_batch = c.to_snapshot();
    let inv_batch = c.apply(c.delete_photos_permanently_ops(&[orig, c1])).unwrap();
    assert!(c.photo(orig).is_none() && c.photo(c1).is_none());
    let p2 = c.photo(c2).unwrap();
    assert_eq!((p2.copy_of, p2.copy_name.as_deref(), p2.deleted), (None, None, true));
    let p3 = c.photo(c3).unwrap();
    assert_eq!((p3.copy_of, p3.copy_name.as_deref()), (Some(c2), Some("Copy 3")));
    c.apply(inv_batch).unwrap();
    assert_eq!(c.to_snapshot(), before_batch);
}

#[test]
fn sorting_by_flag_groups_picks_and_rejects_and_follows_an_updated_flag() {
    let mut c = Catalog::new();
    let date = "2026-03-05T12:00:00";
    let plain = photo(&mut c, "IMG_3.jpg", date);
    let reject = photo(&mut c, "IMG_5.jpg", date);
    let pick = photo(&mut c, "IMG_2.jpg", date);
    let later = photo(&mut c, "IMG_10.jpg", date);
    c.apply(Op::SetFlag { id: reject, flag: Flag::Reject }).unwrap();
    c.apply(Op::SetFlag { id: pick, flag: Flag::Pick }).unwrap();
    let mut sort = Sort { key: SortKey::Flag, ascending: false, ..Default::default() };
    assert_eq!(c.query(&Filter::default(), &sort), [pick, later, plain, reject]);
    sort.ascending = true;
    assert_eq!(c.query(&Filter::default(), &sort), [reject, plain, later, pick]);
    c.apply(Op::SetFlag { id: later, flag: Flag::Pick }).unwrap();
    assert_eq!(c.query(&Filter::default(), &sort), [reject, plain, pick, later]);
}

#[test]
fn filter_search_sort() {
    let mut c = Catalog::new();
    let a = photo(&mut c, "beach.jpg", "2026-05-01T10:00:00");
    let b = photo(&mut c, "alps.jpg", "2026-04-01T10:00:00");
    let d = photo(&mut c, "city.jpg", "2025-12-24T10:00:00");
    c.apply(Op::SetRating { id: b, rating: 5 }).unwrap();
    c.apply(Op::SetFlag { id: d, flag: Flag::Reject }).unwrap();
    let mut m = c.photo(a).unwrap().meta.clone();
    m.keywords = vec!["ocean".into(), "summer".into()];
    m.iso = Some(1600);
    c.apply(Op::SetMeta { id: a, meta: Box::new(m) }).unwrap();

    let all = c.query(&Filter::default(), &Sort::default());
    assert_eq!(all, vec![a, b, d], "newest first");
    let asc = c.query(&Filter::default(), &Sort { key: SortKey::FileName, ascending: true, ..Default::default() });
    assert_eq!(asc, vec![b, a, d]);
    assert_eq!(c.query(&Filter { rating: 4, ..Default::default() }, &Sort::default()), vec![b]);
    assert_eq!(c.query(&Filter { flag: Some(Flag::Reject), ..Default::default() }, &Sort::default()), vec![d]);
    assert_eq!(c.query(&Filter { text: "summer".into(), ..Default::default() }, &Sort::default()), vec![a]);
    assert_eq!(c.query(&Filter { text: "iso:>800".into(), ..Default::default() }, &Sort::default()), vec![a]);
    assert_eq!(c.query(&Filter { text: "date:2025".into(), ..Default::default() }, &Sort::default()), vec![d]);
    assert_eq!(c.query(&Filter { date: Some("2026-04".into()), ..Default::default() }, &Sort::default()), vec![b]);
    c.apply(Op::SetDeleted { id: d, deleted: true, deleted_at: None }).unwrap();
    assert_eq!(c.query(&Filter::default(), &Sort::default()).len(), 2);
    assert_eq!(c.query(&Filter { deleted: true, ..Default::default() }, &Sort::default()), vec![d]);
    let g = c.date_groups();
    assert_eq!(g[0].year, "2026");
    assert_eq!(g[0].count, 2);
    assert_eq!(g[0].months.iter().map(|m| m.1).sum::<usize>(), 2);
    assert_eq!(g[0].days.iter().map(|d| d.1).sum::<usize>(), 2);
    assert!(g[0].days.iter().all(|(d, _)| d.len() == 10 && d.starts_with("2026")));
    assert!(g[0].days.windows(2).all(|w| w[0].0 > w[1].0), "newest first");
    assert_eq!(c.keywords(), vec![("ocean".to_string(), 1), ("summer".to_string(), 1)]);
}

#[test]
fn missing_metadata_matches_blank_fields_and_tracks_each_value_independently() {
    let c = Catalog::new();
    let mut empty = Photo::new(PhotoId(1), Source::Demo { scene: 1 }, "photo", "JPEG", 64, 48, "2026-01-01T10:00:00");
    empty.meta.gps = Some((91.0, 0.0));
    empty.meta.keywords = vec![" ".into(), "\t".into()];
    for text in [
        &mut empty.meta.camera,
        &mut empty.meta.lens,
        &mut empty.meta.title,
        &mut empty.meta.caption,
        &mut empty.meta.creator,
        &mut empty.meta.copyright,
    ] {
        *text = " \n\t ".into();
    }
    for &(key, _) in rules::MISSING_FIELDS {
        let mut filled = empty.clone();
        match key {
            "gps" => filled.meta.gps = Some((0.0, 0.0)),
            "keywords" => filled.meta.keywords.push("Bird".into()),
            "title" => filled.meta.title = "In flight".into(),
            "caption" => filled.meta.caption = "A bird in flight".into(),
            "camera" => filled.meta.camera = "Compact".into(),
            "lens" => filled.meta.lens = "Prime".into(),
            "creator" => filled.meta.creator = "Artist".into(),
            "copyright" => filled.meta.copyright = "Studio".into(),
            "rating" => filled.rating = 1,
            "flag" => filled.flag = Flag::Reject,
            "label" => filled.label = Some(ColorLabel::Blue),
            _ => panic!("missing test value for {key}"),
        }
        let filter = Filter { missing: Some(key.into()), ..Default::default() };
        let rule = |op: &str| Rule::Field { field: "missing".into(), op: op.into(), value: key.into() };
        for (photo, missing) in [(&empty, true), (&filled, false)] {
            assert_eq!(filter.matches(photo, &c), missing, "{key}");
            assert_eq!(rule("is").matches(photo, &c), missing, "{key}");
            assert_eq!(rule("isNot").matches(photo, &c), !missing, "{key}");
        }
    }
}

/// A stored filter (a preset, an album, a log record) with a `missing` value this build doesn't
/// know still loads, and matches no photo: one value must not make the whole file unreadable.
#[test]
fn a_stored_filter_with_an_unknown_missing_value_loads_and_matches_nothing() {
    let filter: Filter = serde_json::from_value(serde_json::json!({"missing": "altText"})).unwrap();
    let photo = Photo::new(PhotoId(1), Source::Demo { scene: 1 }, "photo", "JPEG", 64, 48, "2026-01-01T10:00:00");
    assert!(!filter.matches(&photo, &Catalog::new()));
    assert_eq!(rules::missing_key(" Caption "), Some("caption"));
    assert_eq!(rules::missing_key("altText"), None);
}

#[test]
fn jpeg_filter_uses_photo_format_and_does_not_match_raw_or_jpeg_xl() {
    let c = Catalog::new();
    let f = Filter { jpeg_only: true, ..Default::default() };
    let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 1 }, "photo.jpg", "PNG", 64, 48, "2026-01-02T03:04:05");
    for (format, expected) in [("PNG", false), ("JPEG XL", false), ("jPg", true), ("JPEG", true)] {
        p.format = format.into();
        assert_eq!(f.matches(&p, &c), expected, "{format}");
    }
    p.kind = MediaKind::Raw;
    assert!(!f.matches(&p, &c));
}

/// A search word with a colon whose left part is not a known field ("10:30", "Re:") is plain
/// text, not a fielded token that matches nothing.
/// `flags` (#2588) matches any of its flags; a filter saved before it, with the single `flag`, reads
/// and filters as it did, and a filter without `flags` is written without the key.
#[test]
fn filter_flags_any_of_and_the_old_single_flag() {
    let mut c = Catalog::new();
    let a = photo(&mut c, "a.jpg", "2026-01-01T10:00:00");
    let b = photo(&mut c, "b.jpg", "2026-01-02T10:00:00");
    let d = photo(&mut c, "d.jpg", "2026-01-03T10:00:00");
    c.apply(Op::SetFlag { id: a, flag: Flag::Pick }).unwrap();
    c.apply(Op::SetFlag { id: d, flag: Flag::Reject }).unwrap();
    let f = Filter { flags: vec![Flag::Pick, Flag::None], ..Default::default() };
    assert_eq!(c.query(&f, &Sort::default()), vec![b, a]);
    let f = Filter { flags: vec![Flag::Reject, Flag::None], ..Default::default() };
    assert_eq!(c.query(&f, &Sort::default()), vec![d, b]);
    let saved: Filter = serde_json::from_value(serde_json::json!({"text": "", "rating": 0, "flag": "reject", "label": null})).unwrap();
    assert!(saved.flags.is_empty());
    assert_eq!(c.query(&saved, &Sort::default()), vec![d]);
    let written = serde_json::to_value(&saved).unwrap();
    assert_eq!(written.get("flag"), Some(&serde_json::json!("reject")));
    assert!(written.get("flags").is_none(), "{written}");
    let round: Filter =
        serde_json::from_value(serde_json::to_value(Filter { flags: vec![Flag::Pick, Flag::None], ..Default::default() }).unwrap()).unwrap();
    assert_eq!(round.flags, vec![Flag::Pick, Flag::None]);
}

#[test]
fn excluded_keywords_match_a_whole_branch_including_the_parent() {
    let mut c = Catalog::new();
    let mut add = |name, tags: &[&str]| {
        let id = photo(&mut c, name, "2026-01-01T10:00:00");
        let mut m = c.photo(id).unwrap().meta.clone();
        m.keywords = tags.iter().map(|k| k.to_string()).collect();
        c.apply(Op::SetMeta { id, meta: Box::new(m) }).unwrap();
        id
    };
    let parent = add("a.jpg", &["Fête 2026"]);
    let child = add("b.jpg", &["Film", "Fête 2026|May|Dinner"]);
    let sibling = add("c.jpg", &["Film", "Fête 2026 extra"]);
    let bare = add("d.jpg", &[]);
    let q = |text: &str| {
        let mut ids = c.query(&Filter { text: text.into(), ..Default::default() }, &Sort::default());
        ids.sort();
        ids
    };
    assert_eq!(q("keyword:\"Fête 2026\""), [parent, child]);
    assert_eq!(q("-keyword:\"FÊTE 2026\""), [sibling, bare]);
    assert_eq!(q("kw:film -kw:\"fête 2026|May\""), [sibling]);
    assert_eq!(q("-kw:film -keyword:\"Fête 2026\""), [bare]);
    assert!(q("-keyword:").is_empty() && q("-kw:\" \"").is_empty(), "an incomplete exclusion must not select the whole library");
}

#[test]
fn free_text_with_a_colon_searches_the_text_fields() {
    let mut c = Catalog::new();
    let a = photo(&mut c, "meeting.jpg", "2026-05-01T10:00:00");
    let _b = photo(&mut c, "other.jpg", "2026-04-01T10:00:00");
    let mut m = c.photo(a).unwrap().meta.clone();
    m.caption = "Meeting at 10:30 with Re: notes".into();
    m.iso = Some(1600);
    c.apply(Op::SetMeta { id: a, meta: Box::new(m) }).unwrap();
    let q = |text: &str| c.query(&Filter { text: text.into(), ..Default::default() }, &Sort::default());
    assert_eq!(q("meeting"), vec![a]);
    assert_eq!(q("10:30"), vec![a], "a free-text token with a colon");
    assert_eq!(q("re:"), vec![a]);
    assert_eq!(q("RE: notes"), vec![a], "case-insensitive, one token per word");
    assert_eq!(q("iso:>800"), vec![a], "known fields stay fielded");
    assert_eq!(q("iso:>2000"), Vec::<PhotoId>::new());
    assert_eq!(q("11:45"), Vec::<PhotoId>::new(), "an unknown field matching no text finds nothing");
}

/// `f:`/`aperture:` and `focal:` are stored as `f32`; a typed value that isn't exact in binary
/// (2.8, 5.6) must still match, and `<`/`>` must not count the photo's own value.
#[test]
fn search_tokens_match_f32_aperture_and_focal() {
    let mut c = Catalog::new();
    let a = photo(&mut c, "a.jpg", "2026-05-01T10:00:00");
    let mut m = c.photo(a).unwrap().meta.clone();
    m.aperture = Some(2.8);
    m.focal_mm = Some(5.6);
    c.apply(Op::SetMeta { id: a, meta: Box::new(m) }).unwrap();
    let q = |t: &str| c.query(&Filter { text: t.into(), ..Default::default() }, &Sort::default());
    assert_eq!(q("f:2.8"), vec![a], "f:2.8");
    assert_eq!(q("aperture:=2.8"), vec![a], "aperture:=2.8");
    assert_eq!(q("focal:5.6"), vec![a], "focal:5.6");
    assert!(q("f:2.9").is_empty(), "f:2.9");
    assert!(q("f:<2.8").is_empty(), "f:<2.8");
    assert!(q("f:>2.8").is_empty(), "f:>2.8");
    assert!(q("focal:<5.6").is_empty(), "focal:<5.6");
    assert_eq!(q("f:>2.7"), vec![a], "f:>2.7");
    assert_eq!(q("f:>=2.8"), vec![a], "f:>=2.8 counts the photo's own value");
    assert_eq!(q("focal:<=5.6"), vec![a], "focal:<=5.6");
    assert!(q("f:>=2.9").is_empty(), "f:>=2.9");
    assert!(q("focal:<=5.5").is_empty(), "focal:<=5.5");
}

/// `>=` and `<=` in a fielded token are the inclusive comparisons. They used to read the `=` as
/// part of the number, so `rating:>=3` or `iso:<=400` silently matched no photo at all.
#[test]
fn search_tokens_compare_inclusively() {
    let mut c = Catalog::new();
    let (two, three, four) = (
        photo(&mut c, "two.jpg", "2026-05-01T10:00:00"),
        photo(&mut c, "three.jpg", "2026-05-02T10:00:00"),
        photo(&mut c, "four.jpg", "2026-05-03T10:00:00"),
    );
    for (id, rating, iso) in [(two, 2, 200), (three, 3, 400), (four, 4, 800)] {
        c.apply(Op::SetRating { id, rating }).unwrap();
        let mut m = c.photo(id).unwrap().meta.clone();
        m.iso = Some(iso);
        c.apply(Op::SetMeta { id, meta: Box::new(m) }).unwrap();
    }
    let q = |t: &str| {
        let mut ids = c.query(&Filter { text: t.into(), ..Default::default() }, &Sort::default());
        ids.sort();
        ids
    };
    assert_eq!(q("rating:>=3"), vec![three, four]);
    assert_eq!(q("stars:<=3"), vec![two, three]);
    assert_eq!(q("iso:>=400"), vec![three, four]);
    assert_eq!(q("iso:<=400"), vec![two, three]);
    assert_eq!(q("rating:>3"), vec![four], "strict comparisons are unchanged");
    assert_eq!(q("rating:=3"), vec![three]);
    assert_eq!(q("rating:3"), vec![three]);
    assert!(q("rating:>=").is_empty(), "an operator without a number matches nothing");
    assert!(q("rating:=>3").is_empty(), "not an operator");
}

/// A `captured` string that is not ASCII (the Lightroom importer copies `captureTime` into an
/// `AddPhoto` op verbatim, and a JSON snapshot is valid UTF-8 whatever it holds) must not be
/// sliced on a byte index in `date_groups`: grouping counts the well-formed dates and ignores
/// the rest instead of panicking on a char boundary.
#[test]
fn date_groups_ignores_a_non_ascii_captured() {
    let mut c = Catalog::new();
    let ok = photo(&mut c, "ok.jpg", "2026-05-01T10:00:00");
    // `AddPhoto` takes the field as it is, like `library.importLightroom` building the op
    let bad = photo(&mut c, "bad.jpg", "日本語日本語");
    assert_ne!(ok, bad);
    let g = c.date_groups();
    assert_eq!(g.len(), 1, "the one well-formed date still groups");
    assert_eq!((g[0].year.as_str(), g[0].count), ("2026", 1));
    assert_eq!(g[0].days.iter().map(|d| d.1).sum::<usize>(), 1);
}

#[test]
fn snapshot_and_log_replay() {
    let mut c = Catalog::new();
    let snap0 = c.to_snapshot();
    let mut log = String::new();
    let a = c.alloc_photo_id();
    let ops = vec![
        Op::AddPhoto { photo: Box::new(Photo::new(a, Source::File { path: "/x/a.jpg".into() }, "a.jpg", "JPEG", 10, 10, "t")) },
        Op::SetRating { id: a, rating: 3 },
        Op::SetFlag { id: a, flag: Flag::Pick },
    ];
    for op in ops {
        log.push_str(&Catalog::op_to_log_line(&op));
        c.apply(op).unwrap();
    }
    // torn last line is tolerated
    let torn = format!("{log}{{\"op\":\"setRat");
    let (r, replayed) = Catalog::from_snapshot_and_log(&snap0, &torn).unwrap();
    assert_eq!(replayed, 3);
    assert_eq!(r.to_snapshot(), c.to_snapshot());
    assert!(Catalog::from_snapshot("{nope").is_err());
}

proptest::proptest! {
    #[test]
    fn random_ops_undo_to_start(ratings in proptest::collection::vec((0usize..3, 0u8..6, 0u8..3), 1..40)) {
        let mut c = Catalog::new();
        let ids: Vec<PhotoId> = (0..3).map(|i| photo(&mut c, &format!("p{i}.jpg"), "2026-01-01")).collect();
        let start = c.to_snapshot();
        let mut invs = Vec::new();
        for (i, r, f) in ratings {
            let op = if f == 0 { Op::SetRating { id: ids[i], rating: r } } else { Op::SetFlag { id: ids[i], flag: [Flag::None, Flag::Pick, Flag::Reject][f as usize] } };
            if let Ok(inv) = c.apply(op) { invs.push(inv); }
        }
        for inv in invs.into_iter().rev() { c.apply(inv).unwrap(); }
        proptest::prop_assert_eq!(c.to_snapshot(), start);
    }
}

#[test]
fn smart_albums_update_live() {
    let mut c = Catalog::new();
    let a = photo(&mut c, "a.jpg", "2026-04-01T10:00:00");
    let b = photo(&mut c, "b.jpg", "2026-05-02T10:00:00");
    let z = photo(&mut c, "z.jpg", "2025-12-31T10:00:00");
    let id = c.alloc_album_id();
    let rules = Filter { rating: 3, date_from: Some("2026-01-01".into()), date_to: Some("2026-04".into()), ..Default::default() };
    c.apply(Op::AddAlbum { album: Album { smart: Some(Box::new(rules)), ..Album::new(id, "Good spring") } }).unwrap();
    assert!(c.album_photos(id).is_empty());
    for p in [a, b, z] {
        c.apply(Op::SetRating { id: p, rating: 4 }).unwrap();
    }
    // b is after the range, z before it
    assert_eq!(c.album_photos(id), vec![a]);
    assert_eq!(c.album_count(id), 1);
    assert_eq!(c.albums_of(a), vec![id]);
    // via the album filter (what the grid uses)
    assert_eq!(c.query(&Filter { album: Some(id), ..Default::default() }, &Sort::default()), vec![a]);
    // deleted photos drop out
    c.apply(Op::SetDeleted { id: a, deleted: true, deleted_at: None }).unwrap();
    assert!(c.album_photos(id).is_empty());
    c.apply(Op::SetDeleted { id: a, deleted: false, deleted_at: None }).unwrap();
    // change the rules; inverse restores
    let inv = c.apply(Op::SetAlbumRules { id, rules: Box::new(Filter { rating: 4, rating_op: RatingOp::Exactly, ..Default::default() }) }).unwrap();
    assert_eq!(c.album_photos(id), vec![a, b, z]);
    c.apply(inv).unwrap();
    assert_eq!(c.album_photos(id), vec![a]);
    // smart albums hold no photos and can't nest smart rules
    assert!(c.apply(Op::SetAlbumPhotos { id, photos: vec![b] }).is_err());
    let id2 = c.alloc_album_id();
    let bad = Filter { album: Some(id), ..Default::default() };
    assert!(c.apply(Op::AddAlbum { album: Album { smart: Some(Box::new(bad)), ..Album::new(id2, "x") } }).is_err());
    assert!(c.apply(Op::SetAlbumRules { id, rules: Box::new(Filter { deleted: true, ..Default::default() }) }).is_err());
    // rules on a manual album are rejected
    let manual = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album::new(manual, "m") }).unwrap();
    assert!(c.apply(Op::SetAlbumRules { id: manual, rules: Box::new(Filter::default()) }).is_err());
    // a smart album may narrow a manual album
    c.apply(Op::SetAlbumPhotos { id: manual, photos: vec![b, z] }).unwrap();
    c.apply(Op::SetAlbumRules { id, rules: Box::new(Filter { album: Some(manual), lens: Some(String::new()), ..Default::default() }) }).unwrap();
    assert_eq!(c.album_photos(id), vec![b, z]);
    // persisted in snapshots
    let back = Catalog::from_snapshot(&c.to_snapshot()).unwrap();
    assert_eq!(back.album_photos(id), vec![b, z]);
    assert!(Filter { rating: 3, keyword: Some("sea".into()), ..Default::default() }.describe().contains("rating ≥ 3, keyword sea"));
}

#[test]
fn capture_times_display_like_the_info_panel() {
    use crate::dates::display_time;
    assert_eq!(display_time("2022-03-30T10:11:11"), "March 30, 2022 at 10:11:11 AM");
    assert_eq!(display_time("2022-03-30T22:05:01.5-04:00"), "March 30, 2022 at 10:05:01 PM");
    assert_eq!(display_time("2022-01-02T00:00:00"), "January 2, 2022 at 12:00:00 AM");
    assert_eq!(display_time("2022-07-04"), "July 4, 2022");
    assert_eq!(display_time("someday"), "someday");
}

#[test]
fn folder_paths() {
    use crate::query::in_folder;
    assert!(in_folder("/a/b/c.jpg", "/a/b", false));
    assert!(in_folder("/a/b/c.jpg", "/a/b/", false));
    assert!(!in_folder("/a/b/x/c.jpg", "/a/b", false));
    assert!(in_folder("/a/b/x/c.jpg", "/a/b", true));
    assert!(!in_folder("/a/bc/d.jpg", "/a/b", true), "a sibling with the same prefix");
    assert!(in_folder("C:\\Pics\\a.jpg", "C:\\Pics", false));
}

#[test]
fn merge_results_are_recognised() {
    use crate::query::merged_kind;
    assert_eq!(merged_kind("IMG_1-HDR.dng"), Some("hdr"));
    assert_eq!(merged_kind("IMG_1-Pano.dng"), Some("panorama"));
    assert_eq!(merged_kind("IMG_1-HDR-Pano.dng"), Some("hdrPanorama"));
    assert_eq!(merged_kind("IMG_1-HDR-2.dng"), Some("hdr"), "a second merge of the same photo");
    assert_eq!(merged_kind("hdr.jpg"), None);
    assert_eq!(merged_kind("panorama.jpg"), None);
}

/// Preview-only raws (an undecodable raw variant shown from its embedded JPEG): the reason is
/// stored with the photo, old catalogs without it still load, and Reload's op sets / clears it
/// with an exact inverse that survives serialisation (the journal).
#[test]
fn preview_only_survives_serde_and_set_content_undo() {
    let mut c = Catalog::new();
    let a = c.alloc_photo_id();
    let mut p = Photo::new(a, Source::File { path: "/x/DSC_0001.NEF".into() }, "DSC_0001.NEF", "NEF", 6000, 4000, "2026-10-01T00:00:00");
    p.kind = MediaKind::Raw;
    p.preview_only = Some("Nikon Huffman-compressed NEF".into());
    assert!(!p.develops_raw());
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    // the catalog round-trips it
    let back: Catalog = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
    assert_eq!(back.photo(a).unwrap().preview_only.as_deref(), Some("Nikon Huffman-compressed NEF"));
    // an older catalog (no field) loads as decodable
    let mut v = serde_json::to_value(&c).unwrap();
    let photos = v["photos"].as_object_mut().unwrap();
    let ph = photos.values_mut().next().unwrap();
    ph.as_object_mut().unwrap().remove("preview_only").expect("serialised when set");
    let old: Catalog = serde_json::from_value(v).unwrap();
    assert_eq!(old.photo(a).unwrap().preview_only, None);
    assert!(old.photo(a).unwrap().develops_raw());
    // a newer build still can't decode it: the reason and the stamp of the version that decided
    // it are recorded together (#662)
    let op = Op::SetContent {
        id: a,
        width: 6000,
        height: 4000,
        file_size: 1,
        content_hash: None,
        preview_only: Some("Nikon Huffman-compressed NEF".into()),
        preview_checked: "0.6.0".into(),
    };
    c.apply(op).unwrap();
    assert_eq!(c.photo(a).unwrap().preview_checked, "0.6.0");
    // Reload: the file decodes now → cleared, with its stamp; undo (through the journal's JSON)
    // restores both
    let op =
        Op::SetContent { id: a, width: 6016, height: 4000, file_size: 1, content_hash: None, preview_only: None, preview_checked: String::new() };
    let inv = c.apply(op).unwrap();
    assert!(c.photo(a).unwrap().develops_raw());
    assert_eq!(c.photo(a).unwrap().preview_checked, "");
    let inv: Op = serde_json::from_str(&serde_json::to_string(&inv).unwrap()).unwrap();
    c.apply(inv).unwrap();
    assert_eq!(c.photo(a).unwrap().preview_only.as_deref(), Some("Nikon Huffman-compressed NEF"));
    assert_eq!(c.photo(a).unwrap().preview_checked, "0.6.0");
    assert_eq!(c.photo(a).unwrap().width, 6000);
}

/// Equivalent spellings of one folder (separators, trailing or doubled separators, `.`/`..`,
/// drive-letter case, verbatim and UNC prefixes) share an identity; different folders don't.
#[test]
fn folder_identity_ignores_spelling() {
    use crate::query::{folder_key, folder_within};
    let same = |a: &str, b: &str| assert_eq!(folder_key(a), folder_key(b), "{a} vs {b}");
    let differ = |a: &str, b: &str| assert_ne!(folder_key(a), folder_key(b), "{a} vs {b}");
    for (a, b) in [
        ("D:/Example/Photos", "D:\\Example\\Photos"),
        ("D:/Example/Photos", "d:\\Example\\Photos\\"),
        ("D:\\Example/Photos", "D:/Example//Photos/."),
        ("D:/Example/Photos", "D:/Example/Other/../Photos"),
        ("D:/Example/Photos", "\\\\?\\D:\\Example\\Photos"),
        ("\\\\server\\share\\Photos", "//server/share/Photos/"),
        ("\\\\?\\UNC\\server\\share\\Photos", "//server/share/Photos"),
        ("/home/me/Photos", "/home/me/Photos/"),
        ("/home/me/Photos", "/home//me/./Photos"),
        ("/", "//"),
        ("C:\\", "c:/"),
    ] {
        same(a, b);
    }
    differ("D:/Example/Photos", "D:/Example/Photos2");
    differ("D:/Example/Photos", "E:/Example/Photos");
    differ("/home/me/Photos", "/home/me");
    assert_eq!(folder_key("/a/../../b"), "/b", "`..` stops at the root");
    assert!(folder_within("D:\\Example\\Photos\\2026", "D:/Example/Photos/"));
    assert!(folder_within("D:/Example/Photos", "d:\\Example\\Photos"));
    assert!(!folder_within("D:/Example/Photos2", "D:/Example/Photos"));
    assert!(folder_within("/a/b", "/"));
    assert!(folder_within("C:\\x", "c:\\"));
}

/// A sidecar can name tens of thousands of faces on one photo: each name is still kept once, as
/// first seen and in order, with linear key work.
#[test]
fn many_named_faces_are_gathered_once_each_in_order() {
    use lightcraft_meta::{Rect, Region, RegionKind};
    const N: usize = 40_000;
    let face =
        |name: String| Region { rect: Rect { x0: 0.4, y0: 0.4, x1: 0.6, y1: 0.6 }, kind: RegionKind::Face, name: Some(name), description: None };
    let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 1 }, "a.jpg", "JPEG", 6000, 4000, "2026-09-30T10:00:00");
    p.meta.regions = (0..N).map(|i| face(format!("Person {i}"))).collect();
    p.meta.regions.push(face(" PERSON 7 ".into()));
    p.meta.regions.push(face("Zoë".into()));
    p.meta.regions.push(face("ZOË".into()));
    let before = dedup::key_work::<String>();
    let people = p.people();
    dedup::assert_work::<String>(before, p.meta.regions.len());
    assert_eq!(people.len(), N + 1);
    assert_eq!((people[0], people[7], people[N]), ("Person 0", "Person 7", "Zoë"));
}

/// The People view counts a photo once per person, with linear deduplication work in its faces.
#[test]
fn many_named_faces_count_once_per_photo_in_the_people_view() {
    use lightcraft_meta::{Rect, Region, RegionKind};
    const N: usize = 100_000;
    let rect = Rect { x0: 0.4, y0: 0.4, x1: 0.6, y1: 0.6 };
    let face = |i: usize| Region { rect, kind: RegionKind::Face, name: Some(format!("Person {i}")), description: None };
    let mut c = Catalog::new();
    let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 1 }, "a.jpg", "JPEG", 6000, 4000, "2026-09-30T10:00:00");
    p.meta.regions = (0..N).chain([7]).map(face).collect();
    let faces = p.meta.regions.len();
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let before = dedup::key_work::<String>();
    let people = c.people();
    dedup::assert_work::<String>(before, faces);
    assert_eq!(people.len(), N);
    assert!(people.iter().all(|p| p.count == 1), "a name given twice on one photo counts once");
}

/// People come from named *face* regions: counted once per photo, case-insensitive, most photos
/// first; pets and unnamed faces are not people; the `person` filter and `person:` token match.
#[test]
fn people_from_named_face_regions() {
    use lightcraft_meta::{Rect, Region, RegionKind};
    let region = |name: Option<&str>, kind: RegionKind| Region {
        rect: Rect { x0: 0.4, y0: 0.4, x1: 0.6, y1: 0.6 },
        kind,
        name: name.map(str::to_string),
        description: None,
    };
    let mut c = Catalog::new();
    let mut add = |name: &str, regions: Vec<Region>| {
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::Demo { scene: 1 }, name, "JPEG", 6000, 4000, "2026-09-30T10:00:00");
        p.meta.regions = regions;
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    let a = add(
        "a.jpg",
        vec![region(Some("Jane Doe"), RegionKind::Face), region(Some("jane doe"), RegionKind::Face), region(Some("Rex"), RegionKind::Pet)],
    );
    let b =
        add("b.jpg", vec![region(Some("JANE DOE"), RegionKind::Face), region(Some("John Roe"), RegionKind::Face), region(None, RegionKind::Face)]);
    let big = Rect { x0: 0.2, y0: 0.2, x1: 0.8, y1: 0.8 };
    let d = add("d.jpg", vec![Region { rect: big, ..region(Some("John Roe"), RegionKind::Face) }]);
    let e = add("e.jpg", vec![region(Some("Sam"), RegionKind::Face)]);
    add("f.jpg", vec![]);
    let people = c.people();
    let summary: Vec<(&str, usize)> = people.iter().map(|p| (p.name.as_str(), p.count)).collect();
    assert_eq!(summary, vec![("Jane Doe", 2), ("John Roe", 2), ("Sam", 1)], "once per photo, pets and unnamed faces left out");
    // the picture is the person's largest face; ties go to the lower photo id
    assert_eq!((people[0].photo, people[0].face), (a, Rect { x0: 0.4, y0: 0.4, x1: 0.6, y1: 0.6 }));
    assert_eq!((people[1].photo, people[1].face), (d, big), "the larger face wins over an earlier, smaller one");

    let q = |f: Filter| c.query(&f, &Sort::default());
    assert_eq!(q(Filter { person: Some("jane doe".into()), ..Default::default() }).len(), 2);
    let mut got = q(Filter { person: Some("John Roe".into()), ..Default::default() });
    got.sort();
    assert_eq!(got, vec![b, d]);
    assert!(q(Filter { person: Some("Rex".into()), ..Default::default() }).is_empty(), "a pet is not a person");
    assert_eq!(q(Filter { text: "person:SAM".into(), ..Default::default() }), vec![e], "the search token finds a person, any case");
    assert!(q(Filter { person: Some("Jane Doe".into()), ..Default::default() }).contains(&a));

    // other filters narrow who is offered (so picking a person never ends in an empty grid); the
    // `person` filter itself does not
    c.apply(Op::SetRating { id: b, rating: 3 }).unwrap();
    let names = |f: Filter| c.people_in(&f).into_iter().map(|p| (p.name, p.count)).collect::<Vec<_>>();
    let rated = Filter { rating: 1, ..Default::default() };
    assert_eq!(
        names(rated.clone()),
        vec![("JANE DOE".to_string(), 1), ("John Roe".to_string(), 1)],
        "only the rated photo's people, counted within it, spelled as first seen there"
    );
    assert_eq!(
        names(Filter { person: Some("Sam".into()), ..rated }),
        names(Filter { rating: 1, ..Default::default() }),
        "the person filter is ignored"
    );
    assert_eq!(names(Filter { rating: 5, ..Default::default() }), vec![], "nobody in the filtered photos");

    // the library's people only: a file only browsed in a folder, or a deleted photo, holds no one (a person's page
    // and Rename Person look at the library)
    let mut file = |path: &str, name: &str| {
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: path.into() }, path, "JPEG", 6000, 4000, "2026-09-30T10:00:00");
        p.meta.regions = vec![region(Some(name), RegionKind::Face)];
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    file("/shoot/g.jpg", "Ann");
    let browsed = file("/shoot/h.jpg", "Bea");
    c.apply(Op::SetLocal { id: browsed, local: true }).unwrap();
    c.apply(Op::SetDeleted { id: e, deleted: true, deleted_at: None }).unwrap();
    let names = |f: Filter| c.people_in(&f).into_iter().map(|p| p.name).collect::<Vec<_>>();
    assert_eq!(names(Filter { folder: Some("/shoot".into()), ..Default::default() }), vec!["Ann".to_string()], "a browsed file");
    assert!(names(Filter { deleted: true, ..Default::default() }).is_empty(), "a deleted photo");
}

/// Most photos have no regions: the field is left out of the catalog JSON then, and a catalog written
/// before regions existed (no `regions` key) reads with none.
#[test]
fn empty_regions_are_not_serialized_and_default_when_missing() {
    let m = Meta { keywords: vec!["k".into()], ..Default::default() };
    let v = serde_json::to_value(&m).unwrap();
    assert!(v.get("regions").is_none(), "{v}");
    let back: Meta = serde_json::from_value(v).unwrap();
    assert!(back.regions.is_empty());
    let mut with = m.clone();
    with.regions.push(lightcraft_meta::Region {
        rect: lightcraft_meta::Rect { x0: 0.1, y0: 0.1, x1: 0.2, y1: 0.2 },
        kind: lightcraft_meta::RegionKind::Face,
        name: Some("A".into()),
        description: None,
    });
    let back: Meta = serde_json::from_str(&serde_json::to_string(&with).unwrap()).unwrap();
    assert_eq!(back, with);
}

/// The camera's focus point is optional camera data: absent from the catalog JSON when unknown (so a
/// catalog from before it existed reads with none, and writes the same), kept exactly when known.
#[test]
fn focus_point_is_not_serialized_when_unknown_and_round_trips() {
    let m = Meta { camera: "SONY ILCE-1".into(), ..Default::default() };
    let v = serde_json::to_value(&m).unwrap();
    assert!(v.get("focus").is_none(), "{v}");
    let back: Meta = serde_json::from_value(v).unwrap();
    assert!(back.focus.is_none());
    let mut with = m.clone();
    with.focus = Some(lightcraft_meta::FocusPoint {
        rect: lightcraft_meta::Rect { x0: 0.36, y0: 0.33, x1: 0.38, y1: 0.36 },
        mode: Some("AF-C".into()),
        area: Some("Wide".into()),
        tracking: None,
    });
    let json = serde_json::to_string(&with).unwrap();
    assert!(json.contains("\"focus\"") && !json.contains("tracking"), "{json}");
    let back: Meta = serde_json::from_str(&json).unwrap();
    assert_eq!(back, with);
}

/// A film recipe is camera data, like the focus point: older catalogs have neither field, a photo
/// with no recipe does not grow a null in the JSON, and a recipe that was stored comes back whole.
#[test]
fn fuji_recipe_is_not_serialized_when_unknown_and_round_trips() {
    let old: Meta = serde_json::from_value(serde_json::json!({"camera": "X"})).unwrap();
    assert!(!old.fuji_recipe_known && old.fuji_recipe.is_none());
    let m = Meta { camera: "FUJIFILM X-T5".into(), ..Default::default() };
    let v = serde_json::to_value(&m).unwrap();
    assert!(v.get("fuji_recipe").is_none() && v.get("fuji_recipe_known").is_none(), "{v}");
    let mut with = m.clone();
    with.fuji_recipe_known = true;
    with.fuji_recipe = Some(lightcraft_meta::FujiRecipe {
        rows: vec![lightcraft_meta::FujiRow { tag: 0x1401, label: "Film simulation".into(), value: "Classic Chrome".into() }],
    });
    let json = serde_json::to_string(&with).unwrap();
    assert!(json.contains("fuji_recipe_known") && json.contains("Classic Chrome"), "{json}");
    let back: Meta = serde_json::from_str(&json).unwrap();
    assert_eq!(back, with);
    let absent = Meta { fuji_recipe_known: true, ..m };
    let back: Meta = serde_json::from_str(&serde_json::to_string(&absent).unwrap()).unwrap();
    assert!(back.fuji_recipe_known && back.fuji_recipe.is_none(), "known absence must survive reopening");
}

// ---- random sort: Given a seed, the order is a stable, reproducible shuffle of the matching photos

fn many(c: &mut Catalog, n: usize) -> Vec<PhotoId> {
    (0..n).map(|i| photo(c, &format!("p{i:03}.jpg"), &format!("2026-04-{:02}T10:00:00", i % 28 + 1))).collect()
}

fn random(seed: u64) -> Sort {
    Sort { key: SortKey::Random, seed, ..Default::default() }
}

#[test]
fn random_sort_is_a_reproducible_permutation() {
    let mut c = Catalog::new();
    let ids = many(&mut c, 50);
    let a = c.query(&Filter::default(), &random(7));
    assert_eq!(a, c.query(&Filter::default(), &random(7)), "same seed, same order");
    let mut sorted = a.clone();
    sorted.sort();
    let mut all = ids.clone();
    all.sort();
    assert_eq!(sorted, all, "every photo exactly once");
    assert_ne!(a, c.query(&Filter::default(), &random(8)), "another seed, another order");
    assert_ne!(a, c.query(&Filter::default(), &Sort::default()), "not just the date order");
}

#[test]
fn random_sort_keeps_the_relative_order_when_the_set_changes() {
    let mut c = Catalog::new();
    let ids = many(&mut c, 30);
    let before = c.query(&Filter::default(), &random(3));
    let added = photo(&mut c, "new.jpg", "2026-05-01T10:00:00");
    c.apply(Op::SetRating { id: ids[0], rating: 5 }).unwrap();
    let after: Vec<PhotoId> = c.query(&Filter::default(), &random(3)).into_iter().filter(|id| *id != added).collect();
    assert_eq!(after, before, "adding a photo or editing metadata must not reshuffle the others");
}

#[test]
fn random_sort_respects_the_filter_and_handles_tiny_sets() {
    let mut c = Catalog::new();
    assert!(c.query(&Filter::default(), &random(1)).is_empty());
    let ids = many(&mut c, 10);
    c.apply(Op::SetRating { id: ids[4], rating: 5 }).unwrap();
    assert_eq!(c.query(&Filter { rating: 5, ..Default::default() }, &random(1)), vec![ids[4]]);
}

#[test]
fn random_sort_direction_reverses_and_serde_defaults_hold() {
    let mut c = Catalog::new();
    many(&mut c, 20);
    let desc = c.query(&Filter::default(), &Sort { ascending: false, ..random(5) });
    let mut asc = c.query(&Filter::default(), &Sort { ascending: true, ..random(5) });
    asc.reverse();
    assert_eq!(desc, asc);
    // saved sorts from before the seed existed still load
    let old: Sort = serde_json::from_str(r#"{"key":"fileName","ascending":true}"#).unwrap();
    assert_eq!(old.seed, 0);
    assert_eq!(serde_json::from_str::<Sort>(r#"{"key":"random","seed":9}"#).unwrap(), Sort { key: SortKey::Random, seed: 9, ..Default::default() });
}

#[test]
fn random_sort_has_no_date_headers() {
    let mut c = Catalog::new();
    let ids = many(&mut c, 5);
    assert!(c.date_runs(&ids, SortKey::Random, GroupBy::Day).is_empty());
}

/// Reload stores the lens data a file carries; the inverse (through the journal's JSON) takes it back.
#[test]
fn set_embedded_lens_is_undoable_and_journaled() {
    let mut c = Catalog::default();
    let a = c.alloc_photo_id();
    c.apply(Op::AddPhoto {
        photo: Box::new(Photo::new(a, Source::File { path: "/x.rw2".into() }, "x.rw2", "RW2", 4000, 3000, "2026-10-06T00:00:00")),
    })
    .unwrap();
    let lens =
        lightcraft_develop::EmbeddedLens { warp: Some(Default::default()), vignette: None, stages: Default::default(), source: Default::default() };
    let op = Op::SetEmbeddedLens { id: a, lens: Some(Box::new(lens)) };
    let op: Op = serde_json::from_str(&serde_json::to_string(&op).unwrap()).unwrap();
    let inv = c.apply(op).unwrap();
    assert_eq!(c.photo(a).unwrap().embedded_lens, Some(Box::new(lens)));
    let inv: Op = serde_json::from_str(&serde_json::to_string(&inv).unwrap()).unwrap();
    c.apply(inv).unwrap();
    assert_eq!(c.photo(a).unwrap().embedded_lens, None);
}

/// A lens lookup remembers the database it found nothing in (#3767); the inverse (through the journal's JSON) takes
/// it back, a photo that isn't there is refused, and the stamp leaves a Local record's fingerprint alone.
#[test]
fn set_lens_checked_is_journaled_and_not_a_user_change() {
    let mut c = Catalog::default();
    let a = c.alloc_photo_id();
    let mut p = Photo::new(a, Source::File { path: "/x.nef".into() }, "x.nef", "NEF", 4000, 3000, "2026-10-06T00:00:00");
    let before = p.fingerprint();
    p.lens_checked = "1:00000000000000ff".into();
    assert_eq!(p.fingerprint(), before, "bookkeeping, not something the user changed");
    p.lens_checked.clear();
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let op = Op::SetLensChecked { id: a, checked: "1:00000000000000ff".into() };
    let op: Op = serde_json::from_str(&serde_json::to_string(&op).unwrap()).unwrap();
    let inv = c.apply(op).unwrap();
    assert_eq!(c.photo(a).unwrap().lens_checked, "1:00000000000000ff");
    let inv: Op = serde_json::from_str(&serde_json::to_string(&inv).unwrap()).unwrap();
    c.apply(inv).unwrap();
    assert!(c.photo(a).unwrap().lens_checked.is_empty());
    assert!(c.apply(Op::SetLensChecked { id: PhotoId(999), checked: String::new() }).is_err());
}

/// A decode or Reload stores the as-shot white a raw reads through its camera's matrices; the inverse (through the
/// journal's JSON) takes it back, and a value that is not a number is refused.
#[test]
fn set_as_shot_wb_is_undoable_journaled_and_checked() {
    let mut c = Catalog::default();
    let a = c.alloc_photo_id();
    let mut p = Photo::new(a, Source::File { path: "/x.arw".into() }, "x.arw", "ARW", 4000, 3000, "2026-10-06T00:00:00");
    p.as_shot_wb = Some((6500.0, 0.0));
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let op = Op::SetAsShotWb { id: a, wb: Some((4986.0, -2.0)) };
    let op: Op = serde_json::from_str(&serde_json::to_string(&op).unwrap()).unwrap();
    let inv = c.apply(op).unwrap();
    assert_eq!(c.photo(a).unwrap().as_shot_wb, Some((4986.0, -2.0)));
    let inv: Op = serde_json::from_str(&serde_json::to_string(&inv).unwrap()).unwrap();
    c.apply(inv).unwrap();
    assert_eq!(c.photo(a).unwrap().as_shot_wb, Some((6500.0, 0.0)));
    assert!(c.apply(Op::SetAsShotWb { id: a, wb: Some((f64::NAN, 0.0)) }).is_err());
    assert!(c.apply(Op::SetAsShotWb { id: PhotoId(999), wb: None }).is_err());
    assert_eq!(c.photo(a).unwrap().as_shot_wb, Some((6500.0, 0.0)));
}

/// A saved smart album whose rules no longer check (the album a rule tests was deleted) is found,
/// with its problems; a good one has none; an old album operator is read as it was meant.
#[test]
fn smart_album_problems_flag_stale_rules() {
    let mut c = Catalog::new();
    c.apply(Op::AddAlbum { album: Album::new(AlbumId(1), "Trip") }).unwrap();
    let smart = |id: u64, rules: serde_json::Value| {
        let f: Filter = serde_json::from_value(serde_json::json!({"ruleSet": {"rules": rules}})).unwrap();
        Album { smart: Some(Box::new(f)), ..Album::new(AlbumId(id), "Smart") }
    };
    c.apply(Op::AddAlbum { album: smart(2, serde_json::json!([{"field": "album", "op": "is", "value": 1}])) }).unwrap();
    c.apply(Op::AddAlbum { album: smart(3, serde_json::json!([{"field": "album", "op": "gte", "value": 1}])) }).unwrap();
    assert!(c.smart_album_problems(AlbumId(2)).is_empty());
    assert!(c.smart_album_problems(AlbumId(3)).is_empty(), "an old operator is upgraded, not a problem");
    assert!(c.smart_album_problems(AlbumId(1)).is_empty(), "a plain album has no rules");
    c.apply(Op::RemoveAlbum { id: AlbumId(1) }).unwrap();
    let p = c.smart_album_problems(AlbumId(2));
    assert_eq!(p.iter().map(ToString::to_string).collect::<Vec<_>>(), vec!["rule 1: no album 1".to_string()]);
}

/// A smart album can test another smart album: "Keywords contain travel" and "Album isn't Excluded
/// Photos" (red or rejected) leaves out the excluded photos, and follows that album's rules as they
/// change.
#[test]
fn a_smart_album_can_exclude_another() {
    let mut c = Catalog::new();
    let smart = |id: u64, name: &str, rules: serde_json::Value| {
        let f: Filter = serde_json::from_value(serde_json::json!({"ruleSet": rules})).unwrap();
        Album { smart: Some(Box::new(f)), ..Album::new(AlbumId(id), name) }
    };
    c.apply(Op::AddAlbum {
        album: smart(
            1,
            "Excluded Photos",
            serde_json::json!({"match": "any", "rules": [
            {"field": "label", "op": "is", "value": "red"}, {"field": "flag", "op": "is", "value": "reject"}]}),
        ),
    })
    .unwrap();
    let travel = |c: &mut Catalog, name: &str, label: Option<ColorLabel>, flag: Flag| {
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::Demo { scene: 1 }, name, "JPEG", 6000, 4000, "2026-09-30T10:00:00");
        p.meta.keywords = vec!["travel".into()];
        p.label = label;
        p.flag = flag;
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    let keep = travel(&mut c, "keep.jpg", None, Flag::Pick);
    let red = travel(&mut c, "red.jpg", Some(ColorLabel::Red), Flag::None);
    let rejected = travel(&mut c, "rejected.jpg", None, Flag::Reject);
    let rules: RuleSet = serde_json::from_value(serde_json::json!({"rules": [
        {"field": "keywords", "op": "contains", "value": "travel"}, {"field": "album", "op": "isNot", "value": 1}]}))
    .unwrap();
    assert!(rules.check(&c).is_empty(), "a smart album can be tested: {:?}", rules.check(&c));
    let matched = |c: &Catalog| c.photos().filter(|p| rules.matches(p, c)).map(|p| p.id).collect::<Vec<_>>();
    assert_eq!(matched(&c), vec![keep]);
    // "is" works the other way round
    let inside: RuleSet = serde_json::from_value(serde_json::json!({"rules": [{"field": "album", "op": "is", "value": 1}]})).unwrap();
    assert_eq!(c.photos().filter(|p| inside.matches(p, &c)).count(), 2);
    let _ = (red, rejected);
}

/// An album can't include itself, directly or through other smart albums: the check refuses the
/// loop for the album being edited, and a loop saved anyway (an older version, a hand-edited file)
/// neither recurses forever nor crashes: inside it, the album being evaluated counts as holding no
/// photos, and every album in it is reported.
#[test]
fn smart_album_loops_are_refused_and_survived() {
    let mut c = Catalog::new();
    let refers = |to: u64| -> Filter {
        serde_json::from_value(serde_json::json!({"ruleSet": {"rules": [{"field": "album", "op": "isNot", "value": to}]}})).unwrap()
    };
    let smart = |id: u64, f: Filter| Album { smart: Some(Box::new(f)), ..Album::new(AlbumId(id), "S") };
    // A → B → C
    c.apply(Op::AddAlbum { album: smart(3, Filter::default()) }).unwrap();
    c.apply(Op::AddAlbum { album: smart(2, refers(3)) }).unwrap();
    c.apply(Op::AddAlbum { album: smart(1, refers(2)) }).unwrap();
    let rules = |to: u64| refers(to).rule_set.unwrap();
    assert!(rules(1).check_for(&c, Some(AlbumId(3))).iter().any(|p| p.issue == crate::rules::Issue::AlbumLoop), "C → A closes A → B → C → A");
    assert!(rules(3).check_for(&c, Some(AlbumId(3))).iter().any(|p| p.issue == crate::rules::Issue::AlbumLoop), "an album testing itself");
    assert!(rules(1).check_for(&c, None).is_empty(), "a new album can't be in a loop yet");
    assert!(rules(3).check_for(&c, Some(AlbumId(1))).is_empty(), "A testing C again is no loop");
    assert!(!c.album_reaches(AlbumId(3), AlbumId(1)) && c.album_reaches(AlbumId(1), AlbumId(3)));
    // a loop saved anyway: C → A
    c.apply(Op::SetAlbumRules { id: AlbumId(3), rules: Box::new(refers(1)) }).unwrap();
    let id = photo(&mut c, "a.jpg", "2026-09-01T10:00:00");
    let p = c.photo(id).unwrap().clone();
    for a in [1, 2, 3] {
        let _ = c.album_contains(AlbumId(a), &p); // returns, no stack overflow
        assert!(c.smart_album_problems(AlbumId(a)).iter().any(|p| p.issue == crate::rules::Issue::AlbumLoop), "album {a} is reported");
    }
}

/// Summaries name the albums Album rules test ("album isn't “Excluded Photos”"), not their ids;
/// one that is gone shows as its number.
#[test]
fn summaries_name_albums() {
    let mut c = Catalog::new();
    c.apply(Op::AddAlbum { album: Album::new(AlbumId(4), "Excluded Photos") }).unwrap();
    let rules: RuleSet = serde_json::from_value(serde_json::json!({"rules": [
        {"field": "keywords", "op": "contains", "value": "travel"},
        {"group": {"match": "any", "rules": [{"field": "album", "op": "isNot", "value": 4}, {"field": "album", "op": "is", "value": 9}]}}]}))
    .unwrap();
    assert_eq!(rules.describe_with(&c), "keywords contains travel and (album isn't “Excluded Photos” or album is #9)");
    let f = Filter { rule_set: Some(rules), ..Default::default() };
    assert!(f.describe_with(&c).contains("album isn't “Excluded Photos”"));
}

/// A summary names the merge type, the album, the import date and a fixed list of photos: a smart
/// album saved from a Type: HDR view, an album or Recently Added doesn't read "all photos".
#[test]
fn summaries_name_merged_album_and_recently_added() {
    let mut c = Catalog::new();
    c.apply(Op::AddAlbum { album: Album::new(AlbumId(4), "Road Trip") }).unwrap();
    let all = Filter::default().describe();
    for kind in ["hdr", "panorama", "hdrPanorama", "any"] {
        let text = Filter { merged: Some(kind.into()), ..Default::default() }.describe();
        assert_ne!(text, all, "{kind}");
    }
    assert!(Filter { merged: Some("hdr".into()), ..Default::default() }.describe().contains("HDR"));
    // a type there isn't matches nothing: it doesn't read as `any`
    assert!(Filter { merged: Some("other".into()), ..Default::default() }.describe().contains("other"));
    let album = Filter { album: Some(AlbumId(4)), ..Default::default() };
    assert!(album.describe_with(&c).contains("Road Trip"), "{}", album.describe_with(&c));
    // without a catalog, and for an album that is gone, its number
    assert!(album.describe().contains("#4"), "{}", album.describe());
    assert!(Filter { album: Some(AlbumId(9)), ..Default::default() }.describe_with(&c).contains("#9"));
    let recent = Filter { imported_from: Some("2026-03-14".into()), ..Default::default() };
    assert!(recent.describe().contains("2026-03-14"), "{}", recent.describe());
    // a fixed list of photos (Find Similar), or none of them
    assert!(Filter { only: vec![PhotoId(1), PhotoId(2)], ..Default::default() }.describe().contains('2'));
    assert_ne!(Filter { only_none: true, ..Default::default() }.describe(), all);
    // next to the other conditions, not in place of them
    let both = Filter { rating: 3, merged: Some("panorama".into()), ..Default::default() }.describe();
    assert!(both.contains("rating") && both.to_lowercase().contains("panorama"), "{both}");
}

/// A chain of smart albums each testing the one before twice ("all of: album is X(k-1), album is
/// X(k-1)") costs a pass per album, not 2^depth: each album's answer for a photo is worked out once
/// per question, at most once per album and photo however deep the chain goes.
#[test]
fn chains_of_smart_albums_stay_linear() {
    let mut c = Catalog::new();
    let smart = |id: u64, f: Filter| Album { smart: Some(Box::new(f)), ..Album::new(AlbumId(id), "X") };
    c.apply(Op::AddAlbum { album: smart(1, Filter::default()) }).unwrap();
    for k in 2..=26u64 {
        let f: Filter = serde_json::from_value(serde_json::json!({"ruleSet": {"rules": [
            {"field": "album", "op": "is", "value": k - 1}, {"field": "album", "op": "is", "value": k - 1}]}}))
        .unwrap();
        c.apply(Op::AddAlbum { album: smart(k, f) }).unwrap();
    }
    for i in 0..20 {
        photo(&mut c, &format!("p{i}.jpg"), "2026-09-01T10:00:00");
    }
    // halfway first: without the memo that already costs 2^12 passes (a second), not the minutes of 2^25
    for (albums, top) in [(13, AlbumId(13)), (26, AlbumId(26))] {
        crate::rules::EVALUATED.with(|n| n.set(0));
        assert_eq!(c.album_count(top), 20);
        let worked = crate::rules::EVALUATED.with(std::cell::Cell::get);
        assert!(worked <= albums * 20, "{worked} evaluations for {albums} albums of 20 photos");
    }
}

/// A smart album's own album filter (not only its rules) counts in loops: A filtered to "in A" is
/// reported, and so is A filtered to B while B's rules test A.
#[test]
fn an_album_filter_counts_in_loops() {
    let mut c = Catalog::new();
    let smart = |id: u64, f: Filter| Album { smart: Some(Box::new(f)), ..Album::new(AlbumId(id), "S") };
    c.apply(Op::AddAlbum { album: smart(1, Filter { album: Some(AlbumId(1)), ..Default::default() }) }).unwrap();
    let loops = |c: &Catalog, id: u64| c.smart_album_problems(AlbumId(id)).iter().any(|p| p.issue == crate::rules::Issue::AlbumLoop);
    assert!(loops(&c, 1), "filtered to itself");
    let tests_3: Filter = serde_json::from_value(serde_json::json!({"ruleSet": {"rules": [{"field": "album", "op": "is", "value": 3}]}})).unwrap();
    c.apply(Op::AddAlbum { album: smart(2, Filter { album: Some(AlbumId(3)), ..Default::default() }) }).unwrap();
    c.apply(Op::AddAlbum {
        album: smart(3, serde_json::from_value(serde_json::json!({"ruleSet": {"rules": [{"field": "album", "op": "is", "value": 2}]}})).unwrap()),
    })
    .unwrap();
    assert!(c.album_reaches(AlbumId(3), AlbumId(2)) && c.album_reaches(AlbumId(2), AlbumId(3)));
    assert!(loops(&c, 2) && loops(&c, 3));
    let _ = tests_3;
    let shown: Vec<String> = c.smart_album_problems(AlbumId(1)).iter().map(ToString::to_string).collect();
    assert!(shown.iter().all(|s| !s.starts_with("rule :")), "{shown:?}");
}

#[test]
fn undated_photos_group_under_unknown_date_and_sort_together() {
    let mut c = Catalog::new();
    let add_photo = |c: &mut Catalog, name: &str, captured: Option<&str>, imported: &str| {
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::Demo { scene: 0 }, name, "JPEG", 100, 100, imported);
        p.captured = captured.map(str::to_string);
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    let p_dated1 = add_photo(&mut c, "dated1.jpg", Some("2026-05-10T12:00:00"), "2026-10-01T00:00:00");
    let p_dated2 = add_photo(&mut c, "dated2.jpg", Some("2026-05-20T12:00:00"), "2026-10-01T00:00:00");
    let p_undated1 = add_photo(&mut c, "undated1.jpg", None, "2026-10-05T00:00:00");
    let p_undated2 = add_photo(&mut c, "undated2.jpg", None, "2026-10-02T00:00:00");

    // Descending sort (default, newest first): dated photos first (newest to oldest), undated photos at the end
    let desc = c.query(&Filter::default(), &Sort { key: SortKey::CaptureDate, ascending: false, ..Default::default() });
    assert_eq!(desc, vec![p_dated2, p_dated1, p_undated1, p_undated2]);

    // Ascending sort (oldest first): undated photos at the beginning, dated photos from oldest to newest
    let asc = c.query(&Filter::default(), &Sort { key: SortKey::CaptureDate, ascending: true, ..Default::default() });
    assert_eq!(asc, vec![p_undated2, p_undated1, p_dated1, p_dated2]);

    // date_runs groups undated photos under Unknown Date
    let runs = c.date_runs(&desc, SortKey::CaptureDate, GroupBy::Day);
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0].key, "2026-05-20");
    assert_eq!(runs[1].key, "2026-05-10");
    assert_eq!(runs[2].key, "");
    assert_eq!(runs[2].label, "Unknown Date");
    assert_eq!(runs[2].count, 2);

    // date_groups sidebar tree only counts photos with capture dates
    let groups = c.date_groups();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].year, "2026");
    assert_eq!(groups[0].count, 2);

    // Filter by capture date prefix does not match undated photos
    let filter_day = Filter { date: Some("2026-10-05".into()), ..Default::default() };
    assert_eq!(c.query(&filter_day, &Sort::default()), vec![]);
    let filter_year = Filter { date: Some("2026".into()), ..Default::default() };
    assert_eq!(c.query(&filter_year, &Sort { key: SortKey::CaptureDate, ascending: false, ..Default::default() }), vec![p_dated2, p_dated1]);
}

/// Photos with one import time and capture time, as one import batch or a burst gives them, added
/// with ids that run opposite to their names.
fn batch_with_reversed_ids(c: &mut Catalog) -> Vec<PhotoId> {
    let names = ["DSC_0001.ARW", "DSC_0002.ARW", "DSC_0003.ARW", "DSC_0004.ARW"];
    let mut ids = Vec::new();
    for (n, name) in names.iter().enumerate() {
        let id = PhotoId(1000 - n as u64);
        let mut p = Photo::new(id, Source::Demo { scene: 1 }, name, "ARW", 10, 10, "2026-10-10T09:00:00");
        p.captured = Some("2026-10-01T12:00:00".into());
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        ids.push(id);
    }
    ids // in name order
}

#[test]
fn one_import_batch_sorts_by_file_name_not_id() {
    let mut c = Catalog::new();
    let by_name = batch_with_reversed_ids(&mut c);
    let sort = Sort { key: SortKey::ImportDate, ascending: true, ..Default::default() };
    assert_eq!(c.query(&Filter::default(), &sort), by_name);
}

#[test]
fn burst_in_one_second_sorts_by_file_name_not_id() {
    let mut c = Catalog::new();
    let by_name = batch_with_reversed_ids(&mut c);
    let sort = Sort { key: SortKey::CaptureDate, ascending: true, ..Default::default() };
    assert_eq!(c.query(&Filter::default(), &sort), by_name);
}

#[test]
fn cmp_name_ignores_case_without_allocating() {
    use crate::query::cmp_name;
    use std::cmp::Ordering::*;
    assert_eq!(cmp_name("IMG_1.JPG", "img_1.jpg"), Equal);
    assert_eq!(cmp_name("Ärger.jpg", "ärger.jpg"), Equal);
    assert_eq!(cmp_name("a", "B"), Less);
    assert_eq!(cmp_name("B", "a"), Greater);
    assert_eq!(cmp_name("DSC_0001", "DSC_0002"), Less);
    assert_eq!(cmp_name("a", "ab"), Less);
}

/// What `cmp_name` was before it compared ASCII names byte by byte: every character of both names lower-cased by the
/// Unicode tables, then compared in name order (numbers by value). The reference the fast path must agree with on
/// every name.
fn cmp_name_folded(a: &str, b: &str) -> std::cmp::Ordering {
    crate::query::cmp_natural(a.chars().flat_map(char::to_lowercase), b.chars().flat_map(char::to_lowercase))
}

/// Characters that tell the fast path from the tables: ASCII letters, digits and punctuation; letters whose cases share
/// a leading byte (Ä ä, É é); one that lower-cases to two characters (İ), to ASCII (the Kelvin sign) or to another
/// letter that has its own upper case (ẞ → ß, the Angstrom sign); a titlecase digraph; the three sigmas; a wide
/// character, one of four bytes, and NUL.
const NAME_CHARS: &[char] = &[
    'a', 'A', 'b', 'k', 'K', 'i', 'I', 'z', '0', '9', '_', '.', ' ', 'Ä', 'ä', 'É', 'é', 'ß', 'ẞ', 'İ', 'ı', '\u{212A}', '\u{212B}', 'å', 'ǅ', 'ǆ',
    'Σ', 'σ', 'ς', '日', '😀', '\0',
];

/// Every pair of names of up to two characters, from [`NAME_CHARS`]: the fast path orders them as the tables do.
#[test]
fn cmp_name_orders_every_short_name_as_lower_cased_characters_do() {
    let mut names = vec![String::new()];
    for &c in NAME_CHARS {
        names.push(c.to_string());
        names.extend(NAME_CHARS.iter().map(|d| format!("{c}{d}")));
    }
    for a in &names {
        for b in &names {
            assert_eq!(crate::query::cmp_name(a, b), cmp_name_folded(a, b), "{a:?} against {b:?}");
        }
    }
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(4000))]
    /// Two spellings of one run of [`NAME_CHARS`] (each character in its lower or upper case) with an ending of their own
    /// each, so that the names tie for a while and differ after: at the end, at an ASCII letter, or at a character the
    /// tables must fold.
    #[test]
    fn cmp_name_orders_names_as_lower_cased_characters_do(
        base in proptest::collection::vec(proptest::sample::select(NAME_CHARS), 0..8),
        flips in proptest::collection::vec(proptest::bool::ANY, 16),
        tail_a in proptest::collection::vec(proptest::sample::select(NAME_CHARS), 0..3),
        tail_b in proptest::collection::vec(proptest::sample::select(NAME_CHARS), 0..3),
    ) {
        let spell = |flips: &[bool], tail: &[char]| {
            let mut s = String::new();
            for (c, upper) in base.iter().zip(flips) {
                if *upper { s.extend(c.to_uppercase()) } else { s.push(*c) }
            }
            s.extend(tail);
            s
        };
        let (a, b) = (spell(&flips[..8], &tail_a), spell(&flips[8..], &tail_b));
        proptest::prop_assert_eq!(crate::query::cmp_name(&a, &b), cmp_name_folded(&a, &b), "{:?} against {:?}", a, b);
    }
}

/// How many of the comparisons `f` makes were handed to the Unicode tables.
fn folded_by(f: impl FnOnce()) -> usize {
    let count = || crate::query::CASE_FOLDED.with(std::cell::Cell::get);
    let before = count();
    f();
    count() - before
}

/// A big library's sort compares file names at most of its comparisons (a burst, an import batch tie on their
/// dates), and there the names are ASCII: walking `char::to_lowercase` for each of them is what such a sort spent most
/// of its time on. ASCII names must not reach the tables; a name with another letter still does, from that letter on.
#[test]
fn ascii_names_are_compared_without_the_unicode_tables() {
    use crate::query::cmp_name;
    for (a, b) in [
        ("IMG_0001.CR3", "img_0002.cr3"),
        ("IMG_0001.CR3", "IMG_0001.cr3"),
        ("IMG_0001", "IMG_00010"),
        ("DSC_9.ARW", "DSC_10.ARW"),
        ("", ""),
        ("", "a"),
    ] {
        assert_eq!(folded_by(|| _ = cmp_name(a, b)), 0, "{a:?} against {b:?}");
    }
    for (a, b) in [("Ärger.jpg", "ärger.jpg"), ("IMG_Ä.jpg", "img_ä.jpg"), ("IMG_1", "IMG_É"), ("IMG_Ä", "IMG_A")] {
        assert_eq!(folded_by(|| _ = cmp_name(a, b)), 1, "{a:?} against {b:?}");
    }
}

/// The sort itself: photos of one second and one import batch (names in any case, ids against the names) are put in
/// file name order, for the date and import date keys and the name key, up and down, with no name folded.
#[test]
fn sorting_a_batch_of_ascii_names_folds_none() {
    let mut c = Catalog::new();
    let names: Vec<String> = (0..60).map(|n| format!("{}{:04}.{}", ["IMG_", "img_", "DSC_"][n % 3], 97 * n % 60, ["CR3", "cr3"][n % 2])).collect();
    let mut by_name = Vec::new();
    for (n, name) in names.iter().enumerate() {
        let id = PhotoId(1000 - n as u64);
        let mut p = Photo::new(id, Source::Demo { scene: 1 }, name, "RAW", 6000, 4000, "2026-09-30T10:00:00");
        p.captured = Some("2026-10-01T12:00:00".into());
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        by_name.push((name.to_lowercase(), id));
    }
    by_name.sort();
    let by_name: Vec<PhotoId> = by_name.into_iter().map(|(_, id)| id).collect();
    for key in [SortKey::CaptureDate, SortKey::ImportDate, SortKey::FileName] {
        for ascending in [true, false] {
            let sort = Sort { key, ascending, ..Default::default() };
            let mut got = Vec::new();
            assert_eq!(folded_by(|| got = c.query(&Filter::default(), &sort)), 0, "{key:?} {ascending}");
            let mut want = by_name.clone();
            if !ascending {
                want.reverse();
            }
            assert_eq!(got, want, "{key:?} {ascending}");
        }
    }
}

/// The `FileName` branch of `query_keeping` (cached lower-case keys) gives the order `Sort::order`
/// gives, ascending and descending, with duplicate names so the id tie-break decides. Ids are
/// scrambled against insertion order so an order that leaned on insertion order would show.
#[test]
fn file_name_sort_through_query_keeping_matches_sort_order() {
    use std::collections::HashSet;

    let names = [
        "IMG_0001.dng",
        "img_0001.DNG",
        "IMG_0001.dng",
        "img_0002.dng",
        "Ärger.jpg",
        "ärger.jpg",
        "Ärger.jpg",
        "Zoë.png",
        "İstanbul.jpg",
        "istanbul.jpg",
        "ΣΑΣ.jpg",
        "σας.jpg",
        "σασ.jpg",
        "ς.jpg",
        "",
        "a b",
        "a_b",
        "a_b",
        "日本.jpg",
        "日本.jpg",
    ];
    let mut c = Catalog::new();
    for (i, &name) in names.iter().enumerate() {
        // 7 and 31 are coprime: unique ids 1..=31, in an order unrelated to the names
        let id = PhotoId(((i * 7) % 31) as u64 + 1);
        let p = Photo::new(id, Source::Demo { scene: 1 }, name, "JPEG", 10, 10, "2026-10-10T09:00:00");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }

    let mut expected_asc = Vec::new();
    for ascending in [true, false] {
        let sort = Sort { key: SortKey::FileName, ascending, ..Default::default() };
        let mut photos: Vec<&Photo> = c.photos().map(|p| p.as_ref()).collect();
        photos.sort_by(|a, b| sort.order(a, b));
        let expected: Vec<PhotoId> = photos.into_iter().map(|p| p.id).collect();

        let actual = c.query_keeping(&Filter::default(), &sort, &HashSet::new(), &Filter::default());
        assert_eq!(actual, expected, "ascending = {ascending}");
        assert_eq!(actual, c.query(&Filter::default(), &sort), "query is query_keeping with nothing kept");

        if ascending {
            expected_asc = expected;
        } else {
            expected_asc.reverse();
            assert_eq!(actual, expected_asc, "descending is the exact reverse, ids included");
        }
    }
}

/// Sorted by file name, numbered files follow their numbers, not their characters: `example2` comes
/// before `example10` (#4881), in both directions.
#[test]
fn file_name_sort_orders_numbers_by_value() {
    let mut c = Catalog::new();
    let names = ["example10.jpg", "example2.jpg", "Example1.jpg", "example100.jpg", "example9.jpg"];
    for (n, name) in names.iter().enumerate() {
        let p = Photo::new(PhotoId(n as u64 + 1), Source::Demo { scene: 1 }, name, "JPG", 10, 10, "2026-10-10T09:00:00");
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let sorted = |ascending| -> Vec<String> {
        let ids = c.query(&Filter::default(), &Sort { key: SortKey::FileName, ascending, ..Default::default() });
        ids.iter().map(|id| c.photo(*id).unwrap().file_name.clone()).collect()
    };
    let up = sorted(true);
    assert_eq!(up, ["Example1.jpg", "example2.jpg", "example9.jpg", "example10.jpg", "example100.jpg"]);
    assert_eq!(sorted(false), up.iter().rev().cloned().collect::<Vec<_>>());
}

/// The edges of comparing numbers inside names: leading zeros, runs too long for any integer,
/// numbers in several places, and digits against letters.
#[test]
fn cmp_name_compares_digit_runs_as_numbers() {
    use crate::query::cmp_name;
    use std::cmp::Ordering::*;
    // a padded camera counter keeps its order, also against an unpadded one
    assert_eq!(cmp_name("DSC_0009", "DSC_0010"), Less);
    assert_eq!(cmp_name("IMG_9", "IMG_0010"), Less);
    // the same number padded differently: never Equal, the shorter padding first
    assert_eq!(cmp_name("a1", "a01"), Less);
    assert_eq!(cmp_name("a01", "a1"), Greater);
    // a later difference outweighs padding seen earlier
    assert_eq!(cmp_name("a01b", "a1c"), Less);
    // longer than u64 or u128, compared digit by digit
    assert_eq!(cmp_name("x99999999999999999999999999999999999999999", "x100000000000000000000000000000000000000000"), Less);
    // each number in a name counts on its own
    assert_eq!(cmp_name("day2-shot10", "day2-shot9"), Greater);
    assert_eq!(cmp_name("day10-shot1", "day2-shot9"), Greater);
    // a name that stops where another goes on comes first
    assert_eq!(cmp_name("photo", "photo2"), Less);
    assert_eq!(cmp_name("photo2", "photo2a"), Less);
}

proptest::proptest! {
    /// `cmp_name` is a total order (the standard sort may panic on one that isn't): reversing the
    /// arguments reverses the answer, and it is transitive, on names mixing case, padding and digits.
    #[test]
    fn cmp_name_is_a_total_order(a in "[aB0-9_.]{0,8}", b in "[aB0-9_.]{0,8}", c in "[aB0-9_.]{0,8}") {
        use crate::query::{cmp_name, NameKey};
        proptest::prop_assert_eq!(cmp_name(&a, &b), cmp_name(&b, &a).reverse());
        proptest::prop_assert_eq!(NameKey::new(&a).cmp(&NameKey::new(&b)), cmp_name(&a, &b));
        if cmp_name(&a, &b).is_le() && cmp_name(&b, &c).is_le() {
            proptest::prop_assert!(cmp_name(&a, &c).is_le(), "{a} <= {b} <= {c}");
        }
    }
}

#[test]
fn synonym_search_observes_phrases_and_keeps_unrelated_fields_and_tags_separate() {
    let mut c = Catalog::new();
    let id = photo(&mut c, "One.jpg", "2026-01-29");
    let other = photo(&mut c, "Two.jpg", "2026-01-29");
    for (id, tag) in [(id, "Street|A7"), (other, "More|A7")] {
        let mut meta = c.photo(id).unwrap().meta.clone();
        meta.keywords = vec![tag.into()];
        c.apply(Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    }
    let info = keywords::KeywordInfo { synonyms: vec!["Zebra Crossing".into(), "Île".into()], ..Default::default() };
    c.apply(Op::SetKeyword { path: "Street|a7".into(), info: Some(info) }).unwrap();
    let filter = |text: &str| Filter { text: text.into(), ..Default::default() };
    for query in ["zEb", "île Zebra", "keyword:Zebra Crossing", r#"kw:"Zebra crossing""#, r#""Zebra Crossing" file:one"#] {
        let f = filter(query);
        assert_eq!(c.query(&f, &Sort::default()), [id], "{query}");
        assert!(f.matches(c.photo(id).unwrap(), &c));
    }
    for query in ["camera:zebra", "file:zebra", r#"kw:"Zebra""#, r#""Crossing Île""#] {
        assert!(c.query(&filter(query), &Sort::default()).is_empty(), "{query}");
    }
}

/// Search Photos finds named people in free text, and a quoted value keeps a name of several words
/// together: `person:"Jane Doe"` (issue #1449). Malformed quotes narrow the result or change nothing.
#[test]
fn search_text_finds_people_and_quoted_values() {
    use lightcraft_meta::{Rect, Region, RegionKind};
    let region = |name: &str, kind: RegionKind| Region {
        rect: Rect { x0: 0.4, y0: 0.4, x1: 0.6, y1: 0.6 },
        kind,
        name: Some(name.to_string()),
        description: None,
    };
    let mut c = Catalog::new();
    let mut add = |name: &str, regions: Vec<Region>, keywords: &[&str]| {
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::Demo { scene: 1 }, name, "JPEG", 6000, 4000, "2026-09-30T10:00:00");
        p.meta.regions = regions;
        p.meta.keywords = keywords.iter().map(|k| k.to_string()).collect();
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    let jane = add("a.jpg", vec![region("Jane Doe", RegionKind::Face), region("Rex", RegionKind::Pet)], &[]);
    let both = add("b.jpg", vec![region("Jane Roe", RegionKind::Face), region("John Doe", RegionKind::Face)], &[]);
    let zoe = add("c.jpg", vec![region("Zoë Ångström", RegionKind::Face)], &["New York"]);
    let none = add("lunch 10:30 am.jpg", vec![], &["york minster"]);
    let q = |text: &str| {
        let mut ids = c.query(&Filter { text: text.into(), ..Default::default() }, &Sort::default());
        ids.sort();
        ids
    };

    // free text: a person's name, any case, any part of it; pets are not people
    assert_eq!(q("jane"), vec![jane, both]);
    assert_eq!(q("DOE"), vec![jane, both]);
    assert_eq!(q("ångström"), vec![zoe]);
    assert!(q("rex").is_empty(), "a pet is not a person");
    // words are still ANDed: b.jpg has a Jane and a Doe, a quoted phrase asks for them together
    assert_eq!(q("jane doe"), vec![jane, both]);
    assert_eq!(q("\"jane doe\""), vec![jane]);

    // fielded: the exact name, of several words when quoted
    assert_eq!(q("person:\"Jane Doe\""), vec![jane]);
    assert_eq!(q("who:\"jane roe\""), vec![both]);
    assert_eq!(q("person:\"Zoë Ångström\""), vec![zoe]);
    assert!(q("person:jane").is_empty(), "person: is the whole name, as before");
    assert!(q("person:Jane Doe").is_empty(), "unquoted, the second word is its own token, as before");
    assert_eq!(q("keyword:\"new york\""), vec![zoe], "other fields take quoted values too");
    assert_eq!(q("person:\"Jane Doe\" a.jpg"), vec![jane], "tokens after a quoted one still count");

    // malformed input never widens the match and never panics
    assert_eq!(q("person:\"Jane Doe"), vec![jane], "an unclosed quote runs to the end");
    assert!(q("person:\"Jane Doe a.jpg").is_empty(), "…and takes the rest of the text with it");
    assert!(q("person:\"\"").is_empty());
    assert!(q("person:").is_empty());
    assert_eq!(q("\""), vec![jane, both, zoe, none], "a lone quote is an empty phrase, like an empty search");
    assert_eq!(q("\"\" jane"), vec![jane, both]);
    assert!(q("\"jane:doe\"").is_empty(), "a quoted phrase is free text even with a colon");
    // an unknown field is plain text, its quoted value unquoted (#2099): `10:"30 am"` is the text `10:30 am`
    assert_eq!(q("10:\"30 am\""), vec![none]);
    assert!(q("10:\"30 pm\"").is_empty());
    assert!(q("jane\\\"").is_empty(), "a backslash is an ordinary character");
    let long = format!("person:\"{}", "é ".repeat(50_000));
    assert!(q(&long).is_empty());
    assert_eq!(q("   \t jane \u{3000} "), vec![jane, both], "any whitespace separates tokens");
}

/// The photos a tally that reads only some things of a photo has to look at again: those whose file, presence or flag
/// changed, not those that were only rated, and not what an album, a stack or a folder label changed (no photo's own).
#[test]
fn photos_changed_since_names_the_photos_whose_read_aspects_changed() {
    let mut c = Catalog::default();
    let add = |c: &mut Catalog, name: &str| {
        let id = c.alloc_photo_id();
        c.apply(Op::AddPhoto {
            photo: Box::new(Photo::new(id, Source::File { path: format!("/p/{name}") }, name, "JPEG", 60, 40, "2026-01-01T10:00:00")),
        })
        .unwrap();
        id
    };
    let (a, b) = (add(&mut c, "a.jpg"), add(&mut c, "b.jpg"));
    let files = Aspects::PRESENCE.with(Aspects::FILE);
    let start = c.revision;
    assert_eq!(c.photos_changed_since(start, files), Some(vec![]));
    // a rating changes neither; a flag is read by the flag reader only
    c.apply(Op::SetRating { id: a, rating: 3 }).unwrap();
    c.apply(Op::SetFlag { id: b, flag: Flag::Pick }).unwrap();
    assert_eq!(c.photos_changed_since(start, files), Some(vec![]));
    assert_eq!(c.photos_changed_since(start, Aspects::FLAG), Some(vec![b]));
    assert_eq!(c.touched_since(start), Some(vec![a, b]), "touched_since says every photo that was touched");
    // a photo that comes in, moves or goes
    let new = add(&mut c, "c.jpg");
    c.apply(Op::Relink { id: a, file_name: "m.jpg".into(), source: Source::File { path: "/p/m.jpg".into() }, format: None, kind: None }).unwrap();
    c.apply(Op::RemovePhoto { id: b }).unwrap();
    assert_eq!(c.photos_changed_since(start, files), Some(vec![a, b, new]), "each once, in id order");
    // an op that changes no photo of its own is remembered, and is not in the answer (touched_since gives up on it)
    let before = c.revision;
    let album = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album { photos: vec![a], ..Album::new(album, "Trip") } }).unwrap();
    assert_eq!(c.photos_changed_since(before, files), Some(vec![]));
    assert_eq!(c.touched_since(before), None);
    assert_eq!(c.photos_changed_since(start, files), Some(vec![a, b, new]), "what came before it is still known");
    // not known: a revision that is not this catalog's past, and one set from outside (a library just loaded)
    assert_eq!(c.photos_changed_since(c.revision + 5, files), None);
    let old = c.revision;
    c.revision = 7 << 32;
    assert_eq!(c.photos_changed_since(old, files), None);
    let loaded = c.revision;
    c.apply(Op::SetRating { id: a, rating: 1 }).unwrap();
    assert_eq!(c.photos_changed_since(loaded, files), Some(vec![]));
    assert_eq!(c.photos_changed_since(old, files), None);
}

#[test]
fn losing_a_touch_only_loses_the_answers_that_need_it() {
    let mut c = Catalog::default();
    let a = photo(&mut c, "a.jpg", "2026-01-01T10:00:00");
    let b = photo(&mut c, "b.jpg", "2026-01-01T10:00:00");
    let files = Aspects::PRESENCE.with(Aspects::FILE);
    let ratings = || (0..MAX_TOUCHED).map(|i| Op::SetRating { id: a, rating: (i % 5) as u8 });
    let start = c.revision;
    c.apply(Op::Batch { ops: ratings().collect() }).unwrap();
    assert_eq!(c.touched_since(start), Some(vec![a]), "the whole batch still fits");
    c.apply(Op::SetFlag { id: b, flag: Flag::Pick }).unwrap();
    assert_eq!(c.photos_changed_since(start, files), Some(vec![]));
    assert_eq!(c.photos_changed_since(start, Aspects::FLAG), Some(vec![b]));
    assert_eq!(c.photos_changed_since(start, Aspects::RATING), None);
    assert_eq!(c.touched_since(start), None);
    assert_eq!(c.aspects_since(start), None);

    // A batch has one revision even when only part of it fits in the log.
    let before = c.revision;
    let mut ops: Vec<_> = ratings().collect();
    ops.push(Op::RemovePhoto { id: b });
    let undo = c.apply(Op::Batch { ops }).unwrap();
    assert_eq!(c.photos_changed_since(before, files), Some(vec![b]), "the removal is still known");
    assert_eq!(c.photos_changed_since(before, Aspects::RATING), None, "an edit from the same batch was dropped");
    let after = c.revision;
    c.apply(undo).unwrap();
    assert_eq!(c.photos_changed_since(before, files), None, "the removal was evicted");
    assert_eq!(c.photos_changed_since(after, files), None, "the undo added the photo back before the ratings, losing that note too");
    let restored = c.revision;
    let mut failed: Vec<_> = ratings().collect();
    failed.push(Op::SetRating { id: PhotoId(9_999), rating: 1 });
    assert!(c.apply(Op::Batch { ops: failed }).is_err());
    assert_eq!(c.revision, restored);
    assert_eq!(c.photos_changed_since(restored, files), Some(vec![]), "the failed edit changed no file");
    assert_eq!(c.photos_changed_since(after, files), None, "the rollback did not restore the lost note");
}

/// What the catalog remembers of its latest ops: which photos each changed and what of them, as long as that can be
/// said photo by photo.
#[test]
fn photo_ops_record_touched_ids_and_changed_aspects() {
    let mut c = Catalog::default();
    let (a, b) = (photo(&mut c, "a.jpg", "2026-01-01T10:00:00"), photo(&mut c, "b.jpg", "2026-01-01T10:00:00"));
    let start = c.revision;
    assert_eq!(c.touched_since(start), Some(vec![]));
    assert_eq!(c.aspects_since(start), Some(Aspects::NONE));
    // a rating, then a flag on another photo, as one batch
    c.apply(Op::SetRating { id: a, rating: 3 }).unwrap();
    assert_eq!(c.touched_since(start), Some(vec![a]));
    assert_eq!(c.aspects_since(start), Some(Aspects::RATING));
    let after_rating = c.revision;
    c.apply(Op::Batch { ops: vec![Op::SetFlag { id: b, flag: Flag::Pick }, Op::SetRating { id: a, rating: 4 }] }).unwrap();
    assert_eq!(c.touched_since(start), Some(vec![a, b]), "each once");
    assert_eq!(c.touched_since(after_rating), Some(vec![a, b]));
    assert_eq!(c.aspects_since(after_rating), Some(Aspects::FLAG.with(Aspects::RATING)));
    assert_eq!(c.touched_since(c.revision), Some(vec![]));
    // a photo that goes counts for everything
    let before = c.revision;
    c.apply(Op::RemovePhoto { id: b }).unwrap();
    assert_eq!(c.touched_since(before), Some(vec![b]));
    assert!(c.aspects_since(before).is_some_and(|x| x.any_of(Aspects::PRESENCE) && x.any_of(Aspects::FILE)));
    // an op that changes more than photos of its own: nothing is said of what came before it
    let before = c.revision;
    let album = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album::new(album, "Trip") }).unwrap();
    assert_eq!(c.touched_since(before), None);
    assert_eq!(c.aspects_since(start), None);
    assert_eq!(c.touched_since(c.revision), Some(vec![]), "from after it, it is known again");
}

#[test]
fn history_handles_loaded_revisions_failed_batches_and_retention() {
    let mut c = Catalog::default();
    let a = photo(&mut c, "a.jpg", "2026-01-01T10:00:00");
    let album = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album::new(album, "Trip") }).unwrap();
    // a batch that fails midway is undone as a whole; a batch in a batch is remembered photo by photo; a batch
    // with an op that changes more than photos is not
    let before = c.revision;
    c.revision = 7 << 32;
    assert_eq!(c.touched_since(before), None);
    assert_eq!(c.aspects_since(c.revision), None);
    let loaded = c.revision;
    c.apply(Op::SetRating { id: a, rating: 1 }).unwrap();
    assert_eq!(c.touched_since(loaded), Some(vec![a]));
    assert_eq!(c.touched_since(before), None);

    let before = c.revision;
    assert!(c.apply(Op::Batch { ops: vec![Op::SetRating { id: a, rating: 5 }, Op::SetRating { id: PhotoId(9_999), rating: 1 }] }).is_err());
    assert_eq!((c.revision, c.photo(a).map(|p| p.rating)), (before, Some(1)));
    c.apply(Op::Batch { ops: vec![Op::Batch { ops: vec![Op::SetRating { id: a, rating: 2 }] }] }).unwrap();
    // (the failed batch is not remembered: only the batch that worked)
    assert_eq!(c.touched_since(before), Some(vec![a]));
    let before = c.revision;
    c.apply(Op::Batch { ops: vec![Op::SetRating { id: a, rating: 3 }, Op::RenameAlbum { id: album, name: "Journey".into() }] }).unwrap();
    assert_eq!(c.touched_since(before), None);
    // the keyword list changes no photo: what was touched stays known, and the list is said to have changed
    let before = c.revision;
    c.apply(Op::SetKeyword { path: "travel|Rome".into(), info: Some(Default::default()) }).unwrap();
    assert_eq!(c.touched_since(before), Some(vec![]));
    assert_eq!(c.aspects_since(before), Some(Aspects::KEYWORD_LIST));
    assert_eq!(c.aspects_since(c.revision), Some(Aspects::NONE), "and from after it, not");
    // more ops than are remembered: the oldest are answered with "anything"
    let long_ago = c.revision;
    for i in 0..9000u32 {
        c.apply(Op::SetRating { id: a, rating: (i % 5) as u8 }).unwrap();
    }
    assert_eq!(c.touched_since(long_ago), None);
    assert_eq!(c.touched_since(c.revision - 10), Some(vec![a]));
}

/// Metadata set without touching the keywords (a face region found by the scan, a title) keeps the
/// keyword index and says only META; a change to the keywords, or its undo, forgets the index and says KEYWORDS
/// (#5465).
#[test]
fn metadata_that_leaves_the_keywords_keeps_the_keyword_index() {
    let mut c = Catalog::default();
    let a = photo(&mut c, "a.jpg", "2026-01-01T10:00:00");
    let tagged = Meta { keywords: vec!["travel|Rome".into()], ..Default::default() };
    c.apply(Op::SetMeta { id: a, meta: Box::new(tagged.clone()) }).unwrap();
    c.keyword_index();

    let mut faced = tagged.clone();
    faced.regions.push(lightcraft_meta::Region {
        rect: lightcraft_meta::Rect { x0: 0.1, y0: 0.1, x1: 0.2, y1: 0.2 },
        kind: lightcraft_meta::RegionKind::Face,
        name: None,
        description: None,
    });
    faced.title = "Forum".into();
    let before = c.revision;
    c.apply(Op::SetMeta { id: a, meta: Box::new(faced.clone()) }).unwrap();
    assert!(c.aspects_since(before).is_some_and(|x| x.any_of(Aspects::META) && !x.any_of(Aspects::KEYWORDS)));
    assert!(c.index.keywords_built(), "the keyword index is kept");

    let before = c.revision;
    let renamed = Meta { keywords: vec!["travel|Roma".into()], ..faced };
    let undo = c.apply(Op::SetMeta { id: a, meta: Box::new(renamed) }).unwrap();
    assert!(c.aspects_since(before).is_some_and(|x| x.any_of(Aspects::META) && x.any_of(Aspects::KEYWORDS)));
    assert!(!c.index.keywords_built(), "the keyword index is forgotten");
    assert!(c.keyword_index().photos_of("travel|roma").contains(&a), "the index is built anew");
    let before = c.revision;
    c.apply(undo).unwrap();
    assert!(c.aspects_since(before).is_some_and(|x| x.any_of(Aspects::KEYWORDS)), "the undo changes them back");
    assert!(!c.index.keywords_built());
    assert!(c.keyword_index().photos_of("travel|rome").contains(&a));
}

/// An op that fails leaves nothing behind in what the catalog remembers of its ops: no photo it never changed (one
/// that does not even exist), and, for a batch rolled back, none of what its first ops had touched.
#[test]
fn an_op_that_fails_leaves_no_touched_photos_behind() {
    let mut c = Catalog::default();
    let add = |c: &mut Catalog, name: &str| {
        let id = c.alloc_photo_id();
        c.apply(Op::AddPhoto {
            photo: Box::new(Photo::new(id, Source::File { path: format!("/p/{name}") }, name, "JPEG", 60, 40, "2026-01-01T10:00:00")),
        })
        .unwrap();
        id
    };
    let (a, b) = (add(&mut c, "a.jpg"), add(&mut c, "b.jpg"));
    let missing = PhotoId(9_999);
    let start = c.revision;
    // every op that names a photo, on one that does not exist
    for op in [Op::SetRating { id: missing, rating: 1 }, Op::SetFlag { id: missing, flag: Flag::Pick }, Op::RemovePhoto { id: missing }] {
        assert!(c.apply(op).is_err());
        assert_eq!(c.revision, start, "a failed op makes no revision");
        assert_eq!(c.touched_since(start), Some(vec![]));
        assert_eq!(c.aspects_since(start), Some(Aspects::NONE));
    }
    // an op that changes more than photos and fails does not make earlier revisions unknown
    assert!(c.apply(Op::RenameAlbum { id: AlbumId(77), name: "x".into() }).is_err());
    assert_eq!(c.touched_since(start), Some(vec![]));
    // a batch that fails on its second op names nothing of its first, nor of the rollback
    assert!(c.apply(Op::Batch { ops: vec![Op::SetRating { id: a, rating: 5 }, Op::SetRating { id: missing, rating: 1 }] }).is_err());
    assert_eq!(c.revision, start);
    assert_eq!(c.touched_since(start), Some(vec![]));
    assert_eq!(c.aspects_since(start), Some(Aspects::NONE));
    // a keyword op that fails, alone or inside a batch that is rolled back, does not say the keyword list changed
    assert!(c.apply(Op::SetKeyword { path: " | ".into(), info: Some(Default::default()) }).is_err());
    assert_eq!(c.aspects_since(start), Some(Aspects::NONE));
    let ok = Op::SetKeyword { path: "travel|Rome".into(), info: Some(Default::default()) };
    assert!(c.apply(Op::Batch { ops: vec![ok, Op::SetRating { id: missing, rating: 1 }] }).is_err());
    assert_eq!(c.revision, start);
    assert_eq!(c.aspects_since(start), Some(Aspects::NONE));
    assert_eq!(c.photo(a).map(|p| p.rating), Some(0));
    // a batch that ends in a failed removal of a photo that exists
    assert!(c.apply(Op::Batch { ops: vec![Op::RemovePhoto { id: b }, Op::RemovePhoto { id: b }] }).is_err());
    assert!(c.photo(b).is_some());
    assert_eq!(c.touched_since(start), Some(vec![]));
    // what succeeded after the failures is remembered, and only that
    c.apply(Op::SetRating { id: a, rating: 2 }).unwrap();
    assert_eq!(c.touched_since(start), Some(vec![a]));
    assert_eq!(c.aspects_since(start), Some(Aspects::RATING));
}

/// A batch the rollback of which fails halfway leaves the catalog changed (here a stack is lost), so what the
/// catalog remembers must not say that nothing changed: anything may have.
#[test]
fn a_batch_that_cannot_be_rolled_back_whole_makes_earlier_changes_unknown() {
    let mut c = Catalog::default();
    let mut ids = Vec::new();
    for name in ["a.jpg", "b.jpg"] {
        let id = c.alloc_photo_id();
        let photo = Photo::new(id, Source::File { path: format!("/p/{name}") }, name, "JPEG", 60, 40, "2026-01-01T10:00:00");
        c.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        ids.push(id);
    }
    let stack = c.alloc_stack_id();
    c.apply(Op::AddStack { stack: Stack { id: stack, photos: ids.clone(), collapsed: false } }).unwrap();
    let start = c.revision;
    // the photo goes, then its stack, then an op fails: putting the stack back needs the photo, which comes later
    let failing =
        Op::Batch { ops: vec![Op::RemovePhoto { id: ids[0] }, Op::RemoveStack { id: stack }, Op::SetRating { id: PhotoId(9_999), rating: 1 }] };
    assert!(c.apply(failing).is_err());
    assert_eq!(c.revision, start + 1, "the catalog changed, so what is kept for the revision before is out of date");
    assert!(c.photo(ids[0]).is_some() && c.stack(stack).is_none(), "the rollback went only part of the way");
    assert_eq!(c.touched_since(start), None, "so nothing is said of what changed");
    assert_eq!(c.touched_since(c.revision), Some(vec![]), "from after it, it is known again");
}

/// A batch that fails, and whose rollback fails halfway, says so and hands out what is left of the rollback.
#[test]
fn a_batch_that_cannot_be_rolled_back_whole_hands_out_what_is_left_of_the_rollback() {
    let mut c = Catalog::default();
    let mut ids = Vec::new();
    for name in ["a.jpg", "b.jpg"] {
        let id = c.alloc_photo_id();
        let photo = Photo::new(id, Source::File { path: format!("/p/{name}") }, name, "JPEG", 60, 40, "2026-01-01T10:00:00");
        c.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        ids.push(id);
    }
    let stack = c.alloc_stack_id();
    c.apply(Op::AddStack { stack: Stack { id: stack, photos: ids.clone(), collapsed: false } }).unwrap();
    let before = c.to_snapshot();
    let missing = PhotoId(9_999);
    // the photo goes, then its stack, then an op fails: putting the stack back needs the photo, which comes later
    let torn = |ops: Vec<Op>| Op::Batch { ops: vec![Op::RemovePhoto { id: ids[0] }, Op::RemoveStack { id: stack }].into_iter().chain(ops).collect() };
    let fail = Op::SetRating { id: missing, rating: 1 };

    let revision = c.revision;
    let e = c.apply(torn(vec![fail.clone()])).unwrap_err();
    assert_eq!(c.revision, revision + 1, "the catalog changed, so what is derived from its revision is out of date");
    assert_eq!(c.touched_since(revision), None, "and nothing is said of what changed");
    let CatalogError::PartlyApplied { cause, remaining } = e else { panic!("expected a partly applied batch, got {e:?}") };
    assert_eq!(*cause, CatalogError::NoPhoto(missing));
    assert_ne!(c.to_snapshot(), before, "the rollback went only part of the way");
    // what is left finishes the rollback
    c.apply(*remaining).unwrap();
    assert_eq!(c.to_snapshot(), before);

    // a batch in a batch: what the inner one could not take back is taken back by the outer one's rollback, when it can
    let nested = Op::Batch { ops: vec![Op::SetRating { id: ids[1], rating: 5 }, torn(vec![fail.clone()])] };
    assert_eq!(c.apply(nested), Err(CatalogError::NoPhoto(missing)));
    assert_eq!(c.to_snapshot(), before);

    // an op that fails plainly is not partly applied, and leaves nothing for the next op to hand out
    assert_eq!(c.apply(fail), Err(CatalogError::NoPhoto(missing)));
    assert_eq!(c.to_snapshot(), before);
}

/// A batch that succeeded inside a batch that fails is taken back by its inverse, which is a batch too. When that inverse
/// cannot go through as a whole (the stack is put back before the photo it holds), its ops are taken back one by one,
/// so that what is handed out for a retry is only what still has to be done and the retry can finish.
#[test]
fn the_inverse_of_a_nested_batch_is_taken_back_op_by_op() {
    let mut c = Catalog::default();
    let mut ids = Vec::new();
    for name in ["a.jpg", "b.jpg"] {
        let id = c.alloc_photo_id();
        let photo = Photo::new(id, Source::File { path: format!("/p/{name}") }, name, "JPEG", 60, 40, "2026-01-01T10:00:00");
        c.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        ids.push(id);
    }
    let stack = c.alloc_stack_id();
    c.apply(Op::AddStack { stack: Stack { id: stack, photos: ids.clone(), collapsed: false } }).unwrap();
    let before = c.to_snapshot();
    let missing = PhotoId(9_999);
    // the inner batch goes through (the photo goes, then its stack); the outer one fails after it
    let inner = Op::Batch { ops: vec![Op::RemovePhoto { id: ids[0] }, Op::RemoveStack { id: stack }] };
    let outer = Op::Batch { ops: vec![inner, Op::SetRating { id: missing, rating: 1 }] };
    let e = c.apply(outer).unwrap_err();
    let CatalogError::PartlyApplied { cause, remaining } = e else { panic!("expected a partly applied batch, got {e:?}") };
    assert_eq!(*cause, CatalogError::NoPhoto(missing));
    assert!(c.photo(ids[0]).is_some(), "the photo came back: only what could not yet be done is left");
    let Op::Batch { ops: left } = remaining.as_ref() else { panic!("a batch of what is left") };
    assert!(matches!(left.as_slice(), [Op::AddStack { .. }]), "just the stack, on its own: {left:?}");
    // what is left finishes the rollback
    c.apply(*remaining).unwrap();
    assert_eq!(c.to_snapshot(), before);
}

/// A batch that was only partly taken back is logged as it was and leaves the same changes when the log is replayed: the
/// replay counts it and goes on with the records after it (the journal's open does the same).
#[test]
fn replaying_a_log_goes_on_after_a_partly_applied_batch() {
    let mut c = Catalog::default();
    let mut ids = Vec::new();
    for name in ["a.jpg", "b.jpg"] {
        let id = c.alloc_photo_id();
        let photo = Photo::new(id, Source::File { path: format!("/p/{name}") }, name, "JPEG", 60, 40, "2026-01-01T10:00:00");
        c.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        ids.push(id);
    }
    let stack = c.alloc_stack_id();
    c.apply(Op::AddStack { stack: Stack { id: stack, photos: ids.clone(), collapsed: false } }).unwrap();
    let start = c.clone();
    // the photo goes, then its stack, then an op fails: putting the stack back needs the photo, which comes later
    let torn =
        Op::Batch { ops: vec![Op::RemovePhoto { id: ids[0] }, Op::RemoveStack { id: stack }, Op::SetRating { id: PhotoId(9_999), rating: 1 }] };
    let rate = Op::SetRating { id: ids[1], rating: 4 };
    assert!(matches!(c.apply(torn.clone()), Err(CatalogError::PartlyApplied { .. })));
    c.apply(rate.clone()).unwrap();

    let log = format!("{}{}", Catalog::op_to_log_line(&torn), Catalog::op_to_log_line(&rate));
    let mut replayed = start;
    assert_eq!(replayed.replay(&log).unwrap(), 2, "both records were replayed");
    assert_eq!(replayed.to_snapshot(), c.to_snapshot(), "the log gives what the session had");

    // an op that fails plainly still stops the replay
    let bad = Op::SetRating { id: PhotoId(9_999), rating: 1 };
    assert_eq!(replayed.replay(&Catalog::op_to_log_line(&bad)), Err(CatalogError::NoPhoto(PhotoId(9_999))));
}

/// `Photo::embedded_lens` is boxed to keep photo records small; the box doesn't change the serialized form:
/// a photo written with the lens reads back with it, and its JSON is the bare lens, as before the box.
#[test]
fn boxed_embedded_lens_serializes_like_the_bare_lens() {
    let lens = lightcraft_develop::EmbeddedLens { warp: Some(Default::default()), vignette: None, stages: Default::default(), ..Default::default() };
    let mut p = Photo::new(PhotoId(1), Source::File { path: "/x.dng".into() }, "x.dng", "DNG", 4000, 3000, "2026-10-06T00:00:00");
    p.embedded_lens = Some(Box::new(lens));
    let json = serde_json::to_value(&p).unwrap();
    assert_eq!(json["embedded_lens"], serde_json::to_value(lens).unwrap());
    let back: Photo = serde_json::from_value(json).unwrap();
    assert_eq!(back.embedded_lens.as_deref(), Some(&lens));
    p.embedded_lens = None;
    assert!(serde_json::to_value(&p).unwrap().get("embedded_lens").is_none(), "no lens, no field");
}

/// A Lightroom made in another language names its default colour labels in that language and keeps
/// those names in its catalog and sidecars (`Rot`, `Rouge`, `Roja`, `Rossa`), so they stand for the
/// colours too; a custom name still comes first, and a name no table has stays no label.
#[test]
fn lightroom_default_label_names_in_other_languages_stand_for_their_colours() {
    let mut c = Catalog::new();
    for (name, label) in [
        ("Rot", ColorLabel::Red),
        ("Jaune", ColorLabel::Yellow),
        ("Grün", ColorLabel::Green),
        ("Azul", ColorLabel::Blue),
        ("Púrpura", ColorLabel::Purple),
        ("Rossa", ColorLabel::Red),
        ("gialla", ColorLabel::Yellow),
        ("VIOLET", ColorLabel::Purple),
    ] {
        assert_eq!(c.label_from_name(name), Some(label), "{name}");
    }
    assert_eq!(c.label_from_name("Orange"), None);
    c.apply(Op::SetLabelName { label: ColorLabel::Blue, name: Some("Rot".into()) }).unwrap();
    assert_eq!(c.label_from_name("Rot"), Some(ColorLabel::Blue), "a custom name comes first");
}

/// A rule the check accepts with a Lightroom label name (`label is Rot`) picks the photos with that
/// colour, and `isNot` leaves them out, as with the English name.
#[test]
fn a_label_rule_with_a_lightroom_name_matches_its_colour() {
    let mut c = Catalog::new();
    let mut add = |label: Option<ColorLabel>| {
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::Demo { scene: 1 }, "p.jpg", "JPEG", 6000, 4000, "2026-09-30T10:00:00");
        p.label = label;
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    let red = add(Some(ColorLabel::Red));
    let blue = add(Some(ColorLabel::Blue));
    let none = add(None);
    let matched = |c: &Catalog, op: &str| {
        let rules: RuleSet = serde_json::from_value(serde_json::json!({"rules": [{"field": "label", "op": op, "value": "Rot"}]})).unwrap();
        assert!(rules.check(c).is_empty(), "{:?}", rules.check(c));
        c.photos().filter(|p| rules.matches(p, c)).map(|p| p.id).collect::<Vec<_>>()
    };
    assert_eq!(matched(&c, "is"), vec![red]);
    assert_eq!(matched(&c, "isNot"), vec![blue, none]);
}

/// `contains_lowered` answers as lower-casing the haystack and searching for a lower-cased needle does, for ASCII and other text.
#[test]
fn contains_lowered_matches_lowercase_contains() {
    use crate::query::contains_lowered;
    fn reference(hay: &str, needle: &str) -> bool {
        hay.to_lowercase().contains(&needle.to_lowercase())
    }
    let pairs = [
        ("Canon EOS R5", "eos"),
        ("Canon EOS R5", "EOS r"),
        ("Canon", "canonx"),
        ("abc", ""),
        ("", ""),
        ("", "a"),
        ("IMG_0001.CR3", "img_0001"),
        ("\u{212A}ODAK", "kodak"),
        ("Kodak", "\u{212A}od"),
        ("İSTANBUL.jpg", "i̇stanbul"),
        ("STRAẞE", "straße"),
        ("Ärger", "ÄR"),
    ];
    for (hay, needle) in pairs {
        assert_eq!(contains_lowered(hay, &needle.to_lowercase()), reference(hay, needle), "{hay:?} / {needle:?}");
    }
    assert!(contains_lowered("Canon EOS R5", "eos"));
    assert!(!contains_lowered("Canon", "canonx"));
    assert!(contains_lowered("abc", ""));
    assert!(contains_lowered("\u{212A}ODAK", "kodak"));
}

#[test]
fn photos_after_walks_the_library_in_id_order_from_where_it_stopped() {
    let mut c = Catalog::default();
    let ids: Vec<PhotoId> = (0..5)
        .map(|i| {
            let id = c.alloc_photo_id();
            c.apply(Op::AddPhoto {
                photo: Box::new(Photo::new(id, Source::File { path: format!("/p/{i}.jpg") }, "n.jpg", "JPEG", 60, 40, "2026-01-01T10:00:00")),
            })
            .unwrap();
            id
        })
        .collect();
    let of = |after: Option<PhotoId>| c.photos_after(after).map(|p| p.id).collect::<Vec<_>>();
    assert_eq!(of(None), ids);
    assert_eq!(of(Some(ids[1])), ids[2..].to_vec(), "after the photo, not from it");
    assert_eq!(of(Some(ids[4])), vec![]);
    assert_eq!(of(Some(PhotoId(99))), vec![]);
}

/// Each deletion keeps its own date: undo and redo bring back the one that was there, and only a new deletion
/// after a restore gets a new one.
#[test]
fn a_deletion_date_follows_its_deletion_through_undo_redo_and_restore() {
    let mut c = Catalog::new();
    let id = photo(&mut c, "a.jpg", "2026-01-01T00:00:00");
    let date = |c: &Catalog| c.photo(id).unwrap().deleted_at.clone();
    let delete = c.delete_op(id, "2026-03-01T10:00:00");
    let undelete = c.apply(delete).unwrap();
    let first = date(&c);
    assert!(first.is_some());
    // deleting what is already there is no new deletion
    let again = c.delete_op(id, "2026-03-02T10:00:00");
    c.apply(again).unwrap();
    assert_eq!(date(&c), first);

    let redo = c.apply(undelete).unwrap();
    assert_eq!(date(&c), None, "undone: not in Recently Deleted, so no date");
    c.apply(redo).unwrap();
    assert_eq!(date(&c), first, "redone: the same deletion");

    let restored = c.apply(Op::SetDeleted { id, deleted: false, deleted_at: None }).unwrap();
    assert_eq!(date(&c), None);
    c.apply(restored).unwrap();
    assert_eq!(date(&c), first, "undoing a restore brings its date back");

    c.apply(Op::SetDeleted { id, deleted: false, deleted_at: None }).unwrap();
    let later = c.delete_op(id, "2026-03-03T10:00:00");
    c.apply(later).unwrap();
    assert!(date(&c) > first);
}

/// An older build deletes a photo again with no date; replaying that leaves the date already recorded.
#[test]
fn an_undated_deletion_of_a_deleted_photo_keeps_its_date() {
    let mut c = Catalog::new();
    let id = photo(&mut c, "a.jpg", "2026-01-01T00:00:00");
    let delete = c.delete_op(id, "2026-03-01T10:00:00");
    c.apply(delete).unwrap();
    let first = c.photo(id).unwrap().deleted_at.clone();
    assert!(first.is_some());
    let undo = c.apply(Op::SetDeleted { id, deleted: true, deleted_at: None }).unwrap();
    assert_eq!(c.photo(id).unwrap().deleted_at, first);
    // its inverse puts the same date back
    c.apply(undo).unwrap();
    assert!(c.photo(id).unwrap().deleted);
    assert_eq!(c.photo(id).unwrap().deleted_at, first);
    // a photo that was not deleted still takes the op's date, or none
    c.apply(Op::SetDeleted { id, deleted: false, deleted_at: None }).unwrap();
    c.apply(Op::SetDeleted { id, deleted: true, deleted_at: None }).unwrap();
    assert_eq!(c.photo(id).unwrap().deleted_at, None);
}

/// A dated deletion of a photo that is deleted with no date is undone to that state, and redone to the date.
#[test]
fn dating_an_undated_deleted_photo_is_undone_to_no_date() {
    let mut c = Catalog::new();
    let id = photo(&mut c, "a.jpg", "2026-01-01T00:00:00");
    c.apply(Op::SetDeleted { id, deleted: true, deleted_at: None }).unwrap();
    let state = |c: &Catalog| (c.photo(id).unwrap().deleted, c.photo(id).unwrap().deleted_at.clone());
    let dated = Some("2026-03-01T10:00:00".to_string());
    let undo = c.apply(Op::SetDeleted { id, deleted: true, deleted_at: dated.clone() }).unwrap();
    assert_eq!(state(&c), (true, dated.clone()));
    let redo = c.apply(undo).unwrap();
    assert_eq!(state(&c), (true, None));
    let undo = c.apply(redo).unwrap();
    assert_eq!(state(&c), (true, dated));
    c.apply(undo).unwrap();
    assert_eq!(state(&c), (true, None));
}

#[test]
fn delete_date_order_puts_the_latest_deletion_first_and_undated_ones_last() {
    let mut c = Catalog::new();
    // captured (and named) in the reverse of the order they are deleted in
    let undated = photo(&mut c, "a.jpg", "2026-01-04T00:00:00");
    let older = photo(&mut c, "b.jpg", "2026-01-03T00:00:00");
    let newer = photo(&mut c, "c.jpg", "2026-01-02T00:00:00");
    let undated_too = photo(&mut c, "d.jpg", "2026-01-01T00:00:00");
    for id in [undated, undated_too] {
        c.apply(Op::SetDeleted { id, deleted: true, deleted_at: None }).unwrap();
    }
    for (id, at) in [(older, "2026-03-01T10:00:00"), (newer, "2026-03-02T10:00:00")] {
        let op = c.delete_op(id, at);
        c.apply(op).unwrap();
    }
    let order = c.query(&Filter { deleted: true, ..Default::default() }, &Sort { key: SortKey::DeleteDate, ascending: false, ..Default::default() });
    // the undated ones among themselves go by capture date
    assert_eq!(order, vec![newer, older, undated, undated_too]);
}
