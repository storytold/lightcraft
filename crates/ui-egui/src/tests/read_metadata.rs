//! Photo ▸ Read Metadata from File says which photos it couldn't read, and why (#5535), and reads them on a worker
//! thread, so the window goes on meanwhile (#6837).

use std::path::PathBuf;
use std::time::Duration;

use lightcraft_catalog::{MemStore, Op, Photo, PhotoId, Source, Store};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::read_metadata::{COMMAND, LABEL};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(60);
const PHOTOS: u64 = 6;

/// A folder that goes when the test ends.
struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Photos 1 to [`PHOTOS`], each with a sidecar that rates it 4. The app draws no frame unless it is told to, and only a
/// frame commits what the worker read: what a test looks at before one is what the window has while the files are read.
fn app_with_sidecars(name: &str) -> (Headless, Dir) {
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-read-metadata-{name}-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    std::fs::create_dir_all(&dir.0).unwrap();
    let mut s = lightcraft_engine::Session::new().with_fs();
    for id in 1..=PHOTOS {
        let name = format!("{id}.jpg");
        let path = dir.0.join(&name).to_string_lossy().to_string();
        let p = Photo::new(PhotoId(id), Source::File { path }, &name, "JPEG", 640, 480, "2026-10-08");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        std::fs::write(dir.0.join(format!("{id}.xmp")), RATED_FOUR).unwrap();
    }
    let app = LightcraftApp::new(s, Services { png: None, ..Default::default() });
    (Headless::new(app, [1200.0, 800.0], 1.0), dir)
}

const RATED_FOUR: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4"/></rdf:RDF></x:xmpmeta>"#;

fn all() -> Value {
    json!((1..=PHOTOS).collect::<Vec<_>>())
}

fn ratings(h: &Headless) -> Vec<u8> {
    (1..=PHOTOS).map(|id| h.app.session.catalog.photo(PhotoId(id)).unwrap().rating).collect()
}

fn until_done(h: &mut Headless) {
    assert!(h.step_until(T, |h| h.app.tasks.is_empty()), "the read never ended");
}

fn toast(h: &Headless) -> String {
    crate::panels::shown_toast(&h.app.ui, h.app.tick_now()).map(|t| t.0).unwrap_or_default()
}

/// From the menu the command answers before anything is read into the library, its row can stop it, and all of it is
/// one undo step.
#[test]
fn a_read_from_the_menu_runs_in_the_background_as_one_undo_step() {
    let (mut h, _dir) = app_with_sidecars("menu");
    let commits = h.app.session.commits();
    let r = h.app.run(COMMAND, json!({"ids": all()})).unwrap();
    assert_eq!(r, json!({"background": true, "count": PHOTOS}));
    assert_eq!(ratings(&h), [0; PHOTOS as usize], "nothing is committed before the files are read");
    let rows = h.app.session.activity.list();
    let row = rows.iter().find(|r| r.kind == "readMetadata").expect("a row in the activity stack");
    assert!(row.label == LABEL && row.cancellable, "{row:?}");
    until_done(&mut h);
    assert_eq!(ratings(&h), [4; PHOTOS as usize]);
    assert_eq!(h.app.session.commits(), commits + 1);
    assert_eq!(toast(&h), "", "every photo was read");
    h.app.run("edit.undo", json!({})).unwrap();
    assert_eq!(ratings(&h), [0; PHOTOS as usize], "one undo takes all of it back");
}

/// A photo rated while its file is read keeps that rating, and the failure line says one photo wasn't read.
#[test]
fn a_photo_edited_while_its_file_is_read_keeps_the_edit() {
    let (mut h, _dir) = app_with_sidecars("edited");
    h.app.run(COMMAND, json!({"ids": all()})).unwrap();
    h.app.run("photo.rate", json!({"ids": [2], "rating": 1})).unwrap();
    until_done(&mut h);
    let mut expected = [4; PHOTOS as usize];
    expected[1] = 1;
    assert_eq!(ratings(&h), expected);
    assert!(toast(&h).contains("1 photo:") && toast(&h).contains("changed while"), "{:?}", toast(&h));
}

/// One read at a time: a second is refused while the first runs, and leaves it alone.
#[test]
fn a_second_read_is_refused_while_one_runs() {
    let (mut h, _dir) = app_with_sidecars("second");
    h.app.run(COMMAND, json!({"ids": [1]})).unwrap();
    let e = h.app.run(COMMAND, json!({"ids": [2]})).unwrap_err();
    assert!(e.contains("already being read"), "{e}");
    until_done(&mut h);
    assert_eq!(ratings(&h)[..2], [4, 0]);
    h.app.run(COMMAND, json!({"ids": [2]})).unwrap();
    until_done(&mut h);
    assert_eq!(ratings(&h)[..2], [4, 4]);
}

/// A control request gets the command's own result, when the read ends.
#[test]
fn a_control_request_is_answered_with_the_result() {
    let (mut h, dir) = app_with_sidecars("control");
    std::fs::remove_file(dir.0.join("3.xmp")).unwrap();
    let r = h.request("engine.execute", json!({"command": COMMAND, "params": {"ids": all()}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["read"].as_array().map(Vec::len), Some(PHOTOS as usize - 1), "{r}");
    assert_eq!(r["result"]["failed"][0]["id"], 3, "{r}");
    assert_eq!(ratings(&h)[..3], [4, 4, 0]);
}

/// What was read for a library that was left reaches neither library: the ids in it are that library's own.
#[test]
fn another_library_gets_nothing_of_the_read() {
    let (mut h, dir) = app_with_sidecars("other");
    h.app.run(COMMAND, json!({"ids": all()})).unwrap();
    h.app.session.open_library(dir.0.join("library"), false).unwrap();
    let p = Photo::new(PhotoId(1), Source::File { path: "/elsewhere/a.jpg".into() }, "a.jpg", "JPEG", 640, 480, "2026-10-08");
    h.app.session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    until_done(&mut h);
    assert_eq!(h.app.session.catalog.photo(PhotoId(1)).unwrap().rating, 0);
    assert_eq!(toast(&h), "");
}

#[test]
fn photos_whose_metadata_cannot_be_read_are_counted_with_the_first_reason() {
    let dir = std::env::temp_dir().join(format!("lc-ui-read-metadata-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = lightcraft_engine::Session::new().with_fs();
    for (id, name) in [(1, "one.jpg"), (2, "two.jpg"), (3, "good.jpg")] {
        let path = dir.join(name).to_string_lossy().to_string();
        let p = Photo::new(PhotoId(id), Source::File { path }, name, "JPEG", 640, 480, "2026-10-08");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4"/></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(dir.join("good.xmp"), packet).unwrap();
    s.execute("library.select", &json!({"ids": [1]})).unwrap();
    let mut app = LightcraftApp::new(s, Services { png: None, ..Default::default() });

    let read = app.run("photo.readMetadataFromFile", json!({"ids": [3], "wait": true})).unwrap();
    assert_eq!(read["failed"], json!([]), "{read}");
    assert!(app.ui.toast.is_none() && app.ui.metadata_failed_toast.is_none(), "nothing failed: {:?}", app.ui.toast);

    let read = app.run("photo.readMetadataFromFile", json!({"ids": [1, 2, 3], "wait": true})).unwrap();
    let reason = read["failed"][0]["error"].as_str().unwrap();
    // (the failure has its own toast line, under any notice the same read gave)
    let toast = crate::panels::shown_toast(&app.ui, app.tick_now()).map(|t| t.0).unwrap_or_default();
    assert!(toast.contains("2 photos") && toast.contains(reason), "{toast:?} / {read}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `wait: true` reads in place, but not next to a read that runs.
#[test]
fn a_read_in_place_is_refused_while_one_runs() {
    let (mut h, _dir) = app_with_sidecars("wait");
    h.app.run(COMMAND, json!({"ids": [1]})).unwrap();
    let e = h.app.run(COMMAND, json!({"ids": [2], "wait": true})).unwrap_err();
    assert!(e.contains("already being read"), "{e}");
    until_done(&mut h);
    assert_eq!(ratings(&h)[..2], [4, 0]);
    h.app.run(COMMAND, json!({"ids": [2], "wait": true})).unwrap();
    assert_eq!(ratings(&h)[..2], [4, 4], "read in place");
}

/// A request that names an interaction is held to the live one, as any command is, and the journal doesn't keep it.
#[test]
fn a_read_naming_an_ended_interaction_is_refused() {
    let (mut h, _dir) = app_with_sidecars("interaction");
    let e = h.app.run(COMMAND, json!({"ids": all(), "interaction": 0})).unwrap_err();
    assert!(e.contains("unknown interaction"), "{e}");
    assert!(h.app.tasks.is_empty(), "no read began");
    h.app.run(COMMAND, json!({"ids": [1], "interaction": null})).unwrap();
    until_done(&mut h);
    let last = h.app.session.journal.iter().rfind(|(id, _)| id == COMMAND).unwrap();
    assert_eq!(last.1, json!({"ids": [1]}));
}

/// A catalog whose log can't be written.
struct FullDisk(MemStore);

impl Store for FullDisk {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.0.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.0.write_atomic(name, data)
    }
    fn append(&mut self, _: &str, _: &[u8]) -> std::io::Result<()> {
        Err(std::io::Error::other("disk full"))
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.0.truncate(name, len)
    }
    fn describe(&self) -> String {
        "full disk".into()
    }
}

/// A read that is applied but can't be saved yet is in the journal, as it is when the engine runs the command.
#[test]
fn a_read_that_cannot_be_saved_is_journaled() {
    let (mut h, dir) = app_with_sidecars("unsaved");
    let (catalog, files) = (Box::new(FullDisk(MemStore::new())), Box::new(MemStore::new()));
    let stores = lightcraft_engine::library::LibraryStores { dir: "full".into(), catalog, files, on_disk: false };
    h.app.session.open_library_in(stores, false).unwrap();
    let path = dir.0.join("1.jpg").to_string_lossy().to_string();
    let p = Photo::new(PhotoId(1), Source::File { path }, "1.jpg", "JPEG", 640, 480, "2026-10-08");
    h.app.session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    h.app.run(COMMAND, json!({"ids": [1]})).unwrap();
    until_done(&mut h);
    assert_eq!(h.app.session.catalog.photo(PhotoId(1)).unwrap().rating, 4, "applied all the same");
    assert!(toast(&h).contains("not written to disk"), "{:?}", toast(&h));
    assert!(h.app.session.journal.iter().any(|(id, _)| id == COMMAND));
}
