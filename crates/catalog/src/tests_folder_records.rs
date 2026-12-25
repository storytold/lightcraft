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
        let op = Op::SetFolderRecord { folder: bad.into(), record: Some(FolderRecord { label: Some(ColorLabel::Red), ..Default::default() }) };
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

#[cfg(unix)]
#[test]
fn replaying_pre_exclusion_labels_keeps_portable_separators() {
    let mut c = library();
    // Older journals stored the raw spelling for both setting and clearing.
    for label in [Some(ColorLabel::Blue), None] {
        let record = Some(FolderRecord { label, ..Default::default() });
        c.apply(Op::SetFolderRecord { folder: r"/pics\trip".into(), record }).unwrap();
        assert_eq!(c.folder_color_label("/pics/trip"), label);
    }
}

#[cfg(unix)]
#[test]
fn moved_labels_and_exclusions_follow_their_own_keys() {
    let mut c = library();
    let from = "/pics/trip";
    let to = r"/archive/a\b/trip";
    let alias = "/archive/a/b/trip";
    label(&mut c, from, Some(ColorLabel::Blue));
    c.apply(c.sync_exclusions_op(from, vec!["Proofs".into()])).unwrap();
    c.apply(c.sync_exclusions_op(alias, vec!["Exports".into()])).unwrap();
    let before = c.to_snapshot();
    let undo = c.apply(Op::Batch { ops: c.folder_records_follow(from, to) }).unwrap();
    let mut reopened = Catalog::from_snapshot(&c.to_snapshot()).unwrap();
    assert_eq!(reopened.folder_color_label(to), Some(ColorLabel::Blue));
    assert_eq!(reopened.sync_exclusions(to), ["Proofs"]);
    assert_eq!(reopened.sync_exclusions(alias), ["Exports"]);
    let mut visible = reopened.clone();
    add(&mut visible, &format!("{to}/photo.jpg"));
    assert!(tree_labels(&visible).contains(&(alias.to_string(), ColorLabel::Blue)));
    let back = visible.folder_records_follow(to, from);
    visible.apply(Op::Batch { ops: back }).unwrap();
    assert_eq!(visible.folder_color_label(from), Some(ColorLabel::Blue));
    assert_eq!(visible.sync_exclusions(from), ["Proofs"]);
    assert_eq!(visible.sync_exclusions(alias), ["Exports"]);
    reopened.apply(undo).unwrap();
    assert_eq!(reopened.to_snapshot(), before);
}

#[cfg(unix)]
#[test]
fn moving_a_parent_preserves_literal_subfolder_names_in_sync_settings() {
    let mut c = library();
    c.apply(c.sync_exclusions_op(r"/pics/a\b", vec!["Proofs".into()])).unwrap();
    c.apply(c.sync_exclusions_op("/pics/a/b", vec!["Exports".into()])).unwrap();
    label(&mut c, r"/pics/a\b", Some(ColorLabel::Blue));
    let undo = c.apply(Op::Batch { ops: c.folder_records_follow("/pics", "/moved") }).unwrap();
    let mut reopened = Catalog::from_snapshot(&c.to_snapshot()).unwrap();
    assert_eq!(reopened.folder_color_label("/moved/a/b"), Some(ColorLabel::Blue), "labels still use the portable folder tree");
    assert_eq!(reopened.sync_exclusions(r"/moved/./a\b/"), ["Proofs"]);
    assert_eq!(reopened.sync_exclusions("/moved/a/b"), ["Exports"]);
    reopened.apply(undo).unwrap();
    assert_eq!(reopened.sync_exclusions(r"/pics/a\b"), ["Proofs"]);
    assert_eq!(reopened.sync_exclusions("/pics/a/b"), ["Exports"]);
}

#[test]
fn a_library_saved_before_folder_records_opens_without_any() {
    let c = library();
    let old = c.to_snapshot();
    assert!(!old.contains("folder_records"));
    let reopened = Catalog::from_snapshot(&old).unwrap();
    assert_eq!(reopened.folder_record("/pics/trip"), None);
}
