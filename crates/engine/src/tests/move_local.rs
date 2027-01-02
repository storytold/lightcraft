//! Moving Local (browsed, not added) photos to another folder on disk with `photo.moveToFolder`,
//! which dropping them on a Local row runs:
//!
//! * The files and their sidecars move, the photos stay out of My Photos, and undo restores.
//! * A sidecar is never overwritten nor left behind: a different one in the way refuses the move.
//! * A record of a file deleted from the destination gives way; one with edits refuses the move.
//! * Another record of a moving file (its folder spelled another way) is never left without it.
//! * A move that fails partway puts back what it had moved.
//! * A move made while the photo's folder is still being read survives undo and redo.

use std::path::{Path, PathBuf};

use lightcraft_catalog::{PhotoId, Source};
use serde_json::json;

use crate::Session;

/// A scratch folder with `in` and `out` inside, that goes away with the test, however it ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lc-move-local-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("in")).unwrap();
        std::fs::create_dir_all(dir.join("out")).unwrap();
        // the folders as browsing names them (on macOS the temporary folder is reached through a link)
        Scratch(crate::import::browse_path(&dir).unwrap())
    }
    fn path(&self, rel: &str) -> String {
        self.0.join(rel).components().collect::<PathBuf>().to_string_lossy().to_string()
    }
    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.0.join(rel)).unwrap()
    }
    fn has(&self, rel: &str) -> bool {
        self.0.join(rel).exists()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn png(path: &str, seed: u8) {
    let img = lightcraft_raster::Rgba8::from_fn(16, 12, |x, y| [(x * 9) as u8, (y * 11) as u8, seed, 255]);
    let b =
        crate::export::encode_image(&img, &crate::export::ExportOptions { format: crate::export::ExportFormat::Png, ..Default::default() }).unwrap();
    std::fs::write(path, b).unwrap();
}

fn browse(s: &mut Session, dir: &str) {
    s.execute("library.browse", &json!({"path": dir})).unwrap();
}

/// The records of the file at `path`.
fn at(s: &Session, path: &str) -> Vec<PhotoId> {
    s.catalog.photos().filter(|p| matches!(&p.source, Source::File { path: f } if Path::new(f) == Path::new(path))).map(|p| p.id).collect()
}

fn the(s: &Session, path: &str) -> PhotoId {
    let ids = at(s, path);
    assert_eq!(ids.len(), 1, "one record of {path}");
    ids[0]
}

fn select(s: &mut Session, id: PhotoId) {
    s.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
}

fn move_to(s: &mut Session, ids: &[PhotoId], folder: &str) -> crate::Result<serde_json::Value> {
    s.execute("photo.moveToFolder", &json!({"ids": ids.iter().map(|i| i.0).collect::<Vec<_>>(), "folder": folder}))
}

#[test]
fn local_photos_move_with_their_sidecars_stay_local_and_come_back_on_undo() {
    let dir = Scratch::new("undo");
    png(&dir.path("in/a.png"), 1);
    png(&dir.path("in/b.png"), 2);
    let mut s = Session::new().with_fs();
    browse(&mut s, &dir.path("in"));
    std::fs::write(dir.path("in/a.xmp"), "<a/>").unwrap();
    std::fs::write(dir.path("in/b.png.xmp"), "<b/>").unwrap();
    let ids = [the(&s, &dir.path("in/a.png")), the(&s, &dir.path("in/b.png"))];
    assert_eq!(move_to(&mut s, &ids, &dir.path("out")).unwrap()["moved"], 2);
    for file in ["a.png", "a.xmp", "b.png", "b.png.xmp"] {
        assert!(dir.has(&format!("out/{file}")) && !dir.has(&format!("in/{file}")), "{file} moved");
    }
    assert!(ids.iter().all(|id| s.catalog.photo(*id).unwrap().local), "not added to My Photos");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((dir.read("in/a.xmp"), dir.read("in/b.png.xmp")), ("<a/>".into(), "<b/>".into()));
    assert!(dir.has("in/a.png") && dir.has("in/b.png") && !dir.has("out/a.png") && !dir.has("out/a.xmp"));
    assert_eq!(the(&s, &dir.path("in/a.png")), ids[0]);
    s.execute("edit.redo", &json!({})).unwrap();
    // the destination shows them as the same photos, not new ones
    browse(&mut s, &dir.path("out"));
    assert_eq!(the(&s, &dir.path("out/a.png")), ids[0]);
    assert!(s.visible().contains(&ids[1]));
}

#[test]
fn a_sidecar_that_would_be_overwritten_or_left_behind_refuses_the_move() {
    let dir = Scratch::new("sidecar");
    png(&dir.path("in/a.png"), 1);
    let mut s = Session::new().with_fs();
    browse(&mut s, &dir.path("in"));
    let a = the(&s, &dir.path("in/a.png"));
    std::fs::write(dir.path("in/a.xmp"), "<mine/>").unwrap();
    // another application's sidecar holds the name at the destination
    std::fs::write(dir.path("out/a.xmp"), "<theirs/>").unwrap();
    let e = move_to(&mut s, &[a], &dir.path("out")).unwrap_err().to_string();
    assert!(e.contains("different XMP sidecar"), "{e}");
    assert_eq!((dir.read("in/a.xmp"), dir.read("out/a.xmp")), ("<mine/>".into(), "<theirs/>".into()));
    assert!(dir.has("in/a.png") && !dir.has("out/a.png"));
    // the very same bytes are nothing to lose
    std::fs::write(dir.path("out/a.xmp"), "<mine/>").unwrap();
    move_to(&mut s, &[a], &dir.path("out")).unwrap();
    assert!(dir.has("out/a.png"));

    // two photos arriving, whose sidecars would share one name (a library that names sidecars after
    // the whole file never renames another application's stem sidecar apart)
    s.xmp.naming = crate::sidecar::SidecarNaming::Full;
    for (folder, file, seed) in [("x", "c.png", 3), ("y", "c.jpg", 4)] {
        std::fs::create_dir_all(dir.0.join(folder)).unwrap();
        png(&dir.path(&format!("{folder}/{file}")), seed);
        browse(&mut s, &dir.path(folder));
        std::fs::write(dir.path(&format!("{folder}/c.xmp")), folder).unwrap();
    }
    let both = [the(&s, &dir.path("x/c.png")), the(&s, &dir.path("y/c.jpg"))];
    let e = move_to(&mut s, &both, &dir.path("out")).unwrap_err().to_string();
    assert!(e.contains("same XMP sidecar name"), "{e}");
    assert!(dir.has("x/c.png") && dir.has("y/c.jpg") && !dir.has("out/c.png") && !dir.has("out/c.xmp"));
    assert_eq!((dir.read("x/c.xmp"), dir.read("y/c.xmp")), ("x".into(), "y".into()));
}

#[test]
fn a_record_of_a_file_deleted_from_the_destination_gives_way_unless_it_was_edited() {
    let dir = Scratch::new("stale");
    for (file, seed) in [("out/a.png", 1), ("out/b.png", 2), ("in/a.png", 3), ("in/b.png", 4)] {
        png(&dir.path(file), seed);
    }
    let mut s = Session::new().with_fs();
    browse(&mut s, &dir.path("out"));
    let (gone, edited) = (the(&s, &dir.path("out/a.png")), the(&s, &dir.path("out/b.png")));
    s.execute("photo.rate", &json!({"ids": [edited.0], "rating": 4})).unwrap();
    // deleted by another application, after LightCraft last looked
    std::fs::remove_file(dir.path("out/a.png")).unwrap();
    std::fs::remove_file(dir.path("out/b.png")).unwrap();
    browse(&mut s, &dir.path("in"));
    let (a, b) = (the(&s, &dir.path("in/a.png")), the(&s, &dir.path("in/b.png")));
    move_to(&mut s, &[a], &dir.path("out")).unwrap();
    assert_eq!(the(&s, &dir.path("out/a.png")), a, "one photo at the path, the one that moved");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((the(&s, &dir.path("in/a.png")), the(&s, &dir.path("out/a.png"))), (a, gone), "undo brings the record back");
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(the(&s, &dir.path("out/a.png")), a);
    let e = move_to(&mut s, &[b], &dir.path("out")).unwrap_err().to_string();
    assert!(e.contains("missing") && e.contains("nothing was moved"), "{e}");
    assert!(dir.has("in/b.png") && !dir.has("out/b.png"));
    assert_eq!(s.catalog.photo(edited).unwrap().rating, 4, "its edits are kept");
}

#[cfg(unix)]
#[test]
fn a_move_that_fails_partway_puts_the_local_photos_back() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Scratch::new("partway");
    std::fs::create_dir_all(dir.0.join("locked")).unwrap();
    png(&dir.path("in/a.png"), 1);
    png(&dir.path("locked/b.png"), 2);
    let mut s = Session::new().with_fs();
    browse(&mut s, &dir.path("in"));
    browse(&mut s, &dir.path("locked"));
    std::fs::write(dir.path("in/a.xmp"), "<a/>").unwrap();
    let ids = [the(&s, &dir.path("in/a.png")), the(&s, &dir.path("locked/b.png"))];
    let steps = s.undo.len();
    // the second file can't leave its folder
    std::fs::set_permissions(dir.0.join("locked"), std::fs::Permissions::from_mode(0o555)).unwrap();
    // running as root ignores permissions: nothing to check there
    let root = std::fs::write(dir.0.join("locked/probe"), "x").is_ok();
    let moved = move_to(&mut s, &ids, &dir.path("out"));
    std::fs::set_permissions(dir.0.join("locked"), std::fs::Permissions::from_mode(0o755)).unwrap();
    if root {
        return;
    }
    assert!(moved.is_err());
    assert!(dir.has("in/a.png") && dir.has("locked/b.png"));
    assert_eq!(dir.read("in/a.xmp"), "<a/>");
    assert!(!dir.has("out/a.png") && !dir.has("out/a.xmp") && !dir.has("out/b.png"));
    assert_eq!(the(&s, &dir.path("in/a.png")), ids[0]);
    assert_eq!(s.undo.len(), steps, "no step for a move that did not happen");
}

#[test]
fn a_file_deleted_outside_the_app_does_not_keep_the_sidecar_from_the_one_left() {
    let dir = Scratch::new("orphan");
    png(&dir.path("in/a.jpg"), 1);
    png(&dir.path("in/a.png"), 2);
    let mut s = Session::new().with_fs();
    browse(&mut s, &dir.path("in"));
    // the JPEG comes first by name, so the shared sidecar is its own while it is there
    std::fs::write(dir.path("in/a.xmp"), "<a/>").unwrap();
    let png_photo = the(&s, &dir.path("in/a.png"));
    std::fs::remove_file(dir.path("in/a.jpg")).unwrap();
    move_to(&mut s, &[png_photo], &dir.path("out")).unwrap();
    assert!(dir.has("out/a.xmp") && !dir.has("in/a.xmp"), "not left behind");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(dir.read("in/a.xmp"), "<a/>");
}

/// The library record is never left without its file, whichever of the two records of it is
/// moved: `in/a.png` is in the library, and the same folder is browsed as `alias`.
#[cfg(unix)]
fn keeps_the_library_record(tag: &str, alias: &str) {
    let dir = Scratch::new(tag);
    png(&dir.path("in/a.png"), 1);
    std::os::unix::fs::symlink(dir.0.join("in"), dir.0.join("link")).unwrap();
    // only a volume that ignores letter case has another spelling of `in`
    if !dir.has(alias) {
        lightcraft_testkit::skip!(System, "this volume tells letter case apart: {alias} is not another spelling of the folder");
        return;
    }
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.path("in/a.png")]})).unwrap();
    let library = the(&s, &dir.path("in/a.png"));
    browse(&mut s, &dir.path(alias));
    let local = the(&s, &dir.path(&format!("{alias}/a.png")));
    assert!(local != library && s.catalog.photo(local).unwrap().local && !s.catalog.photo(library).unwrap().local);

    let e = move_to(&mut s, &[local], &dir.path("out")).unwrap_err().to_string();
    assert!(e.contains("nothing was moved") && e.contains("My Photos"), "{e}");
    assert!(dir.has("in/a.png") && !dir.has("out/a.png"));
    // the Local record is not taken from under the person while it is selected
    select(&mut s, local);
    let e = move_to(&mut s, &[library], &dir.path("out")).unwrap_err().to_string();
    assert!(e.contains("selected") && s.catalog.photo(local).is_some(), "{e}");
    assert!(dir.has("in/a.png") && !dir.has("out/a.png"));
    select(&mut s, library);
    // from My Photos the untouched Local record gives way, in the same step
    move_to(&mut s, &[library], &dir.path("out")).unwrap();
    assert_eq!(the(&s, &dir.path("out/a.png")), library);
    assert!(s.catalog.photo(local).is_none());
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(dir.has("in/a.png") && s.catalog.photo(local).is_some());
    assert_eq!(the(&s, &dir.path("in/a.png")), library);
    // one with edits of its own is kept, and the move refused
    s.execute("photo.rate", &json!({"ids": [local.0], "rating": 3})).unwrap();
    let e = move_to(&mut s, &[library], &dir.path("out")).unwrap_err().to_string();
    assert!(e.contains("nothing was moved"), "{e}");
    assert!(dir.has("in/a.png") && !dir.has("out/a.png"));
}

#[cfg(unix)]
#[test]
fn moving_a_file_browsed_through_a_linked_folder_keeps_its_library_photo() {
    keeps_the_library_record("linked", "link");
}

#[cfg(unix)]
#[test]
fn moving_a_file_browsed_in_other_letter_case_keeps_its_library_photo() {
    keeps_the_library_record("case", "IN");
}

#[cfg(unix)]
#[test]
fn a_link_to_a_moving_file_refuses_the_move_and_a_hard_link_of_it_does_not() {
    let dir = Scratch::new("links");
    for folder in ["linked", "hard"] {
        std::fs::create_dir_all(dir.0.join(folder)).unwrap();
    }
    png(&dir.path("in/a.png"), 1);
    png(&dir.path("in/b.png"), 2);
    std::os::unix::fs::symlink(dir.0.join("in/a.png"), dir.0.join("linked/other.png")).unwrap();
    std::fs::hard_link(dir.0.join("in/b.png"), dir.0.join("hard/b.png")).unwrap();
    let mut s = Session::new().with_fs();
    for file in ["linked/other.png", "hard/b.png"] {
        s.execute("library.import", &json!({"paths": [dir.path(file)]})).unwrap();
    }
    browse(&mut s, &dir.path("in"));
    let (a, b) = (the(&s, &dir.path("in/a.png")), the(&s, &dir.path("in/b.png")));
    let e = move_to(&mut s, &[a], &dir.path("out")).unwrap_err().to_string();
    assert!(e.contains("other.png") && e.contains("nothing was moved"), "{e}");
    assert!(dir.has("in/a.png") && !dir.has("out/a.png"));
    // a hard link is a file of its own: it stays where it is
    move_to(&mut s, &[b], &dir.path("out")).unwrap();
    assert!(dir.has("out/b.png") && dir.has("hard/b.png"));
}

/// `in/a.png` added with `add`, then moved or renamed by `act`, and the steps merged, as a folder
/// read that ends afterwards merges them: undo takes it all back, and redo brings it all again,
/// with the file where the record says (`ends_at`). Gives the session and the photo.
fn merged_after_adding(dir: &Scratch, add: &str, act: impl Fn(&Scratch, &mut Session, PhotoId), ends_at: &str) -> (Session, PhotoId) {
    png(&dir.path("in/a.png"), 1);
    let mut s = Session::new().with_fs();
    let start = s.undo.len();
    if add == "library.browse" {
        browse(&mut s, &dir.path("in"));
    } else {
        s.execute(add, &json!({"paths": [dir.path("in/a.png")]})).unwrap();
    }
    std::fs::write(dir.path("in/a.xmp"), "<a/>").unwrap();
    let photo = the(&s, &dir.path("in/a.png"));
    act(dir, &mut s, photo);
    s.merge_undo(s.undo.len() - start, "Add 1 Photo");
    let mut steps = 0;
    while s.undo.len() > start {
        s.execute("edit.undo", &json!({})).unwrap();
        steps += 1;
    }
    assert!(dir.has("in/a.png") && dir.has("in/a.xmp"), "undone");
    assert!(s.catalog.photo(photo).is_none(), "the photo left with the step that added it");
    for _ in 0..steps {
        s.execute("edit.redo", &json!({})).unwrap();
    }
    assert!(at(&s, &dir.path(ends_at)).contains(&photo), "the record followed");
    for file in ["in/a.png", "out/a.png", "in/Trip.png"] {
        assert_eq!(dir.has(file), file == ends_at, "redo left the file where the record says: {file}");
    }
    assert!(dir.has(&std::path::Path::new(ends_at).with_extension("xmp").to_string_lossy()), "with its sidecar");
    (s, photo)
}

fn move_out(dir: &Scratch, s: &mut Session, photo: PhotoId) {
    move_to(s, &[photo], &dir.path("out")).unwrap();
}

#[test]
fn a_local_move_made_while_the_folder_is_read_redoes() {
    merged_after_adding(&Scratch::new("merge-local"), "library.browse", move_out, "out/a.png");
}

#[test]
fn a_library_move_made_during_an_import_redoes() {
    merged_after_adding(&Scratch::new("merge-library"), "library.import", move_out, "out/a.png");
}

#[test]
fn a_rename_made_during_an_import_redoes() {
    let rename = |_: &Scratch, s: &mut Session, photo: PhotoId| {
        s.execute("photo.rename", &json!({"ids": [photo.0], "template": "Trip"})).unwrap();
    };
    merged_after_adding(&Scratch::new("merge-rename"), "library.import", rename, "in/Trip.png");
}

#[test]
fn a_change_made_after_such_a_move_redoes_with_it() {
    let act = |dir: &Scratch, s: &mut Session, photo: PhotoId| {
        move_out(dir, s, photo);
        s.execute("photo.virtualCopy", &json!({"ids": [photo.0]})).unwrap();
        s.execute("photo.rate", &json!({"ids": [photo.0], "rating": 5})).unwrap();
    };
    let dir = Scratch::new("merge-rated");
    let (s, photo) = merged_after_adding(&dir, "library.import", act, "out/a.png");
    assert_eq!(s.catalog.photo(photo).unwrap().rating, 5);
    let paths: Vec<_> = s
        .catalog
        .photos()
        .filter_map(|p| match &p.source {
            Source::File { path } => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(paths, vec![dir.path("out/a.png"); 2], "the virtual copy follows");
}

#[test]
fn a_photo_moved_and_moved_back_during_an_import_redoes() {
    let act = |dir: &Scratch, s: &mut Session, photo: PhotoId| {
        move_out(dir, s, photo);
        move_to(s, &[photo], &dir.path("in")).unwrap();
    };
    merged_after_adding(&Scratch::new("merge-back"), "library.import", act, "in/a.png");
}

#[test]
fn a_move_of_a_photo_the_merged_steps_did_not_add_is_still_merged() {
    let dir = Scratch::new("merge-old");
    png(&dir.path("in/a.png"), 1);
    png(&dir.path("in/b.png"), 2);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.path("in/a.png")]})).unwrap();
    let a = the(&s, &dir.path("in/a.png"));
    let start = s.undo.len();
    s.execute("library.import", &json!({"paths": [dir.path("in/b.png")]})).unwrap();
    move_to(&mut s, &[a], &dir.path("out")).unwrap();
    s.merge_undo(s.undo.len() - start, "Add 1 Photo");
    assert_eq!(s.undo.len(), start + 1);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(dir.has("in/a.png") && !dir.has("out/a.png"));
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(dir.has("out/a.png") && !dir.has("in/a.png"));
}

/// The files under `dir` with a hash of their bytes, and where each record says its file is.
type State = (Vec<(PathBuf, u64)>, Vec<(u64, String)>);

fn state(dir: &Scratch, s: &Session) -> State {
    let (mut files, mut folders) = (Vec::new(), vec![dir.0.clone()]);
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            match path.is_dir() {
                true => folders.push(path),
                false => {
                    let mut hash = std::hash::DefaultHasher::new();
                    std::hash::Hash::hash(&std::fs::read(&path).unwrap(), &mut hash);
                    files.push((path.strip_prefix(&dir.0).unwrap().to_path_buf(), std::hash::Hasher::finish(&hash)));
                }
            }
        }
    }
    files.sort();
    let mut records: Vec<(u64, String)> = s
        .catalog
        .photos()
        .filter_map(|p| match &p.source {
            Source::File { path } => Some((p.id.0, path.clone())),
            _ => None,
        })
        .collect();
    records.sort();
    (files, records)
}

/// `older` is added, then an import adds `in/a.png` (with a sidecar), `act` moves files about, and
/// the import adds one more photo before its steps are merged. Undoing and redoing all of it must
/// work step by step, with every record finding its own file after each, and end where it began.
fn undoes_and_redoes_an_import_with_moves(tag: &str, older: &str, moves: usize, act: impl Fn(&Scratch, &mut Session, PhotoId, PhotoId)) {
    let dir = Scratch::new(tag);
    std::fs::create_dir_all(dir.0.join(older).parent().unwrap()).unwrap();
    png(&dir.path(older), 1);
    png(&dir.path("in/a.png"), 2);
    png(&dir.path("in/r.png"), 3);
    std::fs::write(dir.path("in/a.xmp"), "<a/>").unwrap();
    let mut s = Session::new().with_fs();
    let import = |s: &mut Session, path: String| s.execute("library.import", &json!({"paths": [path]})).unwrap();
    import(&mut s, dir.path(older));
    let old = the(&s, &dir.path(older));
    let before = state(&dir, &s);
    let start = s.undo.len();
    import(&mut s, dir.path("in/a.png"));
    let new = the(&s, &dir.path("in/a.png"));
    act(&dir, &mut s, new, old);
    import(&mut s, dir.path("in/r.png"));
    s.merge_undo(s.undo.len() - start, "Add 2 Photos");
    let after = state(&dir, &s);
    let bytes: std::collections::HashMap<u64, Vec<u8>> = after.1.iter().map(|(id, path)| (*id, std::fs::read(path).unwrap())).collect();
    let found = |s: &Session, when: &str| {
        for (id, path) in state(&dir, s).1 {
            assert_eq!(std::fs::read(&path).ok().as_ref(), bytes.get(&id), "{when}: photo {id} at {path}");
        }
    };
    let mut steps = 0;
    while s.undo.len() > start {
        s.execute("edit.undo", &json!({})).unwrap();
        steps += 1;
        found(&s, &format!("undo {steps}"));
    }
    assert_eq!(state(&dir, &s), before, "undone");
    for step in 1..=steps {
        s.execute("edit.redo", &json!({})).unwrap();
        found(&s, &format!("redo {step}"));
    }
    assert_eq!(state(&dir, &s), after, "redone");
    assert_eq!(steps, moves + 1, "the import is still one step, beside the moves");
}

#[test]
fn a_move_into_the_path_a_new_photo_left_is_undone_in_turn() {
    undoes_and_redoes_an_import_with_moves("merge-freed", "x/a.png", 2, |dir, s, new, old| {
        move_out(dir, s, new);
        move_to(s, &[old], &dir.path("in")).unwrap();
    });
}

#[test]
fn a_rename_to_the_name_a_new_photo_left_is_undone_in_turn() {
    undoes_and_redoes_an_import_with_moves("merge-freed-name", "in/b.png", 2, |_, s, new, old| {
        s.execute("photo.rename", &json!({"ids": [new.0], "template": "Trip"})).unwrap();
        s.execute("photo.rename", &json!({"ids": [old.0], "template": "a"})).unwrap();
    });
}

#[test]
fn a_move_of_the_same_stem_into_that_folder_leaves_the_sidecar_with_its_photo() {
    undoes_and_redoes_an_import_with_moves("merge-freed-stem", "x/a.jpg", 2, |dir, s, new, old| {
        move_out(dir, s, new);
        move_to(s, &[old], &dir.path("in")).unwrap();
    });
}

/// An older photo moved out of the way first: that move is undone in turn too.
#[test]
fn a_move_that_frees_a_path_for_a_new_photo_is_undone_in_turn() {
    undoes_and_redoes_an_import_with_moves("merge-made-room", "x/a.png", 3, |dir, s, new, old| {
        move_to(s, &[old], &dir.path("out")).unwrap();
        move_to(s, &[new], &dir.path("x")).unwrap();
        move_to(s, &[old], &dir.path("in")).unwrap();
    });
}

#[test]
fn another_case_of_a_name_or_folder_counts_only_where_the_disk_ignores_it() {
    let dir = Scratch::new("case-stale");
    // (before the folder is made: only a disk that ignores letter case has it already)
    let ignores = dir.has("OUT");
    std::fs::create_dir_all(dir.0.join("OUT")).unwrap();
    png(&dir.path("in/a.png"), 1);
    png(&dir.path("in/img.png"), 2);
    let mut s = Session::new().with_fs();
    browse(&mut s, &dir.path("in"));
    // a library photo whose file is gone, in a folder or under a name that differs in case alone
    for (record, moving, to, seed) in [("OUT/a.png", "in/a.png", "out/a.png", 3), ("out/IMG.png", "in/img.png", "out/img.png", 4)] {
        png(&dir.path(record), seed);
        s.execute("library.import", &json!({"paths": [dir.path(record)]})).unwrap();
        let gone = the(&s, &dir.path(record));
        std::fs::remove_file(dir.path(record)).unwrap();
        let photo = the(&s, &dir.path(moving));
        let moved = move_to(&mut s, &[photo], &dir.path("out"));
        if ignores {
            let e = moved.unwrap_err().to_string();
            assert!(e.contains("missing") && dir.has(moving), "{record}: {e}");
        } else {
            moved.unwrap();
            assert_eq!(the(&s, &dir.path(to)), photo, "{record}: another file's record does not stand in the way");
            assert_eq!(the(&s, &dir.path(record)), gone, "{record}: and is left alone");
        }
    }
}

/// Where the folder holds nothing to ask whether it ignores letter case, a record in another case
/// is taken to be in the way.
#[cfg(unix)]
#[test]
fn a_folder_with_nothing_to_ask_counts_another_case_as_the_same_file() {
    let dir = Scratch::new("case-unasked");
    png(&dir.path("in/a.png"), 1);
    png(&dir.path("out/A.png"), 2);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.path("out/A.png")]})).unwrap();
    std::fs::remove_file(dir.path("out/A.png")).unwrap();
    // neither a link to nothing nor a name whose capitals differ in length tells
    std::os::unix::fs::symlink(dir.0.join("nowhere.png"), dir.0.join("out/Broken.png")).unwrap();
    std::fs::write(dir.path("out/straße.txt"), "x").unwrap();
    browse(&mut s, &dir.path("in"));
    let a = the(&s, &dir.path("in/a.png"));
    let e = move_to(&mut s, &[a], &dir.path("out")).unwrap_err().to_string();
    assert!(e.contains("missing") && dir.has("in/a.png"), "{e}");
}

/// Two hard links of their own in the destination do not make it a folder that ignores letter case.
#[cfg(unix)]
#[test]
fn hard_links_in_the_destination_do_not_hide_that_case_counts() {
    let dir = Scratch::new("case-probe");
    png(&dir.path("out/b.png"), 1);
    if dir.has("out/B.PNG") {
        lightcraft_testkit::skip!(System, "this volume ignores letter case: b.png and B.PNG are one entry");
        return;
    }
    std::fs::hard_link(dir.0.join("out/b.png"), dir.0.join("out/B.PNG")).unwrap();
    png(&dir.path("in/z.png"), 2);
    png(&dir.path("out/Z.png"), 3);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.path("out/Z.png")]})).unwrap();
    let gone = the(&s, &dir.path("out/Z.png"));
    std::fs::remove_file(dir.path("out/Z.png")).unwrap();
    browse(&mut s, &dir.path("in"));
    let z = the(&s, &dir.path("in/z.png"));
    move_to(&mut s, &[z], &dir.path("out")).unwrap();
    assert_eq!(the(&s, &dir.path("out/Z.png")), gone);
}

#[cfg(unix)]
#[test]
fn a_link_does_not_move_with_a_link_on_its_way() {
    let dir = Scratch::new("link-chain");
    std::fs::create_dir_all(dir.0.join("far")).unwrap();
    png(&dir.path("far/c.png"), 1);
    std::os::unix::fs::symlink(dir.0.join("far/c.png"), dir.0.join("in/b.png")).unwrap();
    std::os::unix::fs::symlink(dir.0.join("in/b.png"), dir.0.join("in/a.png")).unwrap();
    let mut s = Session::new().with_fs();
    browse(&mut s, &dir.path("in"));
    let (a, b) = (the(&s, &dir.path("in/a.png")), the(&s, &dir.path("in/b.png")));
    let e = move_to(&mut s, &[a, b], &dir.path("out")).unwrap_err().to_string();
    assert!(e.contains("is a link to") && dir.has("in/a.png") && dir.has("in/b.png"), "{e}");
    // the file the links end at stays, so the one that names it can go alone
    move_to(&mut s, &[a], &dir.path("out")).unwrap();
    assert!(dir.has("out/a.png"));
}

/// A hard link of the file a link names is not the entry it names: that one stays, and the link still finds it.
#[cfg(unix)]
#[test]
fn a_link_moves_with_another_hard_link_of_its_file() {
    let dir = Scratch::new("link-hard");
    png(&dir.path("in/t.png"), 1);
    std::fs::hard_link(dir.0.join("in/t.png"), dir.0.join("in/h.png")).unwrap();
    std::os::unix::fs::symlink(dir.0.join("in/t.png"), dir.0.join("in/s.png")).unwrap();
    let mut s = Session::new().with_fs();
    browse(&mut s, &dir.path("in"));
    let ids = [the(&s, &dir.path("in/h.png")), the(&s, &dir.path("in/s.png"))];
    move_to(&mut s, &ids, &dir.path("out")).unwrap();
    assert!(dir.has("out/s.png") && dir.has("out/h.png") && dir.has("in/t.png"));
}

#[cfg(unix)]
#[test]
fn a_link_does_not_move_with_the_file_it_points_at_by_a_path() {
    for (tag, target, refused) in [("link-absolute", None, true), ("link-beside", Some("a.png"), false)] {
        let dir = Scratch::new(tag);
        png(&dir.path("in/a.png"), 1);
        let target = target.map_or_else(|| dir.0.join("in/a.png"), PathBuf::from);
        std::os::unix::fs::symlink(target, dir.0.join("in/b.png")).unwrap();
        let mut s = Session::new().with_fs();
        browse(&mut s, &dir.path("in"));
        let ids = [the(&s, &dir.path("in/a.png")), the(&s, &dir.path("in/b.png"))];
        let moved = move_to(&mut s, &ids, &dir.path("out"));
        if refused {
            let e = moved.unwrap_err().to_string();
            assert!(e.contains("is a link to") && dir.has("in/a.png") && dir.has("in/b.png"), "{e}");
        } else {
            moved.unwrap();
            assert_eq!(std::fs::read(dir.path("out/b.png")).unwrap(), std::fs::read(dir.path("out/a.png")).unwrap());
        }
    }
}

#[cfg(unix)]
#[test]
fn a_hard_link_whose_name_differs_only_in_case_stays() {
    let dir = Scratch::new("case-link");
    png(&dir.path("in/a.png"), 1);
    if dir.has("in/A.png") {
        lightcraft_testkit::skip!(System, "this volume ignores letter case: a.png and A.png are one entry");
        return;
    }
    std::fs::hard_link(dir.0.join("in/a.png"), dir.0.join("in/A.png")).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.path("in/A.png")]})).unwrap();
    let library = the(&s, &dir.path("in/A.png"));
    browse(&mut s, &dir.path("in"));
    let a = the(&s, &dir.path("in/a.png"));
    move_to(&mut s, &[a], &dir.path("out")).unwrap();
    assert!(dir.has("out/a.png") && dir.has("in/A.png"));
    assert_eq!(the(&s, &dir.path("in/A.png")), library);
}

#[test]
fn a_local_record_about_to_give_way_does_not_keep_the_sidecar() {
    // alone, and beside a file of the stem that ranks after it and so leaves the sidecar to it
    for beside in [false, true] {
        let dir = Scratch::new(&format!("case-sidecar-{beside}"));
        png(&dir.path("in/a.png"), 1);
        if !dir.has("IN") {
            lightcraft_testkit::skip!(System, "this volume tells letter case apart: IN is not another spelling of in");
            return;
        }
        if beside {
            png(&dir.path("in/a.tif"), 2);
        }
        let mut s = Session::new().with_fs();
        browse(&mut s, &dir.path("IN"));
        let local = the(&s, &dir.path("IN/a.png"));
        // the library record of the same file, numbered after the Local one, which ranks first by that
        let mut photo = lightcraft_catalog::Photo::clone(s.catalog.photo(local).unwrap());
        photo.id = PhotoId(local.0 + 100);
        photo.local = false;
        photo.source = Source::File { path: dir.path("in/a.png") };
        let library = photo.id;
        s.commit("Add", lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        std::fs::write(dir.path("in/a.xmp"), "<a/>").unwrap();
        select(&mut s, library);
        move_to(&mut s, &[library], &dir.path("out")).unwrap();
        assert!(!dir.has("in/a.xmp"), "beside {beside}: the sidecar travels with its photo");
        assert_eq!(dir.read("out/a.xmp"), "<a/>", "beside {beside}");
        for (command, there, gone) in [("edit.undo", "in", "out"), ("edit.redo", "out", "in")] {
            s.execute(command, &json!({})).unwrap();
            assert!(!dir.has(&format!("{gone}/a.xmp")), "beside {beside}, {command}");
            assert_eq!(dir.read(&format!("{there}/a.xmp")), "<a/>", "beside {beside}, {command}");
        }
    }
}

/// A move that fails, and can't be taken back either, records the removals made for the files that
/// stayed moved, and only those.
#[test]
fn a_move_stuck_partway_still_removes_the_record_it_made_way_for() {
    use crate::rename::{RenamePlan, tests::FakeFs};
    let fs = FakeFs::new(false, &[("/p/a.jpg", "A"), ("/p/b.jpg", "B")]);
    let mut s = Session::new();
    for (id, path) in [(1, "/p/a.jpg"), (2, "/p/b.jpg"), (3, "/q/a.jpg"), (4, "/q/b.jpg")] {
        let name = Path::new(path).file_name().unwrap().to_string_lossy();
        let photo = lightcraft_catalog::Photo::new(PhotoId(id), Source::File { path: path.into() }, &name, "JPEG", 16, 16, "");
        s.commit("Add", lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    let plan = |id: u64, file: &str| RenamePlan {
        id,
        from: file.into(),
        to: file.into(),
        from_path: Some(format!("/p/{file}")),
        to_path: Some(format!("/q/{file}")),
    };
    let removal = |id: u64, file: &str| (lightcraft_catalog::Op::RemovePhoto { id: PhotoId(id) }, format!("/p/{file}"));
    // the first file moves, the second fails, and the first can't be moved back
    *fs.fail_renames.borrow_mut() = vec![1, 2];
    let plans = [plan(1, "a.jpg"), plan(2, "b.jpg")];
    let first = vec![removal(3, "a.jpg"), removal(4, "b.jpg")];
    let r = s.execute_fn("photo.moveToFolder", |s| {
        s.apply_file_plans_after(&fs, &plans, first.clone(), &|n| format!("Move {n}"))?;
        Ok(serde_json::Value::Null)
    });
    assert!(r.is_err());
    assert!(s.catalog.photo(PhotoId(3)).is_none(), "made way for the file that stayed moved");
    assert!(s.catalog.photo(PhotoId(4)).is_some(), "its file never moved");
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().source, Source::File { path: "/q/a.jpg".into() });
}

/// Redo that fails and can't take a file back removes the record made way for it, and only that one; doing it again
/// and then taking it back leaves the library as it was.
#[test]
fn a_redo_stuck_partway_removes_the_record_it_made_way_for_and_undo_brings_it_back() {
    use crate::rename::{RenamePlan, tests::FakeFs};
    let fs = FakeFs::new(false, &[("/p/a.jpg", "A"), ("/p/b.jpg", "B")]);
    let mut s = Session::new();
    for (id, path) in [(1, "/p/a.jpg"), (2, "/p/b.jpg"), (3, "/q/a.jpg"), (4, "/q/b.jpg")] {
        let name = Path::new(path).file_name().unwrap().to_string_lossy();
        let photo = lightcraft_catalog::Photo::new(PhotoId(id), Source::File { path: path.into() }, &name, "JPEG", 16, 16, "");
        s.commit("Add", lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    }
    let plan = |id: u64, file: &str| RenamePlan {
        id,
        from: file.into(),
        to: file.into(),
        from_path: Some(format!("/p/{file}")),
        to_path: Some(format!("/q/{file}")),
    };
    let removal = |id: u64, file: &str| (lightcraft_catalog::Op::RemovePhoto { id: PhotoId(id) }, format!("/p/{file}"));
    let plans = [plan(1, "a.jpg"), plan(2, "b.jpg")];
    let first = vec![removal(3, "a.jpg"), removal(4, "b.jpg")];
    s.execute_fn("photo.moveToFolder", |s| {
        s.apply_file_plans_after(&fs, &plans, first.clone(), &|n| format!("Move {n}"))?;
        Ok(serde_json::Value::Null)
    })
    .unwrap();
    let records = |s: &Session| {
        let mut all: Vec<_> = s.catalog.photos().map(|p| (p.id, p.source.clone())).collect();
        all.sort_by_key(|p| p.0);
        all
    };
    s.undo_step_with(&fs).unwrap();
    let before = records(&s);
    // the first file moves, the second fails, and the first can't be moved back
    let made = fs.renames.get();
    *fs.fail_renames.borrow_mut() = vec![made + 1, made + 2];
    assert!(s.redo_step_with(&fs).is_err());
    assert!(s.catalog.photo(PhotoId(3)).is_none(), "made way for the file that stayed moved");
    assert!(s.catalog.photo(PhotoId(4)).is_some(), "its file never moved");
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().source, Source::File { path: "/q/a.jpg".into() });
    fs.fail_renames.borrow_mut().clear();
    s.redo_step_with(&fs).unwrap();
    assert!(s.catalog.photo(PhotoId(4)).is_none());
    s.undo_step_with(&fs).unwrap();
    assert_eq!(records(&s), before);
}

/// A library record that reaches its file through a link that moves would be left reaching nothing; one that reaches
/// the file another way keeps it.
#[cfg(unix)]
#[test]
fn a_link_does_not_move_from_under_a_library_record() {
    for (tag, target, refused) in [("chain", "in/mid.png", true), ("direct", "far/real.png", false)] {
        let dir = Scratch::new(&format!("record-{tag}"));
        for folder in ["far", "else"] {
            std::fs::create_dir_all(dir.0.join(folder)).unwrap();
        }
        png(&dir.path("far/real.png"), 1);
        std::os::unix::fs::symlink(dir.0.join("far/real.png"), dir.0.join("in/mid.png")).unwrap();
        std::os::unix::fs::symlink(dir.0.join(target), dir.0.join("else/record.png")).unwrap();
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [dir.path("else/record.png")]})).unwrap();
        browse(&mut s, &dir.path("in"));
        let mid = the(&s, &dir.path("in/mid.png"));
        let moved = move_to(&mut s, &[mid], &dir.path("out"));
        if refused {
            let e = moved.unwrap_err().to_string();
            assert!(e.contains("is also recorded as") && dir.has("in/mid.png") && !dir.has("out/mid.png"), "{tag}: {e}");
        } else {
            moved.unwrap();
            assert!(dir.has("out/mid.png"), "{tag}");
        }
        assert!(dir.has("else/record.png"), "{tag}: the record still reaches its file");
    }
}

/// Undo and redo take a sidecar along or do nothing: another one that turned up at the photo's other place refuses them.
#[test]
fn undo_and_redo_refuse_while_another_sidecar_is_in_the_way() {
    for name in ["a.xmp", "a.png.xmp"] {
        let dir = Scratch::new(&format!("replay-{}", name.len()));
        png(&dir.path("in/a.png"), 1);
        let mut s = Session::new().with_fs();
        browse(&mut s, &dir.path("in"));
        let a = the(&s, &dir.path("in/a.png"));
        std::fs::write(dir.path(&format!("in/{name}")), "<mine/>").unwrap();
        move_to(&mut s, &[a], &dir.path("out")).unwrap();
        for (command, from, to) in [("edit.undo", "out", "in"), ("edit.redo", "in", "out")] {
            let theirs = dir.path(&format!("{to}/{name}"));
            std::fs::write(&theirs, "<theirs/>").unwrap();
            let e = s.execute(command, &json!({})).unwrap_err().to_string();
            assert!(e.contains("different XMP sidecar"), "{command}: {e}");
            assert!(dir.has(&format!("{from}/a.png")) && !dir.has(&format!("{to}/a.png")), "{command}: the photo stays with its sidecar");
            assert_eq!((dir.read(&format!("{from}/{name}")), dir.read(&format!("{to}/{name}"))), ("<mine/>".into(), "<theirs/>".into()));
            // out of the way, the step works
            std::fs::remove_file(&theirs).unwrap();
            s.execute(command, &json!({})).unwrap();
            assert!(dir.has(&format!("{to}/a.png")));
            assert_eq!(dir.read(&format!("{to}/{name}")), "<mine/>");
        }
    }
}

/// One undo step in which a photo leaves a folder while a file staying there shares its sidecar, and another photo
/// arrives there with a different one: Undo and Redo move the photos, and neither sidecar is taken, replaced or lost
/// (they stay where they are, as [`crate::rename::OccupiedPackets::RefuseUnlessCopied`] says). An arriving photo named
/// in another letter case doesn't count as sharing it: the step is refused, and nothing at all changes.
#[test]
fn undo_and_redo_keep_a_sidecar_shared_with_a_file_that_stays() {
    let ignores_case = {
        let dir = Scratch::new("shared-case");
        std::fs::write(dir.path("in/a"), "").unwrap();
        dir.has("in/A")
    };
    for (stem, command) in [("a", "edit.undo"), ("a", "edit.redo"), ("A", "edit.undo"), ("A", "edit.redo")] {
        if stem == "A" && !ignores_case {
            continue;
        }
        let dir = Scratch::new(&format!("shared-{stem}-{}", command.len()));
        for folder in ["x", "y"] {
            std::fs::create_dir_all(dir.0.join(folder)).unwrap();
        }
        // `first` leaves `in` for `x`, then `second` comes from `y`: one step, so its undo has `second` leave and `first`
        // arrive, and its redo the other way round
        let undo = command == "edit.undo";
        let (first, second) = if undo { (format!("{stem}.png"), "a.jpg".to_string()) } else { ("a.png".to_string(), format!("{stem}.jpg")) };
        png(&dir.path(&format!("in/{first}")), 1);
        png(&dir.path(&format!("y/{second}")), 2);
        let mut s = Session::new().with_fs();
        browse(&mut s, &dir.path("in"));
        browse(&mut s, &dir.path("y"));
        let ids = [the(&s, &dir.path(&format!("in/{first}"))), the(&s, &dir.path(&format!("y/{second}")))];
        let start = s.undo.len();
        move_to(&mut s, &ids[..1], &dir.path("x")).unwrap();
        move_to(&mut s, &ids[1..], &dir.path("in")).unwrap();
        s.merge_undo(s.undo.len() - start, "Move 2 Photos");
        assert_eq!(s.undo.len(), start + 1);
        let arriving = if undo {
            format!("x/{stem}.xmp")
        } else {
            s.execute("edit.undo", &json!({})).unwrap();
            format!("y/{stem}.xmp")
        };
        // another application adds a file of the same stem beside the photo that leaves, and the sidecars
        std::fs::write(dir.path("in/a.tif"), "stays").unwrap();
        std::fs::write(dir.path("in/a.xmp"), "<shared/>").unwrap();
        std::fs::write(dir.path(&arriving), "<arriving/>").unwrap();
        let state = |s: &Session| {
            let mut files = Vec::new();
            for folder in ["in", "x", "y"] {
                for entry in std::fs::read_dir(dir.0.join(folder)).unwrap() {
                    let path = entry.unwrap().path();
                    files.push((path.clone(), std::fs::read(path).unwrap()));
                }
            }
            files.sort();
            let sources: Vec<_> = ids.iter().map(|id| s.catalog.photo(*id).unwrap().source.clone()).collect();
            (files, sources, s.catalog.photos().count(), s.undo.len(), s.redo.len())
        };
        let back = if undo { "edit.redo" } else { "edit.undo" };
        let before = state(&s);
        if stem == "A" {
            let e = s.execute(command, &json!({})).unwrap_err().to_string();
            assert!(e.contains("different XMP sidecar"), "{command}: {e}");
            assert_eq!(state(&s), before, "{command}");
            continue;
        }
        for command in [command, back, command] {
            s.execute(command, &json!({})).unwrap();
            assert_eq!((dir.read("in/a.xmp"), dir.read("in/a.tif")), ("<shared/>".into(), "stays".into()), "{stem} {command}");
            assert_eq!(dir.read(&arriving), "<arriving/>", "{stem} {command}");
            let after = state(&s);
            for source in &after.1 {
                assert!(matches!(source, Source::File { path } if Path::new(path).is_file()), "{stem} {command}: {source:?}");
            }
            assert_eq!(after.1 == before.1, command == back, "{stem} {command}: the photos moved");
            assert_eq!((after.2, after.3 + after.4), (before.2, before.3 + before.4), "{stem} {command}: one step, no other record");
        }
    }
}

/// A link that names its file by a relative path would open another one, or none, from another folder.
#[cfg(unix)]
#[test]
fn a_relative_link_that_would_lose_its_file_does_not_move() {
    for (tag, target, decoy) in [("link-gone", "../far/c.png", None), ("link-bare", "c.png", None), ("link-other", "c.png", Some("out/c.png"))] {
        let dir = Scratch::new(tag);
        std::fs::create_dir_all(dir.0.join("in/deep")).unwrap();
        std::fs::create_dir_all(dir.0.join("in/far")).unwrap();
        let real = if target == "c.png" { "in/deep/c.png" } else { "in/far/c.png" };
        png(&dir.path(real), 1);
        if let Some(decoy) = decoy {
            png(&dir.path(decoy), 2);
        }
        std::os::unix::fs::symlink(target, dir.0.join("in/deep/b.png")).unwrap();
        let mut s = Session::new().with_fs();
        browse(&mut s, &dir.path("in/deep"));
        let b = the(&s, &dir.path("in/deep/b.png"));
        let e = move_to(&mut s, &[b], &dir.path("out")).unwrap_err().to_string();
        assert!(e.contains("is a link") && dir.has("in/deep/b.png") && !dir.has("out/b.png"), "{tag}: {e}");
        // from a folder where the path finds the same file it moves
        if target != "c.png" {
            std::fs::create_dir_all(dir.0.join("in/beside")).unwrap();
            move_to(&mut s, &[b], &dir.path("in/beside")).unwrap();
            assert_eq!(std::fs::read(dir.path("in/beside/b.png")).unwrap(), std::fs::read(dir.path(real)).unwrap());
        }
    }
}
