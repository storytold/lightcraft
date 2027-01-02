//! Lens profiles stay per lens. Presets, Copy / Paste and Sync carry "Enable Lens Corrections" and
//! its amounts, never a profile: each photo keeps the one found for its own lens. And photos imported before the lens
//! database was there get their profile when it arrives (`cmd::lens_refresh`).

use std::sync::Arc;

use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use lightcraft_develop::{EmbeddedLens, EmbeddedWarp, LensSource};
use serde_json::json;

use crate::Session;

fn lens(k: f64) -> EmbeddedLens {
    EmbeddedLens {
        warp: Some(EmbeddedWarp { planes: [[1.0, k, 0.0, 0.0, 0.0, 0.0]; 3], radius: 0.6, ..Default::default() }),
        source: LensSource::Database,
        ..Default::default()
    }
}

fn lens_of(s: &Session, id: PhotoId) -> Option<EmbeddedLens> {
    s.catalog.photo(id).and_then(|p| p.embedded_lens.as_deref().copied())
}

/// Two demo photos "taken with different lenses".
fn two_lenses() -> (Session, PhotoId, PhotoId) {
    let mut s = Session::with_demo();
    let ids: Vec<PhotoId> = s.visible().iter().copied().take(2).collect();
    let (a, b) = (ids[0], ids[1]);
    s.catalog.apply(Op::SetEmbeddedLens { id: a, lens: Some(Box::new(lens(-0.05))) }).unwrap();
    s.catalog.apply(Op::SetEmbeddedLens { id: b, lens: Some(Box::new(lens(0.03))) }).unwrap();
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"optics": {"lens_profile": true}}, "label": "Lens Corrections"})).unwrap();
    s.execute("develop.set", &json!({"values": {"optics.profileDistortion": 60}})).unwrap();
    (s, a, b)
}

fn carried(s: &Session, id: PhotoId) {
    let d = s.develop_of(id).unwrap();
    assert!(d.optics.lens_profile, "the switch travels");
    assert_eq!(d.optics.profile_distortion, 60.0, "the amount travels");
}

#[test]
fn copy_paste_carries_the_switch_and_amounts_never_the_profile() {
    let (mut s, a, b) = two_lenses();
    s.execute("develop.copy", &json!({})).unwrap();
    s.execute("develop.paste", &json!({"ids": [b.0]})).unwrap();
    carried(&s, b);
    assert_eq!(lens_of(&s, b), Some(lens(0.03)), "b keeps its own lens's profile");
    assert_eq!(lens_of(&s, a), Some(lens(-0.05)));
}

#[test]
fn sync_and_presets_keep_each_photos_own_profile() {
    let (mut s, a, b) = two_lenses();
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    s.execute("develop.sync", &json!({})).unwrap();
    carried(&s, b);
    assert_eq!(lens_of(&s, b), Some(lens(0.03)));
    // a preset made on a's settings, applied to b
    let pid = s.execute("preset.create", &json!({"name": "Optics", "groups": ["optics"]})).unwrap()["id"].as_str().unwrap().to_string();
    s.execute("library.select", &json!({"ids": [b.0]})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"optics": {"lens_profile": false}}, "label": "Lens Corrections"})).unwrap();
    s.execute("preset.apply", &json!({"id": pid})).unwrap();
    carried(&s, b);
    assert_eq!(lens_of(&s, b), Some(lens(0.03)), "a preset never brings another lens's profile");
    assert_eq!(lens_of(&s, a), Some(lens(-0.05)));
}

/// A batch of results gives each probed photo's profile to that photo and to its own virtual copies, never to the
/// copies of a photo that wasn't probed.
#[test]
fn each_result_reaches_its_photos_virtual_copies_and_no_others() {
    let mut s = Session::new();
    for p in [raw(1, "50mm F1.8", false), raw(2, "50mm F1.8", false), raw(3, "50mm F1.8", false)] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    for (id, of) in [(11, 1), (12, 1), (21, 2), (31, 3)] {
        let mut copy = raw(id, "50mm F1.8", false);
        copy.copy_of = Some(PhotoId(of));
        copy.source = s.catalog.photo(PhotoId(of)).unwrap().source.clone();
        s.catalog.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();
    }
    let probed = [1, 2].map(|id| {
        let m = crate::cmd::lens_refresh::Missing {
            id: PhotoId(id),
            path: format!("/photos/{id}.cr3"),
            checked: String::new(),
            lookup: String::new(),
            complete_only: false,
            verify_panorama: false,
            replacement: false,
            automatic: false,
        };
        (m, Ok(crate::media::ProbeInfo { embedded_lens: Some(lens(-0.01)), ..Default::default() }))
    });
    let mut found = crate::cmd::lens_refresh::apply(&mut s, probed.into()).unwrap();
    found.sort();
    assert_eq!(found, [1, 2, 11, 12, 21].map(PhotoId), "each probed photo and its own copies");
    for id in [1, 2, 11, 12, 21] {
        assert!(s.catalog.photo(PhotoId(id)).unwrap().embedded_lens.is_some(), "photo {id} gets the profile");
    }
    for id in [3, 31] {
        assert!(s.catalog.photo(PhotoId(id)).unwrap().embedded_lens.is_none(), "photo {id} wasn't probed: unchanged");
    }
}

/// A raw in a library folder, as an older import left it: no lens data.
fn raw(id: u64, lens_name: &str, edited: bool) -> Photo {
    let mut p =
        Photo::new(PhotoId(id), Source::File { path: format!("/photos/{id}.cr3") }, &format!("{id}.cr3"), "CR3", 600, 400, "2026-10-01T00:00:00");
    p.kind = MediaKind::Raw;
    p.meta.camera = "Testcam TC-1".into();
    p.meta.lens = lens_name.into();
    if edited {
        let mut d = (*p.develop).clone();
        d.light.exposure = 0.5;
        p.develop = Arc::new(d);
        p.edited = Some("2026-10-02T00:00:00".into());
    }
    p
}

const DB: &str = r#"<lensdatabase>
  <camera><maker>Testcam</maker><model>TC-1</model><mount>T</mount><cropfactor>1</cropfactor></camera>
  <lens><maker>Testcam</maker><model>Testcam 50mm f/1.8</model><mount>T</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="50" k1="-0.01" /></calibration></lens></lensdatabase>"#;

fn panorama_dng(flag: &str) -> Vec<u8> {
    let packet = format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:aux="http://ns.adobe.com/exif/1.0/aux/" aux:IsMergedPanorama="{flag}"/></rdf:RDF></x:xmpmeta>"#
    );
    crate::tests_xmp::synthetic_dng_with(Some(&packet), Default::default())
}

#[test]
fn a_new_panorama_explains_the_missing_profile_before_any_sweep() {
    use crate::cmd::lens_refresh::{NoProfile, no_profile_reason};

    let dir = temp_dir("merged-panorama");
    let path = dir.join("unnamed.dng");
    std::fs::write(&path, panorama_dng("True")).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let imported = s.catalog.photos().next().unwrap();
    assert_eq!(no_profile_reason(imported), Some(NoProfile::MergedPanorama));
    let id = imported.id;
    std::fs::write(&path, panorama_dng("False")).unwrap();
    s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
    let single = s.catalog.photo(id).unwrap();
    assert!(matches!(no_profile_reason(single), Some(NoProfile::NoLens | NoProfile::NotFound(_))), "the replacement clears the panorama reason");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn failed_incomplete_or_stale_panorama_reads_leave_the_correction_retryable() {
    use crate::cmd::lens_refresh::{apply, missing};
    use crate::media::ProbeInfo;

    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let mut s = Session::new();
    let existing = lens(-0.03);
    let mut p = with_lens(raw(1, "unknown", false), Some(existing), true);
    p.format = "DNG".into();
    p.content_hash = Some("old".into());
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let check = missing(&s.catalog, &db, None, false).pop().unwrap();
    let merged = ProbeInfo { content_hash: Some("old".into()), panorama: Some(true), ..Default::default() };
    for result in [
        Err("offline".into()),
        Ok(ProbeInfo::default()),
        Ok(ProbeInfo { preview_only: Some("preview".into()), ..merged.clone() }),
        Ok(ProbeInfo { sparse_header: true, ..merged.clone() }),
    ] {
        apply(&mut s, vec![(check.clone(), result)]).unwrap();
        assert_eq!(missing(&s.catalog, &db, None, false).as_slice(), std::slice::from_ref(&check));
        assert_eq!(lens_of(&s, PhotoId(1)), Some(existing));
    }
    let newer = lens(-0.05);
    s.catalog.apply(Op::SetEmbeddedLens { id: PhotoId(1), lens: Some(Box::new(newer)) }).unwrap();
    apply(&mut s, vec![(check, Ok(merged.clone()))]).unwrap();
    assert_eq!(lens_of(&s, PhotoId(1)), Some(newer));
    assert_eq!(missing(&s.catalog, &db, None, false).len(), 1, "the superseded read didn't certify the new profile");
    // No later read of another file than the record can certify it.
    let check = missing(&s.catalog, &db, None, false).pop().unwrap();
    apply(&mut s, vec![(check, Ok(ProbeInfo { content_hash: Some("new".into()), ..merged }))]).unwrap();
    assert!(missing(&s.catalog, &db, None, false).is_empty(), "a changed file waits for Reload or relinking");
    assert_eq!(lens_of(&s, PhotoId(1)), Some(newer));
}

#[test]
fn an_ordinary_lookup_of_a_changed_dng_is_remembered_without_a_merge_flag() {
    use crate::cmd::lens_refresh::{NoProfile, apply, missing, no_profile_reason};
    use crate::media::ProbeInfo;

    let db = db_with_shading();
    let warp = lens(-0.01);
    let both = EmbeddedLens { vignette: Some(Default::default()), ..warp };
    for (before, merged) in [(Some(warp), false), (Some(warp), true), (None, false), (None, true)] {
        let mut s = Session::new();
        let mut p = with_lens(raw(1, "50mm F1.8", false), before, before.is_some());
        p.format = "DNG".into();
        p.content_hash = Some("aaaa".into());
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let listed = missing(&s.catalog, &db, None, false);
        assert_eq!(listed.len(), 1);
        let changed =
            ProbeInfo { content_hash: Some("bbbb".into()), panorama: Some(merged), embedded_lens: (!merged).then_some(both), ..Default::default() };
        apply(&mut s, listed.into_iter().map(|m| (m, Ok(changed.clone()))).collect()).unwrap();
        // A working profile stays; a photo without one takes what a single frame gives.
        assert_eq!(lens_of(&s, PhotoId(1)), before.or((!merged).then_some(both)));
        assert!(missing(&s.catalog, &db, None, false).is_empty(), "the next sweep doesn't read the file again");
        let p = s.catalog.photo(PhotoId(1)).unwrap();
        assert!(!p.lens_checked.is_empty());
        assert_ne!(no_profile_reason(p), Some(NoProfile::MergedPanorama), "another file's flag says nothing about this record");
    }
}

#[test]
fn a_replacement_of_a_changed_merged_dng_settles_without_a_merge_flag() {
    use crate::cmd::lens_refresh::{NoProfile, Plan, no_profile_reason};
    use crate::media::ProbeInfo;

    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let id = PhotoId(1);
    // The desktop's queued sweep, and `all: true` by id.
    for ids in [None, Some(&[id][..])] {
        let mut s = Session::new();
        let mut p = with_lens(raw(1, "50mm F1.8", false), Some(lens(-0.01)), true);
        p.format = "DNG".into();
        p.content_hash = Some("aaaa".into());
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let mut plan = Plan::new(&mut s, &db, ids, true).unwrap();
        let item = plan.next_batch().pop().unwrap();
        assert!(item.replacement);
        let changed = ProbeInfo { content_hash: Some("bbbb".into()), panorama: Some(true), ..Default::default() };
        plan.apply(&mut s, vec![(item, Ok(changed))]).unwrap();
        assert_eq!(lens_of(&s, id), None);
        assert!(Plan::new(&mut s, &db, None, false).unwrap().is_empty(), "the next open doesn't read the file again");
        assert_ne!(no_profile_reason(s.catalog.photo(id).unwrap()), Some(NoProfile::MergedPanorama));
    }
}

#[test]
fn an_explicit_merged_lookup_leaves_a_copys_database_profile_to_the_sweep() {
    use crate::cmd::lens_refresh::{apply, missing};
    use crate::media::ProbeInfo;

    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let (id, copy_id) = (PhotoId(1), PhotoId(2));
    let mut s = Session::new();
    let mut root = raw(1, "50mm F1.8", false);
    root.format = "DNG".into();
    let mut copy = with_lens(root.clone(), Some(lens(-0.01)), true);
    copy.id = copy_id;
    copy.copy_of = Some(id);
    for p in [root, copy] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let merged = ProbeInfo { panorama: Some(true), ..Default::default() };
    let item = missing(&s.catalog, &db, Some(&[id]), false).pop().unwrap();
    apply(&mut s, vec![(item, Ok(merged.clone()))]).unwrap();
    assert_eq!(lens_of(&s, copy_id), Some(lens(-0.01)), "a lookup by id removes no correction");
    let item = missing(&s.catalog, &db, None, false).pop().expect("the copy still needs its merge check");
    apply(&mut s, vec![(item, Ok(merged))]).unwrap();
    assert_eq!(lens_of(&s, copy_id), None);
    assert!(missing(&s.catalog, &db, None, false).is_empty());
}

#[test]
fn a_late_metadata_update_drops_the_miss_but_keeps_the_verified_panorama() {
    use crate::cmd::convert::superseded_read_ops;
    use crate::media::ProbeInfo;

    let mut s = Session::new();
    let mut p = raw(1, "", false);
    p.format = "DNG".into();
    p.content_hash = Some("same".into());
    p.lens_checked = "merged-dng:replacement-pending:queued|old".into();
    let id = p.id;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let mut probe = ProbeInfo { content_hash: Some("same".into()), ..Default::default() };
    probe.meta.lens = "50mm F1.8".into();
    let mut ops = Vec::new();
    let mut changed = Vec::new();
    superseded_read_ops(&s.catalog, &probe, &mut ops, &mut changed, &[id], |_| true, true);
    s.catalog.apply(Op::Batch { ops }).unwrap();
    let p = s.catalog.photo(id).unwrap();
    assert_eq!(p.meta.lens, "50mm F1.8");
    assert_eq!(p.lens_checked, "merged-dng:replacement-pending:queued");
}

#[test]
fn relinked_panorama_copies_share_a_probe_only_for_their_own_file() {
    use crate::cmd::lens_refresh::{NoProfile, apply, missing, no_profile_reason};

    let mut s = Session::new();
    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    for n in 1..=3 {
        let mut p = with_lens(raw(n, "old lens", false), Some(lens(-0.01)), true);
        p.format = "DNG".into();
        if n != 1 {
            p.copy_of = Some(PhotoId(1));
            p.source = Source::File { path: "/photos/relinked.dng".into() };
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let jobs = missing(&s.catalog, &db, None, false);
    assert_eq!(jobs.len(), 2);
    // Deliver one probe per batch. The first stamp changes the family,
    // but the probe of the other file must still be current.
    for item in jobs {
        let merged = item.path == "/photos/relinked.dng";
        let info = crate::media::ProbeInfo { panorama: Some(merged), ..Default::default() };
        apply(&mut s, vec![(item, Ok(info))]).unwrap();
    }
    assert!(lens_of(&s, PhotoId(1)).is_some());
    for id in [PhotoId(2), PhotoId(3)] {
        assert_eq!(no_profile_reason(s.catalog.photo(id).unwrap()), Some(NoProfile::MergedPanorama));
    }
    assert!(missing(&s.catalog, &db, None, false).is_empty());
}

#[test]
fn a_full_explicit_panorama_read_finishes_only_the_matching_replacement() {
    use crate::cmd::lens_refresh::{NoProfile, Plan, no_profile_reason};
    use crate::media::ProbeInfo;

    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let mut s = Session::new();
    let id = PhotoId(1);
    let mut p = raw(1, "50mm F1.8", false);
    p.format = "DNG".into();
    p.source = Source::File { path: "/photos/merged.dng".into() };
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let mut read = Plan::new(&mut s, &db, Some(&[id]), false).unwrap();
    let stamp = read.next_batch().pop().unwrap().checked;
    for pending in ["other", stamp.as_str()] {
        s.catalog.apply(Op::SetLensChecked { id, checked: format!("replacement-pending:{pending}") }).unwrap();
        let mut read = Plan::new(&mut s, &db, Some(&[id]), false).unwrap();
        let item = read.next_batch().pop().unwrap();
        assert!(!item.replacement);
        read.apply(&mut s, vec![(item, Ok(ProbeInfo { panorama: Some(true), ..Default::default() }))]).unwrap();
        let p = s.catalog.photo(id).unwrap();
        assert_eq!(no_profile_reason(p), Some(NoProfile::MergedPanorama));
        assert_eq!(p.lens_checked.contains("replacement-pending:"), pending != stamp);
    }
}

#[test]
fn a_merged_probe_applies_a_file_profile_without_falling_back_to_the_database() {
    use crate::cmd::lens_refresh::{NoProfile, Plan, no_profile_reason};
    use crate::media::ProbeInfo;

    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let id = PhotoId(1);
    for source in [LensSource::File, LensSource::Database] {
        let mut s = Session::new();
        let mut p = raw(1, "50mm F1.8", false);
        p.format = "DNG".into();
        p.source = Source::File { path: "/photos/merged.dng".into() };
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let mut read = Plan::new(&mut s, &db, Some(&[id]), false).unwrap();
        let item = read.next_batch().pop().unwrap();
        let lens = EmbeddedLens { source, ..lens(-0.01) };
        let probe = ProbeInfo { panorama: Some(true), embedded_lens: Some(lens), ..Default::default() };
        let found = read.apply(&mut s, vec![(item, Ok(probe))]).unwrap();
        if source == LensSource::File {
            assert_eq!(found, vec![id]);
            assert_eq!(lens_of(&s, id), Some(lens));
        } else {
            assert!(found.is_empty());
            assert_eq!(no_profile_reason(s.catalog.photo(id).unwrap()), Some(NoProfile::MergedPanorama));
        }
    }
}

#[test]
fn an_explicit_merged_probe_keeps_the_root_queued_when_a_copy_has_other_bytes() {
    use crate::cmd::lens_refresh::{NoProfile, Plan, no_profile_reason};
    use crate::media::ProbeInfo;

    let mut s = Session::new();
    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let id = PhotoId(1);
    let mut root = raw(1, "50mm F1.8", false);
    root.format = "DNG".into();
    root.source = Source::File { path: "/photos/merged.dng".into() };
    root.content_hash = Some("current".into());
    let mut copy = with_lens(root.clone(), Some(lens(-0.01)), true);
    copy.id = PhotoId(2);
    copy.copy_of = Some(id);
    copy.content_hash = Some("previous".into());
    for p in [root, copy] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let mut queued = Plan::new(&mut s, &db, None, true).unwrap();
    let item = queued.next_batch().pop().unwrap();
    assert_eq!(item.id, id);
    assert!(item.replacement);
    let mut read = Plan::new(&mut s, &db, Some(&[id]), false).unwrap();
    let ordinary = read.next_batch().pop().unwrap();
    assert!(!ordinary.replacement);
    let probe = ProbeInfo { content_hash: Some("current".into()), panorama: Some(true), ..Default::default() };
    read.apply(&mut s, vec![(ordinary, Ok(probe))]).unwrap();
    assert_eq!(no_profile_reason(s.catalog.photo(id).unwrap()), Some(NoProfile::MergedPanorama));
    assert!(lens_of(&s, PhotoId(2)).is_some());
    let mut resume = Plan::new(&mut s, &db, None, false).unwrap();
    assert!(resume.next_batch().iter().any(|job| job.id == id && job.replacement), "the copy still needs its own valid read");
}

#[test]
fn the_first_sweep_repairs_merged_dngs_once_and_remembers_single_frames_across_reopen() {
    use crate::cmd::lens_refresh::{NoProfile, Plan, missing, no_profile_reason};
    use crate::library::LibraryStores;
    use lightcraft_catalog::{Journal, MemStore};

    let store = MemStore::new();
    let (mut journal, mut catalog, _) = Journal::open(Box::new(store.clone())).unwrap();
    let complete = EmbeddedLens { vignette: Some(Default::default()), ..lens(-0.01) };
    let mut original = with_lens(raw(1, "old lens", true), Some(complete), true);
    original.format = "DNG".into();
    original.source = Source::File { path: "/photos/stitch.dng".into() };
    for n in 1..=5 {
        let mut p = original.clone();
        p.id = PhotoId(n);
        if n == 5 {
            p.source = Source::File { path: "/photos/single.dng".into() };
        } else if n != 1 {
            p.copy_of = Some(original.id);
        }
        if n == 3 || n == 4 {
            let source = if n == 3 { LensSource::File } else { LensSource::Chosen };
            p.embedded_lens = Some(Box::new(EmbeddedLens { source, ..complete }));
        }
        catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    journal.snapshot(&catalog).unwrap();
    let open = || {
        let mut session = Session::new();
        let stores = LibraryStores { dir: "panoramas".into(), catalog: Box::new(store.clone()), files: Box::new(MemStore::new()), on_disk: false };
        session.open_library_in(stores, false).unwrap();
        session
    };
    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let mut s = open();
    let mut plan = Plan::new(&mut s, &db, None, false).unwrap();
    assert_eq!(plan.len(), 2, "one read per file, even with a complete profile and no matching lens");
    let results = plan.next_batch().into_iter().map(|item| {
        let bytes = panorama_dng(if item.id == PhotoId(1) { "True" } else { "False" });
        let probe = crate::files::probe_bytes(&item.path, &bytes).unwrap();
        (item, Ok(probe))
    });
    plan.apply(&mut s, results.collect()).unwrap();
    s.persist().unwrap();
    s.flush_log().unwrap();
    drop(s);

    let mut reopened = open();
    for id in [PhotoId(1), PhotoId(2)] {
        let p = reopened.catalog.photo(id).unwrap();
        assert!(p.embedded_lens.is_none());
        assert_eq!(no_profile_reason(p), Some(NoProfile::MergedPanorama));
        assert_eq!(p.develop, original.develop, "preserve the user's correction settings");
    }
    assert_eq!(lens_of(&reopened, PhotoId(3)).unwrap().source, LensSource::File);
    assert_eq!(lens_of(&reopened, PhotoId(4)).unwrap().source, LensSource::Chosen);
    assert_eq!(lens_of(&reopened, PhotoId(5)), Some(complete), "a normal frame keeps its calibration");
    assert!(missing(&reopened.catalog, &db, None, false).is_empty(), "neither file is opened at every start");
    let replacement = Plan::new(&mut reopened, &db, None, true).unwrap();
    assert_eq!(replacement.len(), 1, "only the normal frame still has a database profile");
    assert_eq!(no_profile_reason(reopened.catalog.photo(PhotoId(1)).unwrap()), Some(NoProfile::MergedPanorama));
    reopened.persist().unwrap();
    reopened.flush_log().unwrap();
    drop(reopened);
    let mut resumed = open();
    let mut queued = Plan::new(&mut resumed, &db, None, false).unwrap();
    assert_eq!(queued.len(), 1);
    assert!(queued.next_batch().iter().any(|item| item.id == PhotoId(5) && item.replacement), "the pending replacement survived the check");
}

/// When the database arrives, the library's raws whose lens it knows get their profile; untouched photos get the
/// correction switched on as import would, edited ones keep their settings; lenses it doesn't know are not probed.
#[test]
fn photos_get_their_profile_when_the_database_arrives() {
    let mut s = Session::new();
    for p in [raw(1, "50mm F1.8", false), raw(2, "50mm F1.8", true), raw(3, "300mm F4", false), raw(4, "", false)] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let listed = crate::cmd::lens_refresh::missing(&s.catalog, &db, None, false);
    assert_eq!(listed.iter().map(|m| m.id.0).collect::<Vec<_>>(), [1, 2], "only lenses the database knows");
    assert_eq!(crate::cmd::lens_refresh::missing(&s.catalog, &db, Some(&[PhotoId(2)]), false).len(), 1, "or only the photos asked for");
    // what the files give when read again
    let results = listed.into_iter().map(|m| (m, Ok(crate::media::ProbeInfo { embedded_lens: Some(lens(-0.01)), ..Default::default() }))).collect();
    let found = crate::cmd::lens_refresh::apply(&mut s, results).unwrap();
    assert_eq!(found, [PhotoId(1), PhotoId(2)]);
    let p = |id: u64| s.catalog.photo(PhotoId(id)).unwrap().clone();
    assert!(p(1).embedded_lens.is_some() && p(1).develop.optics.lens_profile, "untouched: on, as import would");
    assert!(p(2).embedded_lens.is_some() && !p(2).develop.optics.lens_profile, "edited: its settings stay");
    assert!(p(3).embedded_lens.is_none());
    assert!(s.undo.is_empty(), "bookkeeping, not an undo step");
    // the Optics panel's words
    use crate::cmd::lens_refresh::{NoProfile, no_profile_reason};
    let reason = |p: &Photo| no_profile_reason(p).map(|r| r.message());
    assert_eq!(reason(&p(3)).as_deref(), Some("No lens profile found for 300mm F4."));
    assert_eq!(reason(&p(4)).as_deref(), Some("This file names no lens."));
    assert_eq!(no_profile_reason(&p(1)), None);
    // a rendered image (a camera JPEG or HEIF) is never "no profile found for" its lens
    let mut jpeg = (*p(3)).clone();
    (jpeg.kind, jpeg.format) = (lightcraft_catalog::MediaKind::Image, "JPG".into());
    assert_eq!(no_profile_reason(&jpeg), Some(NoProfile::RenderedImage));
    jpeg.format = "HIF".into();
    assert_eq!(no_profile_reason(&jpeg), Some(NoProfile::RenderedImage));
    // a raw whose kind was never probed (`Image`, the default: an offline SRW from a Lightroom catalog) is not
    let mut unprobed = (*p(3)).clone();
    (unprobed.kind, unprobed.format) = (lightcraft_catalog::MediaKind::Image, "SRW".into());
    assert_eq!(no_profile_reason(&unprobed), Some(NoProfile::NotFound("300mm F4".into())));
    // a raw shown from its embedded preview, and a video, have reasons of their own
    let mut preview_only = (*p(3)).clone();
    preview_only.preview_only = Some("a coding not decoded yet".into());
    assert_eq!(no_profile_reason(&preview_only), Some(NoProfile::PreviewOnly));
    let mut video = (*p(3)).clone();
    video.kind = lightcraft_catalog::MediaKind::Video;
    assert_eq!(no_profile_reason(&video), Some(NoProfile::Video));
    // a result read from a file the photo no longer has (moved meanwhile) is dropped, for its virtual copies too
    let mut copy = raw(5, "300mm F4", false);
    copy.copy_of = Some(PhotoId(3));
    copy.source = p(3).source.clone();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();
    let stale = crate::cmd::lens_refresh::Missing {
        id: PhotoId(3),
        path: "/elsewhere/3.cr3".into(),
        checked: "stale".into(),
        lookup: String::new(),
        complete_only: false,
        verify_panorama: false,
        replacement: false,
        automatic: false,
    };
    let ok = crate::media::ProbeInfo { embedded_lens: Some(lens(-0.01)), ..Default::default() };
    assert!(crate::cmd::lens_refresh::apply(&mut s, vec![(stale, Ok(ok))]).unwrap().is_empty());
    assert!(s.catalog.photo(PhotoId(3)).unwrap().embedded_lens.is_none(), "a stale probe changes nothing");
    assert!(s.catalog.photo(PhotoId(5)).unwrap().embedded_lens.is_none(), "nor the copies");
    assert!(s.catalog.photo(PhotoId(3)).unwrap().lens_checked.is_empty(), "nor is it remembered as looked up");
    // without file access the command says so instead of clearing anything
    assert!(s.execute("library.refreshLensProfiles", &json!({})).is_err());
    assert!(s.execute("library.refreshLensProfiles", &json!({"ids": "x"})).is_err());
}

/// #6010: an explicit lookup can read and update a Local photo.
#[test]
fn a_photo_browsed_under_local_is_looked_up_when_asked_for_by_id() {
    use crate::cmd::lens_refresh::{apply, missing};
    use crate::media::ProbeInfo;

    let mut s = Session::new();
    let mut p = raw(1, "50mm F1.8", false);
    p.local = true;
    let id = p.id;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    for again in [false, true] {
        assert!(missing(&s.catalog, &db, None, again).is_empty(), "library sweeps skip Local photos");
    }
    let listed = missing(&s.catalog, &db, Some(&[id]), false);
    assert_eq!(listed.len(), 1);
    let item = listed.into_iter().next().unwrap();
    apply(&mut s, vec![(item.clone(), Ok(ProbeInfo::default()))]).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().lens_checked, item.checked, "a Local miss is remembered");

    let item = missing(&s.catalog, &db, Some(&[id]), false).pop().expect("an explicit lookup can retry a miss");
    let correction = lens(-0.01);
    let info = ProbeInfo { embedded_lens: Some(correction), ..Default::default() };
    assert_eq!(apply(&mut s, vec![(item, Ok(info))]).unwrap(), [id]);
    assert_eq!(lens_of(&s, id), Some(correction));
    assert!(s.catalog.photo(id).unwrap().lens_checked.is_empty());
}

#[test]
fn an_explicit_local_lookup_drops_a_result_for_old_contents_at_the_same_path() {
    use crate::cmd::{lens_refresh, reload};
    use crate::media::ProbeInfo;

    let mut s = Session::new();
    let mut p = compact(1);
    p.local = true;
    p.content_hash = Some("original bytes".into());
    let id = p.id;
    let mut old = ProbeInfo { content_hash: p.content_hash.clone(), embedded_lens: Some(lens(-0.01)), ..Default::default() };
    old.meta.lens = "Lens from the old file".into();
    let revised =
        ProbeInfo { width: p.width, height: p.height, file_size: p.file_size, content_hash: Some("revised bytes".into()), ..Default::default() };
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();

    let db = compacts();
    let stale = lens_refresh::missing(&s.catalog, &db, Some(&[id]), false).pop().unwrap();
    let items = reload::plan(&mut s, &json!({"ids": [id.0]})).unwrap();
    assert_eq!(reload::apply(&mut s, items, vec![Ok(revised)]).unwrap().reloaded, [id]);
    let fresh = lens_refresh::missing(&s.catalog, &db, Some(&[id]), false).pop().unwrap();
    assert_eq!(stale.path, fresh.path);
    assert_ne!(stale.lookup, fresh.lookup);
    lens_refresh::apply(&mut s, vec![(fresh, Ok(ProbeInfo::default()))]).unwrap();
    let before = s.catalog.photo(id).unwrap().clone();
    assert!(!before.lens_checked.is_empty(), "the current file's miss was recorded");

    assert!(lens_refresh::apply(&mut s, vec![(stale, Ok(old))]).unwrap().is_empty());
    let after = s.catalog.photo(id).unwrap();
    assert_eq!(after.lens_checked, before.lens_checked);
    assert_eq!(after.embedded_lens, before.embedded_lens);
    assert_eq!(after.meta, before.meta);
}

#[test]
fn a_library_sweep_drops_the_result_when_the_photo_returns_to_local() {
    use crate::cmd::lens_refresh::{Plan, missing};
    use crate::media::ProbeInfo;

    let mut s = Session::new();
    let p = compact(1);
    let id = p.id;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let db = compacts();
    let mut plan = Plan::new(&mut s, &db, None, false).unwrap();
    let item = plan.next_batch().pop().unwrap();
    s.catalog.apply(Op::SetLocal { id, local: true }).unwrap();
    let mut info = ProbeInfo { embedded_lens: Some(lens(-0.01)), ..Default::default() };
    info.meta.lens = "Lens read from file".into();
    assert!(plan.apply(&mut s, vec![(item, Ok(info))]).unwrap().is_empty());
    let photo = s.catalog.photo(id).unwrap();
    assert!(photo.embedded_lens.is_none());
    assert!(photo.meta.lens.is_empty());
    assert!(photo.lens_checked.is_empty());
    assert_eq!(missing(&s.catalog, &db, Some(&[id]), false).len(), 1);
}

#[test]
fn cancelling_during_a_batch_keeps_reads_that_started_and_leaves_the_rest_eligible() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

    use crate::cmd::lens_refresh::{Plan, missing, probe_batch};
    use crate::media::{FileProbe, ProbeInfo};

    let mut s = Session::new();
    for id in 1..=32 {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(raw(id, "50mm F1.8", false)) }).unwrap();
    }
    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let mut plan = Plan::new(&mut s, &db, None, false).unwrap();
    let batch = plan.next_batch();
    let attempts = AtomicUsize::new(0);
    let cancel = Arc::new(AtomicBool::new(false));
    let probe: FileProbe = {
        let cancel = cancel.clone();
        Arc::new(move |_| {
            cancel.store(true, Relaxed);
            Ok(ProbeInfo::default())
        })
    };
    let results = probe_batch(&probe, batch, &attempts, &cancel);
    let attempted = attempts.load(Relaxed);
    assert!(attempted > 0 && attempted < results.len(), "cancellation interrupted the batch");
    plan.apply(&mut s, results).unwrap();
    assert_eq!(s.catalog.len() - missing(&s.catalog, &db, None, false).len(), attempted, "only finished reads were remembered");
}

/// Issue #3767: a Nikon DSLR raw names no lens, only its specification, which the catalog keeps as "50.0 mm f/1.8".
/// The database knows that by name (any maker's 50 mm f/1.8 scores), so the library-wide lookup lists the photo; but
/// the file's own lookup takes only a profile named exactly by the specification and finds none. That outcome is
/// remembered: the next start (same database) doesn't read the file again, while a changed database, Enable Lens
/// Corrections (the photo asked for by id) and an agent's `all` still do.
#[test]
fn a_lookup_that_found_nothing_is_not_repeated_until_the_database_changes() {
    use lightcraft_geom::Orientation;
    let spec = [50.0, 50.0, 1.8, 1.8];
    let name = lightcraft_meta::lens_spec_name(spec).unwrap();
    let mut s = Session::new();
    let mut copy = raw(2, &name, false);
    copy.copy_of = Some(PhotoId(1));
    let original = raw(1, &name, false);
    copy.source = original.source.clone();
    for p in [original, copy] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    // the two sides disagree about this photo
    assert!(crate::lens_profiles::profile_name(&db, "Testcam TC-1", &name).is_some(), "known by name: listed");
    let file = lightcraft_meta::Metadata {
        make: Some("Testcam".into()),
        model: Some("TC-1".into()),
        lens_spec: Some(spec),
        focal_length: Some(50.0),
        f_number: Some(1.8),
        ..Default::default()
    };
    let found = crate::lens_profiles::lookup(&db, &file, 600.0, 400.0, Orientation::Normal);
    assert!(found.is_none(), "the file's lookup finds no profile named \"50mm f/1.8\"");
    let ids = |v: &[crate::cmd::lens_refresh::Missing]| v.iter().map(|m| m.id.0).collect::<Vec<_>>();
    let missing = |s: &Session, db: &lightcraft_lensdb::LensDb, only: Option<&[PhotoId]>, again: bool| {
        crate::cmd::lens_refresh::missing(&s.catalog, db, only, again)
    };
    // the first lookup reads it, and finds nothing
    let listed = missing(&s, &db, None, false);
    assert_eq!(ids(&listed), [1]);
    let results = listed.into_iter().map(|m| (m, Ok(crate::media::ProbeInfo { embedded_lens: found, ..Default::default() }))).collect();
    assert!(crate::cmd::lens_refresh::apply(&mut s, results).unwrap().is_empty());
    assert!(s.undo.is_empty(), "bookkeeping, not an undo step");
    // the next start, same database (read again from the same files): not read again
    let same = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    assert!(missing(&s, &same, None, false).is_empty(), "a completed lookup is not repeated");
    // asked for by id (Enable Lens Corrections ticked, on it or its virtual copy), or every photo (`all`): read again
    assert_eq!(ids(&missing(&s, &same, Some(&[PhotoId(1)]), false)), [1]);
    assert_eq!(ids(&missing(&s, &same, Some(&[PhotoId(2)]), false)), [1]);
    assert_eq!(ids(&missing(&s, &same, None, true)), [1]);
    // a replaced database (a recalibrated profile, or the alias that names the specification): listed once more
    let aliased = DB.replace("<model>Testcam 50mm f/1.8</model>", "<model>Testcam 50mm f/1.8</model><model>50mm f/1.8</model>");
    let replaced = lightcraft_lensdb::LensDb::parse(&aliased).unwrap();
    let listed = missing(&s, &replaced, None, false);
    assert_eq!(ids(&listed), [1], "the new database may give a profile");
    let found = crate::lens_profiles::lookup(&replaced, &file, 600.0, 400.0, Orientation::Normal);
    assert!(found.is_some(), "the alias names the specification");
    let results = listed.into_iter().map(|m| (m, Ok(crate::media::ProbeInfo { embedded_lens: found, ..Default::default() }))).collect();
    assert_eq!(crate::cmd::lens_refresh::apply(&mut s, results).unwrap(), [PhotoId(1), PhotoId(2)]);
    assert!(s.catalog.photo(PhotoId(1)).unwrap().lens_checked.is_empty(), "found: nothing to remember");
    // a file that couldn't be read is tried again next time
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw(3, &name, false)) }).unwrap();
    let listed = missing(&s, &db, None, false);
    assert_eq!(ids(&listed), [3]);
    let failed = listed.into_iter().map(|m| (m, Err("the share went away".to_string()))).collect();
    assert!(crate::cmd::lens_refresh::apply(&mut s, failed).unwrap().is_empty());
    assert_eq!(ids(&missing(&s, &db, None, false)), [3], "an unread file is not remembered as looked up");
}

/// A `<compat>` mount added to the database can make a usable profile outrank an unrelated one, so an earlier miss is
/// looked up again (#7747).
#[test]
fn a_new_compatible_mount_retries_an_earlier_miss() {
    use lightcraft_geom::Orientation;
    // the lens for mount U has the exact name, but no crop factor, so it gives no correction
    const MOUNTS: &str = r#"<lensdatabase>
      <mount><name>T</name></mount>
      <camera><maker>Testcam</maker><model>TC-1</model><mount>T</mount><cropfactor>1</cropfactor></camera>
      <lens><maker>Testcam</maker><model>Testcam 50mm f/1.8 DG</model><mount>U</mount>
        <calibration><distortion model="poly3" focal="50" k1="-0.01" /></calibration></lens>
      <lens><maker>Testcam</maker><model>Testcam 50mm f/1.8 DG HSM</model><mount>F</mount><cropfactor>1</cropfactor>
        <calibration><distortion model="poly3" focal="50" k1="-0.01" /></calibration></lens></lensdatabase>"#;
    let name = "50mm f/1.8 DG";
    let before = lightcraft_lensdb::LensDb::parse(MOUNTS).unwrap();
    let after = lightcraft_lensdb::LensDb::parse(&MOUNTS.replace("<name>T</name>", "<name>T</name><compat>F</compat>")).unwrap();
    let file = lightcraft_meta::Metadata {
        make: Some("Testcam".into()),
        model: Some("TC-1".into()),
        lens_model: Some(name.into()),
        focal_length: Some(50.0),
        ..Default::default()
    };
    let found = |db: &lightcraft_lensdb::LensDb| crate::lens_profiles::lookup(db, &file, 600.0, 400.0, Orientation::Normal);
    assert!(found(&before).is_none(), "the unrelated profile wins and is unusable");
    assert!(found(&after).is_some(), "the compatible mount's profile wins");
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(raw(1, name, false)) }).unwrap();
    let listed = crate::cmd::lens_refresh::missing(&s.catalog, &before, None, false);
    assert_eq!(listed.len(), 1);
    let results = listed.into_iter().map(|m| (m, Ok(crate::media::ProbeInfo::default()))).collect();
    crate::cmd::lens_refresh::apply(&mut s, results).unwrap();
    assert!(crate::cmd::lens_refresh::missing(&s.catalog, &before, None, false).is_empty(), "same database: the miss is remembered");
    assert_eq!(crate::cmd::lens_refresh::missing(&s.catalog, &after, None, false).len(), 1, "one new compatible mount: looked up again");
}

/// A probe that fell back to the embedded preview ran no lookup, so it sets no stamp and drops an existing one.
#[test]
fn a_preview_only_result_is_not_remembered_as_a_lookup() {
    let mut s = Session::new();
    for p in [raw(1, "50mm F1.8", false), raw(2, "50mm F1.8", false), raw(3, "50mm F1.8", false)] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    s.catalog.apply(Op::SetLensChecked { id: PhotoId(2), checked: "1:old".into() }).unwrap();
    let miss = |id: u64| crate::cmd::lens_refresh::Missing {
        id: PhotoId(id),
        path: format!("/photos/{id}.cr3"),
        checked: "1:new".into(),
        lookup: String::new(),
        complete_only: false,
        verify_panorama: false,
        replacement: false,
        automatic: false,
    };
    let preview = crate::media::ProbeInfo { preview_only: Some("a raw variant we can't decode yet".into()), ..Default::default() };
    crate::cmd::lens_refresh::apply(&mut s, vec![(miss(1), Ok(preview.clone())), (miss(2), Ok(preview))]).unwrap();
    assert!(s.catalog.photo(PhotoId(1)).unwrap().lens_checked.is_empty(), "preview-only: not stamped");
    assert!(s.catalog.photo(PhotoId(2)).unwrap().lens_checked.is_empty(), "preview-only: an old stamp is dropped");
    // control: a whole-file read that found nothing stamps as before
    crate::cmd::lens_refresh::apply(&mut s, vec![(miss(3), Ok(crate::media::ProbeInfo::default()))]).unwrap();
    assert_eq!(s.catalog.photo(PhotoId(3)).unwrap().lens_checked, "1:new", "a real lookup that found nothing is remembered");
}

fn reload_file_ops(s: &mut Session, id: PhotoId, info: &crate::media::ProbeInfo, ops: &mut Vec<Op>, changed: &mut Vec<PhotoId>) {
    let mut items = crate::cmd::reload::plan(s, &json!({"ids": [id.0]})).unwrap();
    crate::cmd::reload::include_same_file_copies(s, items.iter_mut());
    let item = items.first_mut().unwrap();
    let representative = item.current_representative(s).unwrap();
    assert!(item.read_ops(s, representative, info, ops, changed));
}

/// Reload from Disk (and the preview-only recheck) clears the stamp only when what a lookup reads of the file changed.
#[test]
fn reload_clears_the_lens_miss_stamp_only_when_the_file_changed() {
    let mut s = Session::new();
    let mut copy = raw(2, "50mm F1.8", false);
    copy.copy_of = Some(PhotoId(1));
    copy.source = raw(1, "", false).source;
    for p in [raw(1, "50mm F1.8", false), copy] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    for id in [PhotoId(1), PhotoId(2)] {
        s.catalog.apply(Op::SetLensChecked { id, checked: "1:old".into() }).unwrap();
    }
    let ph = s.catalog.photo(PhotoId(1)).unwrap().clone();
    let same = crate::media::ProbeInfo {
        width: ph.width,
        height: ph.height,
        file_size: ph.file_size,
        content_hash: ph.content_hash.clone(),
        ..Default::default()
    };
    let (mut ops, mut changed) = (Vec::new(), Vec::new());
    reload_file_ops(&mut s, PhotoId(1), &same, &mut ops, &mut changed);
    assert!(ops.is_empty() && changed.is_empty(), "unchanged: nothing to bring up to date");
    let different = crate::media::ProbeInfo { content_hash: Some("the editor saved it again".into()), ..same };
    let (mut ops, mut changed) = (Vec::new(), Vec::new());
    reload_file_ops(&mut s, PhotoId(1), &different, &mut ops, &mut changed);
    assert_eq!(changed, [PhotoId(1), PhotoId(2)], "the photo and its virtual copies");
    for op in ops {
        s.catalog.apply(op).unwrap();
    }
    for id in [PhotoId(1), PhotoId(2)] {
        assert!(s.catalog.photo(id).unwrap().lens_checked.is_empty(), "photo {}: the stamp read the old file", id.0);
    }
}

/// A reload clears the stamp when it fills in camera/lens fields a lookup keys on, even with the file's content unchanged.
#[test]
fn reload_clears_the_lens_miss_stamp_when_lookup_metadata_arrives_without_a_content_change() {
    let mut s = Session::new();
    let mut ph0 = raw(1, "", false);
    ph0.meta.camera = String::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(ph0) }).unwrap();
    s.catalog.apply(Op::SetLensChecked { id: PhotoId(1), checked: "1:old".into() }).unwrap();
    let ph = s.catalog.photo(PhotoId(1)).unwrap().clone();
    let mut info = crate::media::ProbeInfo {
        width: ph.width,
        height: ph.height,
        file_size: ph.file_size,
        content_hash: ph.content_hash.clone(),
        ..Default::default()
    };
    info.meta.camera = "Testcam TC-1".into();
    info.meta.lens = "50mm F1.8".into();
    let (mut ops, mut changed) = (Vec::new(), Vec::new());
    reload_file_ops(&mut s, PhotoId(1), &info, &mut ops, &mut changed);
    assert_eq!(changed, [PhotoId(1)]);
    for op in ops {
        s.catalog.apply(op).unwrap();
    }
    let after = s.catalog.photo(PhotoId(1)).unwrap();
    assert_eq!(after.meta.lens, "50mm F1.8", "the metadata fill landed");
    assert!(after.lens_checked.is_empty(), "the stamp read the photo without its lens metadata");
}

/// A reload of the original that brings the file's lens data clears its virtual copy's stamp too.
#[test]
fn a_reload_that_brings_lens_data_clears_a_virtual_copys_stamp_too() {
    let mut s = Session::new();
    let mut master = raw(1, "50mm F1.8", false);
    master.embedded_lens = Some(Box::new(lens(-0.01)));
    let mut copy = raw(2, "50mm F1.8", false);
    copy.copy_of = Some(PhotoId(1));
    copy.source = master.source.clone();
    for p in [master, copy] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    for id in [PhotoId(1), PhotoId(2)] {
        s.catalog.apply(Op::SetLensChecked { id, checked: "1:old".into() }).unwrap();
    }
    let ph = s.catalog.photo(PhotoId(1)).unwrap().clone();
    let info = crate::media::ProbeInfo {
        width: ph.width,
        height: ph.height,
        file_size: ph.file_size,
        content_hash: ph.content_hash.clone(),
        embedded_lens: Some(lens(-0.01)),
        ..Default::default()
    };
    let (mut ops, mut changed) = (Vec::new(), Vec::new());
    reload_file_ops(&mut s, PhotoId(1), &info, &mut ops, &mut changed);
    for op in ops {
        s.catalog.apply(op).unwrap();
    }
    assert!(s.catalog.photo(PhotoId(2)).unwrap().embedded_lens.is_some(), "the copy received the file's lens data");
    // (the original already had the lens data: losing its stamp alone doesn't make it reloaded)
    assert_eq!(changed, [PhotoId(2)], "only the copy, which got the lens data, is reloaded");
    for id in [PhotoId(1), PhotoId(2)] {
        assert!(s.catalog.photo(id).unwrap().lens_checked.is_empty(), "photo {}: the stamp read the file without its lens data", id.0);
    }
}

/// A reload of one virtual copy that changes the lookup inputs clears the stamp of every photo that
/// shares the file, a second copy included, not only the copy read and the original.
#[test]
fn a_copy_reload_that_changes_lookup_inputs_clears_a_second_copys_stamp_too() {
    let mut s = Session::new();
    let master = raw(1, "50mm F1.8", false);
    let (mut first, mut second) = (raw(2, "50mm F1.8", false), raw(3, "50mm F1.8", false));
    first.copy_of = Some(PhotoId(1));
    second.copy_of = Some(PhotoId(1));
    (first.source, second.source) = (master.source.clone(), master.source.clone());
    for p in [master, first, second] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    for id in [1, 2, 3].map(PhotoId) {
        s.catalog.apply(Op::SetLensChecked { id, checked: "1:old".into() }).unwrap();
    }
    let ph = s.catalog.photo(PhotoId(2)).unwrap().clone();
    let info = crate::media::ProbeInfo {
        width: ph.width,
        height: ph.height,
        file_size: ph.file_size,
        content_hash: ph.content_hash.clone(),
        embedded_lens: Some(lens(-0.01)),
        ..Default::default()
    };
    let (mut ops, mut changed) = (Vec::new(), Vec::new());
    reload_file_ops(&mut s, PhotoId(2), &info, &mut ops, &mut changed);
    for op in ops {
        s.catalog.apply(op).unwrap();
    }
    for id in [1, 2, 3].map(PhotoId) {
        assert!(s.catalog.photo(id).unwrap().lens_checked.is_empty(), "photo {}: it shares the file the copy's read changed", id.0);
    }
}

/// Relinking to a different file clears the stamp of the photo's virtual copies too.
#[test]
fn relinking_to_a_changed_file_drops_the_miss_stamp_of_its_copies() {
    let dir = temp_dir("relink-copies");
    let (a, b) = (dir.join("a.png"), dir.join("b.png"));
    write_png(&a, 1);
    write_png(&b, 2);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let mut copy = (**s.catalog.photo(id).unwrap()).clone();
    copy.id = s.catalog.alloc_photo_id();
    copy.copy_of = Some(id);
    let copy_id = copy.id;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();
    for id in [id, copy_id] {
        s.catalog.apply(Op::SetLensChecked { id, checked: "1:old".into() }).unwrap();
    }
    s.media.file_probe = Some(Arc::new(|_| Ok(crate::media::ProbeInfo { content_hash: Some("another-file".into()), ..Default::default() })));
    s.execute("photo.relink", &json!({"id": id.0, "path": b.to_string_lossy()})).unwrap();
    for id in [id, copy_id] {
        assert!(s.catalog.photo(id).unwrap().lens_checked.is_empty(), "photo {}: the old file's miss stamp is invalidated", id.0);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn relink_uses_the_new_panorama_fact_only_on_the_photo_that_moved() {
    use crate::cmd::lens_refresh::{NoProfile, no_profile_reason};
    use crate::media::ProbeInfo;

    let dir = temp_dir("relink-merged-profile");
    let path = dir.join("merged.dng");
    std::fs::write(&path, panorama_dng("True")).unwrap();
    let mut s = Session::new();
    let mut p = raw(1, "unknown lens", false);
    p.format = "DNG".into();
    p.lens_checked = "merged-dng:replacement-pending:queued|old".into();
    let id = p.id;
    let mut copy = p.clone();
    copy.copy_of = Some(id);
    copy.id = PhotoId(2);
    copy.lens_checked = "single-dng:replacement-pending:queued|old".into();
    let copy_id = copy.id;
    for p in [p, copy] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    s.media.file_probe = Some(Arc::new(|_| {
        Ok(ProbeInfo { content_hash: Some("new".into()), panorama: Some(true), format: "DNG".into(), kind: MediaKind::Raw, ..Default::default() })
    }));
    s.execute("photo.relink", &json!({"id":copy_id.0, "path":path.to_string_lossy()})).unwrap();
    let moved = s.catalog.photo(copy_id).unwrap();
    let original = s.catalog.photo(id).unwrap();
    assert_ne!(original.source, moved.source);
    for p in [moved, original] {
        assert_eq!(no_profile_reason(p), Some(NoProfile::MergedPanorama));
        assert_eq!(p.lens_checked, "merged-dng:replacement-pending:queued");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn relinking_keeps_a_pending_replacement_and_rejects_the_old_path_result() {
    use crate::cmd::lens_refresh::Plan;
    use crate::media::ProbeInfo;

    let dir = temp_dir("relink-pending");
    let new_file = dir.join("new.cr3");
    std::fs::write(&new_file, b"").unwrap();
    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let mut s = Session::new();
    let id = PhotoId(1);
    let warp = lens(-0.01);
    let photo = with_lens(raw(id.0, "50mm F1.8", false), Some(warp), true);
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    let mut plan = Plan::new(&mut s, &db, None, true).unwrap();
    let old = plan.next_batch().pop().unwrap();

    let other = db_with_shading();
    let mut ordinary = Plan::new(&mut s, &other, None, false).unwrap();
    let miss = ordinary.next_batch().pop().unwrap();
    assert!(miss.complete_only);
    ordinary.apply(&mut s, vec![(miss, Ok(ProbeInfo::default()))]).unwrap();
    assert!(Plan::new(&mut s, &other, None, false).unwrap().is_empty());
    s.execute("photo.relink", &json!({"id": id.0, "path": new_file.to_string_lossy()})).unwrap();
    plan.apply(&mut s, vec![(old, Ok(ProbeInfo::default()))]).unwrap();
    assert_eq!(lens_of(&s, id), Some(warp), "the old path's miss cannot remove the correction");
    assert_eq!(Plan::new(&mut s, &other, None, false).unwrap().len(), 1, "the other database can try the new file");

    let mut retry = Plan::new(&mut s, &db, None, false).unwrap();
    let pending = retry.next_batch().pop().unwrap();
    assert!(pending.replacement);
    assert_eq!(std::path::Path::new(&pending.path), new_file.as_path());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A sweep stamps only the photos whose own file it read: a copy relinked to another file keeps its stamp as it was.
#[test]
fn a_sweep_does_not_stamp_a_copy_relinked_to_another_file() {
    let mut s = Session::new();
    let mut copy = raw(2, "50mm F1.8", false);
    copy.copy_of = Some(PhotoId(1));
    copy.source = Source::File { path: "/photos/elsewhere.cr3".into() };
    for p in [raw(1, "50mm F1.8", false), copy] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let listed = crate::cmd::lens_refresh::missing(&s.catalog, &db, None, false);
    assert_eq!(listed.len(), 1);
    let results = listed.into_iter().map(|m| (m, Ok(crate::media::ProbeInfo::default()))).collect();
    crate::cmd::lens_refresh::apply(&mut s, results).unwrap();
    assert!(!s.catalog.photo(PhotoId(1)).unwrap().lens_checked.is_empty(), "the file read is remembered");
    assert!(s.catalog.photo(PhotoId(2)).unwrap().lens_checked.is_empty(), "the copy's own file wasn't read");
}

#[test]
fn ordinary_lookups_only_apply_lens_data_to_family_members_sharing_the_probed_file() {
    use crate::cmd::lens_refresh::{apply, missing};
    use crate::media::ProbeInfo;

    let mut s = Session::new();
    let original = compact(1);
    let mut relinked = compact(2);
    relinked.copy_of = Some(original.id);
    relinked.lens_checked = "separate file".into();
    let mut deleted = compact(3);
    deleted.copy_of = Some(original.id);
    deleted.source = original.source.clone();
    deleted.deleted = true;
    deleted.lens_checked = "recently deleted".into();
    let mut local = compact(4);
    local.copy_of = Some(original.id);
    local.source = original.source.clone();
    local.local = true;
    for p in [original, relinked, deleted, local] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }

    let db = compacts();
    let listed = missing(&s.catalog, &db, None, false);
    assert_eq!(listed.iter().map(|m| m.id).collect::<Vec<_>>(), [PhotoId(1)]);
    let mut info = ProbeInfo { embedded_lens: Some(lens(-0.01)), ..Default::default() };
    info.meta.lens = "Original lens".into();
    let mut found = apply(&mut s, listed.into_iter().map(|item| (item, Ok(info.clone()))).collect()).unwrap();
    found.sort_unstable();
    assert_eq!(found, [PhotoId(1), PhotoId(3)]);
    let local = s.catalog.photo(PhotoId(4)).unwrap();
    assert!(local.embedded_lens.is_none() && local.meta.lens.is_empty() && local.lens_checked.is_empty());
    let deleted = s.catalog.photo(PhotoId(3)).unwrap();
    assert_eq!(deleted.meta.lens, "Original lens");
    assert_eq!(deleted.lens_checked, "recently deleted");
    let relinked = s.catalog.photo(PhotoId(2)).unwrap();
    assert!(relinked.embedded_lens.is_none());
    assert!(relinked.meta.lens.is_empty());
    assert_eq!(relinked.lens_checked, "separate file");

    let mut listed = missing(&s.catalog, &db, Some(&[PhotoId(2)]), false);
    assert_eq!(listed.len(), 1);
    let item = listed.pop().unwrap();
    assert_eq!(item.id, PhotoId(2));
    assert_eq!(Some(item.path.as_str()), relinked.library_file());
    let different_lens = lens(-0.03);
    let mut info = ProbeInfo { embedded_lens: Some(different_lens), ..Default::default() };
    info.meta.lens = "Relinked lens".into();
    assert_eq!(apply(&mut s, vec![(item, Ok(info))]).unwrap(), [PhotoId(2)]);
    assert_eq!(lens_of(&s, PhotoId(2)), Some(different_lens));
    assert_eq!(s.catalog.photo(PhotoId(2)).unwrap().meta.lens, "Relinked lens");
}

#[test]
fn explicit_lookups_skip_deleted_originals_and_copies() {
    use crate::cmd::lens_refresh::{apply, missing};
    use crate::media::ProbeInfo;

    let db = compacts();
    for (deleted, live) in [(PhotoId(1), PhotoId(2)), (PhotoId(2), PhotoId(1))] {
        let mut s = Session::new();
        let mut original = compact(1);
        let mut copy = compact(2);
        copy.copy_of = Some(original.id);
        copy.source = original.source.clone();
        for p in [&mut original, &mut copy] {
            p.deleted = p.id == deleted;
            p.local = p.id == live;
            p.lens_checked = "old check".into();
        }
        for p in [original, copy] {
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }

        assert!(missing(&s.catalog, &db, Some(&[deleted]), false).is_empty());
        let mut listed = missing(&s.catalog, &db, Some(&[live]), false);
        assert_eq!(listed.len(), 1);
        let item = listed.pop().unwrap();
        assert_eq!(item.id, live);
        let profile = lens(-0.01);
        let mut info = ProbeInfo { embedded_lens: Some(profile), ..Default::default() };
        info.meta.lens = "Read from file".into();
        assert_eq!(apply(&mut s, vec![(item, Ok(info))]).unwrap(), [live]);

        let photo = s.catalog.photo(live).unwrap();
        assert_eq!(photo.meta.lens, "Read from file");
        assert!(photo.lens_checked.is_empty());
        assert_eq!(lens_of(&s, live), Some(profile));
        let photo = s.catalog.photo(deleted).unwrap();
        assert!(photo.meta.lens.is_empty());
        assert_eq!(photo.lens_checked, "old check");
        assert_eq!(lens_of(&s, deleted), None);
    }
}

#[test]
fn explicit_lookups_require_a_raw_file_before_mapping_to_the_original() {
    use crate::cmd::lens_refresh::missing;

    let db = compacts();
    for (ineligible, eligible) in [(PhotoId(1), PhotoId(2)), (PhotoId(2), PhotoId(1))] {
        for (source, kind) in [(compact(1).source, MediaKind::Image), (Source::Demo { scene: 0 }, MediaKind::Raw)] {
            let mut s = Session::new();
            let mut original = compact(1);
            let mut copy = compact(2);
            copy.copy_of = Some(original.id);
            copy.source = original.source.clone();
            let photo = if original.id == ineligible { &mut original } else { &mut copy };
            photo.source = source;
            photo.kind = kind;
            for p in [original, copy] {
                s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            }

            assert!(missing(&s.catalog, &db, Some(&[ineligible]), false).is_empty());
            let listed = missing(&s.catalog, &db, Some(&[eligible]), false);
            assert_eq!(listed.iter().map(|item| item.id).collect::<Vec<_>>(), [eligible]);
        }
    }
}

#[test]
fn explicit_lookups_read_each_file_once_when_copies_cannot_use_the_original() {
    use crate::cmd::lens_refresh::{apply, missing};
    use crate::media::ProbeInfo;

    let db = compacts();
    let original = compact(1);
    let mut deleted = original.clone();
    deleted.deleted = true;
    let mut non_raw = original.clone();
    non_raw.kind = MediaKind::Image;
    let relinked = Photo { source: compact(6).source, ..original.clone() };
    for root in [deleted, non_raw, relinked] {
        let mut s = Session::new();
        let mut requested = vec![root.id];
        let mut paths = Vec::new();
        if !root.deleted && root.develops_raw() {
            paths.push(compact(6).source);
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(root) }).unwrap();
        for (ids, source) in [([2, 3], original.source.clone()), ([4, 5], compact(4).source)] {
            paths.push(source.clone());
            for id in ids {
                let copy = Photo { copy_of: Some(original.id), source: source.clone(), ..compact(id) };
                requested.push(copy.id);
                s.catalog.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();
            }
        }

        let listed = missing(&s.catalog, &db, Some(&requested), false);
        let read: Vec<_> = listed.iter().map(|item| Source::File { path: item.path.clone() }).collect();
        assert_eq!(read, paths);
        let results = listed.into_iter().map(|item| (item, Ok(ProbeInfo { embedded_lens: Some(lens(-0.01)), ..Default::default() }))).collect();
        let mut found = apply(&mut s, results).unwrap();
        found.sort_unstable();
        let eligible: Vec<_> = s.catalog.photos().filter(|p| !p.deleted && p.develops_raw()).map(|p| p.id).collect();
        assert_eq!(found, eligible, "each eligible photo is counted once");
    }
}

#[test]
fn an_explicit_lookup_can_fill_a_copy_whose_same_file_original_already_has_a_profile() {
    use crate::cmd::lens_refresh::{apply, missing};
    use crate::media::ProbeInfo;

    let db = compacts();
    let mut s = Session::new();
    let existing = lens(-0.01);
    let profile = lens(-0.03);
    let original = with_lens(compact(1), Some(existing), true);
    let copy = Photo { local: true, copy_of: Some(original.id), source: original.source.clone(), ..compact(2) };
    let ids = [original.id, copy.id];
    for p in [original, copy] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }

    let mut listed = missing(&s.catalog, &db, Some(&[ids[1]]), false);
    assert_eq!(listed.len(), 1);
    let item = listed.pop().unwrap();
    assert_eq!(item.id, ids[1]);
    let info = ProbeInfo { embedded_lens: Some(profile), ..Default::default() };
    assert_eq!(apply(&mut s, vec![(item, Ok(info))]).unwrap(), [ids[1]]);
    assert_eq!(lens_of(&s, ids[0]), Some(existing));
    assert_eq!(lens_of(&s, ids[1]), Some(profile));
}

#[test]
fn an_explicit_lookup_fills_the_requested_photo_after_a_copy_chooses_a_profile() {
    use crate::cmd::lens_refresh::Plan;
    use crate::media::ProbeInfo;

    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let mut s = Session::new();
    let original = raw(1, "50mm F1.8", false);
    let id = original.id;
    let copy_id = PhotoId(2);
    let copy = with_lens(Photo { id: copy_id, copy_of: Some(id), ..original.clone() }, Some(lens(-0.02)), true);
    for photo in [original, copy] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }

    let mut plan = Plan::new(&mut s, &db, Some(&[id]), false).unwrap();
    let item = plan.next_batch().pop().unwrap();
    let file = lightcraft_meta::Metadata {
        make: Some("Testcam".into()),
        model: Some("TC-1".into()),
        lens_model: Some("Testcam 50mm f/1.8".into()),
        focal_length: Some(50.0),
        ..Default::default()
    };
    let profile = crate::lens_profiles::lookup(&db, &file, 600.0, 400.0, lightcraft_geom::Orientation::Normal).unwrap();

    let chosen = EmbeddedLens { source: LensSource::Chosen, ..lens(-0.03) };
    s.catalog.apply(Op::SetEmbeddedLens { id: copy_id, lens: Some(Box::new(chosen)) }).unwrap();
    let info = ProbeInfo { embedded_lens: Some(profile), ..Default::default() };
    assert_eq!(plan.apply(&mut s, vec![(item, Ok(info))]).unwrap(), [id]);
    assert_eq!(lens_of(&s, id), Some(profile));
    assert_eq!(lens_of(&s, copy_id), Some(chosen));
}

/// A metadata-only reload (content unchanged) also clears a virtual copy's stamp, since the copy shares the file the lookup keys on.
#[test]
fn a_metadata_only_reload_clears_a_virtual_copys_lens_miss_stamp_too() {
    let mut s = Session::new();
    let mut master = raw(1, "", false);
    master.meta.camera = String::new();
    let mut copy = raw(2, "50mm F1.8", false);
    copy.copy_of = Some(PhotoId(1));
    copy.source = master.source.clone();
    for p in [master, copy] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    for id in [PhotoId(1), PhotoId(2)] {
        s.catalog.apply(Op::SetLensChecked { id, checked: "1:old".into() }).unwrap();
    }
    let ph = s.catalog.photo(PhotoId(1)).unwrap().clone();
    let mut info = crate::media::ProbeInfo {
        width: ph.width,
        height: ph.height,
        file_size: ph.file_size,
        content_hash: ph.content_hash.clone(),
        ..Default::default()
    };
    info.meta.camera = "Testcam TC-1".into();
    info.meta.lens = "50mm F1.8".into();
    let (mut ops, mut changed) = (Vec::new(), Vec::new());
    reload_file_ops(&mut s, PhotoId(1), &info, &mut ops, &mut changed);
    assert_eq!(changed, [PhotoId(1)], "the copy only lost its stamp: it is not reloaded");
    for op in ops {
        s.catalog.apply(op).unwrap();
    }
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().meta.lens, "50mm F1.8", "the metadata fill landed");
    for id in [PhotoId(1), PhotoId(2)] {
        assert!(s.catalog.photo(id).unwrap().lens_checked.is_empty(), "photo {}: the stamp read the file without its lens metadata", id.0);
    }
}

/// The recheck an update runs on ORFs refreshes only their app-version stamp when it reads the same file: the
/// remembered lens miss of the photo and of its virtual copy stays, so the next start doesn't read them again.
#[test]
fn an_app_version_only_recheck_keeps_the_lens_miss_stamp() {
    let mut s = Session::new();
    let orf = |id: u64| {
        let mut p = raw(id, "50mm F1.8", false);
        p.format = "ORF".into();
        p.source = Source::File { path: "/photos/1.orf".into() };
        p.content_hash = Some("the same bytes".into());
        p.preview_checked = "0.0.1".into();
        p
    };
    let mut copy = orf(2);
    copy.copy_of = Some(PhotoId(1));
    for p in [orf(1), copy] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    for id in [PhotoId(1), PhotoId(2)] {
        s.catalog.apply(Op::SetLensChecked { id, checked: "1:old".into() }).unwrap();
    }
    let ph = s.catalog.photo(PhotoId(1)).unwrap().clone();
    let listed = crate::cmd::recheck::stale(&mut s, false);
    assert_eq!(listed.len(), 1, "another version checked the ORF: it is read again");
    let same = crate::media::ProbeInfo {
        width: ph.width,
        height: ph.height,
        file_size: ph.file_size,
        content_hash: ph.content_hash.clone(),
        ..Default::default()
    };
    let results = listed.into_iter().map(|m| (m, Ok(same.clone()))).collect();
    let out = crate::cmd::recheck::apply(&mut s, results).unwrap();
    assert!(out.updated.contains(&PhotoId(1)), "the version stamp was brought up to date");
    for id in [PhotoId(1), PhotoId(2)] {
        let p = s.catalog.photo(id).unwrap();
        assert_ne!(p.preview_checked, "0.0.1", "photo {}: rechecked by this version", id.0);
        assert_eq!(p.lens_checked, "1:old", "photo {}: the same file, still remembered as looked up", id.0);
    }
}

/// A virtual copy relinked to a file of its own is another file: relinking or reloading it leaves the stamps of
/// the original and of a copy that still shares the original's file, and relinking the original leaves its stamp.
#[test]
fn a_copy_with_its_own_file_keeps_its_stamp_apart_from_the_originals() {
    let dir = temp_dir("own-file");
    let target = dir.join("replacement.cr3");
    std::fs::write(&target, b"another file").unwrap();
    let mut s = Session::new();
    let (mut own, mut shared) = (raw(2, "50mm F1.8", false), raw(3, "50mm F1.8", false));
    own.copy_of = Some(PhotoId(1));
    own.source = Source::File { path: "/photos/elsewhere.cr3".into() };
    shared.copy_of = Some(PhotoId(1));
    shared.source = Source::File { path: "/photos/1.cr3".into() };
    for p in [raw(1, "50mm F1.8", false), own, shared] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let stamp_all = |s: &mut Session| {
        for id in [1, 2, 3].map(PhotoId) {
            s.catalog.apply(Op::SetLensChecked { id, checked: "1:old".into() }).unwrap();
        }
    };
    let stamped = |s: &Session| [1, 2, 3].map(|id| !s.catalog.photo(PhotoId(id)).unwrap().lens_checked.is_empty());
    stamp_all(&mut s);
    // a reload of the copy's own file that finds it changed
    let ph = s.catalog.photo(PhotoId(2)).unwrap().clone();
    let changed_file = crate::media::ProbeInfo {
        width: ph.width,
        height: ph.height,
        file_size: ph.file_size,
        content_hash: Some("the editor saved it again".into()),
        ..Default::default()
    };
    let (mut ops, mut changed) = (Vec::new(), Vec::new());
    reload_file_ops(&mut s, PhotoId(2), &changed_file, &mut ops, &mut changed);
    for op in ops {
        s.catalog.apply(op).unwrap();
    }
    assert_eq!(stamped(&s), [true, false, true], "only the copy's own file changed");
    // relinking the copy to a file not shown to be the same
    stamp_all(&mut s);
    s.media.file_probe = Some(Arc::new(|_| Ok(crate::media::ProbeInfo { content_hash: Some("another-file".into()), ..Default::default() })));
    s.execute("photo.relink", &json!({"id": 2, "path": target.to_string_lossy()})).unwrap();
    assert_eq!(stamped(&s), [true, false, true], "the copy's relink replaced only its own file");
    // relinking the original: the copy that shares its file follows, the one with its own file doesn't
    stamp_all(&mut s);
    std::fs::write(dir.join("other.cr3"), b"yet another file").unwrap();
    s.execute("photo.relink", &json!({"id": 1, "path": dir.join("other.cr3").to_string_lossy()})).unwrap();
    assert_eq!(stamped(&s), [false, true, false], "the original's file was replaced, not the copy's own");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Find Missing Photos keeps the remembered lens miss of a photo whose file it found by its content hash, and drops
/// it for a photo found by name and size alone (not known to be the same file).
#[test]
fn find_missing_drops_the_stamp_of_a_file_it_could_not_confirm() {
    let dir = temp_dir("find-missing");
    std::fs::create_dir_all(dir.join("found")).unwrap();
    let (a, b) = (b"the confirmed photo".as_slice(), b"a look-alike by name".as_slice());
    std::fs::write(dir.join("found").join("a.cr3"), a).unwrap();
    std::fs::write(dir.join("found").join("b.cr3"), b).unwrap();
    let mut s = Session::new();
    let gone = |id: u64, name: &str, bytes: &[u8], hash: bool| {
        let mut p = raw(id, "50mm F1.8", false);
        p.source = Source::File { path: dir.join("gone").join(name).to_string_lossy().into_owned() };
        p.file_size = bytes.len() as u64;
        p.content_hash = hash.then(|| lightcraft_preview::hash_bytes(bytes).to_string());
        p
    };
    for p in [gone(1, "a.cr3", a, true), gone(2, "b.cr3", b, false)] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    for id in [PhotoId(1), PhotoId(2)] {
        s.catalog.apply(Op::SetLensChecked { id, checked: "1:old".into() }).unwrap();
    }
    let r = s.execute("library.findMissing", &json!({"folder": dir.join("found").to_string_lossy()})).unwrap();
    assert_eq!(r["found"].as_array().map(Vec::len), Some(2), "{r}");
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().lens_checked, "1:old", "found by its content: the same file");
    assert!(s.catalog.photo(PhotoId(2)).unwrap().lens_checked.is_empty(), "found by name and size only: looked up again");
    let _ = std::fs::remove_dir_all(&dir);
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-lens-refresh-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A small procedural PNG (distinct per seed), as the import tests write.
fn write_png(path: &std::path::Path, seed: u8) {
    let (w, h) = (48usize, 32usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 5) as u8, (i / w * 7) as u8, seed, 255]).collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// Relinking to a file with the same content keeps the stamp (and the skip it buys).
#[test]
fn relinking_to_the_same_content_keeps_the_miss_stamp() {
    let dir = temp_dir("relink-same");
    let (a, b) = (dir.join("a.png"), dir.join("b.png"));
    write_png(&a, 1);
    write_png(&b, 1);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    s.catalog.apply(Op::SetLensChecked { id, checked: "1:old".into() }).unwrap();
    let ph = s.catalog.photo(id).unwrap().clone();
    s.media.file_probe = Some(Arc::new(move |_| {
        Ok(crate::media::ProbeInfo {
            width: ph.width,
            height: ph.height,
            file_size: ph.file_size,
            content_hash: ph.content_hash.clone(),
            embedded_lens: ph.embedded_lens.as_deref().cloned(),
            ..Default::default()
        })
    }));
    s.execute("photo.relink", &json!({"id": id.0, "path": b.to_string_lossy()})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().lens_checked, "1:old", "same content: still remembered as looked up");
    let _ = std::fs::remove_dir_all(&dir);
}

/// One sweep searches the database once per (camera, lens maker, lens) triple, whether the database knows the lens or not: a
/// library of many raws and virtual copies sharing a few triples costs a few searches, not one per photo (#3999). The
/// photos listed are the ones each photo's own search would list.
#[test]
fn a_sweep_searches_each_camera_and_lens_triple_once() {
    let mut s = Session::new();
    // 40 raws: two known pairs (one on another body), one unknown lens, and each raw with a virtual copy
    let lenses = ["50mm F1.8", "50mm F1.8", "300mm F4", "50mm F1.8"];
    for i in 0..40u64 {
        let mut p = raw(i + 1, lenses[(i % 4) as usize], false);
        if i % 4 == 3 {
            p.meta.camera = "Testcam TC-2".into();
        }
        let mut copy = raw(i + 101, lenses[(i % 4) as usize], false);
        copy.copy_of = Some(p.id);
        copy.source = p.source.clone();
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        s.catalog.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();
    }
    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let mut searches: std::collections::HashMap<(String, String), usize> = std::collections::HashMap::new();
    let listed = crate::cmd::lens_refresh::missing_with(&s.catalog, None, false, &crate::lens_profiles::stamp(&db), |camera, lens_make, lens| {
        *searches.entry((camera.to_string(), lens.to_string())).or_default() += 1;
        assert_eq!(lens_make, "", "these photos name no lens maker");
        crate::cmd::lens_refresh::coverage(&db, camera, lens_make, lens)
    });
    assert_eq!(searches.len(), 3, "three distinct pairs: {searches:?}");
    assert!(searches.values().all(|&n| n == 1), "each searched once, the unknown lens too: {searches:?}");
    assert_eq!(searches.get(&("Testcam TC-1".to_string(), "300mm F4".to_string())), Some(&1), "a miss is remembered for the sweep");
    // the same list as before: originals whose lens the database knows, once each, in library order
    let ids: Vec<u64> = listed.iter().map(|m| m.id.0).collect();
    let expected: Vec<u64> = (0..40u64).filter(|i| i % 4 != 2).map(|i| i + 1).collect();
    assert_eq!(ids, expected);
    assert_eq!(listed, crate::cmd::lens_refresh::missing(&s.catalog, &db, None, false), "missing lists the same photos");
    // the next sweep (a database loaded or replaced meanwhile) searches again
    let mut again = 0;
    crate::cmd::lens_refresh::missing_with(&s.catalog, None, false, "stamp", |_, _, _| {
        again += 1;
        crate::cmd::lens_refresh::Coverage::Unknown
    });
    assert_eq!(again, 3, "answers are kept for one sweep only");
}

/// A virtual copy asked for on its own uses its original's pair, searched once for both.
#[test]
fn virtual_copies_share_their_originals_search() {
    let mut s = Session::new();
    let original = raw(1, "50mm F1.8", false);
    let (id, source) = (original.id, original.source.clone());
    s.catalog.apply(Op::AddPhoto { photo: Box::new(original) }).unwrap();
    for copy_id in [2, 3, 4] {
        // A same-file copy uses the original's lens name.
        let mut copy = raw(copy_id, "other lens", false);
        copy.copy_of = Some(id);
        copy.source = source.clone();
        s.catalog.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();
    }
    let mut searched = Vec::new();
    let listed =
        crate::cmd::lens_refresh::missing_with(&s.catalog, Some(&[PhotoId(2), PhotoId(3), PhotoId(4)]), false, "stamp", |camera, _, lens| {
            searched.push((camera.to_string(), lens.to_string()));
            crate::cmd::lens_refresh::Coverage::Known
        });
    assert_eq!(searched, [("Testcam TC-1".to_string(), "50mm F1.8".to_string())]);
    assert_eq!(listed.iter().map(|m| m.id.0).collect::<Vec<_>>(), [1], "the original, listed once");
}

/// [`DB`] with two compacts: C1 has the lens alone and with a converter on its mount, C2 one profile.
fn compacts() -> lightcraft_lensdb::LensDb {
    lightcraft_lensdb::LensDb::parse(&DB.replace(
        "</lensdatabase>",
        r#"<camera><maker>Testcam</maker><model>Testcam Compact C1</model><mount>testcamC1</mount><cropfactor>2.7</cropfactor></camera>
  <lens><maker>Testcam</maker><model>Testcam Compact C1 &amp; compatibles</model><mount>testcamC1</mount><cropfactor>2.7</cropfactor>
    <calibration><distortion model="poly3" focal="8.8" k1="-0.03" /></calibration></lens>
  <lens><maker>Testcam</maker><model>Testcam Compact C1 with tele converter</model><mount>testcamC1</mount><cropfactor>2.7</cropfactor>
    <calibration><distortion model="poly3" focal="62" k1="0.01" /></calibration></lens>
  <camera><maker>Testcam</maker><model>Compact C2</model><mount>testcamC2</mount><cropfactor>2.7</cropfactor></camera>
  <lens><maker>Testcam</maker><model>Compact C2 &amp; compatibles</model><mount>testcamC2</mount><cropfactor>2.7</cropfactor>
    <calibration><distortion model="poly3" focal="8.8" k1="-0.03" /></calibration></lens></lensdatabase>"#,
    ))
    .unwrap()
}

/// A raw of compact C1 that names no lens.
fn compact(id: u64) -> Photo {
    let mut p = raw(id, "", false);
    p.meta.camera = "Testcam Compact C1".into();
    p
}

/// A compact's raw that names no lens is looked up too, by its camera's built-in lens; a body's isn't, since any
/// lens could have been on it (issue #3855). With the lens alone and with a converter on the compact's mount, the
/// file's lens specification picks one when it is read, so the photo is listed.
#[test]
fn an_unnamed_lens_is_looked_up_when_the_camera_has_a_built_in_lens() {
    let db = compacts();
    let mut s = Session::new();
    for p in [compact(1), raw(2, "", false), with_lens(compact(3), Some(lens(-0.03)), true)] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let listed = crate::cmd::lens_refresh::missing(&s.catalog, &db, None, false);
    assert_eq!(listed.iter().map(|m| m.id.0).collect::<Vec<_>>(), [1], "the compact without a profile, not the body");
    assert!(crate::lens_profiles::has_built_in_lens(&db, "Testcam Compact C1"));
    // a make of several words, as the library joins EXIF make "Testcam Imaging" and model "Compact C2"
    assert!(crate::lens_profiles::has_built_in_lens(&db, "Testcam Imaging Compact C2"));
    // a file with no EXIF make: the library keeps the model alone
    assert!(crate::lens_profiles::has_built_in_lens(&db, "Compact C2"));
    assert!(!crate::lens_profiles::has_built_in_lens(&db, "Testcam TC-1") && !crate::lens_profiles::has_built_in_lens(&db, ""));
}

/// A compact's raw that names no lens and was read in vain is stamped like any other miss (#3767): the next start
/// doesn't read it again, while the user asking, `all` and a changed database do.
#[test]
fn an_unnamed_compact_read_in_vain_is_not_read_at_every_start() {
    use crate::cmd::lens_refresh::{Missing, apply, missing};
    let ids = |v: &[Missing]| v.iter().map(|m| m.id.0).collect::<Vec<_>>();
    let db = compacts();
    let mut s = Session::new();
    for p in [compact(1), compact(2)] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let listed = missing(&s.catalog, &db, None, false);
    assert_eq!(ids(&listed), [1, 2]);
    // photo 2's drive is offline
    let results = listed.into_iter().map(|m| if m.id.0 == 2 { (m, Err("offline".into())) } else { (m, Ok(Default::default())) }).collect();
    assert!(apply(&mut s, results).unwrap().is_empty());
    assert_eq!(ids(&missing(&s.catalog, &db, None, false)), [2], "read in vain: not again; unread: tried again");
    assert_eq!(ids(&missing(&s.catalog, &db, Some(&[PhotoId(1)]), false)), [1], "the user asked");
    assert_eq!(ids(&missing(&s.catalog, &db, None, true)), [1, 2], "every photo");
    let mut other = compacts();
    other.extend(lightcraft_lensdb::LensDb::parse(DB).unwrap());
    assert_eq!(ids(&missing(&s.catalog, &other, None, false)), [1, 2], "other data");
}

/// A compact's raw that records only its lens's specification is catalogued as "8.8-36.8 mm f/1.8-2.8". Its built-in
/// lens's profile may be named by focal length after the camera: the file's lookup takes it, a search by name doesn't
/// (the camera's "1" is not in the specification). The library-wide lookup lists the photo all the same, and the Optics
/// panel names that profile.
#[test]
fn a_compact_that_records_only_its_lens_specification_is_looked_up() {
    let mut db = compacts();
    let alone = db.lenses.iter_mut().find(|l| l.models.iter().any(|m| m == "Testcam Compact C1 & compatibles")).unwrap();
    alone.models = vec!["Testcam C1 8.8-36.8 mm f/1.8-2.8".into()];
    let spec = [8.8, 36.8, 1.8, 2.8];
    let name = lightcraft_meta::lens_spec_name(spec).unwrap();
    let mut p = compact(1);
    p.meta.lens = name.clone();
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let file = lightcraft_meta::Metadata {
        make: Some("Testcam".into()),
        model: Some("Testcam Compact C1".into()),
        lens_spec: Some(spec),
        focal_length: Some(8.8),
        f_number: Some(1.8),
        ..Default::default()
    };
    let found = crate::lens_profiles::lookup(&db, &file, 600.0, 400.0, lightcraft_geom::Orientation::Normal);
    assert!(found.is_some(), "the file's lookup finds it");
    let listed = crate::cmd::lens_refresh::missing(&s.catalog, &db, None, false);
    assert_eq!(listed.iter().map(|m| m.id.0).collect::<Vec<_>>(), [1], "so the library-wide lookup reads the file");
    assert_eq!(crate::lens_profiles::profile_name(&db, "Testcam Compact C1", &name).as_deref(), Some("Testcam C1 8.8-36.8 mm f/1.8-2.8"));
}

fn with_lens(mut p: Photo, l: Option<EmbeddedLens>, on: bool) -> Photo {
    p.embedded_lens = l.map(Box::new);
    let mut d = (*p.develop).clone();
    d.optics.lens_profile = on;
    p.develop = Arc::new(d);
    p
}

fn db_with_shading() -> lightcraft_lensdb::LensDb {
    lightcraft_lensdb::LensDb::parse(
        &DB.replace("</calibration>", r#"<vignetting model="pa" focal="50" aperture="1.8" k1="-0.5" k2="0" k3="0"/></calibration>"#),
    )
    .unwrap()
}

#[test]
fn partial_database_profiles_are_completed_once_without_replacing_other_profiles() {
    use crate::cmd::lens_refresh::{apply, missing};
    use crate::media::ProbeInfo;
    use lightcraft_develop::EmbeddedVignette;
    let db = db_with_shading();
    let warp = lens(-0.01);
    let both = EmbeddedLens { vignette: Some(EmbeddedVignette { radius: 0.6, k: [0.4, 0.0, 0.0, 0.0, 0.0].into(), ..Default::default() }), ..warp };
    let shading = EmbeddedLens { warp: None, ..both };
    let mut s = Session::new();
    for (id, profile) in [
        (1, warp),
        (2, shading),
        (3, both),
        (4, EmbeddedLens { source: LensSource::Chosen, ..warp }),
        (5, EmbeddedLens { source: LensSource::File, ..warp }),
        (6, warp),
    ] {
        let p = with_lens(raw(id, "50mm F1.8", true), Some(profile), false);
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let list = |s: &Session| missing(&s.catalog, &db, None, false);
    let listed = list(&s);
    assert_eq!(listed.iter().map(|m| m.id.0).collect::<Vec<_>>(), [1, 2, 6]);
    let result = |profile| Ok(ProbeInfo { embedded_lens: profile, ..Default::default() });
    let results = listed
        .into_iter()
        .map(|m| {
            let info = match m.id.0 {
                1 => result(Some(both)),
                2 => Err("offline".to_string()),
                _ => result(None),
            };
            (m, info)
        })
        .collect();
    assert_eq!(apply(&mut s, results).unwrap(), [PhotoId(1)]);
    assert_eq!(lens_of(&s, PhotoId(1)), Some(both));
    assert!(!s.develop_of(PhotoId(1)).unwrap().optics.lens_profile);
    assert_eq!(lens_of(&s, PhotoId(2)), Some(shading));
    assert_eq!(lens_of(&s, PhotoId(6)), Some(warp));
    let retry = list(&s);
    assert_eq!(retry.iter().map(|m| m.id.0).collect::<Vec<_>>(), [2], "only the offline file needs another read");
    apply(&mut s, retry.into_iter().map(|m| (m, result(Some(both)))).collect()).unwrap();
    assert_eq!(lens_of(&s, PhotoId(2)), Some(both));
    assert!(list(&s).is_empty());
}

#[test]
fn a_partial_retry_rejects_stale_results_and_leaves_relinked_copies_alone() {
    use crate::cmd::lens_refresh::{apply, missing};
    use crate::media::ProbeInfo;
    let db = db_with_shading();
    let warp = lens(-0.01);
    let both = EmbeddedLens { vignette: Some(Default::default()), ..warp };
    let mut s = Session::new();
    for id in 1..=3 {
        let mut p = with_lens(raw(id, "50mm F1.8", false), Some(warp), true);
        if id == 3 {
            p.copy_of = Some(PhotoId(2)); // deliberately relinked to a different path
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let listed = missing(&s.catalog, &db, None, false);
    let newer = lens(-0.02);
    s.catalog.apply(Op::SetEmbeddedLens { id: PhotoId(1), lens: Some(Box::new(newer)) }).unwrap();
    let results = listed.into_iter().map(|m| (m, Ok(ProbeInfo { embedded_lens: Some(both), ..Default::default() }))).collect();
    assert_eq!(apply(&mut s, results).unwrap(), [PhotoId(2)]);
    assert_eq!(lens_of(&s, PhotoId(1)), Some(newer));
    assert_eq!(lens_of(&s, PhotoId(3)), Some(warp));
    let pending = missing(&s.catalog, &db, None, false);
    let preview = ProbeInfo { preview_only: Some("unsupported raw".into()), ..Default::default() };
    apply(&mut s, pending.iter().cloned().map(|m| (m, Ok(preview.clone()))).collect()).unwrap();
    assert_eq!(missing(&s.catalog, &db, None, false), pending);
    assert_eq!(lens_of(&s, PhotoId(1)), Some(newer));
}

/// A partial profile whose file changed on disk can't take the read, but the read is remembered: later sweeps don't open the raw again.
#[test]
fn a_partial_profile_whose_file_changed_is_not_read_at_every_sweep() {
    use crate::cmd::lens_refresh::{apply, missing};
    use crate::media::ProbeInfo;
    let db = db_with_shading();
    let warp = lens(-0.01);
    let both = EmbeddedLens { vignette: Some(Default::default()), ..warp };
    let mut s = Session::new();
    let mut p = with_lens(raw(1, "50mm F1.8", false), Some(warp), true);
    p.content_hash = Some("aaaa".into());
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let listed = missing(&s.catalog, &db, None, false);
    assert_eq!(listed.len(), 1);
    let changed = ProbeInfo { embedded_lens: Some(both), content_hash: Some("bbbb".into()), ..Default::default() };
    assert!(apply(&mut s, listed.into_iter().map(|m| (m, Ok(changed.clone()))).collect()).unwrap().is_empty());
    assert_eq!(lens_of(&s, PhotoId(1)), Some(warp), "its lens data is untouched");
    assert!(missing(&s.catalog, &db, None, false).is_empty(), "the next sweep doesn't read the file again");
}

/// When the database's files were replaced, the photos whose profile came from the old database are read again
/// (they get the new profile, or lose one the database no longer gives), and so are the raws that named no lens when
/// they were imported. A profile from the file itself is left alone, and none of these are read at an ordinary start.
#[test]
fn a_replaced_database_looks_up_database_profiles_and_unnamed_photos_again() {
    let mut s = Session::new();
    let file_lens = EmbeddedLens { source: LensSource::File, ..lens(-0.04) };
    for p in [
        with_lens(raw(1, "50mm F1.8", false), Some(lens(-0.01)), true),
        with_lens(raw(2, "50mm F1.8", false), Some(file_lens), true),
        raw(3, "", false),
        with_lens(raw(4, "300mm F4", false), Some(lens(-0.02)), true),
    ] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let ids = |v: Vec<crate::cmd::lens_refresh::Missing>| v.iter().map(|m| m.id.0).collect::<Vec<_>>();
    assert!(crate::cmd::lens_refresh::missing(&s.catalog, &db, None, false).is_empty(), "an ordinary start reads none of them");
    let listed = crate::cmd::lens_refresh::missing(&s.catalog, &db, None, true);
    assert_eq!(ids(listed.clone()), [1, 3, 4], "database profiles and unnamed raws, never the file's own correction");
    // what the files give with the new database: 1 another profile, 3 its lens (now read) and a profile, 4 nothing
    let gives = |id: u64| match id {
        1 => crate::media::ProbeInfo { embedded_lens: Some(lens(-0.03)), ..Default::default() },
        3 => {
            let mut info = crate::media::ProbeInfo { embedded_lens: Some(lens(-0.01)), ..Default::default() };
            info.meta.lens = "50mm F1.8".into();
            info
        }
        _ => crate::media::ProbeInfo::default(),
    };
    let results = listed.into_iter().map(|m| (m.clone(), Ok(gives(m.id.0)))).collect();
    let found = crate::cmd::lens_refresh::apply(&mut s, results).unwrap();
    assert_eq!(found, [PhotoId(1), PhotoId(3)]);
    assert_eq!(lens_of(&s, PhotoId(1)), Some(lens(-0.03)), "the new database's profile");
    assert_eq!(lens_of(&s, PhotoId(2)), Some(file_lens), "the file's own correction stays");
    assert_eq!(lens_of(&s, PhotoId(3)), Some(lens(-0.01)));
    assert_eq!(s.catalog.photo(PhotoId(3)).unwrap().meta.lens, "50mm F1.8", "the lens's name, read now");
    assert_eq!(lens_of(&s, PhotoId(4)), None, "a profile the database no longer gives is gone");
    assert!(s.undo.is_empty(), "bookkeeping, not an undo step");
}

#[test]
fn a_replacement_lookup_resumes_failed_and_unstarted_files_after_reopen() {
    use crate::cmd::lens_refresh::{Plan, missing};
    use crate::library::LibraryStores;
    use crate::media::ProbeInfo;
    use lightcraft_catalog::{Journal, MemStore};

    let store = MemStore::new();
    let (mut journal, mut catalog, _) = Journal::open(Box::new(store.clone())).unwrap();
    let complete = EmbeddedLens { vignette: Some(Default::default()), ..lens(-0.01) };
    let batch_size = crate::import::batch_size() as u64;
    let unread_profile = batch_size + 1;
    let unnamed = batch_size + 2;
    for n in 1..=unnamed {
        let p = raw(n, if n == unnamed { "" } else { "50mm F1.8" }, false);
        let p = if n <= 3 || n == unread_profile { with_lens(p, Some(complete), true) } else { p };
        catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let original = raw(2, "50mm F1.8", false);
    for (n, source) in [(unnamed + 1, LensSource::Chosen), (unnamed + 2, LensSource::File)] {
        let mut copy = with_lens(raw(n, "50mm F1.8", false), Some(EmbeddedLens { source, ..complete }), true);
        copy.copy_of = Some(original.id);
        copy.source = original.source.clone();
        catalog.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();
    }
    journal.snapshot(&catalog).unwrap();
    let open = || {
        let mut session = Session::new();
        let stores = LibraryStores { dir: "lens-lookup".into(), catalog: Box::new(store.clone()), files: Box::new(MemStore::new()), on_disk: false };
        session.open_library_in(stores, false).unwrap();
        session
    };
    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let mut s = open();
    let mut plan = Plan::new(&mut s, &db, None, true).unwrap();
    let first = plan.next_batch().into_iter().map(|item| {
        let result = match item.id.0 {
            1 => Ok(ProbeInfo { embedded_lens: Some(complete), ..Default::default() }),
            2 => Err("offline".into()),
            3 => Ok(ProbeInfo { preview_only: Some("unsupported raw".into()), ..Default::default() }),
            _ => Ok(ProbeInfo::default()),
        };
        (item, result)
    });
    plan.apply(&mut s, first.collect()).unwrap();
    drop(plan); // The rest of the sweep was stopped before another batch started.
    s.persist().unwrap();
    s.flush_log().unwrap();
    drop(s);

    let mut reopened = open();
    assert_eq!(lens_of(&reopened, PhotoId(2)), Some(complete));
    assert_eq!(lens_of(&reopened, PhotoId(3)), Some(complete), "a preview read keeps the previous profile");
    assert!(missing(&reopened.catalog, &db, None, false).is_empty(), "ordinary sweeps do not resume replacements");
    let mut retry = Plan::new(&mut reopened, &db, None, false).unwrap();
    let listed = retry.next_batch();
    assert_eq!(listed.iter().map(|m| m.id.0).collect::<Vec<_>>(), [2, 3, unread_profile, unnamed]);
    assert!(listed.iter().all(|m| m.replacement));
    let updated = EmbeddedLens { warp: lens(-0.03).warp, ..complete };
    let results = listed.into_iter().map(|item| {
        let mut info = ProbeInfo::default();
        match item.id.0 {
            2 => info.embedded_lens = Some(updated),
            id if id == unnamed => info.meta.lens = "50mm F1.8".into(),
            _ => {}
        }
        (item, Ok(info))
    });
    retry.apply(&mut reopened, results.collect()).unwrap();
    assert_eq!(lens_of(&reopened, PhotoId(2)), Some(updated), "the resumed replacement can update a complete profile");
    assert_eq!(lens_of(&reopened, PhotoId(unread_profile)), None, "the resumed replacement can remove a superseded profile");
    assert_eq!(reopened.catalog.photo(PhotoId(unnamed)).unwrap().meta.lens, "50mm F1.8");
    assert_eq!(lens_of(&reopened, PhotoId(unnamed + 1)).unwrap().source, LensSource::Chosen);
    assert_eq!(lens_of(&reopened, PhotoId(unnamed + 2)).unwrap().source, LensSource::File);
    assert!(Plan::new(&mut reopened, &db, None, false).unwrap().is_empty(), "successful reads are not repeated");
}

#[test]
fn an_explicit_plan_replaces_local_database_profiles_without_queuing_them() {
    use crate::cmd::lens_refresh::{Plan, missing};
    use crate::media::ProbeInfo;

    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let mut s = Session::new();
    let old = lens(-0.01);
    let new = lens(-0.03);
    let chosen = EmbeddedLens { source: LensSource::Chosen, ..old };
    let first = raw(1, "50mm F1.8", false);
    let copy = Photo { copy_of: Some(first.id), source: first.source.clone(), ..raw(3, "50mm F1.8", false) };
    for (mut p, profile) in [(first, old), (raw(2, "50mm F1.8", false), old), (copy, chosen), (raw(4, "50mm F1.8", false), old)] {
        p.local = true;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(with_lens(p, Some(profile), true)) }).unwrap();
    }

    let ids = [PhotoId(1), PhotoId(2)];
    let mut plan = Plan::new(&mut s, &db, Some(&ids), true).unwrap();
    let listed = plan.next_batch();
    assert_eq!(listed, missing(&s.catalog, &db, Some(&ids), true));
    assert_eq!(listed.len(), ids.len());
    assert!(listed.iter().all(|item| item.replacement && !item.automatic));
    assert!(s.catalog.photos().all(|p| p.lens_checked.is_empty()));

    let results = listed
        .into_iter()
        .map(|item| {
            let info = ProbeInfo { embedded_lens: (item.id == ids[0]).then_some(new), ..Default::default() };
            (item, Ok(info))
        })
        .collect();
    assert_eq!(plan.apply(&mut s, results).unwrap(), [ids[0]]);
    assert_eq!(lens_of(&s, ids[0]), Some(new));
    assert_eq!(lens_of(&s, ids[1]), None);
    assert_eq!(lens_of(&s, PhotoId(3)), Some(chosen));
    assert_eq!(lens_of(&s, PhotoId(4)), Some(old));
}

#[test]
fn another_database_can_retry_ordinary_misses_without_consuming_pending_replacements() {
    use crate::cmd::lens_refresh::Plan;
    use crate::media::ProbeInfo;

    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let mut other = db_with_shading();
    other.extend(compacts());
    let mut s = Session::new();
    let warp = lens(-0.01);
    let complete = EmbeddedLens { vignette: Some(Default::default()), ..warp };
    for p in [with_lens(raw(1, "50mm F1.8", false), Some(complete), true), with_lens(raw(2, "50mm F1.8", false), Some(warp), true), compact(3)] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let mut copy = with_lens(compact(4), Some(complete), true);
    copy.copy_of = Some(PhotoId(3));
    copy.source = compact(3).source;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();
    assert_eq!(Plan::new(&mut s, &db, None, true).unwrap().len(), 3);

    let mut ordinary = Plan::new(&mut s, &other, None, false).unwrap();
    let listed = ordinary.next_batch();
    assert_eq!(listed.iter().map(|m| m.id.0).collect::<Vec<_>>(), [2, 3]);
    assert!(listed[0].complete_only && listed.iter().all(|m| !m.replacement));
    ordinary.apply(&mut s, listed.into_iter().map(|m| (m, Ok(ProbeInfo::default()))).collect()).unwrap();
    assert_eq!(lens_of(&s, PhotoId(1)), Some(complete));
    assert_eq!(lens_of(&s, PhotoId(2)), Some(warp));
    assert_eq!(lens_of(&s, PhotoId(4)), Some(complete), "an ordinary miss cannot remove a copy's working correction");
    assert!(Plan::new(&mut s, &other, None, false).unwrap().is_empty(), "the same database remembers both ordinary misses");
    assert_eq!(Plan::new(&mut s, &db, None, true).unwrap().len(), 3);
    assert!(Plan::new(&mut s, &other, None, false).unwrap().is_empty(), "restarting the replacement keeps the ordinary misses");

    let mut resumed = Plan::new(&mut s, &db, None, false).unwrap();
    let listed = resumed.next_batch();
    assert_eq!(listed.iter().map(|m| m.id.0).collect::<Vec<_>>(), [1, 2, 3]);
    assert!(listed.iter().all(|m| m.replacement));

    Plan::new(&mut s, &other, None, true).unwrap();
    resumed.apply(&mut s, listed.into_iter().map(|m| (m, Ok(ProbeInfo::default()))).collect()).unwrap();
    assert_eq!(lens_of(&s, PhotoId(1)), Some(complete), "a superseded plan cannot remove the correction");
    assert_eq!(Plan::new(&mut s, &other, None, false).unwrap().len(), 3);
}

#[test]
fn a_full_ordinary_lookup_can_finish_a_matching_replacement() {
    use crate::cmd::lens_refresh::Plan;
    use crate::media::ProbeInfo;

    let db = compacts();
    let mut s = Session::new();
    let id = PhotoId(1);
    let root = compact(id.0);
    let source_file = root.source.clone();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(root) }).unwrap();
    for (n, source) in [(2, LensSource::Chosen), (3, LensSource::File), (4, LensSource::Database)] {
        let mut copy = with_lens(compact(n), Some(EmbeddedLens { source, ..lens(-0.01) }), true);
        copy.copy_of = Some(id);
        if source != LensSource::Database {
            copy.source = source_file.clone();
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();
    }
    assert_eq!(Plan::new(&mut s, &db, None, true).unwrap().len(), 1);
    let list = |s: &mut Session| Plan::new(s, &db, Some(&[id]), false).unwrap();
    let mut ordinary = list(&mut s);
    let item = ordinary.next_batch().pop().unwrap();
    assert!(!item.replacement);
    for result in [Err("offline".into()), Ok(ProbeInfo { preview_only: Some("unsupported raw".into()), ..Default::default() })] {
        ordinary.apply(&mut s, vec![(item.clone(), result)]).unwrap();
        assert_eq!(Plan::new(&mut s, &db, None, false).unwrap().len(), 1);
    }

    let mut meta = s.catalog.photo(id).unwrap().meta.clone();
    meta.focal_mm = Some(8.8);
    s.catalog.apply(Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    ordinary.apply(&mut s, vec![(item, Ok(ProbeInfo::default()))]).unwrap();
    assert_eq!(Plan::new(&mut s, &db, None, false).unwrap().len(), 1, "the stale miss leaves the replacement queued");

    let mut ordinary = list(&mut s);
    let fresh = ordinary.next_batch().pop().unwrap();
    let info = ProbeInfo { embedded_lens: Some(lens(-0.03)), ..Default::default() };
    assert_eq!(ordinary.apply(&mut s, vec![(fresh, Ok(info))]).unwrap(), [id]);
    assert!(Plan::new(&mut s, &db, None, false).unwrap().is_empty(), "the full read finished the queued replacement");
}

#[test]
fn an_ordinary_read_keeps_replacements_queued_for_same_file_database_copies_it_skipped() {
    use crate::cmd::lens_refresh::{Plan, apply, missing};
    use crate::media::ProbeInfo;

    let id = PhotoId(1);
    let copy_id = PhotoId(2);
    let warp = lens(-0.01);
    let complete = EmbeddedLens { vignette: Some(Default::default()), ..warp };
    let updated = EmbeddedLens { warp: lens(-0.03).warp, ..complete };
    let from_file = EmbeddedLens { source: LensSource::File, ..updated };
    for (before, ordinary_result) in [(None, None), (None, Some(updated)), (None, Some(from_file)), (Some(warp), Some(updated))] {
        let mut s = Session::new();
        let (db, root) = if before.is_some() { (db_with_shading(), raw(id.0, "50mm F1.8", false)) } else { (compacts(), compact(id.0)) };
        let root = with_lens(root, before, before.is_some());
        let mut copy = with_lens(root.clone(), Some(complete), true);
        copy.id = copy_id;
        copy.copy_of = Some(id);
        for photo in [root, copy] {
            s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        assert_eq!(Plan::new(&mut s, &db, None, true).unwrap().len(), 1);
        let item = missing(&s.catalog, &db, None, false).pop().unwrap();
        assert!(!item.replacement);
        assert_eq!(item.complete_only, before.is_some());
        let info = ProbeInfo { embedded_lens: ordinary_result, ..Default::default() };
        apply(&mut s, vec![(item, Ok(info))]).unwrap();
        assert_eq!(lens_of(&s, id), ordinary_result);
        assert_eq!(lens_of(&s, copy_id), Some(complete));

        let mut retry = Plan::new(&mut s, &db, None, false).unwrap();
        let item = retry.next_batch().pop().expect("the same-file copy still needs the replacement");
        assert!(item.replacement);
        let info = ProbeInfo { embedded_lens: ordinary_result, ..Default::default() };
        retry.apply(&mut s, vec![(item, Ok(info))]).unwrap();
        assert_eq!(lens_of(&s, copy_id), ordinary_result);
        assert!(Plan::new(&mut s, &db, None, false).unwrap().is_empty());
    }
}

#[test]
fn an_ordinary_partial_miss_keeps_a_matching_replacement_queued() {
    use crate::cmd::lens_refresh::{Plan, apply, missing};
    use crate::media::ProbeInfo;

    let db = db_with_shading();
    let mut s = Session::new();
    let id = PhotoId(1);
    let warp = lens(-0.01);
    let photo = with_lens(raw(id.0, "50mm F1.8", false), Some(warp), true);
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    assert_eq!(Plan::new(&mut s, &db, None, true).unwrap().len(), 1);

    let item = missing(&s.catalog, &db, None, false).pop().unwrap();
    assert!(item.complete_only);
    apply(&mut s, vec![(item.clone(), Ok(ProbeInfo::default()))]).unwrap();
    assert_eq!(lens_of(&s, id), Some(warp));
    assert_eq!(Plan::new(&mut s, &db, None, false).unwrap().len(), 1);

    let complete = EmbeddedLens { vignette: Some(Default::default()), ..warp };
    let info = ProbeInfo { embedded_lens: Some(complete), ..Default::default() };
    assert_eq!(apply(&mut s, vec![(item, Ok(info))]).unwrap(), [id]);
    assert!(Plan::new(&mut s, &db, None, false).unwrap().is_empty());
}

#[test]
fn a_replacement_reaches_copies_duplicating_existing_lookup_inputs_during_the_read() {
    use crate::cmd::lens_refresh::Plan;
    use crate::media::ProbeInfo;

    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let mut s = Session::new();
    let original = with_lens(raw(1, "50mm F1.8", false), Some(lens(-0.01)), true);
    let id = original.id;
    let mut chosen = original.clone();
    chosen.id = PhotoId(2);
    chosen.copy_of = Some(id);
    chosen.embedded_lens = Some(Box::new(EmbeddedLens { source: LensSource::Chosen, ..lens(-0.04) }));
    let mut relinked = with_lens(raw(3, "50mm F1.8", false), Some(lens(-0.05)), true);
    relinked.copy_of = Some(id);
    let mut differs = original.clone();
    differs.id = PhotoId(4);
    differs.copy_of = Some(id);
    differs.meta.focal_mm = Some(35.0);
    for photo in [original, chosen, relinked, differs] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }

    let mut plan = Plan::new(&mut s, &db, None, true).unwrap();
    let item = plan.next_batch().pop().unwrap();
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let copies = s.execute("photo.virtualCopy", &json!({"ids": [id.0, 4]})).unwrap();
    let copy = PhotoId(copies["ids"][0].as_u64().unwrap());
    let duplicate = PhotoId(copies["ids"][1].as_u64().unwrap());
    s.catalog.apply(crate::cmd::missing::relink_op(PhotoId(3), "/photos/elsewhere.cr3")).unwrap();
    let updated = lens(-0.03);
    let info = ProbeInfo { embedded_lens: Some(updated), ..Default::default() };
    let mut found = plan.apply(&mut s, vec![(item, Ok(info))]).unwrap();
    found.sort_unstable();
    assert_eq!(found, [id, PhotoId(4), copy, duplicate]);
    for photo in found {
        assert_eq!(lens_of(&s, photo), Some(updated));
    }
    assert_eq!(lens_of(&s, PhotoId(2)), Some(EmbeddedLens { source: LensSource::Chosen, ..lens(-0.04) }));
    assert_eq!(lens_of(&s, PhotoId(3)), Some(lens(-0.05)), "the copy relinked between its own files keeps its profile");
    assert!(Plan::new(&mut s, &db, None, false).unwrap().is_empty());

    let mut plan = Plan::new(&mut s, &db, None, true).unwrap();
    let item = plan.next_batch().pop().unwrap();
    let mut meta = s.catalog.photo(copy).unwrap().meta.clone();
    meta.focal_mm = Some(50.0);
    s.catalog.apply(Op::SetMeta { id: copy, meta: Box::new(meta) }).unwrap();
    plan.apply(&mut s, vec![(item, Ok(ProbeInfo::default()))]).unwrap();
    assert_eq!(lens_of(&s, id), Some(updated), "the copy's changed lookup inputs make the read stale");
    assert_eq!(lens_of(&s, copy), Some(updated));
    assert_eq!(Plan::new(&mut s, &db, None, false).unwrap().len(), 1);
}

#[test]
fn explicit_agent_replacements_supersede_the_desktop_queue() {
    use crate::cmd::lens_refresh::Plan;
    use crate::media::ProbeInfo;

    const CHILD: &str = "LIGHTCRAFT_TEST_LENS_SCOPE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let dir = temp_dir("agent-scope");
        std::fs::write(dir.join("lenses.xml"), DB).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::lens_refresh::explicit_agent_replacements_supersede_the_desktop_queue"])
            .env(CHILD, "1")
            .env(crate::lens_profiles::ENV, &dir)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let out = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && out.contains("1 passed"), "{out}\n{}", String::from_utf8_lossy(&output.stderr));
        return;
    }

    let mut s = Session::new();
    let id = PhotoId(1);
    let complete = EmbeddedLens { vignette: Some(Default::default()), ..lens(-0.01) };
    let photo = with_lens(raw(id.0, "50mm F1.8", false), Some(complete), true);
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.media.file_probe = Some(Arc::new(|_| Ok(ProbeInfo::default())));
    let db = crate::lens_profiles::database().unwrap();
    assert_eq!(Plan::new(&mut s, &db, None, true).unwrap().len(), 1);

    assert!(Plan::new(&mut s, &db, Some(&[id]), false).unwrap().is_empty());
    for params in [json!({}), json!({"ids": [id.0], "all": false})] {
        assert_eq!(s.execute("library.refreshLensProfiles", &params).unwrap()["checked"], 0);
        assert_eq!(lens_of(&s, id), Some(complete));
    }
    assert_eq!(Plan::new(&mut s, &db, None, false).unwrap().len(), 1, "the desktop sweep can still resume the replacement");
    assert_eq!(s.execute("library.refreshLensProfiles", &json!({"ids": [id.0], "all": true})).unwrap()["checked"], 1);
    assert_eq!(lens_of(&s, id), None, "an explicit replacement can remove a superseded profile");
    assert!(Plan::new(&mut s, &db, None, false).unwrap().is_empty());

    let old_db = db_with_shading();
    s.catalog.apply(Op::SetEmbeddedLens { id, lens: Some(Box::new(complete)) }).unwrap();
    let mut old = Plan::new(&mut s, &old_db, None, true).unwrap();
    let item = old.next_batch().pop().unwrap();
    assert_ne!(item.checked, crate::lens_profiles::stamp(&db));
    s.media.file_probe = Some(Arc::new(move |_| Ok(ProbeInfo { embedded_lens: Some(complete), ..Default::default() })));
    let result = s.execute("library.refreshLensProfiles", &json!({"all": true})).unwrap();
    assert_eq!(result["checked"], 1);
    assert_eq!(result["found"], json!([]), "the newer database returned the same correction");
    old.apply(&mut s, vec![(item, Ok(ProbeInfo::default()))]).unwrap();
    assert_eq!(lens_of(&s, id), Some(complete), "the superseded read cannot remove it");
    assert!(Plan::new(&mut s, &old_db, None, false).unwrap().is_empty());
}

/// Every render of a photo uses the one database profile the catalog holds for it: a fresh decode that looked the lens
/// up in a newer database doesn't override it (a cached preview and a fresh render agree), while the file's own
/// correction, part of the file, still comes from the decode.
#[test]
fn a_decode_never_overrides_the_photos_database_profile() {
    use crate::media::DecodedSource;
    let img = Arc::new(lightcraft_raster::Rgb32f::new(4, 4));
    let decoded = |l: EmbeddedLens| DecodedSource::new(img.clone(), Some(lightcraft_pipeline::SourceInfo { lens: Some(l), ..Default::default() }));
    let header = |l: Option<EmbeddedLens>| lightcraft_pipeline::SourceInfo { lens: l, ..Default::default() };
    assert_eq!(decoded(lens(-0.05)).info_or(header(Some(lens(-0.01)))).lens, Some(lens(-0.01)), "the catalog's profile");
    assert_eq!(decoded(lens(-0.05)).info_or(header(None)).lens, None, "none until the photo is given one");
    let file_lens = EmbeddedLens { source: LensSource::File, ..lens(-0.04) };
    assert_eq!(decoded(file_lens).info_or(header(None)).lens, Some(file_lens), "the file's own correction");
    // the original was replaced by one without a correction: the decode finds none, and the catalog's old file
    // correction isn't put back
    let none = DecodedSource::new(img.clone(), Some(lightcraft_pipeline::SourceInfo { lens: None, ..Default::default() }));
    assert_eq!(none.info_or(header(Some(file_lens))).lens, None, "no file correction the file no longer has");
    assert_eq!(none.info_or(header(Some(lens(-0.01)))).lens, Some(lens(-0.01)), "the database profile stays");
}

/// When a photo's database profile changes (a replaced database looked up again), its render key and its thumbnail
/// and variant cache keys change, so no cached render made with the old profile is shown. With the correction off
/// they change too: the decode fits the raw's starting colour through the profile's vignetting either way.
#[test]
fn a_new_database_profile_changes_the_render_and_cache_keys() {
    let mut s = Session::new();
    s.catalog.apply(Op::AddPhoto { photo: Box::new(with_lens(raw(1, "50mm F1.8", false), Some(lens(-0.01)), true)) }).unwrap();
    let id = PhotoId(1);
    let keys = |s: &mut Session| {
        let render = s.render_job(id, 800, 600, false, true).unwrap().key;
        let thumb = s.thumb_job(id, 256).unwrap().cache.unwrap().1;
        let p = s.catalog.photo(id).unwrap().clone();
        (render, thumb, Session::variant_key(&p, &p.develop, 128, 0), s.view_key(&p, true))
    };
    let before = keys(&mut s);
    s.catalog.apply(Op::SetEmbeddedLens { id, lens: Some(Box::new(lens(-0.03))) }).unwrap();
    let after = keys(&mut s);
    assert_ne!(before.0, after.0, "render key");
    assert_ne!(before.1, after.1, "thumbnail cache key");
    assert_ne!(before.2, after.2, "variant cache key");
    assert_ne!(before.3, after.3, "loupe view cache key");
    // correction off: the starting colour's fit still uses the profile, so the keys change as well
    let off = with_lens((**s.catalog.photo(id).unwrap()).clone(), Some(lens(-0.03)), false);
    s.catalog.apply(Op::SetDevelop { id, settings: off.develop.clone(), label: "Lens Corrections".into(), edited: None }).unwrap();
    let off_before = keys(&mut s);
    s.catalog.apply(Op::SetEmbeddedLens { id, lens: Some(Box::new(lens(-0.05))) }).unwrap();
    let off_after = keys(&mut s);
    assert_ne!(off_before.0, off_after.0, "render key, correction off");
    assert_ne!(off_before.1, off_after.1, "thumbnail cache key, correction off");
    assert_ne!(off_before.2, off_after.2, "variant cache key, correction off");
    assert_ne!(off_before.3, off_after.3, "loupe view cache key, correction off");
}

/// `lens.downloadDatabase` selects the folder it downloads into, so the session reads the database once it is in
/// place (a headless session would otherwise download it and go on without it); and the app's own folder is read
/// only when it is whole (its marker, written last, is there).
///
/// It selects and reloads the process-wide lens database, which other tests' cache keys follow
/// (`smart::look_checked`, `lens_profiles::cache_key`), so it runs in a child process of its own, as the other tests
/// that change that database do.
#[test]
fn the_downloaded_database_is_selected_and_read_only_when_whole() {
    use crate::{lens_profiles, lensfun_download};
    const CHILD: &str = "LIGHTCRAFT_TEST_LENS_SELECT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let config = std::env::temp_dir().join(format!("lc-lens-select-config-{}", std::process::id()));
        std::fs::create_dir_all(&config).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::lens_refresh::the_downloaded_database_is_selected_and_read_only_when_whole", "--nocapture"])
            .env(CHILD, "1")
            .env_remove(lens_profiles::ENV)
            .env("LIGHTCRAFT_CONFIG_DIR", &config)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&config);
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        // the child ran the test, not zero tests (a renamed test would otherwise pass here)
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"), "{}", String::from_utf8_lossy(&output.stdout));
        return;
    }
    if std::env::var_os(lens_profiles::ENV).is_some_and(|v| !v.is_empty()) {
        lightcraft_testkit::skip!(Input, "LIGHTCRAFT_LENSFUN_DIR names the folder in use");
        return;
    }
    let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let root = std::env::temp_dir().join(format!("lc-lens-select-{}-{unique}", std::process::id()));
    let dir = root.join("lensfun");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("lenses.xml"), DB).unwrap();
    let before = lens_profiles::host_dir();
    let mut s = Session::new();
    // nothing listens on port 1: the download fails at once, without the network
    crate::cmd::lens_refresh::start_download(&mut s, &dir, vec!["http://127.0.0.1:1/db".into()], lensfun_download::FILES).unwrap();
    assert_eq!(lens_profiles::dir().as_deref(), Some(dir.as_path()), "the session reads the folder it downloads into");
    assert!(lens_profiles::database().is_none(), "no marker: a download that never finished is not read");
    std::fs::write(dir.join(lensfun_download::MARKER), "whole").unwrap();
    lens_profiles::reload();
    assert_eq!(lens_profiles::database().map(|db| db.lenses.len()), Some(1), "whole: read");
    let t0 = std::time::Instant::now();
    while s.lensfun.running() && t0.elapsed() < std::time::Duration::from_secs(60) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    lens_profiles::use_dir(before);
    let _ = std::fs::remove_dir_all(&root);
}

/// A sweep result read before a reload changed the lookup inputs (here through a virtual copy) stamps nothing; one read after stamps as usual.
#[test]
fn a_sweep_result_read_before_a_reload_changed_the_lookup_inputs_stamps_nothing() {
    let mut s = Session::new();
    let mut copy = raw(2, "50mm F1.8", false);
    copy.copy_of = Some(PhotoId(1));
    copy.source = raw(1, "", false).source;
    for p in [raw(1, "50mm F1.8", false), copy] {
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let db = lightcraft_lensdb::LensDb::parse(DB).unwrap();
    let listed = crate::cmd::lens_refresh::missing(&s.catalog, &db, None, false);
    assert_eq!(listed.len(), 1);
    // the sweep is reading; meanwhile a reload of the copy finds the shared file changed
    let ph = s.catalog.photo(PhotoId(2)).unwrap().clone();
    let info = crate::media::ProbeInfo {
        width: ph.width,
        height: ph.height,
        file_size: ph.file_size,
        content_hash: Some("the editor saved it again".into()),
        ..Default::default()
    };
    let (mut ops, mut changed) = (Vec::new(), Vec::new());
    reload_file_ops(&mut s, PhotoId(2), &info, &mut ops, &mut changed);
    for op in ops {
        s.catalog.apply(op).unwrap();
    }
    let nothing = |m: crate::cmd::lens_refresh::Missing| vec![(m, Ok(crate::media::ProbeInfo::default()))];
    crate::cmd::lens_refresh::apply(&mut s, nothing(listed[0].clone())).unwrap();
    for id in [1, 2] {
        assert!(s.catalog.photo(PhotoId(id)).unwrap().lens_checked.is_empty(), "photo {id}: the result read the old file");
    }
    assert_eq!(crate::cmd::lens_refresh::missing(&s.catalog, &db, None, false).len(), 1, "so the next sweep reads it again");
    // control: a read listed after the change is remembered
    let fresh = crate::cmd::lens_refresh::missing(&s.catalog, &db, None, false);
    crate::cmd::lens_refresh::apply(&mut s, nothing(fresh[0].clone())).unwrap();
    assert!(!s.catalog.photo(PhotoId(1)).unwrap().lens_checked.is_empty(), "a read of the current file is remembered");
}

/// Two profiles share a lens name; the lens maker the file names picks between them. A partial profile is
/// judged against the one of its own maker, not the other.
#[test]
fn the_sweep_judges_a_partial_profile_against_its_lens_makers_profile() {
    use crate::cmd::lens_refresh::missing;
    let db = lightcraft_lensdb::LensDb::parse(
        r#"<lensdatabase>
  <camera><maker>Testcam</maker><model>TC-1</model><mount>T</mount><cropfactor>1</cropfactor></camera>
  <lens><maker>Alpha</maker><model>50mm f/1.8</model><mount>T</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="50" k1="-0.01" /></calibration></lens>
  <lens><maker>Beta</maker><model>50mm f/1.8</model><mount>T</mount><cropfactor>1</cropfactor>
    <calibration><distortion model="poly3" focal="50" k1="-0.01" />
    <vignetting model="pa" focal="50" aperture="1.8" k1="-0.5" k2="0" k3="0"/></calibration></lens></lensdatabase>"#,
    )
    .unwrap();
    let mut s = Session::new();
    for (id, make) in [(1, "Alpha"), (2, "Beta")] {
        let mut p = with_lens(raw(id, "50mm F1.8", true), Some(lens(-0.01)), false);
        p.meta.lens_make = make.into();
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let listed = missing(&s.catalog, &db, None, false);
    assert_eq!(listed.iter().map(|m| m.id.0).collect::<Vec<_>>(), [2], "only the maker whose profile has shading is retried");
    assert!(listed[0].automatic);
}
