//! Changing the Smart Previews folder on a worker (issue #7132).

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::TestDir;
use super::import_move::write_png;
use crate::Session;
use crate::cmd::previews::relocate::tests::shut;

/// A library on disk with two photos and their smart previews in its own folder.
fn library(lib: &Path, src: &Path) -> Session {
    write_png(&src.join("a.png"), 3);
    write_png(&src.join("b.png"), 9);
    let mut s = Session::new().with_fs();
    s.open_library(lib, false).unwrap();
    let paths = [src.join("a.png"), src.join("b.png")].map(|p| p.to_string_lossy().into_owned());
    s.execute("library.import", &json!({ "paths": paths })).unwrap();
    s.execute("library.smartPreviews", &json!({"ids": s.catalog.photos().map(|p| p.id.0).collect::<Vec<_>>()})).unwrap();
    assert_eq!(crate::smart::stats(&lib.join("Smart Previews")).0, 2);
    s
}

fn row(s: &Session) -> Option<crate::activity::TaskInfo> {
    s.activity.list().into_iter().find(|t| t.kind == "smartPreviewsFolder")
}

/// Run the session thread's part until the job ends → its result.
fn wait_for_end(s: &mut Session) -> Value {
    let started = Instant::now();
    loop {
        s.start_waiting();
        if let Some(r) = s.take_smart_relocated() {
            return r.unwrap();
        }
        assert!(started.elapsed() < Duration::from_secs(20), "the folder change never ended");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn shown(s: &mut Session) -> bool {
    s.execute("photo.smartPreview", &json!({})).unwrap()["smartPreview"] == true
}

#[test]
fn a_move_in_the_background_answers_at_once_and_keeps_previews_in_use_until_they_are_all_there() {
    let (lib, src, away, other) = (TestDir::new("relo-lib"), TestDir::new("relo-src"), TestDir::new("relo-away"), TestDir::new("relo-other"));
    let mut s = library(&lib, &src);
    let old = lib.join("Smart Previews");
    let to = away.join("proxies");
    let gate = shut();
    let r = s.execute("library.smartPreviewsLocation", &json!({"path": to.to_string_lossy(), "existing": "move", "background": true})).unwrap();
    // the command came back while the worker waits at its first preview: the session thread is free
    assert_eq!(r["running"], true, "{r}");
    let loc = s.execute("library.smartPreviewsLocation", &json!({})).unwrap();
    assert_eq!((loc["path"].as_str(), loc["moving"].clone()), (Some(&*old.to_string_lossy()), json!(true)), "{loc}");
    assert!(shown(&mut s), "the photo still reads its preview in the folder in use");
    let task = row(&s).expect("a row in the activity stack");
    assert!(task.cancellable, "{task:?}");
    // what has to wait for it
    let again = s.execute("library.smartPreviewsLocation", &json!({"path": other.to_string_lossy(), "existing": "move", "background": true}));
    assert!(again.is_err(), "a second change waits");
    assert!(s.execute("library.smartPreviews", &json!({})).is_err(), "a build would write into the old folder");
    assert!(s.switch_library(&*other).is_err(), "another library waits");

    drop(gate);
    let r = wait_for_end(&mut s);
    assert_eq!((r["handled"].clone(), r["stopped"].clone(), r["path"].as_str()), (json!(2), json!(false), Some(&*to.to_string_lossy())), "{r}");
    assert_eq!((crate::smart::stats(&old).0, crate::smart::stats(&to).0), (0, 2));
    assert!(row(&s).is_none(), "the row ends with the job");
    assert!(shown(&mut s), "the photo reads its preview in the new folder");
    assert_eq!(s.execute("library.smartPreviewsLocation", &json!({})).unwrap()["moving"], false);
}

#[test]
fn a_move_stopped_while_it_copies_leaves_the_folder_as_it_was() {
    let (lib, src, away) = (TestDir::new("relo-stop-lib"), TestDir::new("relo-stop-src"), TestDir::new("relo-stop-away"));
    let mut s = library(&lib, &src);
    let old = lib.join("Smart Previews");
    let to = away.join("proxies");
    let gate = shut();
    s.execute("library.smartPreviewsLocation", &json!({"path": to.to_string_lossy(), "existing": "move", "background": true})).unwrap();
    s.activity.cancel(row(&s).unwrap().id).unwrap();
    drop(gate);
    let r = wait_for_end(&mut s);
    assert_eq!((r["stopped"].clone(), r["path"].as_str()), (json!(true), Some(&*old.to_string_lossy())), "{r}");
    assert_eq!((crate::smart::stats(&old).0, crate::smart::stats(&to).0), (2, 0));
    assert!(shown(&mut s));
}

#[test]
fn a_delete_in_the_background_changes_the_folder_first_and_empties_the_old_one() {
    let (lib, src, away) = (TestDir::new("relo-del-lib"), TestDir::new("relo-del-src"), TestDir::new("relo-del-away"));
    let mut s = library(&lib, &src);
    let old = lib.join("Smart Previews");
    let to = away.join("proxies");
    let gate = shut();
    let r = s.execute("library.smartPreviewsLocation", &json!({"path": to.to_string_lossy(), "existing": "discard", "background": true})).unwrap();
    assert_eq!((r["running"].clone(), r["path"].as_str()), (json!(true), Some(&*to.to_string_lossy())), "{r}");
    drop(gate);
    let r = wait_for_end(&mut s);
    assert_eq!(r["handled"], 2, "{r}");
    assert_eq!(crate::smart::stats(&old).0, 0);
}

/// The smart preview files of the library's photos in `dir`.
fn preview_files(s: &Session, dir: &Path) -> Vec<std::path::PathBuf> {
    s.catalog.photos().map(|p| crate::smart::sharded_file_path(dir, p)).collect()
}

#[test]
fn a_move_that_cannot_copy_every_preview_keeps_the_old_folder() {
    let (lib, src, away) = (TestDir::new("relo-full-lib"), TestDir::new("relo-full-src"), TestDir::new("relo-full-away"));
    let mut s = library(&lib, &src);
    let old = lib.join("Smart Previews");
    let to = away.join("proxies");
    // one preview's shard can't be made in the new folder (as on a full or unplugged drive): a file has its name
    std::fs::create_dir(&to).unwrap();
    let first = preview_files(&s, &old).remove(0);
    let shard = first.parent().unwrap().file_name().unwrap().to_owned();
    std::fs::write(to.join(&shard), b"in the way").unwrap();
    s.execute("library.smartPreviewsLocation", &json!({"path": to.to_string_lossy(), "existing": "move", "background": true})).unwrap();
    let r = wait_for_end(&mut s);
    assert_eq!((r["changed"].clone(), r["path"].as_str()), (json!(false), Some(&*old.to_string_lossy())), "{r}");
    assert!(r["failed"].as_array().is_some_and(|f| !f.is_empty()), "the preview that got no copy is reported: {r}");
    assert_eq!((crate::smart::stats(&old).0, crate::smart::stats(&to).0), (2, 0), "the copies made are gone again");
    assert!(shown(&mut s));
}

#[test]
fn a_preview_replaced_while_the_move_copies_reaches_the_new_folder() {
    let (lib, src, away) = (TestDir::new("relo-repl-lib"), TestDir::new("relo-repl-src"), TestDir::new("relo-repl-away"));
    let mut s = library(&lib, &src);
    let old = lib.join("Smart Previews");
    let to = away.join("proxies");
    let gate = shut();
    s.execute("library.smartPreviewsLocation", &json!({"path": to.to_string_lossy(), "existing": "move", "background": true})).unwrap();
    drop(gate);
    // the copies are made (the row can't be stopped any more), and the setting has not changed yet
    let started = Instant::now();
    while row(&s).is_some_and(|t| t.cancellable) {
        assert!(started.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(5));
    }
    // a repair replaces the first preview in the folder still in use (a new file under its name)
    let [first, second] = <[_; 2]>::try_from(preview_files(&s, &old)).unwrap();
    let newer = std::fs::read(&second).unwrap();
    assert_ne!(std::fs::read(&first).unwrap(), newer);
    let spare = first.with_extension("new");
    std::fs::write(&spare, &newer).unwrap();
    std::fs::rename(&spare, &first).unwrap();
    let r = wait_for_end(&mut s);
    assert_eq!(r["changed"], true, "{r}");
    let moved = to.join(first.strip_prefix(&old).unwrap());
    assert_eq!(std::fs::read(&moved).unwrap(), newer, "the new folder holds the replacement, not the copy made before it");
}
