//! Journal (op log + snapshot) tests: replay(log) == state, torn tails, stale logs, damage.

use std::sync::Arc;

use lightcraft_develop::DevelopSettings;
use proptest::prelude::*;

use crate::journal::{LOG, SNAPSHOT, decode_record, encode_record};
use crate::*;

fn open(m: &MemStore) -> (Journal, Catalog, LoadReport) {
    Journal::open(Box::new(m.clone())).unwrap()
}

/// Interpret a random action against the live catalog as an op (may be invalid: then the live
/// apply fails and, like in the engine, nothing is logged).
fn op_for(c: &mut Catalog, kind: u8, a: u8, b: u8) -> Op {
    let photos: Vec<PhotoId> = c.photos().map(|p| p.id).collect();
    let albums: Vec<AlbumId> = c.albums().map(|a| a.id).collect();
    let pid = photos.get(a as usize % photos.len().max(1)).copied().unwrap_or(PhotoId(99));
    let aid = albums.get(a as usize % albums.len().max(1)).copied().unwrap_or(AlbumId(99));
    let rules = |b: u8| Filter {
        rating: b % 6,
        flag: [None, Some(Flag::Pick), Some(Flag::Reject)][b as usize % 3],
        date_from: (b % 4 == 1).then(|| "2026-01".to_string()),
        text: if b.is_multiple_of(5) { format!("{}", b % 10) } else { String::new() },
        ..Default::default()
    };
    match kind % 16 {
        0 | 1 => {
            let id = c.alloc_photo_id();
            let mut p = Photo::new(id, Source::File { path: format!("/p/{}.jpg", id.0) }, &format!("{}.jpg", id.0), "JPEG", 60, 40, "2026-01-01");
            p.content_hash = Some(format!("{:032x}", id.0 * 7919));
            Op::AddPhoto { photo: Box::new(p) }
        }
        2 => Op::SetRating { id: pid, rating: b % 7 },
        3 => Op::SetFlag { id: pid, flag: [Flag::None, Flag::Pick, Flag::Reject][b as usize % 3] },
        4 => {
            let mut d = DevelopSettings::default();
            d.light.exposure = b as f64 / 37.0 - 2.0;
            d.light.contrast = -(a as f64) * 0.37;
            let settings = Arc::new(d);
            Op::Batch {
                ops: vec![
                    Op::SetDevelop { id: pid, settings: settings.clone(), label: "Exposure".into(), edited: Some(format!("t{b}")) },
                    Op::PushHistory { id: pid, step: HistoryStep { label: "Exposure".into(), settings, start: false, control: None } },
                ],
            }
        }
        5 => {
            let id = c.alloc_album_id();
            Op::AddAlbum {
                album: Album {
                    id,
                    name: format!("A{b}"),
                    parent: None,
                    folder: b.is_multiple_of(4),
                    photos: vec![],
                    cover: None,
                    smart: None,
                    quick: false,
                    order: None,
                    photo_order: vec![],
                },
            }
        }
        6 => Op::SetAlbumPhotos { id: aid, photos: photos.iter().copied().filter(|p| (p.0 + b as u64).is_multiple_of(3)).collect() },
        7 => Op::RenameAlbum { id: aid, name: format!("Renamed {b} ✓") },
        8 => Op::SetDeleted { id: pid, deleted: b.is_multiple_of(2), deleted_at: None },
        10 => {
            let id = c.alloc_album_id();
            Op::AddAlbum { album: Album { smart: Some(Box::new(rules(b))), ..Album::new(id, format!("Smart {b}")) } }
        }
        11 => Op::SetAlbumRules { id: aid, rules: Box::new(rules(b)) },
        12 => {
            let members: Vec<PhotoId> = photos.iter().copied().filter(|p| (p.0 + b as u64).is_multiple_of(4)).collect();
            c.group_ops(pid, &members, b.is_multiple_of(2)).unwrap_or(Op::Batch { ops: vec![] })
        }
        13 => Op::Batch { ops: c.remove_from_stacks_ops(&[pid]) },
        14 => c.set_top_ops(pid).unwrap_or(Op::Batch { ops: vec![] }),
        9 if b.is_multiple_of(5) => Op::SetLabelName { label: ColorLabel::ALL[a as usize % 5], name: (a % 3 != 1).then(|| format!("Label {b}")) },
        9 if b % 7 == 5 => Op::SetKeyword {
            path: format!("travel|place {}", b % 4),
            info: (!b.is_multiple_of(3)).then(|| crate::keywords::KeywordInfo {
                person: a.is_multiple_of(2),
                synonyms: vec![format!("trip {a}")],
                ..Default::default()
            }),
        },
        9 if b % 11 == 4 => c.folder_label_op(&format!("/p/f{}", a % 4), ColorLabel::ALL.get(usize::from(b % 6)).copied()),
        9 if b % 13 == 6 => match c.album(aid) {
            Some(al) => Op::SetAlbumPhotoOrder { id: aid, order: al.photos.iter().rev().copied().chain([pid]).collect() },
            None => Op::SetAlbumOrder { id: aid, order: None },
        },
        9 if b % 7 == 3 => Op::SetAlbumOrder { id: aid, order: (!b.is_multiple_of(3)).then_some(u32::from(b % 5)) },
        9 if b.is_multiple_of(2) => {
            Op::SetFile { id: pid, file_name: format!("Renamed_{b}.jpg"), source: Source::File { path: format!("/p/Renamed_{b}.jpg") } }
        }
        9 => Op::SetCaptured { id: pid, captured: (!b.is_multiple_of(3)).then(|| format!("2026-0{}-1{}T10:{:02}:00", 1 + b % 9, b % 10, a % 60)) },
        15 => match c.photo(pid).cloned() {
            // a virtual copy: same source, own id, copy_of/copy_name set
            Some(src) => {
                let id = c.alloc_photo_id();
                let mut v = (*src).clone();
                v.id = id;
                v.copy_of = Some(pid);
                v.copy_name = Some(format!("Copy {b}"));
                Op::AddPhoto { photo: Box::new(v) }
            }
            None => Op::Batch { ops: vec![] },
        },
        _ => c.delete_permanently_ops(pid),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// replay(snapshot + log) == live state, with snapshots at random points and reopening
    /// (resuming appends) in between.
    #[test]
    fn replay_equals_state(actions in proptest::collection::vec((0u8..20, 0u8..255, 0u8..255, 0u8..12), 1..80)) {
        let m = MemStore::new();
        let (mut j, mut live, r) = open(&m);
        prop_assert!(r.created);
        for (kind, a, b, ctl) in actions {
            let op = op_for(&mut live, kind, a, b);
            if live.apply(op.clone()).is_ok() {
                j.append(&[op]).unwrap();
            }
            match ctl {
                0 => j.snapshot(&live).unwrap(),
                1 => {
                    let (j2, c2, _) = open(&m);
                    prop_assert_eq!(c2.to_snapshot(), live.to_snapshot());
                    j = j2;
                }
                _ => {}
            }
        }
        let (_, loaded, r) = open(&m);
        prop_assert_eq!(r.failed, 0);
        prop_assert_eq!(loaded.to_snapshot(), live.to_snapshot());
        // allocation continues where it left off
        prop_assert_eq!(loaded.clone().alloc_photo_id(), live.clone().alloc_photo_id());
    }
}

fn sample_catalog_with_log() -> (MemStore, Catalog, Catalog) {
    let m = MemStore::new();
    let (mut j, mut c, _) = open(&m);
    for k in 0..6u8 {
        let op = op_for(&mut c, k, k, k * 3);
        if c.apply(op.clone()).is_ok() {
            j.append(&[op]).unwrap();
        }
    }
    let before_last = c.clone();
    let op = Op::SetRating { id: c.photos().next().unwrap().id, rating: 5 };
    c.apply(op.clone()).unwrap();
    j.append(&[op]).unwrap();
    (m, before_last, c)
}

/// A crash mid-append: every possible truncation of the last record still loads (to the state
/// before that op), the torn bytes are cut off, and appending afterwards works.
#[test]
fn torn_last_record_is_tolerated() {
    let (m, before_last, full) = sample_catalog_with_log();
    let log = m.get(LOG).unwrap();
    let last_start = log[..log.len() - 1].iter().rposition(|b| *b == b'\n').unwrap() + 1;
    for cut in last_start..log.len() {
        let t = MemStore::new();
        t.set(LOG, log[..cut].to_vec());
        let (mut j, mut c, r) = open(&t);
        // the full record minus only its newline is complete and kept
        let expect = if cut == log.len() - 1 { &full } else { &before_last };
        assert_eq!(c.to_snapshot(), expect.to_snapshot(), "cut at {cut}");
        assert!(r.damaged.is_none());
        if cut < log.len() - 1 {
            assert_eq!(r.torn_bytes as usize, cut - last_start, "cut at {cut}");
        }
        // keeps working after recovery
        let id = c.photos().next().unwrap().id;
        let op = Op::SetFlag { id, flag: Flag::Reject };
        c.apply(op.clone()).unwrap();
        j.append(&[op]).unwrap();
        let (_, c2, r2) = open(&t);
        assert_eq!(c2.to_snapshot(), c.to_snapshot(), "cut at {cut}");
        assert_eq!(r2.torn_bytes, 0);
    }
    // garbage bytes (a partially flushed page) at the end are a torn tail too
    let t = MemStore::new();
    let mut g = log.clone();
    g.extend_from_slice(&[0, 0, 0, b'{', 0xff]);
    t.set(LOG, g);
    let (_, c, r) = open(&t);
    assert_eq!(c.to_snapshot(), full.to_snapshot());
    assert_eq!(r.torn_bytes, 5);
}

/// Crash after the snapshot was written but before the log was reset: the stale records are
/// skipped by sequence number.
#[test]
fn stale_log_after_snapshot_is_skipped() {
    let (m, _, full) = sample_catalog_with_log();
    let old_log = m.get(LOG).unwrap();
    let (mut j, c, _) = open(&m);
    j.snapshot(&c).unwrap();
    assert!(m.get(LOG).unwrap().is_empty());
    m.set(LOG, old_log);
    let (_, c2, r) = open(&m);
    assert_eq!(c2.to_snapshot(), full.to_snapshot());
    assert!(r.stale > 0 && r.replayed == 0);
}

/// Damage in the middle of the log (not a torn tail): recover what precedes it, keep the
/// damaged file, and write a consistent snapshot.
#[test]
fn mid_log_damage_is_preserved_and_recovered() {
    let (m, _, _) = sample_catalog_with_log();
    let log = m.get(LOG).unwrap();
    let text = String::from_utf8(log).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    assert!(lines.len() > 4);
    lines[2] = lines[2].replacen("\"op\":{\"op\":\"", "\"op\":{\"op\":\"x", 1);
    let bad = format!("{}\n", lines.join("\n")).into_bytes();
    m.set(LOG, bad.clone());
    let (_, c, r) = open(&m);
    let name = r.damaged.clone().expect("damage reported");
    assert_eq!(m.get(&name).unwrap(), bad);
    assert_eq!(r.replayed, 2);
    // the recovered state was snapshotted: reopening is clean and identical
    let (_, c2, r2) = open(&m);
    assert_eq!(c2.to_snapshot(), c.to_snapshot());
    assert!(r2.damaged.is_none());
}

/// `log` with its third record damaged, the damage spelled `mark` (so two such logs differ).
fn damaged_at_record_three(log: &[u8], mark: &str) -> Vec<u8> {
    let text = String::from_utf8(log.to_vec()).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    assert!(lines.len() > 4);
    lines[2] = lines[2].replacen("\"op\":{\"op\":\"", &format!("\"op\":{{\"op\":\"{mark}"), 1);
    format!("{}\n", lines.join("\n")).into_bytes()
}

/// A library that reaches the same change number twice with a damaged log (restored from an older
/// backup, say) keeps both damaged logs: the second never replaces the first.
#[test]
fn a_second_damaged_log_at_the_same_change_is_kept_beside_the_first() {
    let (m, _, _) = sample_catalog_with_log();
    let clean = m.get(LOG).unwrap();
    let first = damaged_at_record_three(&clean, "x");
    m.set(LOG, first.clone());
    let (_, _, r1) = open(&m);
    let name1 = r1.damaged.expect("damage reported");
    assert_eq!(m.get(&name1).unwrap(), first);

    let second = damaged_at_record_three(&clean, "y");
    m.set(LOG, second.clone());
    let (_, _, r2) = open(&m);
    let name2 = r2.damaged.expect("damage reported again");
    assert_eq!(name2, format!("{name1}-2"), "the second copy takes the next name (the web start-up reads names of this shape)");
    assert_eq!(m.get(&name1).unwrap(), first, "the first copy is untouched");
    assert_eq!(m.get(&name2).unwrap(), second);

    let third = damaged_at_record_three(&clean, "z");
    m.set(LOG, third.clone());
    let (_, _, r3) = open(&m);
    let name3 = r3.damaged.expect("damage reported a third time");
    assert_eq!(name3, format!("{name1}-3"));
    assert_eq!(m.get(&name1).unwrap(), first);
    assert_eq!(m.get(&name2).unwrap(), second);
    assert_eq!(m.get(&name3).unwrap(), third);
}

/// The same damaged log twice (an open whose snapshot failed, then a retry) is the copy already
/// kept: no second file, and the report names the first.
#[test]
fn the_same_damaged_log_twice_is_kept_once() {
    let (m, _, _) = sample_catalog_with_log();
    let bad = damaged_at_record_three(&m.get(LOG).unwrap(), "x");
    m.set(LOG, bad.clone());
    let (_, _, r1) = open(&m);
    let name1 = r1.damaged.expect("damage reported");
    m.set(LOG, bad.clone());
    let (_, _, r2) = open(&m);
    assert_eq!(r2.damaged, Some(name1.clone()));
    assert_eq!(m.get(&name1).unwrap(), bad);
    assert_eq!(m.get(&format!("{name1}-2")), None, "no second copy of the same bytes");
}

#[cfg(unix)]
#[test]
fn retained_logs_skip_dangling_links_and_links_with_matching_bytes() {
    use std::{fs, os::unix::fs::symlink};

    let (m, _, _) = sample_catalog_with_log();
    let bad = damaged_at_record_three(&m.get(LOG).unwrap(), "x");
    let first = first_copy_name(&m, "x");
    let dir = std::env::temp_dir().join(format!("lc-journal-retained-links-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join(SNAPSHOT), m.get(SNAPSHOT).unwrap()).unwrap();
    let dangling = dir.join(&first);
    let linked = dir.join(format!("{first}-2"));
    symlink("missing", &dangling).unwrap();
    symlink(LOG, &linked).unwrap();

    let retained = format!("{first}-3");
    for retry in [false, true] {
        fs::write(dir.join(LOG), &bad).unwrap();
        let _fault = retry.then(|| crate::safe_file::fail_writes_after(0));
        let (_, _, report) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
        assert_eq!(report.damaged.as_deref(), Some(retained.as_str()));
        assert_eq!(fs::read(dir.join(&retained)).unwrap(), bad);
    }
    assert!(!dir.join(format!("{first}-4")).exists());
    assert_eq!(fs::read_link(dangling).unwrap(), std::path::Path::new("missing"));
    assert_eq!(fs::read_link(linked).unwrap(), std::path::Path::new(LOG));
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_matching_retained_log_must_still_be_in_the_opened_folder() {
    use std::fs;

    let root = std::env::temp_dir().join(format!("lc-journal-retained-folder-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let dir = root.join("library");
    let moved = root.join("moved");
    let mut store = FsStore::open(&dir).unwrap();
    let note = b"the original folder's owner note";
    store.folder().vouch(note);
    let name = "catalog.log.damaged-2";
    let copy = dir.join(name);
    let bad = b"damaged log";
    fs::write(&copy, bad).unwrap();
    fs::write(dir.join(crate::lock::OWNER), note).unwrap();

    let syncs = crate::safe_file::syncs_on_this_thread();
    let error = store.matches_file_with(name, bad, || {
        assert!(crate::safe_file::syncs_on_this_thread() > syncs, "the matching file is synced before the final checks");
        fs::rename(&dir, &moved).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::write(&copy, bad).unwrap();
    });
    assert!(error.unwrap_err().to_string().contains("was moved or replaced"));
    assert!(store.matches_file(name, bad).is_err());

    fs::copy(moved.join(crate::lock::OWNER), dir.join(crate::lock::OWNER)).unwrap();
    assert_eq!(store.matches_file(name, bad).unwrap(), Some(true));
    let error = store.matches_file_with(name, bad, || {
        fs::remove_file(&copy).unwrap();
        fs::write(&copy, bad).unwrap();
    });
    assert!(error.unwrap_err().to_string().contains("the matching catalog file was replaced"));
    fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn a_matching_retained_log_requires_write_access_to_sync_on_windows() {
    use std::fs::{self, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_SHARE_READ: u32 = 1;

    let (m, _, _) = sample_catalog_with_log();
    let clean = m.get(LOG).unwrap();
    let bad = damaged_at_record_three(&clean, "x");
    let different = damaged_at_record_three(&clean, "y");
    assert_eq!(different.len(), bad.len());
    let name = first_copy_name(&m, "x");
    let dir = std::env::temp_dir().join(format!("lc-journal-retained-sync-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let mut store = FsStore::open(&dir).unwrap();
    let copy = dir.join(&name);
    let snapshot = m.get(SNAPSHOT).unwrap();
    fs::write(dir.join(SNAPSHOT), &snapshot).unwrap();
    fs::write(dir.join(LOG), &bad).unwrap();
    fs::write(&copy, &bad).unwrap();

    let syncs = crate::safe_file::syncs_on_this_thread();
    let matched = store.matches_file_with(&name, &bad, || {
        assert!(crate::safe_file::syncs_on_this_thread() > syncs, "the matching file is synced before the final checks");
    });
    assert_eq!(matched.unwrap(), Some(true));

    let blocked = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&copy).unwrap();
    assert_eq!(store.matches_file(&name, &different).unwrap(), Some(false));
    let Err(CatalogError::Io(message)) = Journal::open(Box::new(store)) else {
        panic!("recovery opened without syncing the matching log");
    };
    assert!(message.contains(&name), "{message}");
    assert_eq!(fs::read(&copy).unwrap(), bad);
    assert_eq!(fs::read(dir.join(LOG)).unwrap(), bad);
    assert_eq!(fs::read(dir.join(SNAPSHOT)).unwrap(), snapshot);
    assert!(!dir.join(format!("{name}-2")).exists());
    drop(blocked);
    fs::remove_dir_all(dir).unwrap();
}

/// A taken name `catalog.log.damaged-<seq>-<n>` (another log's copy) for each `n` in `2..=last`.
fn take_damaged_names(m: &MemStore, first: &str, last: u32) -> Vec<(String, Vec<u8>)> {
    (2..=last)
        .map(|n| {
            let (name, bytes) = (format!("{first}-{n}"), format!("another copy {n}").into_bytes());
            m.set(&name, bytes.clone());
            (name, bytes)
        })
        .collect()
}

/// With every free name taken the library is refused, its damaged log still in place (a copy is
/// never replaced to make room).
#[test]
fn a_damaged_log_with_every_name_taken_is_refused_untouched() {
    let (m, _, _) = sample_catalog_with_log();
    let clean = m.get(LOG).unwrap();
    let kept = damaged_at_record_three(&clean, "x");
    m.set(LOG, kept.clone());
    let (_, _, r) = open(&m);
    let first = r.damaged.expect("damage reported");
    let others = take_damaged_names(&m, &first, 100);
    let bad = damaged_at_record_three(&clean, "w");
    m.set(LOG, bad.clone());
    let Err(e) = Journal::open(Box::new(m.clone())) else { panic!("the library opened with every name taken") };
    // it says which files to clear away: the first and the last name
    let said = e.to_string();
    assert!(said.contains("100 damaged logs") && said.contains(&first) && said.contains(&format!("{first}-100")), "{said}");
    assert!(said.contains("Move those files out of the library folder"), "{said}");
    assert_eq!(m.get(LOG).unwrap(), bad, "the damaged log stays where it is");
    assert_eq!(m.get(&first).unwrap(), kept, "the first copy is untouched");
    for (name, bytes) in others {
        assert_eq!(m.get(&name).unwrap(), bytes, "{name} is untouched");
    }
}

/// A store that counts the reads of kept damaged logs, and says their lengths without reading them.
struct CountsCopyReads {
    files: MemStore,
    reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Store for CountsCopyReads {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        if name.starts_with("catalog.log.damaged-") {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        self.files.read(name)
    }
    fn len(&mut self, name: &str) -> std::io::Result<Option<u64>> {
        self.files.len(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.files.write_atomic(name, data)
    }
    fn write_new_with(&mut self, name: &str, fill: &mut dyn FnMut(&mut dyn std::io::Write) -> std::io::Result<()>) -> std::io::Result<u64> {
        self.files.write_new_with(name, fill)
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.files.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.files.truncate(name, len)
    }
    fn describe(&self) -> String {
        "counts copy reads".into()
    }
}

/// Copies of another length than the damaged log are passed over without being read: only their
/// lengths are asked for, so a folder of large kept logs costs no full reads.
#[test]
fn kept_copies_of_another_length_are_not_read() {
    let (m, _, _) = sample_catalog_with_log();
    let clean = m.get(LOG).unwrap();
    m.set(LOG, damaged_at_record_three(&clean, "x"));
    let (_, _, r) = open(&m);
    let first = r.damaged.expect("damage reported");
    // (`take_damaged_names` gives each copy a few bytes: never the damaged log's length)
    take_damaged_names(&m, &first, 5);
    let bad = damaged_at_record_three(&clean, "wider");
    assert_ne!(bad.len(), m.get(&first).map_or(0, |b| b.len()), "the first copy has another length");
    m.set(LOG, bad.clone());
    let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let store = CountsCopyReads { files: m.clone(), reads: reads.clone() };
    let (_, _, r) = Journal::open(Box::new(store)).unwrap();
    assert_eq!(r.damaged.as_deref(), Some(format!("{first}-6").as_str()));
    assert_eq!(m.get(&format!("{first}-6")).unwrap(), bad);
    assert_eq!(reads.load(std::sync::atomic::Ordering::Relaxed), 0, "no kept copy was read");
}

/// The last name, `-100`, is tried: with 2 to 99 taken the copy goes there.
#[test]
fn the_last_free_damaged_log_name_is_used() {
    let (m, _, _) = sample_catalog_with_log();
    let clean = m.get(LOG).unwrap();
    m.set(LOG, damaged_at_record_three(&clean, "x"));
    let (_, _, r) = open(&m);
    let first = r.damaged.expect("damage reported");
    take_damaged_names(&m, &first, 99);
    let bad = damaged_at_record_three(&clean, "w");
    m.set(LOG, bad.clone());
    let (_, _, r) = open(&m);
    assert_eq!(r.damaged, Some(format!("{first}-100")));
    assert_eq!(m.get(&format!("{first}-100")).unwrap(), bad);
}

/// A store that misbehaves around the damaged-log copies: `rival` appears under its name right
/// after a read found nothing there (another open of the same folder, between a read and a
/// write). The remaining fields can make a copy unreadable, unwritable, or fail to sync.
struct Copies {
    files: MemStore,
    rival: Option<(String, Vec<u8>)>,
    damaged_unreadable: bool,
    damaged_unwritable: bool,
    sync_fails: bool,
}

impl Copies {
    fn new(files: &MemStore) -> Copies {
        Copies { files: files.clone(), rival: None, damaged_unreadable: false, damaged_unwritable: false, sync_fails: false }
    }
}

impl Store for Copies {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        if self.damaged_unreadable && name.starts_with("catalog.log.damaged-") {
            return Err(std::io::Error::other("network drive went away"));
        }
        let read = self.files.read(name)?;
        if read.is_none()
            && let Some((rival, bytes)) = self.rival.take_if(|r| r.0 == name)
        {
            self.files.set(&rival, bytes);
        }
        Ok(read)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        if self.damaged_unwritable && name.starts_with("catalog.log.damaged-") {
            return Err(std::io::Error::other("disk full"));
        }
        self.files.write_atomic(name, data)
    }
    fn write_new_with(&mut self, name: &str, fill: &mut dyn FnMut(&mut dyn std::io::Write) -> std::io::Result<()>) -> std::io::Result<u64> {
        if self.damaged_unwritable && name.starts_with("catalog.log.damaged-") {
            return Err(std::io::Error::other("disk full"));
        }
        self.files.write_new_with(name, fill)
    }
    fn sync(&mut self) -> std::io::Result<()> {
        if self.sync_fails {
            return Err(std::io::Error::other("folder sync failed"));
        }
        self.files.sync()
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.files.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.files.truncate(name, len)
    }
    fn describe(&self) -> String {
        self.files.describe()
    }
}

/// The name the first damaged copy of a log marked `mark` gets in a library like `m` (found by
/// keeping it in a scratch copy of its files).
fn first_copy_name(m: &MemStore, mark: &str) -> String {
    let scratch = MemStore::new();
    *scratch.files.lock().unwrap() = m.files.lock().unwrap().clone();
    scratch.set(LOG, damaged_at_record_three(&m.get(LOG).unwrap(), mark));
    open(&scratch).2.damaged.expect("damage reported")
}

/// Another open of the same folder keeps a different damaged log under the name this one just
/// found free: the copy that appeared is not replaced, this one goes to the next name.
#[test]
fn a_damaged_log_kept_by_another_open_meanwhile_is_not_replaced() {
    let (m, _, _) = sample_catalog_with_log();
    let clean = m.get(LOG).unwrap();
    let name1 = first_copy_name(&m, "x");
    let mine = damaged_at_record_three(&clean, "y");
    m.set(LOG, mine.clone());
    let mut store = Copies::new(&m);
    store.rival = Some((name1.clone(), b"the other open's copy".to_vec()));
    Journal::open(Box::new(store)).unwrap();
    assert_eq!(m.get(&name1).unwrap(), b"the other open's copy", "the copy that appeared meanwhile is untouched");
    assert_eq!(m.get(&format!("{name1}-2")).unwrap(), mine);
}

/// … and when what appeared is this very log (two opens of the same damaged log), it is the copy.
#[test]
fn the_same_damaged_log_kept_by_another_open_meanwhile_is_the_copy() {
    let (m, _, _) = sample_catalog_with_log();
    let clean = m.get(LOG).unwrap();
    let name1 = first_copy_name(&m, "x");
    let mine = damaged_at_record_three(&clean, "x");
    m.set(LOG, mine.clone());
    let mut store = Copies::new(&m);
    store.rival = Some((name1.clone(), mine.clone()));
    let (_, _, report) = Journal::open(Box::new(store)).unwrap();
    assert_eq!(report.damaged, Some(name1.clone()));
    assert_eq!(m.get(&name1).unwrap(), mine);
    assert_eq!(m.get(&format!("{name1}-2")), None, "no second copy of the same bytes");
}

#[test]
fn a_damaged_log_copy_must_sync_before_recovery_and_on_retry() {
    for copy_appears_during_open in [false, true] {
        let (m, _, _) = sample_catalog_with_log();
        let name = first_copy_name(&m, "x");
        let bad = damaged_at_record_three(&m.get(LOG).unwrap(), "x");
        m.set(LOG, bad.clone());
        let original_snapshot = m.get(SNAPSHOT);
        let mut first = Copies::new(&m);
        first.rival = copy_appears_during_open.then(|| (name.clone(), bad.clone()));

        for mut store in [first, Copies::new(&m)] {
            store.sync_fails = true;
            let Err(e) = Journal::open(Box::new(store)) else { panic!("recovery succeeded without syncing the kept copy") };
            assert!(e.to_string().contains("folder sync failed"), "{e}");
            assert_eq!(m.get(&name).as_deref(), Some(bad.as_slice()));
            assert_eq!(m.get(LOG).as_deref(), Some(bad.as_slice()));
            assert_eq!(m.get(SNAPSHOT), original_snapshot);
        }

        let (_, _, report) = Journal::open(Box::new(Copies::new(&m))).unwrap();
        assert_eq!(report.damaged.as_deref(), Some(name.as_str()));
        assert_eq!(m.get(&format!("{name}-2")), None);
    }
}

/// The identical copy is found under a later name too, not only under the first.
#[test]
fn the_same_damaged_log_is_found_under_a_later_name() {
    let (m, _, _) = sample_catalog_with_log();
    let clean = m.get(LOG).unwrap();
    let name1 = first_copy_name(&m, "x");
    let bad = damaged_at_record_three(&clean, "y");
    m.set(&name1, b"another log's copy".to_vec());
    m.set(&format!("{name1}-2"), bad.clone());
    m.set(LOG, bad.clone());
    let (_, _, r) = open(&m);
    assert_eq!(r.damaged, Some(format!("{name1}-2")));
    assert_eq!(m.get(&format!("{name1}-3")), None, "no new file");
    assert_eq!(m.get(&name1).unwrap(), b"another log's copy");
}

/// … even when every name is taken: the copy that is this log is what the open needs.
#[test]
fn the_same_damaged_log_is_found_when_every_name_is_taken() {
    let (m, _, _) = sample_catalog_with_log();
    let clean = m.get(LOG).unwrap();
    let name1 = first_copy_name(&m, "x");
    let bad = damaged_at_record_three(&clean, "y");
    m.set(&name1, b"another log's copy".to_vec());
    take_damaged_names(&m, &name1, 100);
    m.set(&format!("{name1}-100"), bad.clone());
    m.set(LOG, bad);
    let (_, _, r) = open(&m);
    assert_eq!(r.damaged, Some(format!("{name1}-100")));
}

/// A copy that can't be read, or written, fails the open and leaves the log and the copies kept
/// before as they are (the next open tries again).
#[test]
fn a_damaged_log_that_cannot_be_kept_fails_the_open_untouched() {
    let (m, _, _) = sample_catalog_with_log();
    let clean = m.get(LOG).unwrap();
    let name1 = first_copy_name(&m, "x");
    m.set(&name1, b"a copy kept before".to_vec());
    let bad = damaged_at_record_three(&clean, "y");
    m.set(LOG, bad.clone());
    let files_before = m.files.lock().unwrap().clone();
    for (unreadable, unwritable) in [(true, false), (false, true)] {
        let mut store = Copies::new(&m);
        store.damaged_unreadable = unreadable;
        store.damaged_unwritable = unwritable;
        let Err(e) = Journal::open(Box::new(store)) else { panic!("the library opened without keeping the damaged log") };
        let why = e.to_string();
        assert!(why.contains("network drive went away") || why.contains("disk full"), "{why}");
        assert_eq!(*m.files.lock().unwrap(), files_before, "no file changed (unreadable {unreadable}, unwritable {unwritable})");
    }
}

#[test]
fn record_codec() {
    let op = Op::RenameAlbum { id: AlbumId(3), name: "Line\nbreak \"quoted\" }".into() };
    let line = encode_record(42, &op);
    assert!(!line.contains('\n'));
    assert_eq!(decode_record(&line), Some((42, op)));
    assert_eq!(decode_record(&line.replace("Line", "Lime")), None, "crc mismatch");
    assert_eq!(decode_record(&line[..line.len() - 1]), None);
    // log lines stay plain JSON
    let v: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(v["op"]["op"], "renameAlbum");
}

#[test]
fn push_history_is_bounded_and_invertible() {
    let mut c = Catalog::new();
    let id = c.alloc_photo_id();
    c.apply(Op::AddPhoto { photo: Box::new(Photo::new(id, Source::Demo { scene: 1 }, "a", "JPEG", 1, 1, "t")) }).unwrap();
    let step = |i: usize| HistoryStep { label: format!("s{i}"), settings: Arc::new(DevelopSettings::default()), start: false, control: None };
    for i in 0..HISTORY_LIMIT + 5 {
        c.apply(Op::PushHistory { id, step: step(i) }).unwrap();
    }
    let h = &c.photo(id).unwrap().history;
    assert_eq!(h.len(), HISTORY_LIMIT);
    assert_eq!(h[0].label, "s5");
    let before = c.to_snapshot();
    let inv = c.apply(Op::PushHistory { id, step: step(999) }).unwrap();
    c.apply(inv).unwrap();
    assert_eq!(c.to_snapshot(), before);
}

/// A photo added with, or given, a whole History (op log replay, undo of a removal) kept every
/// step: only `PushHistory` applied the limit (#2579).
#[test]
fn add_photo_and_set_history_are_bounded_and_invertible() {
    let mut c = Catalog::new();
    let id = c.alloc_photo_id();
    let step = |i: usize| HistoryStep { label: format!("s{i}"), settings: Arc::new(DevelopSettings::default()), start: false, control: None };
    let mut p = Photo::new(id, Source::Demo { scene: 1 }, "a", "JPEG", 1, 1, "t");
    p.history = (0..HISTORY_LIMIT + 5).map(step).collect();
    p.history_cursor = Some(10);
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let p = c.photo(id).unwrap();
    assert_eq!((p.history.len(), p.history[0].label.as_str()), (HISTORY_LIMIT, "s5"));
    assert_eq!(p.history_cursor, Some(5), "the cursor stays on step s10");

    let before = c.to_snapshot();
    let inv = c.apply(Op::SetHistory { id, history: (0..HISTORY_LIMIT * 2).map(step).collect() }).unwrap();
    let p = c.photo(id).unwrap();
    assert_eq!(p.history.len(), HISTORY_LIMIT);
    assert_eq!(p.history[0].label, format!("s{HISTORY_LIMIT}"));
    assert_eq!(p.history_cursor, Some(0), "its step was dropped: the oldest one kept");
    c.apply(inv).unwrap();
    assert_eq!(c.to_snapshot(), before);
}

/// An Import step at the bottom stays when a whole History is trimmed to the limit (#4203); a cursor on a dropped step
/// goes to the oldest step kept after it.
#[test]
fn trimming_keeps_the_import_step_and_moves_the_cursor_past_it() {
    let mut c = Catalog::new();
    let step = |i: usize| HistoryStep { label: format!("s{i}"), settings: Arc::new(DevelopSettings::default()), start: false, control: None };
    let import = || HistoryStep { label: IMPORT_STEP.into(), settings: Arc::new(DevelopSettings::default()), start: true, control: None };
    let mut add = |cursor: usize| {
        let id = c.alloc_photo_id();
        let mut p = Photo::new(id, Source::Demo { scene: 1 }, "a", "JPEG", 1, 1, "t");
        p.history = std::iter::once(import()).chain((0..HISTORY_LIMIT + 5).map(step)).collect();
        let label = p.history[cursor].label.clone();
        p.history_cursor = Some(cursor);
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        (id, label)
    };
    let (on_import, import_label) = add(0);
    let (on_dropped, dropped_label) = add(3);
    let (on_kept, kept_label) = add(50);
    for id in [on_import, on_dropped, on_kept] {
        let p = c.photo(id).unwrap();
        assert_eq!(p.history.len(), HISTORY_LIMIT);
        assert_eq!(p.history[0].label, IMPORT_STEP, "the Import step stays at the bottom");
    }
    let cursor = |id| {
        let p = c.photo(id).unwrap();
        p.history_cursor.map(|i| (i, p.history[i].label.clone()))
    };
    assert_eq!(cursor(on_import), Some((0, import_label)), "a cursor on the Import step stays on it");
    let (i, label) = cursor(on_dropped).unwrap();
    assert_ne!(label, dropped_label, "its step was dropped");
    assert_eq!(i, 1, "the cursor goes to the oldest step kept after the Import step");
    let (_, label) = cursor(on_kept).unwrap();
    assert_eq!(label, kept_label, "a cursor on a kept step stays on it");
}

/// An older version let a caller label an edit Import. Its journal still replays that edit onto a photo that already
/// has History as an ordinary step: listed, with the steps after the cursor dropped and the cursor back at the newest
/// step (#4203).
#[test]
fn an_old_import_labelled_edit_replays_onto_existing_history() {
    let m = MemStore::new();
    let (mut j, mut c, _) = open(&m);
    let id = c.alloc_photo_id();
    let exposure = |ev: f64| {
        let mut d = DevelopSettings::default();
        d.light.exposure = ev;
        Arc::new(d)
    };
    let edit = |label: &str, ev: f64| {
        let settings = exposure(ev);
        Op::Batch {
            ops: vec![
                Op::SetDevelop { id, settings: settings.clone(), label: label.into(), edited: None },
                Op::PushHistory { id, step: HistoryStep { label: label.into(), settings, start: false, control: None } },
            ],
        }
    };
    // what an older version logged; nothing here is applied live, so the reopen below replays all of it
    j.append(&[
        Op::AddPhoto { photo: Box::new(Photo::new(id, Source::Demo { scene: 1 }, "a", "JPEG", 1, 1, "t")) },
        edit("Exposure", 0.5),
        edit("Exposure", 1.0),
        Op::SetHistoryCursor { id, cursor: Some(0) },
        edit(IMPORT_STEP, 1.5),
    ])
    .unwrap();
    drop(j);
    let (_, c, _) = open(&m);
    let p = c.photo(id).unwrap();
    let steps: Vec<(&str, f64)> = p.history.iter().map(|s| (s.label.as_str(), s.settings.light.exposure)).collect();
    assert_eq!(steps, [("Exposure", 0.5), (IMPORT_STEP, 1.5)], "the edit is listed after the step the cursor was on");
    assert_eq!(p.history_cursor, None, "the cursor is back at the newest step");
    assert_eq!(p.develop.light.exposure, 1.5);
}

/// An older version also let a caller label a photo's first edit Import, so its History can start with a step that
/// looks like the Import step. A later Import-labelled edit back to those settings is still an edit and replays as one,
/// whether the cursor had moved back or was at the newest step (#4203).
#[test]
fn an_old_import_labelled_edit_back_to_an_old_import_labelled_first_edit_replays() {
    let m = MemStore::new();
    let (mut j, mut c, _) = open(&m);
    let moved = c.alloc_photo_id();
    let newest = c.alloc_photo_id();
    let exposure = |ev: f64| {
        let mut d = DevelopSettings::default();
        d.light.exposure = ev;
        Arc::new(d)
    };
    let edit = |id: PhotoId, label: &str, ev: f64| {
        let settings = exposure(ev);
        Op::Batch {
            ops: vec![
                Op::SetDevelop { id, settings: settings.clone(), label: label.into(), edited: None },
                Op::PushHistory { id, step: HistoryStep { label: label.into(), settings, start: false, control: None } },
            ],
        }
    };
    let add = |id: PhotoId| Op::AddPhoto { photo: Box::new(Photo::new(id, Source::Demo { scene: 1 }, "a", "JPEG", 1, 1, "t")) };
    // what an older version logged; nothing here is applied live, so the reopen below replays all of it
    j.append(&[
        add(moved),
        edit(moved, IMPORT_STEP, 0.5),
        edit(moved, "Exposure", 1.0),
        edit(moved, "Exposure", 0.5),
        Op::SetHistoryCursor { id: moved, cursor: Some(1) },
        edit(moved, IMPORT_STEP, 0.5),
        add(newest),
        edit(newest, IMPORT_STEP, 0.5),
        edit(newest, "Exposure", 1.0),
        edit(newest, IMPORT_STEP, 0.5),
    ])
    .unwrap();
    drop(j);
    let (_, c, _) = open(&m);
    let steps = |id| {
        let p = c.photo(id).unwrap();
        (p.history.iter().map(|s| (s.label.clone(), s.settings.light.exposure)).collect::<Vec<_>>(), p.history_cursor)
    };
    let (moved_steps, moved_cursor) = steps(moved);
    assert_eq!(moved_steps.len(), 3, "the edit replaces the step after the cursor: {moved_steps:?}");
    assert_eq!(moved_steps.last(), Some(&(IMPORT_STEP.to_string(), 0.5)));
    assert_eq!(moved_cursor, None, "the cursor is back at the newest step");
    let (newest_steps, newest_cursor) = steps(newest);
    assert_eq!(newest_steps.len(), 3, "the edit is listed after the others: {newest_steps:?}");
    assert_eq!(newest_steps.last(), Some(&(IMPORT_STEP.to_string(), 0.5)));
    assert_eq!(newest_cursor, None);
}

/// A full History an older version kept can start with an ordinary edit a caller labelled Import. Its journal replays
/// with the trimming that version applied: the next edit drops that oldest step, so a later jump to the first step
/// lands on the step that version listed there and its settings (#4203).
#[test]
fn an_old_full_history_starting_with_an_import_labelled_edit_replays_its_trimming() {
    let m = MemStore::new();
    let (mut j, mut c, _) = open(&m);
    let id = c.alloc_photo_id();
    let exposure = |i: usize| {
        let mut d = DevelopSettings::default();
        d.light.exposure = i as f64 / 100.0;
        d
    };
    // a step as an older version saved it, with no field beyond its label and settings
    let old_step =
        |label: &str, i: usize| -> HistoryStep { serde_json::from_value(serde_json::json!({ "label": label, "settings": exposure(i) })).unwrap() };
    let mut p = Photo::new(id, Source::Demo { scene: 1 }, "a", "JPEG", 1, 1, "t");
    p.history = std::iter::once(old_step(IMPORT_STEP, 0)).chain((1..HISTORY_LIMIT).map(|i| old_step("Exposure", i))).collect();
    p.develop = p.history[HISTORY_LIMIT - 1].settings.clone();
    let newest = Arc::new(exposure(HISTORY_LIMIT));
    // what that version logged: one more edit, then a jump to the step it then listed first (the second edit)
    j.append(&[
        Op::AddPhoto { photo: Box::new(p) },
        Op::Batch {
            ops: vec![
                Op::SetDevelop { id, settings: newest.clone(), label: "Exposure".into(), edited: None },
                Op::PushHistory { id, step: old_step("Exposure", HISTORY_LIMIT) },
            ],
        },
        Op::Batch {
            ops: vec![
                Op::SetDevelop { id, settings: Arc::new(exposure(1)), label: "History: Exposure".into(), edited: None },
                Op::SetHistoryCursor { id, cursor: Some(0) },
            ],
        },
    ])
    .unwrap();
    drop(j);
    let (_, c, _) = open(&m);
    let p = c.photo(id).unwrap();
    let at = p.history_cursor.and_then(|i| p.history.get(i)).expect("the cursor is on a step");
    assert_eq!(*at.settings, *p.develop, "the step under the cursor holds the photo's settings");
    assert!(p.history.iter().all(|s| s.label != IMPORT_STEP), "the oldest step was dropped, as that version did");
    assert_eq!(p.history.last().map(|s| *s.settings == *newest), Some(true), "the newest edit is listed last");
}

/// The Import step History adds stays marked through a snapshot, so a full History reopened from one still keeps it at
/// the bottom when the next edit drops the oldest (#4203).
#[test]
fn the_import_step_stays_at_the_bottom_after_a_reopen() {
    let m = MemStore::new();
    let (mut j, mut c, _) = open(&m);
    let id = c.alloc_photo_id();
    let step = |i: usize| HistoryStep { label: format!("s{i}"), settings: Arc::new(DevelopSettings::default()), start: false, control: None };
    let mut p = Photo::new(id, Source::Demo { scene: 1 }, "a", "JPEG", 1, 1, "t");
    p.history =
        std::iter::once(HistoryStep { label: IMPORT_STEP.into(), settings: Arc::new(DevelopSettings::default()), start: true, control: None })
            .chain((1..HISTORY_LIMIT).map(step))
            .collect();
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    j.snapshot(&c).unwrap();
    drop(j);
    let (_, mut c, _) = open(&m);
    c.apply(Op::PushHistory { id, step: step(HISTORY_LIMIT) }).unwrap();
    let h = &c.photo(id).unwrap().history;
    assert!(h[0].start && h[0].label == IMPORT_STEP, "the Import step is still at the bottom");
    assert!(h.iter().all(|s| s.label != "s1"), "the oldest edit was dropped instead");
}

#[test]
fn fs_store_roundtrip() {
    let dir = std::env::temp_dir().join(format!("lc-journal-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (mut j, mut c, r) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
    assert!(r.created);
    let id = c.alloc_photo_id();
    let add = Op::AddPhoto { photo: Box::new(Photo::new(id, Source::File { path: "/a.jpg".into() }, "a.jpg", "JPEG", 1, 1, "t")) };
    c.apply(add.clone()).unwrap();
    c.apply(Op::SetRating { id, rating: 4 }).unwrap();
    j.append(&[add, Op::SetRating { id, rating: 4 }]).unwrap();
    drop(j);
    let (mut j, c2, r) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
    assert_eq!((r.replayed, r.created), (2, false));
    assert_eq!(c2.to_snapshot(), c.to_snapshot());
    j.snapshot(&c2).unwrap();
    assert_eq!(std::fs::metadata(dir.join(LOG)).unwrap().len(), 0);
    assert!(!dir.join(format!("{SNAPSHOT}.tmp")).exists());
    let (_, c3, r) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
    assert_eq!((r.snapshot_seq, r.replayed), (2, 0));
    assert_eq!(c3.to_snapshot(), c.to_snapshot());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A library on an SMB share (issue #1407): macOS can't make the full flush there (`F_FULLFSYNC`
/// fails with ENOTSUP), so the files are flushed with a plain `fsync` and the new library's
/// snapshot, its log and `prefs.json` are still written. Compaction also attempts plain `fsync`
/// on the directory after each rename. A failed append can be rolled back and retried.
#[cfg(unix)]
#[test]
fn a_volume_without_a_full_flush_still_gets_its_files() {
    let dir = std::env::temp_dir().join(format!("lc-journal-nofullsync-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    crate::fault::write_on_caller(&dir, true);
    let fsyncs = crate::safe_file::plain_fsyncs();
    let c = {
        let _smb = crate::safe_file::full_sync_unsupported();
        let (mut j, mut c, r) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
        assert!(r.created);
        assert!(dir.join(SNAPSHOT).exists(), "the new library's snapshot is written");
        let id = c.alloc_photo_id();
        let add = Op::AddPhoto { photo: Box::new(Photo::new(id, Source::File { path: "/a.jpg".into() }, "a.jpg", "JPEG", 1, 1, "t")) };
        c.apply(add.clone()).unwrap();
        crate::fault::install(
            &dir,
            Arc::new(|step| if step == crate::fault::Step::Sync { Err(std::io::Error::other("injected failed append sync")) } else { Ok(()) }),
        );
        let failed = j.append(std::slice::from_ref(&add));
        crate::fault::remove(&dir);
        assert!(failed.is_err());
        assert!(std::fs::read(dir.join(LOG)).unwrap().is_empty(), "the failed append was rolled back");
        j.append(&[add]).unwrap();
        let dir_fsyncs = crate::safe_file::dir_plain_fsyncs();
        j.snapshot(&c).unwrap();
        assert_eq!(crate::safe_file::dir_plain_fsyncs() - dir_fsyncs, 2, "snapshot and log renames each fall back to a directory fsync");
        let mut s = FsStore::open(&dir).unwrap();
        s.write_atomic("prefs.json", b"{}").unwrap();
        s.truncate(LOG, 0).unwrap();
        // The new snapshot, rollback and truncate after the failure, retried append, snapshot and emptied log, prefs.json, final truncate.
        assert_eq!(crate::safe_file::plain_fsyncs() - fsyncs, 8, "each sync falls back to fsync");
        c
    };
    crate::fault::write_on_caller(&dir, false);
    let mut names: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    names.sort();
    assert_eq!(names, vec![LOG, SNAPSHOT, "prefs.json"], "no temp file left behind");
    let (_, c2, r) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
    assert_eq!((r.snapshot_seq, c2.to_snapshot()), (1, c.to_snapshot()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The streamed snapshot is byte-for-byte what was written before streaming (issue #37), with
/// the defaults a library states; FsStore and MemStore agree.
#[test]
fn streamed_snapshot_keeps_the_on_disk_format() {
    let (m, _, full) = sample_catalog_with_log();
    let (mut j, c, _) = open(&m);
    assert_eq!(c.to_snapshot(), full.to_snapshot());
    j.snapshot(&c).unwrap();
    let legacy = format!(
        "{{\"format\":\"lightcraft-catalog\",\"version\":{},\"seq\":{},\"defaults\":{},\"catalog\":{}}}\n",
        crate::journal::VERSION,
        j.seq(),
        crate::stored::base().0,
        c.to_snapshot()
    );
    assert_eq!(String::from_utf8(m.get(SNAPSHOT).unwrap()).unwrap(), legacy);
    assert_eq!(j.stats().last_snapshot.bytes, legacy.len() as u64);

    let dir = std::env::temp_dir().join(format!("lc-journal-stream-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // an old-style snapshot (written by a build before streaming) loads, and is rewritten the same
    std::fs::write(dir.join(SNAPSHOT), legacy.as_bytes()).unwrap();
    let (mut fj, fc, r) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
    assert_eq!((fc.to_snapshot(), r.snapshot_seq), (c.to_snapshot(), j.seq()));
    fj.snapshot(&fc).unwrap();
    assert_eq!(std::fs::read(dir.join(SNAPSHOT)).unwrap(), legacy.as_bytes());
    drop(fj);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A snapshot that fails while streaming (serialisation or I/O error) leaves the old file in
/// place and removes its temp file.
#[test]
fn failed_streamed_write_keeps_the_old_file() {
    let dir = std::env::temp_dir().join(format!("lc-journal-streamfail-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = FsStore::open(&dir).unwrap();
    s.write_atomic(SNAPSHOT, b"old").unwrap();
    let r = s.write_atomic_with(SNAPSHOT, &mut |w| {
        w.write_all(b"partial new content")?;
        Err(std::io::Error::other("serialisation failed"))
    });
    assert!(r.is_err());
    assert_eq!(std::fs::read(dir.join(SNAPSHOT)).unwrap(), b"old");
    assert!(!dir.join(format!("{SNAPSHOT}.tmp")).exists());
    assert_eq!(s.write_atomic_with(SNAPSHOT, &mut |w| w.write_all(b"new")).unwrap(), 3);
    assert_eq!(std::fs::read(dir.join(SNAPSHOT)).unwrap(), b"new");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn exclusive_write_checks_the_folder_after_filling() {
    use std::fs;

    let root = std::env::temp_dir().join(format!("lc-journal-new-folder-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let dir = root.join("library");
    let moved = root.join("moved");
    let mut store = FsStore::open(&dir).unwrap();
    let note = b"the original folder's owner note";
    fs::write(dir.join(crate::lock::OWNER), note).unwrap();
    store.folder().vouch(note);
    let name = "catalog.log.damaged-2";

    let result = store.write_new_with(name, &mut |w| {
        w.write_all(b"damaged log")?;
        fs::rename(&dir, &moved)?;
        fs::create_dir(&dir)
    });
    assert!(result.unwrap_err().to_string().contains("was moved or replaced"));
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    assert!(!moved.join(name).exists());

    fs::copy(moved.join(crate::lock::OWNER), dir.join(crate::lock::OWNER)).unwrap();
    store.write_new_with(name, &mut |w| w.write_all(b"damaged log")).unwrap();
    assert_eq!(fs::read(dir.join(name)).unwrap(), b"damaged log");
    assert!(!moved.join(name).exists());
    fs::remove_dir_all(root).unwrap();
}

/// A damaged rendering process in a saved photo (snapshot or log) reads as V1 and costs nothing
/// else: the photo and its edits load (`docs/process-versions.md`).
#[test]
fn a_damaged_process_value_loads_as_v1_with_the_edits() {
    use lightcraft_develop::ProcessVersion;
    let mut c = Catalog::new();
    let id = c.alloc_photo_id();
    let mut p = Photo::new(id, Source::Demo { scene: 1 }, "a.jpg", "JPEG", 10, 10, "2026-10-09T00:00:00");
    p.develop = Arc::new(DevelopSettings {
        process: ProcessVersion(7),
        light: lightcraft_develop::Light { exposure: 0.5, ..Default::default() },
        ..Default::default()
    });
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let snapshot = c.to_snapshot();
    assert!(snapshot.contains(r#""process":7"#));
    let snapshot = format!(
        "{{\"format\":\"lightcraft-catalog\",\"version\":{},\"seq\":0,\"catalog\":{}}}\n",
        crate::journal::VERSION,
        snapshot.replace(r#""process":7"#, r#""process":-1"#)
    );
    let m = MemStore::new();
    m.set(SNAPSHOT, snapshot.into_bytes());
    let (_, loaded, _) = open(&m);
    let d = &loaded.photo(id).unwrap().develop;
    assert_eq!((d.process, d.light.exposure), (ProcessVersion::V1, 0.5));
    // and in a (CRC-valid) log record
    let edit = DevelopSettings {
        process: ProcessVersion(7),
        light: lightcraft_develop::Light { exposure: 0.8, ..Default::default() },
        ..Default::default()
    };
    let op = Op::SetDevelop { id, settings: Arc::new(edit), label: "Edit".into(), edited: None };
    let body = serde_json::to_string(&op).unwrap().replace(r#""process":7"#, r#""process":"seven""#);
    assert!(body.contains("seven"));
    m.set(LOG, format!("{{\"seq\":1,\"crc\":{},\"op\":{body}}}\n", crc32fast::hash(body.as_bytes())).into_bytes());
    let (_, loaded, _) = open(&m);
    let d = &loaded.photo(id).unwrap().develop;
    assert_eq!((d.process, d.light.exposure), (ProcessVersion::V1, 0.8));
}

/// A snapshot whose `seq` is near `u64::MAX` is refused as corrupt: the next record's seq would
/// wrap (and every later edit would be skipped as stale on reopen) or overflow-panic in debug.
#[test]
fn snapshot_with_seq_near_u64_max_is_corrupt() {
    for seq in [u64::MAX, u64::MAX - 1, u64::MAX / 2 + 1] {
        let m = MemStore::new();
        m.set(
            SNAPSHOT,
            format!("{{\"format\":\"lightcraft-catalog\",\"version\":1,\"seq\":{seq},\"catalog\":{}}}\n", Catalog::new().to_snapshot()).into_bytes(),
        );
        let e = Journal::open(Box::new(m)).err();
        assert!(matches!(e, Some(CatalogError::Corrupt(_))), "seq {seq}: {e:?}");
    }
}
