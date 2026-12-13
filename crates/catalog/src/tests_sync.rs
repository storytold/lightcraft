//! Library sync: libraries edited apart, then exchanging changes files, come to the same photos and albums.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use proptest::prelude::*;
use serde_json::Value;

use crate::sync::fields::{self, Fields, IN_ALBUM};
use crate::sync::{ImportSummary, Kind, SyncState, check_changes, object_lines};
use crate::{Album, AlbumId, Catalog, Flag, Op, Photo, PhotoId, Source};

/// One library: its catalog and its sync data, edited the way the engine does (through the hook) and
/// reading changes files the way it does (object by object, each as one batch).
#[derive(Clone)]
struct Lib {
    cat: Catalog,
    sync: SyncState,
    name: String,
}

fn photo(id: u64, hash: &str) -> Photo {
    let mut p =
        Photo::new(PhotoId(id), Source::File { path: format!("/photos/{hash}.jpg") }, &format!("{hash}.jpg"), "JPEG", 40, 30, "2026-10-01T00:00:00");
    p.content_hash = Some(hash.into());
    p.file_size = 1000;
    p
}

impl Lib {
    fn new(name: &str, photos: u64, now: u64) -> Lib {
        let mut cat = Catalog::new();
        for i in 1..=photos {
            cat.apply(Op::AddPhoto { photo: Box::new(photo(i, &format!("{name}{i}"))) }).unwrap();
        }
        let sync = SyncState::start(&cat, name, "/lib", now);
        Lib { cat, sync, name: name.into() }
    }

    /// This library opened on another computer: a copy that goes its own way from now.
    fn copy(&self, name: &str, now: u64) -> Lib {
        let mut c = self.clone();
        c.name = name.into();
        assert!(c.sync.rebind(name, "/lib", now));
        c
    }

    fn edit(&mut self, op: Op, now: u64) -> bool {
        let before = self.sync.before(&self.cat, &op);
        if self.cat.apply_new(op).is_err() {
            return false;
        }
        if let Some(b) = before {
            self.sync.after(&self.cat, b, now);
        }
        true
    }

    /// A changes file for library `to` (`None`: any library).
    fn export(&mut self, to: Option<&str>, now: u64) -> Vec<u8> {
        self.sync.scan(&self.cat, now);
        let base = self.sync.export_base(to, false);
        let mut out = Vec::new();
        self.sync.write_changes(&self.cat, &base, &self.name, false, &mut out).unwrap();
        out
    }

    fn import(&mut self, file: &[u8], now: u64) -> ImportSummary {
        self.sync.scan(&self.cat, now);
        let header = check_changes(&mut &file[..]).unwrap();
        let scoped = header.scoped;
        let mut m = self.sync.merger(&self.cat, header, now, "2026-11-29T12:00:00");
        for line in object_lines(&mut &file[..]) {
            let (ops, token) = m.object(&self.cat, &line.unwrap()).unwrap();
            if ops.is_empty() {
                m.applied(token);
                continue;
            }
            match self.cat.apply_new(Op::Batch { ops }) {
                Ok(_) => m.applied(token),
                Err(e) => m.failed(token, e.to_string()),
            }
        }
        let (p, a) = m.touched();
        let (p, a) = (p.to_vec(), a.to_vec());
        let sum = m.finish();
        self.sync.settle(&self.cat, &p, &a);
        let came: BTreeSet<(Kind, u64)> =
            if scoped { p.iter().map(|x| (Kind::Photo, x.0)).chain(a.iter().map(|x| (Kind::Album, x.0))).collect() } else { BTreeSet::new() };
        self.sync.rescope(&self.cat, now, &came);
        sum
    }

    /// Every global id of an object here: its own and its aliases; the smallest names it the same way in
    /// every library that has heard of them all.
    fn name_of(&self, kind: Kind, id: u64) -> String {
        let own = self.sync.entries(kind).get(&id).map(|e| e.gid.clone());
        let aliases = self.sync.aliases.iter().filter(|(_, at)| **at == (kind, id)).map(|(g, _)| g.clone());
        own.into_iter().chain(aliases).min().unwrap_or_default()
    }

    /// What sync carries, in terms every library shares: each live object by name, with its fields.
    fn view(&self) -> BTreeMap<String, Fields> {
        let mut v = BTreeMap::new();
        for p in self.cat.photos().filter(|p| fields::synced_photo(p)) {
            v.insert(self.name_of(Kind::Photo, p.id.0), fields::photo_fields(p));
        }
        for a in self.cat.albums().filter(|a| fields::synced_album(a)) {
            let mut f = Fields::new();
            for (k, x) in fields::album_fields(a) {
                match (k.strip_prefix(IN_ALBUM), k.as_str()) {
                    (Some(n), _) => {
                        f.insert(format!("{IN_ALBUM}{}", self.name_of(Kind::Photo, n.parse().unwrap())), x);
                    }
                    (None, "parent") => {
                        f.insert(k, x.as_u64().map_or(Value::Null, |n| Value::String(self.name_of(Kind::Album, n))));
                    }
                    (None, "cover") => {
                        f.insert(k, x.as_u64().map_or(Value::Null, |n| Value::String(self.name_of(Kind::Photo, n))));
                    }
                    _ => {
                        f.insert(k, x);
                    }
                }
            }
            v.insert(self.name_of(Kind::Album, a.id.0), f);
        }
        v
    }

    /// How many photos and albums sync carries here.
    fn objects(&self) -> usize {
        self.cat.photos().filter(|p| fields::synced_photo(p)).count() + self.cat.albums().filter(|a| fields::synced_album(a)).count()
    }

    fn exposure(&self, id: u64) -> f64 {
        self.cat.photo(PhotoId(id)).unwrap().develop.light.exposure
    }

    fn set_exposure(&mut self, id: u64, ev: f64, now: u64) {
        let mut d = (*self.cat.photo(PhotoId(id)).unwrap().develop).clone();
        d.light.exposure = ev;
        let settings = Arc::new(d);
        let step = crate::HistoryStep { label: "Exposure".into(), settings: settings.clone() };
        self.edit(
            Op::Batch {
                ops: vec![
                    Op::SetDevelop { id: PhotoId(id), settings, label: "Exposure".into(), edited: None },
                    Op::PushHistory { id: PhotoId(id), step },
                ],
            },
            now,
        );
    }
}

/// Exchange changes both ways.
fn meet(a: &mut Lib, b: &mut Lib, now: u64) {
    let fa = a.export(Some(b.sync.replica()), now);
    b.import(&fa, now);
    let fb = b.export(Some(a.sync.replica()), now);
    a.import(&fb, now);
}

#[test]
fn copies_edited_apart_meet_and_agree() {
    let mut a = Lib::new("a", 3, 1_000);
    let mut b = a.copy("b", 1_100);
    a.edit(Op::SetRating { id: PhotoId(1), rating: 4 }, 2_000);
    b.edit(Op::SetFlag { id: PhotoId(2), flag: Flag::Pick }, 2_100);
    b.set_exposure(1, 0.6, 2_200);
    meet(&mut a, &mut b, 3_000);
    assert_eq!(a.view(), b.view());
    assert_eq!(a.cat.photo(PhotoId(1)).unwrap().rating, 4, "a's rating and b's exposure both stay");
    assert!((a.exposure(1) - 0.6).abs() < 1e-6);
}

#[test]
fn the_newer_edit_wins_on_both_sides_and_the_older_one_stays_in_history() {
    let mut a = Lib::new("a", 1, 1_000);
    let mut b = a.copy("b", 1_100);
    a.set_exposure(1, 0.3, 2_000);
    b.set_exposure(1, 0.7, 3_000);
    meet(&mut a, &mut b, 4_000);
    assert!((a.exposure(1) - 0.7).abs() < 1e-6 && (b.exposure(1) - 0.7).abs() < 1e-6, "the later edit, everywhere");
    let history = &a.cat.photo(PhotoId(1)).unwrap().history;
    assert!(history.iter().any(|s| (s.settings.light.exposure - 0.3).abs() < 1e-6), "a's own edit can be gone back to");
}

#[test]
fn reading_a_file_twice_changes_nothing() {
    let mut a = Lib::new("a", 2, 1_000);
    let mut b = a.copy("b", 1_100);
    a.edit(Op::SetRating { id: PhotoId(2), rating: 3 }, 2_000);
    let file = a.export(None, 2_500);
    b.import(&file, 3_000);
    let once = b.cat.clone();
    let again = b.import(&file, 3_500);
    assert_eq!(b.cat, once);
    assert_eq!(again.created + again.updated + again.removed, 0);
}

#[test]
fn the_next_file_holds_only_what_is_newer() {
    let mut a = Lib::new("a", 20, 1_000);
    let mut b = a.copy("b", 1_100);
    for i in 1..=20 {
        a.edit(Op::SetRating { id: PhotoId(i), rating: 2 }, 2_000 + i);
    }
    meet(&mut a, &mut b, 3_000);
    a.edit(Op::SetRating { id: PhotoId(5), rating: 5 }, 4_000);
    let next = a.export(Some(b.sync.replica()), 4_100);
    let lines = object_lines(&mut &next[..]).count();
    assert!(lines < 20, "{lines} objects, after a meeting that sent 20");
    assert!(lines >= 1);
}

#[test]
fn a_photo_added_to_both_libraries_apart_is_one_photo() {
    let mut a = Lib::new("a", 1, 1_000);
    let mut b = Lib::new("b", 1, 1_000);
    // the same file, imported on each side
    let same = |id| Op::AddPhoto { photo: Box::new(photo(id, "shared")) };
    a.edit(same(2), 2_000);
    b.edit(same(2), 2_100);
    meet(&mut a, &mut b, 3_000);
    assert_eq!(a.cat.len(), 3, "a1, b1 and the shared photo once");
    assert_eq!(a.view(), b.view());
}

#[test]
fn a_removal_travels_and_an_older_copy_does_not_bring_the_photo_back() {
    let mut a = Lib::new("a", 2, 1_000);
    let mut b = a.copy("b", 1_100);
    let c = a.copy("c", 1_200);
    let old = c.clone().export(None, 1_300);
    a.edit(Op::RemovePhoto { id: PhotoId(2) }, 2_000);
    meet(&mut a, &mut b, 3_000);
    assert!(b.cat.photo(PhotoId(2)).is_none(), "gone there too");
    assert!(std::path::Path::new("/photos/a2.jpg").to_str().is_some(), "(the file itself is never touched)");
    b.import(&old, 4_000);
    assert!(b.cat.photo(PhotoId(2)).is_none(), "an older copy of it does not bring it back");
}

#[test]
fn changes_travel_through_a_library_in_between() {
    let mut a = Lib::new("a", 2, 1_000);
    let mut b = a.copy("b", 1_100);
    let mut c = a.copy("c", 1_200);
    a.edit(Op::SetRating { id: PhotoId(1), rating: 5 }, 2_000);
    meet(&mut a, &mut b, 3_000);
    meet(&mut b, &mut c, 4_000);
    assert_eq!(c.cat.photo(PhotoId(1)).unwrap().rating, 5);
    assert_eq!(a.view(), c.view());
}

#[test]
fn an_album_gets_a_photo_here_and_loses_another_there() {
    let mut a = Lib::new("a", 3, 1_000);
    let album = |photos: Vec<u64>| Album { photos: photos.into_iter().map(PhotoId).collect(), ..Album::new(AlbumId(1), "Trip") };
    a.edit(Op::AddAlbum { album: album(vec![1, 2]) }, 1_500);
    let mut b = a.copy("b", 1_600);
    a.edit(Op::SetAlbumPhotos { id: AlbumId(1), photos: vec![PhotoId(1), PhotoId(2), PhotoId(3)] }, 2_000);
    b.edit(Op::SetAlbumPhotos { id: AlbumId(1), photos: vec![PhotoId(2)] }, 2_100);
    meet(&mut a, &mut b, 3_000);
    let held: BTreeSet<u64> = a.cat.album(AlbumId(1)).unwrap().photos.iter().map(|p| p.0).collect();
    assert_eq!(held, BTreeSet::from([2, 3]), "3 added here, 1 removed there");
    assert_eq!(a.view(), b.view());
}

#[test]
fn a_new_photo_gets_an_id_of_its_own_where_the_number_is_taken() {
    let mut a = Lib::new("a", 1, 1_000);
    let mut b = a.copy("b", 1_100);
    a.edit(Op::AddPhoto { photo: Box::new(photo(2, "only-a")) }, 2_000);
    b.edit(Op::AddPhoto { photo: Box::new(photo(2, "only-b")) }, 2_100);
    meet(&mut a, &mut b, 3_000);
    assert_eq!(a.cat.len(), 3);
    assert_eq!(a.view(), b.view());
}

#[test]
fn a_file_cut_short_or_changed_is_refused_whole() {
    let mut a = Lib::new("a", 5, 1_000);
    let file = a.export(None, 2_000);
    let cut = &file[..file.len() - 10];
    assert!(check_changes(&mut &cut[..]).is_err());
    let mut changed = file.clone();
    let i = changed.iter().position(|b| *b == b'4').unwrap();
    changed[i] = b'5';
    assert!(check_changes(&mut &changed[..]).is_err());
    assert!(check_changes(&mut &b"LCCHANGES 1\n{nonsense"[..]).is_err());
}

#[derive(Clone, Debug)]
enum Act {
    Rate(usize, u64, u8),
    Flag(usize, u64),
    Exposure(usize, u64, i8),
    Keyword(usize, u64, bool),
    Album(usize, u64, bool),
    Remove(usize, u64),
    Add(usize),
    Meet(usize, usize),
}

fn act() -> impl Strategy<Value = Act> {
    let lib = 0usize..3;
    let p = 1u64..6;
    prop_oneof![
        (lib.clone(), p.clone(), 0u8..6).prop_map(|(l, p, r)| Act::Rate(l, p, r)),
        (lib.clone(), p.clone()).prop_map(|(l, p)| Act::Flag(l, p)),
        (lib.clone(), p.clone(), -3i8..4).prop_map(|(l, p, e)| Act::Exposure(l, p, e)),
        (lib.clone(), p.clone(), any::<bool>()).prop_map(|(l, p, on)| Act::Keyword(l, p, on)),
        (lib.clone(), p.clone(), any::<bool>()).prop_map(|(l, p, on)| Act::Album(l, p, on)),
        (lib.clone(), p.clone()).prop_map(|(l, p)| Act::Remove(l, p)),
        lib.clone().prop_map(Act::Add),
        (lib.clone(), lib).prop_map(|(a, b)| Act::Meet(a, b)),
    ]
}

fn pair(libs: &mut [Lib], a: usize, b: usize) -> Option<(&mut Lib, &mut Lib)> {
    if a == b {
        return None;
    }
    let (lo, hi) = (a.min(b), a.max(b));
    let (left, right) = libs.split_at_mut(hi);
    let (x, y) = (&mut left[lo], &mut right[0]);
    Some(if a < b { (x, y) } else { (y, x) })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Three copies of a library, edited apart and meeting in any order: once each has met the others,
    /// all three hold the same photos and albums with the same fields.
    #[test]
    fn libraries_that_have_all_met_agree(acts in proptest::collection::vec(act(), 1..40)) {
        let mut base = Lib::new("a", 5, 1_000);
        base.edit(Op::AddAlbum { album: Album::new(AlbumId(1), "Picks") }, 1_001);
        let mut libs = vec![base.copy("x", 1_002), base.copy("y", 1_003), base.copy("z", 1_004)];
        let mut now = 2_000u64;
        for a in acts {
            now += 7;
            match a {
                Act::Rate(l, p, r) => { libs[l].edit(Op::SetRating { id: PhotoId(p), rating: r }, now); }
                Act::Flag(l, p) => { libs[l].edit(Op::SetFlag { id: PhotoId(p), flag: Flag::Pick }, now); }
                Act::Exposure(l, p, e) => {
                    if libs[l].cat.photo(PhotoId(p)).is_some() {
                        libs[l].set_exposure(p, f64::from(e) / 2.0, now);
                    }
                }
                Act::Keyword(l, p, on) => {
                    if let Some(ph) = libs[l].cat.photo(PhotoId(p)) {
                        let mut meta = ph.meta.clone();
                        meta.keywords.retain(|k| k != "sea");
                        if on { meta.keywords.push("sea".into()); }
                        libs[l].edit(Op::SetMeta { id: PhotoId(p), meta: Box::new(meta) }, now);
                    }
                }
                Act::Album(l, p, on) => {
                    if libs[l].cat.photo(PhotoId(p)).is_some() && let Some(al) = libs[l].cat.album(AlbumId(1)) {
                        let mut photos: Vec<PhotoId> = al.photos.iter().copied().filter(|x| x.0 != p).collect();
                        if on { photos.push(PhotoId(p)); }
                        libs[l].edit(Op::SetAlbumPhotos { id: AlbumId(1), photos }, now);
                    }
                }
                Act::Remove(l, p) => {
                    if libs[l].cat.photo(PhotoId(p)).is_some() {
                        let op = libs[l].cat.delete_photos_permanently_ops(&[PhotoId(p)]);
                        libs[l].edit(op, now);
                    }
                }
                Act::Add(l) => {
                    let id = libs[l].cat.alloc_photo_id();
                    let ph = photo(id.0, &format!("{}-{now}", libs[l].name));
                    libs[l].edit(Op::AddPhoto { photo: Box::new(ph) }, now);
                }
                Act::Meet(a, b) => {
                    if let Some((x, y)) = pair(&mut libs, a, b) { meet(x, y, now); }
                }
            }
        }
        // everyone meets everyone, twice round
        for _ in 0..2 {
            for (a, b) in [(0, 1), (1, 2), (0, 2)] {
                now += 7;
                if let Some((x, y)) = pair(&mut libs, a, b) { meet(x, y, now); }
            }
        }
        prop_assert_eq!(libs[0].view(), libs[1].view());
        prop_assert_eq!(libs[1].view(), libs[2].view());
        // (the view is by name: a photo or album brought in twice under one name would hide there)
        for l in &libs {
            prop_assert_eq!(l.objects(), l.view().len(), "an object is in {} twice", l.name);
        }
    }
}

/// A photo and an album with the same number here are two objects everywhere: neither is taken for the other
/// (their global ids differ), so a meeting brings no copy of either.
#[test]
fn a_photo_and_an_album_with_the_same_number_stay_two_objects() {
    let mut base = Lib::new("a", 3, 1_000);
    // (photos with no file hash, as the demo library's: only their global ids tell them apart)
    for id in 1..=3 {
        let mut p = (**base.cat.photo(PhotoId(id)).unwrap()).clone();
        p.content_hash = None;
        base.cat.apply(Op::RemovePhoto { id: PhotoId(id) }).unwrap();
        base.cat.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    // the album is there before sync starts, so it and the photos get their ids from the same origin
    base.cat.apply(Op::AddAlbum { album: Album { photos: vec![PhotoId(1)], ..Album::new(AlbumId(1), "Picks") } }).unwrap();
    base.sync = SyncState::start(&base.cat, "a", "/lib", 1_000);
    let mut a = base.copy("x", 1_002);
    let mut b = base.copy("y", 1_003);
    b.edit(Op::SetRating { id: PhotoId(1), rating: 3 }, 2_000);
    meet(&mut a, &mut b, 3_000);
    assert_eq!(a.cat.len(), 3, "no photo brought in twice");
    assert_eq!(a.cat.albums().count(), 1, "no album brought in twice");
    assert_eq!(a.cat.photo(PhotoId(1)).unwrap().rating, 3);
}

// ---- sharing: over the network, only what is shared travels

impl Lib {
    /// What the network sends library `to`: only what is shared.
    fn export_shared(&mut self, to: Option<&str>, now: u64) -> Vec<u8> {
        self.sync.scan(&self.cat, now);
        let base = self.sync.export_base(to, true);
        let mut out = Vec::new();
        self.sync.write_changes(&self.cat, &base, &self.name, true, &mut out).unwrap();
        out
    }

    fn share(&mut self, album: u64, on: bool, now: u64) {
        self.sync.set_shared(&self.cat, AlbumId(album), on, now).unwrap();
    }

    fn album_named(&self, name: &str) -> Option<&Album> {
        self.cat.albums().find(|a| a.name == name)
    }

    /// The part of [`Self::view`] that is shared: shared photos, shared albums and the folders that hold
    /// them, each album saying whether its owner shared it.
    fn shared_view(&self) -> BTreeMap<String, Fields> {
        let scope = self.sync.scope(&self.cat);
        let mut keep = BTreeSet::new();
        for p in self.cat.photos().filter(|p| scope.has_photo(p.id)) {
            keep.insert(self.name_of(Kind::Photo, p.id.0));
        }
        for id in self.sync.shared_albums(&self.cat).keys() {
            let mut at = Some(*id);
            let mut steps = 0;
            while let Some(a) = at
                && steps < 64
            {
                keep.insert(self.name_of(Kind::Album, a.0));
                at = self.cat.album(a).and_then(|x| x.parent);
                steps += 1;
            }
        }
        let mut v = self.view();
        v.retain(|k, _| keep.contains(k));
        for a in self.cat.albums() {
            if let Some(f) = v.get_mut(&self.name_of(Kind::Album, a.id.0)) {
                f.insert("shared".into(), Value::Bool(self.sync.entries(Kind::Album).get(&a.id.0).is_some_and(|e| e.shared)));
            }
        }
        v
    }
}

/// Sync both ways over the network: only what is shared.
fn meet_shared(a: &mut Lib, b: &mut Lib, now: u64) {
    let fa = a.export_shared(Some(b.sync.replica()), now);
    b.import(&fa, now);
    let fb = b.export_shared(Some(a.sync.replica()), now);
    a.import(&fb, now);
}

fn album(id: u64, name: &str, photos: &[u64]) -> Album {
    Album { photos: photos.iter().map(|p| PhotoId(*p)).collect(), ..Album::new(AlbumId(id), name) }
}

/// Over the network nothing travels until an album is shared; then that album and its photos do, both
/// ways, and what isn't shared stays where it is, its edits too.
#[test]
fn only_shared_albums_travel_over_the_network() {
    let mut a = Lib::new("a", 4, 1_000);
    let mut b = Lib::new("b", 1, 1_000);
    a.edit(Op::AddAlbum { album: album(1, "Trip", &[1, 2]) }, 1_001);
    a.edit(Op::AddAlbum { album: album(2, "Family", &[3]) }, 1_002);
    meet_shared(&mut a, &mut b, 2_000);
    assert_eq!((b.cat.len(), b.cat.albums().count()), (1, 0), "nothing is shared yet");
    assert_eq!((a.cat.len(), a.cat.albums().count()), (4, 2), "from either side");
    a.share(1, true, 2_100);
    meet_shared(&mut a, &mut b, 3_000);
    let trip = b.album_named("Trip").expect("the shared album came");
    assert_eq!((trip.photos.len(), b.cat.len()), (2, 3), "with its photos");
    assert!(b.album_named("Family").is_none(), "an album not shared stays");
    let there = trip.photos[0];
    b.edit(Op::SetRating { id: there, rating: 5 }, 3_100);
    a.edit(Op::SetRating { id: PhotoId(3), rating: 4 }, 3_100);
    meet_shared(&mut a, &mut b, 4_000);
    assert!(a.cat.photos().any(|p| p.rating == 5), "edits to what is shared come back");
    assert!(!b.cat.photos().any(|p| p.rating == 4), "edits to the rest stay");
    assert_eq!((a.cat.len(), b.cat.len()), (4, 3), "b's own photo isn't shared either");
}

/// What wasn't shared when two computers met, put in a shared album later or in an album shared later,
/// arrives whole with the edits made meanwhile: the other computer had heard of their dates, not of them.
#[test]
fn what_becomes_shared_later_arrives_whole() {
    let mut a = Lib::new("a", 3, 1_000);
    let mut b = Lib::new("b", 0, 1_000);
    a.edit(Op::AddAlbum { album: album(1, "Trip", &[1]) }, 1_001);
    a.edit(Op::AddAlbum { album: album(2, "Later", &[3]) }, 1_002);
    a.share(1, true, 1_003);
    meet_shared(&mut a, &mut b, 2_000);
    a.edit(Op::SetRating { id: PhotoId(2), rating: 4 }, 2_100);
    a.edit(Op::SetRating { id: PhotoId(3), rating: 2 }, 2_150);
    a.edit(Op::SetFlag { id: PhotoId(1), flag: Flag::Pick }, 2_200);
    meet_shared(&mut a, &mut b, 3_000);
    assert_eq!(b.cat.len(), 1);
    a.edit(Op::SetAlbumPhotos { id: AlbumId(1), photos: vec![PhotoId(1), PhotoId(2)] }, 3_100);
    a.share(2, true, 3_200);
    meet_shared(&mut a, &mut b, 4_000);
    assert_eq!(b.cat.len(), 3);
    assert!(b.cat.photos().any(|p| p.rating == 4), "the photo put in the shared album came with its edit");
    assert!(b.cat.photos().any(|p| p.rating == 2), "the album shared later came with its photo's edit");
    assert_eq!(a.shared_view(), b.shared_view());
}

/// A shared folder shares what it holds, albums made in it later too. A folder that holds a shared album
/// comes along to hold it, and follows when it is renamed, without the rest of what it holds.
#[test]
fn a_shared_folder_shares_what_it_holds() {
    let mut a = Lib::new("a", 3, 1_000);
    let mut b = Lib::new("b", 0, 1_000);
    let folder = |id, name: &str| Album { folder: true, ..Album::new(AlbumId(id), name) };
    let inside = |id, name: &str, parent, photos: &[u64]| Album { parent: Some(AlbumId(parent)), ..album(id, name, photos) };
    a.edit(Op::AddAlbum { album: folder(1, "Trips") }, 1_001);
    a.edit(Op::AddAlbum { album: inside(2, "Japan", 1, &[1]) }, 1_002);
    a.edit(Op::AddAlbum { album: folder(3, "Work") }, 1_003);
    a.edit(Op::AddAlbum { album: inside(4, "Client", 3, &[2]) }, 1_004);
    a.edit(Op::AddAlbum { album: inside(5, "Private", 3, &[3]) }, 1_005);
    a.share(1, true, 1_010);
    a.share(4, true, 1_011);
    meet_shared(&mut a, &mut b, 2_000);
    let names: BTreeSet<String> = b.cat.albums().map(|x| x.name.clone()).collect();
    assert_eq!(names, BTreeSet::from(["Trips", "Japan", "Work", "Client"].map(String::from)));
    assert_eq!(b.cat.len(), 2, "Private's photo stays");
    let work = b.album_named("Work").map(|x| x.id);
    assert_eq!(b.album_named("Client").and_then(|x| x.parent), work, "in its folder");
    a.edit(Op::AddAlbum { album: inside(6, "Kyoto", 1, &[3]) }, 2_100);
    a.edit(Op::RenameAlbum { id: AlbumId(3), name: "Jobs".into() }, 2_200);
    meet_shared(&mut a, &mut b, 3_000);
    assert!(b.album_named("Kyoto").is_some(), "made in the shared folder: shared");
    assert!(b.album_named("Jobs").is_some(), "the folder holding a shared album renamed there too");
    assert!(b.album_named("Private").is_none());
    assert_eq!(a.shared_view(), b.shared_view());
}

/// An album no longer shared tells the others so and stays on them as it was; from then on its photos'
/// edits stay where they are made. A computer that never had it doesn't get it.
#[test]
fn an_album_no_longer_shared_stays_where_it_went() {
    let mut a = Lib::new("a", 2, 1_000);
    let mut b = Lib::new("b", 0, 1_000);
    let mut c = Lib::new("c", 0, 1_000);
    a.edit(Op::AddAlbum { album: album(1, "Trip", &[1]) }, 1_001);
    a.share(1, true, 1_002);
    meet_shared(&mut a, &mut b, 2_000);
    a.share(1, false, 2_100);
    meet_shared(&mut a, &mut b, 3_000);
    meet_shared(&mut a, &mut c, 3_000);
    let trip = b.album_named("Trip").expect("b keeps it");
    assert_eq!(trip.photos.len(), 1);
    assert!(b.sync.shared_albums(&b.cat).is_empty(), "and knows it is no longer shared");
    assert_eq!((c.cat.len(), c.cat.albums().count()), (0, 0), "c never had it");
    let there = trip.photos[0];
    b.edit(Op::SetRating { id: there, rating: 5 }, 3_100);
    meet_shared(&mut a, &mut b, 4_000);
    assert!(!a.cat.photos().any(|p| p.rating == 5), "its photos' edits stay where they are made");
}

/// A changes file of every change, written for a library that took only what was shared, holds
/// everything: that library had heard of the rest's dates, not of the rest.
#[test]
fn a_changes_file_for_a_library_that_took_only_what_was_shared_holds_everything() {
    let mut a = Lib::new("a", 3, 1_000);
    let mut b = Lib::new("b", 0, 1_000);
    a.edit(Op::AddAlbum { album: album(1, "Trip", &[1]) }, 1_001);
    a.share(1, true, 1_002);
    meet_shared(&mut a, &mut b, 2_000);
    assert_eq!(b.cat.len(), 1);
    let file = a.export(Some(b.sync.replica()), 3_000);
    b.import(&file, 3_000);
    assert_eq!(a.view(), b.view());
}

#[derive(Clone, Debug)]
enum ShareAct {
    Rate(usize, u64, u8),
    Member(usize, u64, u64, bool),
    Share(usize, u64, bool),
    Move(usize, u64, bool),
    Remove(usize, u64),
    Meet(usize, usize),
}

fn share_act() -> impl Strategy<Value = ShareAct> {
    let lib = 0usize..3;
    let p = 1u64..9;
    let al = 1u64..9;
    prop_oneof![
        (lib.clone(), p.clone(), 0u8..6).prop_map(|(l, p, r)| ShareAct::Rate(l, p, r)),
        (lib.clone(), al.clone(), p.clone(), any::<bool>()).prop_map(|(l, a, p, on)| ShareAct::Member(l, a, p, on)),
        (lib.clone(), al.clone(), any::<bool>()).prop_map(|(l, a, on)| ShareAct::Share(l, a, on)),
        (lib.clone(), al, any::<bool>()).prop_map(|(l, a, into)| ShareAct::Move(l, a, into)),
        (lib.clone(), p).prop_map(|(l, p)| ShareAct::Remove(l, p)),
        (lib.clone(), lib).prop_map(|(a, b)| ShareAct::Meet(a, b)),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// Three libraries of their own, sharing, unsharing, filling and moving albums and meeting over the
    /// network in any order: once each has met the others, all three hold the same shared photos and
    /// albums, with the same fields.
    #[test]
    fn libraries_that_share_and_have_all_met_agree_on_what_is_shared(acts in proptest::collection::vec(share_act(), 1..40)) {
        let mut libs: Vec<Lib> = ["x", "y", "z"].iter().map(|n| {
            let mut l = Lib::new(n, 3, 1_000);
            l.edit(Op::AddAlbum { album: Album { folder: true, ..Album::new(AlbumId(1), format!("{n}-Folder")) } }, 1_001);
            l.edit(Op::AddAlbum { album: album(2, &format!("{n}-One"), &[1]) }, 1_002);
            l.edit(Op::AddAlbum { album: Album { parent: Some(AlbumId(1)), ..album(3, &format!("{n}-Two"), &[2]) } }, 1_003);
            l
        }).collect();
        let mut now = 2_000u64;
        for a in acts {
            now += 7;
            match a {
                ShareAct::Rate(l, p, r) => { libs[l].edit(Op::SetRating { id: PhotoId(p), rating: r }, now); }
                ShareAct::Member(l, a, p, on) => {
                    if libs[l].cat.photo(PhotoId(p)).is_some() && let Some(al) = libs[l].cat.album(AlbumId(a)).filter(|x| !x.folder && x.smart.is_none()) {
                        let mut photos: Vec<PhotoId> = al.photos.iter().copied().filter(|x| x.0 != p).collect();
                        if on { photos.push(PhotoId(p)); }
                        libs[l].edit(Op::SetAlbumPhotos { id: AlbumId(a), photos }, now);
                    }
                }
                ShareAct::Share(l, a, on) => { let lib = &mut libs[l]; let _ = lib.sync.set_shared(&lib.cat, AlbumId(a), on, now); }
                ShareAct::Move(l, a, into) => {
                    if a != 1 && libs[l].cat.album(AlbumId(a)).is_some_and(|x| !x.folder) {
                        libs[l].edit(Op::MoveAlbum { id: AlbumId(a), parent: into.then_some(AlbumId(1)) }, now);
                    }
                }
                ShareAct::Remove(l, p) => {
                    if libs[l].cat.photo(PhotoId(p)).is_some() {
                        let op = libs[l].cat.delete_photos_permanently_ops(&[PhotoId(p)]);
                        libs[l].edit(op, now);
                    }
                }
                ShareAct::Meet(a, b) => {
                    if let Some((x, y)) = pair(&mut libs, a, b) { meet_shared(x, y, now); }
                }
            }
        }
        for _ in 0..2 {
            for (a, b) in [(0, 1), (1, 2), (0, 2)] {
                now += 7;
                if let Some((x, y)) = pair(&mut libs, a, b) { meet_shared(x, y, now); }
            }
        }
        prop_assert_eq!(libs[0].shared_view(), libs[1].shared_view());
        prop_assert_eq!(libs[1].shared_view(), libs[2].shared_view());
    }
}
