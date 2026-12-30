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
