//! What the library keeps about its folders: a colour label, like a photo's (see
//! [`crate::folders::FolderRecord`]).
//!
//! Scenarios, in the words of someone organising their library by folder:
//!
//! * Given a folder of the library, when I give it a colour label, its row in the folder tree
//!   shows that label; the folders around it show none.
//! * However the folder is spelled, it is one folder with one label.
//! * When I take the label off, the library keeps nothing about the folder.
//! * Every change is one undo step: undo puts back the label the folder had before.
//! * A path that names no folder is refused and nothing changes.
//! * When the folder is renamed or moved, its label and those of the folders inside it go along;
//!   a folder beside it whose name merely starts the same way keeps its own. Undo brings them
//!   back, also a label that was left at the destination.
//! * Labels survive closing and reopening the library.

use crate::*;

fn add(c: &mut Catalog, path: &str) {
    let id = c.alloc_photo_id();
    let name = path.rsplit('/').next().unwrap_or(path);
    let p = Photo::new(id, Source::File { path: path.into() }, name, "JPEG", 60, 40, "2026-01-01T10:00:00");
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
}

fn library() -> Catalog {
    let mut c = Catalog::new();
    for p in ["/pics/trip/a.jpg", "/pics/trip/day1/b.jpg", "/pics/trip2/c.jpg", "/pics/home/d.jpg"] {
        add(&mut c, p);
    }
    c
}

fn label(c: &mut Catalog, path: &str, l: Option<ColorLabel>) -> Op {
    let op = c.folder_label_op(path, l);
    c.apply(op).unwrap()
}

/// The label of each row of the tree, by path, depth first (rows without one left out).
fn tree_labels(c: &Catalog) -> Vec<(String, ColorLabel)> {
    fn walk(n: &FolderNode, out: &mut Vec<(String, ColorLabel)>) {
        if let Some(l) = n.label {
            out.push((n.path.clone(), l));
        }
        n.children.iter().for_each(|c| walk(c, out));
    }
    let mut out = Vec::new();
    c.folder_tree().iter().for_each(|n| walk(n, &mut out));
    out
}

#[test]
fn a_new_library_knows_nothing_about_its_folders() {
    let c = library();
    assert_eq!(c.folder_record("/pics/trip"), None);
    assert_eq!(c.folder_color_label("/pics/trip"), None);
    assert!(tree_labels(&c).is_empty());
}

#[test]
fn a_labelled_folder_shows_its_label_in_the_tree_and_only_there() {
    let mut c = library();
    label(&mut c, "/pics/trip", Some(ColorLabel::Red));
    assert_eq!(c.folder_color_label("/pics/trip"), Some(ColorLabel::Red));
    assert_eq!(tree_labels(&c), vec![("/pics/trip".to_string(), ColorLabel::Red)]);
}

#[test]
fn however_a_folder_is_spelled_it_has_one_label() {
    let mut c = library();
    label(&mut c, "/pics//trip/", Some(ColorLabel::Green));
    assert_eq!(c.folder_color_label("/pics/./trip"), Some(ColorLabel::Green));
    label(&mut c, "/pics/home/../trip", Some(ColorLabel::Blue));
    assert_eq!(c.folder_color_label("/pics/trip"), Some(ColorLabel::Blue));
    assert_eq!(tree_labels(&c).len(), 1, "one folder, one record");
}

#[test]
fn taking_the_label_off_leaves_no_record() {
    let mut c = library();
    label(&mut c, "/pics/trip", Some(ColorLabel::Purple));
    label(&mut c, "/pics/trip", None);
    assert_eq!(c.folder_record("/pics/trip"), None);
    assert!(!c.to_snapshot().contains("folder_records"), "nothing empty is saved");
}

#[test]
fn an_empty_record_is_no_record() {
    let mut c = library();
    c.apply(Op::SetFolderRecord { folder: "/pics/trip".into(), record: Some(FolderRecord::default()) }).unwrap();
    assert_eq!(c.folder_record("/pics/trip"), None);
}

#[test]
fn undo_puts_back_the_label_the_folder_had() {
    let mut c = library();
    let undo_first = label(&mut c, "/pics/trip", Some(ColorLabel::Yellow));
    let undo_second = label(&mut c, "/pics/trip", Some(ColorLabel::Red));
    c.apply(undo_second).unwrap();
    assert_eq!(c.folder_color_label("/pics/trip"), Some(ColorLabel::Yellow));
    c.apply(undo_first).unwrap();
    assert_eq!(c.folder_record("/pics/trip"), None);
}

#[test]
fn a_path_that_names_no_folder_is_refused() {
    let mut c = library();
    let before = c.to_snapshot();
    for bad in ["", "relative/trip", ".", "a/.."] {
        let op = Op::SetFolderRecord { folder: bad.into(), record: Some(FolderRecord { label: Some(ColorLabel::Red), made: None }) };
        assert!(c.apply(op).is_err(), "{bad:?} names no folder");
    }
    assert_eq!(c.to_snapshot(), before);
}

#[test]
fn a_moved_folder_takes_its_labels_and_its_subfolders_labels_along() {
    let mut c = library();
    label(&mut c, "/pics/trip", Some(ColorLabel::Red));
    label(&mut c, "/pics/trip/day1", Some(ColorLabel::Green));
    label(&mut c, "/pics/trip2", Some(ColorLabel::Blue));
    let ops = c.folder_records_follow("/pics/trip", "/archive/2026/trip");
    c.apply(Op::Batch { ops }).unwrap();
    assert_eq!(c.folder_record("/pics/trip"), None);
    assert_eq!(c.folder_color_label("/archive/2026/trip"), Some(ColorLabel::Red));
    assert_eq!(c.folder_color_label("/archive/2026/trip/day1"), Some(ColorLabel::Green));
    assert_eq!(c.folder_color_label("/pics/trip2"), Some(ColorLabel::Blue), "a neighbour that only starts the same stays");
}

#[test]
fn undoing_a_move_brings_back_every_label_also_one_left_at_the_destination() {
    let mut c = library();
    label(&mut c, "/pics/trip", Some(ColorLabel::Red));
    // a folder that once was at the destination left its labels behind
    label(&mut c, "/pics/holiday", Some(ColorLabel::Purple));
    label(&mut c, "/pics/holiday/day9", Some(ColorLabel::Yellow));
    let before = c.to_snapshot();
    let ops = c.folder_records_follow("/pics/trip", "/pics/holiday");
    let undo = c.apply(Op::Batch { ops }).unwrap();
    assert_eq!(c.folder_color_label("/pics/holiday"), Some(ColorLabel::Red), "the moved folder's label wins");
    assert_eq!(c.folder_record("/pics/holiday/day9"), None, "what was known about the old folder goes");
    c.apply(undo).unwrap();
    assert_eq!(c.to_snapshot(), before);
}

#[test]
fn a_folder_without_labels_moves_without_ops() {
    let c = library();
    assert!(c.folder_records_follow("/pics/trip", "/elsewhere/trip").is_empty());
}

#[test]
fn an_unlabelled_folder_moved_onto_a_stale_label_does_not_inherit_it() {
    let mut c = library();
    // a folder that was at the destination once (its photos are gone) left its label behind
    label(&mut c, "/pics/holiday", Some(ColorLabel::Purple));
    let ops = c.folder_records_follow("/pics/trip", "/pics/holiday");
    let undo = c.apply(Op::Batch { ops }).unwrap();
    assert_eq!(c.folder_record("/pics/holiday"), None, "the folder now there is another one");
    c.apply(undo).unwrap();
    assert_eq!(c.folder_color_label("/pics/holiday"), Some(ColorLabel::Purple));
}

#[test]
fn a_located_folder_keeps_what_the_library_knows_of_the_folders_already_at_the_destination() {
    let mut c = library();
    label(&mut c, "/pics/trip", Some(ColorLabel::Red));
    label(&mut c, "/pics/trip/day1", Some(ColorLabel::Green));
    // other folders of the library at the place it is said to be at: nothing arrived there
    label(&mut c, "/pics/home", Some(ColorLabel::Blue));
    label(&mut c, "/pics/home/old", Some(ColorLabel::Yellow));
    let before = c.to_snapshot();
    let ops = c.folder_records_located("/pics/trip", "/pics/home");
    let undo = c.apply(Op::Batch { ops }).unwrap();
    assert_eq!(c.folder_record("/pics/trip"), None, "what was known at the old place goes");
    assert_eq!(c.folder_record("/pics/trip/day1"), None);
    assert_eq!(c.folder_color_label("/pics/home"), Some(ColorLabel::Red), "a record carried over replaces the one at the same place");
    assert_eq!(c.folder_color_label("/pics/home/old"), Some(ColorLabel::Yellow), "a folder of the library there keeps its own");
    c.apply(undo).unwrap();
    assert_eq!(c.to_snapshot(), before);
}

#[test]
fn a_located_folder_with_labels_inside_lands_them_at_the_same_places_below() {
    let mut c = library();
    label(&mut c, "/pics/trip", Some(ColorLabel::Red));
    label(&mut c, "/pics/trip/day1", Some(ColorLabel::Green));
    let ops = c.folder_records_located("/pics/trip", "/mnt/nas/trip");
    c.apply(Op::Batch { ops }).unwrap();
    assert_eq!(c.folder_color_label("/mnt/nas/trip"), Some(ColorLabel::Red));
    assert_eq!(c.folder_color_label("/mnt/nas/trip/day1"), Some(ColorLabel::Green));
}

#[test]
fn a_folder_located_below_itself_leaves_the_records_of_the_folders_already_there_in_place() {
    let mut c = library();
    label(&mut c, "/pics/trip", Some(ColorLabel::Red));
    label(&mut c, "/pics/trip/day1", Some(ColorLabel::Green));
    // another folder of the library already sits at the place the folder is said to be at
    label(&mut c, "/pics/trip/day1/raw", Some(ColorLabel::Blue));
    let before = c.to_snapshot();
    let ops = c.folder_records_located("/pics/trip", "/pics/trip/day1");
    let undo = c.apply(Op::Batch { ops }).unwrap();
    assert_eq!(c.folder_record("/pics/trip"), None, "what was known at the old place goes");
    assert_eq!(c.folder_color_label("/pics/trip/day1"), Some(ColorLabel::Red), "a record carried over replaces the one at the same place");
    assert_eq!(c.folder_color_label("/pics/trip/day1/raw"), Some(ColorLabel::Blue), "a folder below the destination keeps its own");
    assert_eq!(c.folder_record("/pics/trip/day1/day1"), None, "the record at the destination is not carried below itself");
    assert_eq!(c.folder_record("/pics/trip/day1/day1/raw"), None);
    c.apply(undo).unwrap();
    assert_eq!(c.to_snapshot(), before);
}

#[test]
fn a_folder_located_where_it_is_or_without_labels_gives_no_ops() {
    let mut c = library();
    assert!(c.folder_records_located("/pics/trip", "/elsewhere/trip").is_empty());
    label(&mut c, "/pics/trip", Some(ColorLabel::Red));
    assert!(c.folder_records_located("/pics/trip", "/pics/trip").is_empty());
}

#[test]
fn labels_survive_the_journal_without_a_snapshot() {
    let m = MemStore::new();
    let (mut j, mut c, _) = Journal::open(Box::new(m.clone())).unwrap();
    {
        let p = "/pics/trip/a.jpg";
        let id = c.alloc_photo_id();
        let op = Op::AddPhoto { photo: Box::new(Photo::new(id, Source::File { path: p.into() }, "a.jpg", "JPEG", 6, 4, "2026-01-01")) };
        c.apply(op.clone()).unwrap();
        j.append(std::slice::from_ref(&op)).unwrap();
    }
    let op = c.folder_label_op("/pics/trip", Some(ColorLabel::Yellow));
    c.apply(op.clone()).unwrap();
    j.append(std::slice::from_ref(&op)).unwrap();
    drop(j);
    let (_, reopened, r) = Journal::open(Box::new(m)).unwrap();
    assert!(r.replayed >= 2, "{r:?}");
    assert_eq!(reopened.folder_color_label("/pics/trip"), Some(ColorLabel::Yellow));
}

#[test]
fn labels_survive_closing_and_reopening_the_library() {
    let mut c = library();
    label(&mut c, "/pics/home", Some(ColorLabel::Green));
    let reopened = Catalog::from_snapshot(&c.to_snapshot()).unwrap();
    assert_eq!(reopened.folder_color_label("/pics/home"), Some(ColorLabel::Green));
}

#[test]
fn a_library_saved_before_folder_records_opens_without_any() {
    let c = library();
    let old = c.to_snapshot();
    assert!(!old.contains("folder_records"));
    let reopened = Catalog::from_snapshot(&old).unwrap();
    assert_eq!(reopened.folder_record("/pics/trip"), None);
}

/// The rows of the tree as `(path, count, own)`, depth first.
fn tree_rows(c: &Catalog) -> Vec<(String, usize, usize)> {
    fn walk(n: &FolderNode, out: &mut Vec<(String, usize, usize)>) {
        out.push((n.path.clone(), n.count, n.own));
        n.children.iter().for_each(|c| walk(c, out));
    }
    let mut out = Vec::new();
    c.folder_tree().iter().for_each(|n| walk(n, &mut out));
    out
}

#[test]
fn a_made_folder_is_a_row_with_no_photos_that_undo_takes_away() {
    let mut c = library();
    let before = c.to_snapshot();
    let op = c.folder_made_op("/pics/new");
    let undo = c.apply(op).unwrap();
    assert!(c.holds_made_folder("/pics//new/"), "however it is spelled");
    assert!(tree_rows(&c).contains(&("/pics/new".to_string(), 0, 0)));
    c.apply(undo).unwrap();
    assert_eq!(c.to_snapshot(), before, "undo leaves nothing behind");
    assert!(!tree_rows(&c).iter().any(|r| r.0 == "/pics/new"));
}

#[test]
fn a_made_folder_is_one_row_before_and_after_it_gains_photos() {
    let mut c = library();
    let op = c.folder_made_op("/pics/new");
    c.apply(op).unwrap();
    add(&mut c, "/pics//new/x.jpg");
    let rows: Vec<_> = tree_rows(&c).into_iter().filter(|r| r.0.ends_with("/new")).collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!((rows[0].1, rows[0].2), (1, 1));
}

#[test]
fn a_made_folder_in_a_folder_with_no_photos_of_its_own_nests_there_and_adds_nothing_to_the_counts() {
    let mut c = library();
    let op = c.folder_made_op("/pics/trip/day9");
    c.apply(op).unwrap();
    let rows = tree_rows(&c);
    let at = |p: &str| rows.iter().position(|r| r.0 == p).unwrap_or_else(|| panic!("{p}: {rows:?}"));
    assert!(at("/pics/trip") < at("/pics/trip/day9"), "below its parent");
    assert_eq!(rows[at("/pics/trip")].1, 2, "the parent counts photos only");
    assert_eq!(rows[at("/pics/trip/day9")].1, 0);
}

#[test]
fn a_made_folder_on_a_disk_the_library_has_no_photo_on_is_listed_under_that_disk() {
    let mut c = library();
    let op = c.folder_made_op("/Volumes/spare/new");
    c.apply(op).unwrap();
    let rows = tree_rows(&c);
    assert!(rows.contains(&("/Volumes/spare".to_string(), 0, 0)) && rows.contains(&("/Volumes/spare/new".to_string(), 0, 0)), "{rows:?}");
}

#[test]
fn the_made_flag_follows_a_moved_folder_and_keeps_the_label_it_has() {
    let mut c = library();
    let op = c.folder_made_op("/pics/new");
    c.apply(op).unwrap();
    label(&mut c, "/pics/new", Some(ColorLabel::Red));
    label(&mut c, "/pics/new", None);
    assert!(c.holds_made_folder("/pics/new"), "taking the label off keeps the folder's record");
    let ops = c.folder_records_follow("/pics/new", "/archive/new");
    c.apply(Op::Batch { ops }).unwrap();
    assert!(!c.holds_made_folder("/pics/new") && c.holds_made_folder("/archive/new"));
    let spelled = c.folder_record("/archive/new").and_then(|r| r.made.clone());
    assert_eq!(spelled.as_deref(), Some("/archive/new"), "the row is spelled where the folder now is");
}

#[test]
fn an_unlabeled_made_folder_located_at_a_labelled_one_keeps_both() {
    let mut c = library();
    let op = c.folder_made_op("/pics/new");
    c.apply(op).unwrap();
    label(&mut c, "/pics/home", Some(ColorLabel::Red));
    let before = c.to_snapshot();
    let ops = c.folder_records_located("/pics/new", "/pics/home");
    let undo = c.apply(Op::Batch { ops }).unwrap();
    assert_eq!(c.folder_color_label("/pics/home"), Some(ColorLabel::Red), "the carried record says no label");
    assert!(c.holds_made_folder("/pics/home"));
    assert_eq!(c.folder_record("/pics/new"), None);
    c.apply(undo).unwrap();
    assert_eq!(c.to_snapshot(), before);
}

#[test]
fn a_labelled_folder_located_at_a_made_one_keeps_both() {
    let mut c = library();
    label(&mut c, "/pics/trip", Some(ColorLabel::Red));
    let op = c.folder_made_op("/pics/new");
    c.apply(op).unwrap();
    let before = c.to_snapshot();
    let ops = c.folder_records_located("/pics/trip", "/pics/new");
    let undo = c.apply(Op::Batch { ops }).unwrap();
    assert_eq!(c.folder_color_label("/pics/new"), Some(ColorLabel::Red));
    assert_eq!(c.folder_record("/pics/new").and_then(|r| r.made.as_deref()), Some("/pics/new"), "the row there stays");
    c.apply(undo).unwrap();
    assert_eq!(c.to_snapshot(), before);
}

#[test]
fn a_made_folders_spelling_follows_a_rename_that_keeps_its_identity() {
    // (on Windows `new` → `New` is one folder: keys are lower case; here a spelling that reads the same)
    let mut c = library();
    let op = c.folder_made_op("/pics/new");
    c.apply(op).unwrap();
    let ops = c.folder_records_follow("/pics/new", "/pics/./new");
    assert!(!ops.is_empty());
    c.apply(Op::Batch { ops }).unwrap();
    assert_eq!(c.folder_record("/pics/new").and_then(|r| r.made.clone()).as_deref(), Some("/pics/./new"));
    assert!(c.folder_records_follow("/pics/./new", "/pics/./new").is_empty(), "the same path again changes nothing");
}

#[test]
fn a_folder_above_disks_holds_none_of_their_made_folders() {
    let mut c = library();
    let op = c.folder_made_op("/Volumes/spare/new");
    c.apply(op).unwrap();
    assert!(c.holds_made_folder("/Volumes/spare") && c.holds_made_folder("/Volumes/spare/new"));
    assert!(!c.holds_made_folder("/Volumes"), "what covers other disks is not offered for choosing or scanning");
    assert!(c.folders_unmade_ops("/Volumes", false).is_empty());
    assert_eq!(c.folders_unmade_ops("/Volumes", true).len(), 1, "removing a whole folder of disks forgets theirs too");
}

#[test]
fn a_made_folder_survives_closing_and_reopening_and_an_older_record_reads_as_not_made() {
    let mut c = library();
    let op = c.folder_made_op("/pics/new");
    c.apply(op).unwrap();
    let reopened = Catalog::from_snapshot(&c.to_snapshot()).unwrap();
    assert!(reopened.holds_made_folder("/pics/new"));
    assert!(tree_rows(&reopened).contains(&("/pics/new".to_string(), 0, 0)));
    // a record saved by a build that knew only the label has no `made`, and an unmade one is
    // saved just so
    let json = serde_json::to_string(&FolderRecord { label: Some(ColorLabel::Red), made: None }).unwrap();
    assert!(!json.contains("made"), "{json}");
    let old: FolderRecord = serde_json::from_str(&json).unwrap();
    assert!(old.made.is_none() && !old.is_empty());
}

#[test]
fn forgetting_made_folders_keeps_a_label_and_undo_restores_the_record() {
    let mut c = library();
    for p in ["/pics/new", "/pics/new/inner", "/pics/newer"] {
        let op = c.folder_made_op(p);
        c.apply(op).unwrap();
    }
    label(&mut c, "/pics/new", Some(ColorLabel::Blue));
    let before = c.to_snapshot();
    let ops = c.folders_unmade_ops("/pics/new", false);
    let undo = c.apply(Op::Batch { ops }).unwrap();
    assert!(!c.holds_made_folder("/pics/new") && !c.holds_made_folder("/pics/new/inner"));
    assert!(c.holds_made_folder("/pics/newer"), "a neighbor whose name starts the same stays");
    assert_eq!(c.folder_color_label("/pics/new"), Some(ColorLabel::Blue));
    assert!(c.folders_unmade_ops("/pics/trip", false).is_empty());
    c.apply(undo).unwrap();
    assert_eq!(c.to_snapshot(), before);
}
