//! Runs two apps' clients against a real Storage Craft server.
#![cfg(not(target_arch = "wasm32"))]

mod server;

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use lightcraft_storage::{Desktop, Error, Event, Intent, RemoteFile, Request, Resolution, Saved, Worker};
use serde_json::Value;
use server::Server;

impl Server {
    fn app(&self, app: &str, folder: &Path) -> Desktop {
        Desktop::new(self.options(app, folder)).unwrap()
    }

    fn connect(&self, app: &mut Desktop, files: &[&RemoteFile]) {
        let connect = app.begin_connect(if files.is_empty() { Intent::Workspace } else { Intent::ChooseFiles }).unwrap();
        let page = connect.url.to_string();
        std::thread::scope(|scope| {
            scope.spawn(|| self.approve(&page, files));
            app.finish_connect(connect, &AtomicBool::new(false)).unwrap();
        });
    }
}

fn write(folder: &Path, name: &str, text: &str) -> PathBuf {
    let path = folder.join(name);
    std::fs::write(&path, text).unwrap();
    path
}

fn text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn named(app: &mut Desktop, name: &str) -> RemoteFile {
    app.files(name).unwrap().into_iter().find(|file| file.name == name).unwrap()
}

#[test]
fn two_apps_edit_one_file_without_losing_either_version() {
    let Some(server) = Server::start(true) else { return };
    let folder = tempfile::tempdir().unwrap();
    let mut photocraft = server.app("photocraft", folder.path());
    server.connect(&mut photocraft, &[]);
    let mine = write(folder.path(), "poster.psd", "base");
    photocraft.save_new(&mine, "poster.psd").unwrap();
    let file = named(&mut photocraft, "poster.psd");

    // LightCraft sees the file only after the person chooses it.
    let mut lightcraft = server.app("lightcraft", folder.path());
    server.connect(&mut lightcraft, &[]);
    assert!(lightcraft.files("poster").unwrap().is_empty());
    server.connect(&mut lightcraft, &[&file]);
    let theirs = named(&mut lightcraft, "poster.psd");
    assert!(theirs.granted && theirs.can_edit);
    let copy = lightcraft.open(&theirs, true).unwrap().path;
    assert_eq!(text(&copy), "base");

    std::fs::write(&copy, "lightcraft edit").unwrap();
    assert_eq!(lightcraft.save(&copy, false), Ok(Saved::Current));
    assert_eq!(lightcraft.save(&copy, false), Ok(Saved::Unchanged));
    std::fs::write(&mine, "photocraft edit").unwrap();
    assert_eq!(photocraft.save(&mine, false), Ok(Saved::Conflict));
    // Saving again continues from the conflict instead of adding another decision.
    std::fs::write(&mine, "photocraft edit 2").unwrap();
    assert_eq!(photocraft.save(&mine, true), Ok(Saved::Conflict));
    let versions = server.versions(&file.id);
    assert_eq!(versions.len(), 4);
    assert_eq!(versions.iter().filter(|version| version["conflictState"] == "open").count(), 1);

    // The conflict survives a restart, and the newer file is not pulled over it.
    drop(photocraft);
    let mut photocraft = server.app("photocraft", folder.path());
    assert!(photocraft.link(&mine).unwrap().conflict.is_some());
    server.connect(&mut photocraft, &[]);
    assert_eq!(photocraft.refresh(&mine), Err(Error::UnsavedChanges));
    assert_eq!(text(&mine), "photocraft edit 2");

    // Unsent edits block taking the other version.
    std::fs::write(&mine, "unsent").unwrap();
    assert_eq!(photocraft.resolve(&mine, Resolution::UseTheirs), Err(Error::UnsavedChanges));
    std::fs::write(&mine, "photocraft edit 2").unwrap();
    assert!(!photocraft.resolve(&mine, Resolution::UseMine).unwrap().replaced);
    assert!(photocraft.link(&mine).unwrap().conflict.is_none());
    assert!(lightcraft.refresh(&copy).unwrap().replaced);
    assert_eq!(text(&copy), "photocraft edit 2");

    // The next conflict goes the other way.
    std::fs::write(&mine, "third").unwrap();
    assert_eq!(photocraft.save(&mine, false), Ok(Saved::Current));
    std::fs::write(&copy, "late").unwrap();
    assert_eq!(lightcraft.save(&copy, false), Ok(Saved::Conflict));
    assert!(lightcraft.resolve(&copy, Resolution::UseTheirs).unwrap().replaced);
    assert_eq!(text(&copy), "third");
    std::fs::write(&copy, "after").unwrap();
    assert_eq!(lightcraft.save(&copy, false), Ok(Saved::Current));
}

#[test]
fn keeping_both_continues_in_a_separate_file() {
    let Some(server) = Server::start(true) else { return };
    let folder = tempfile::tempdir().unwrap();
    let mut photocraft = server.app("photocraft", folder.path());
    server.connect(&mut photocraft, &[]);
    let mine = write(folder.path(), "cover.psd", "base");
    photocraft.save_new(&mine, "cover.psd").unwrap();
    let file = named(&mut photocraft, "cover.psd");
    let mut lightcraft = server.app("lightcraft", folder.path());
    server.connect(&mut lightcraft, &[&file]);
    let theirs = named(&mut lightcraft, "cover.psd");
    let copy = lightcraft.open(&theirs, false).unwrap().path;

    std::fs::write(&mine, "photocraft").unwrap();
    photocraft.save(&mine, false).unwrap();
    std::fs::write(&copy, "lightcraft").unwrap();
    assert_eq!(lightcraft.save(&copy, false), Ok(Saved::Conflict));
    // LightCraft may not add files beside the original, so its copy is its own.
    lightcraft.resolve(&copy, Resolution::KeepBoth).unwrap();
    let link = lightcraft.link(&copy).unwrap().clone();
    assert!(link.file != file.id && !link.granted && link.conflict.is_none());
    assert!(server.versions(&file.id).iter().all(|version| version["conflictState"] != "open"));
    std::fs::write(&copy, "lightcraft 2").unwrap();
    assert_eq!(lightcraft.save(&copy, false), Ok(Saved::Current));
    assert_eq!(photocraft.refresh(&mine).map(|fresh| fresh.replaced), Ok(false));

    // Opening the original again must not touch the copy that was kept.
    std::fs::write(&copy, "unsent").unwrap();
    let original = lightcraft.open(&theirs, false).unwrap().path;
    assert_eq!((text(&original).as_str(), text(&copy).as_str()), ("photocraft", "unsent"));
    assert_ne!(lightcraft.link(&copy).unwrap().file, lightcraft.link(&original).unwrap().file);

    // In its own workspace the server makes the copy.
    let old = server.app("photocraft", &folder.path().join("second"));
    let mut second = old;
    server.connect(&mut second, &[]);
    let file = named(&mut second, "cover.psd");
    let other = second.open(&file, false).unwrap().path;
    server.connect(&mut photocraft, &[]);
    std::fs::write(&mine, "newer").unwrap();
    photocraft.save(&mine, false).unwrap();
    server.connect(&mut second, &[]);
    std::fs::write(&other, "stale").unwrap();
    assert_eq!(second.save(&other, false), Ok(Saved::Conflict));
    second.resolve(&other, Resolution::KeepBoth).unwrap();
    assert_ne!(second.link(&other).unwrap().file, file.id);
    assert_eq!(second.save(&other, false), Ok(Saved::Unchanged));
}

#[test]
fn a_sidecar_records_its_photo_version_and_reports_when_the_photo_moves_on() {
    let Some(server) = Server::start(true) else { return };
    let folder = tempfile::tempdir().unwrap();
    let mut first = server.app("lightcraft", folder.path());
    server.connect(&mut first, &[]);
    let photo = write(folder.path(), "DSC1.ARW", "raw");
    first.save_new(&photo, "DSC1.ARW").unwrap();
    let xmp = write(folder.path(), "DSC1.xmp", "<exposure 1>");
    let sent = first.save_sidecar(&photo, &xmp).unwrap();
    assert_eq!((sent.saved, sent.linked), (Saved::Current, true));

    let mut second = server.app("lightcraft", &folder.path().join("laptop"));
    server.connect(&mut second, &[]);
    let file = named(&mut second, "DSC1.ARW");
    let opened = second.open(&file, true).unwrap();
    let sidecar = opened.sidecar.unwrap();
    assert_eq!((text(&sidecar).as_str(), opened.sidecar_outdated), ("<exposure 1>", false));

    // Edits to the same photo on two computers are both kept.
    std::fs::write(&sidecar, "<exposure 2>").unwrap();
    assert_eq!(second.save_sidecar(&opened.path, &sidecar).unwrap().saved, Saved::Current);
    server.connect(&mut first, &[]);
    std::fs::write(&xmp, "<contrast 3>").unwrap();
    assert_eq!(first.save_sidecar(&photo, &xmp).unwrap().saved, Saved::Conflict);
    first.resolve(&xmp, Resolution::UseTheirs).unwrap();
    assert_eq!(text(&xmp), "<exposure 2>");

    std::fs::write(&photo, "retouched").unwrap();
    first.save(&photo, false).unwrap();
    server.connect(&mut second, &[]);
    assert!(second.open(&file, true).unwrap().sidecar_outdated);
    // Sending the same edits again must not claim they were made for the new photo.
    assert_eq!(second.save_sidecar(&opened.path, &sidecar).unwrap().saved, Saved::Unchanged);
    assert!(second.open(&file, true).unwrap().sidecar_outdated);

    // Edits that appeared after this copy was opened are never replaced.
    let bare = write(folder.path(), "DSC2.ARW", "raw 2");
    second.save_new(&bare, "DSC2.ARW").unwrap();
    let mut third = server.app("lightcraft", &folder.path().join("desk"));
    server.connect(&mut third, &[]);
    let file = named(&mut third, "DSC2.ARW");
    let desk = third.open(&file, true).unwrap();
    assert_eq!(desk.sidecar, None);
    server.connect(&mut second, &[]);
    let first_edit = write(folder.path(), "DSC2.xmp", "<one>");
    second.save_sidecar(&bare, &first_edit).unwrap();
    server.connect(&mut third, &[]);
    let late = write(desk.path.parent().unwrap(), "DSC2.xmp", "<two>");
    assert_eq!(third.save_sidecar(&desk.path, &late), Err(Error::WouldOverwrite));
}

#[test]
fn a_server_without_versioning_is_never_overwritten() {
    let Some(server) = Server::start(false) else { return };
    let folder = tempfile::tempdir().unwrap();
    let mut first = server.app("photocraft", folder.path());
    server.connect(&mut first, &[]);
    assert!(!first.versioning());
    let mine = write(folder.path(), "a.psd", "base");
    first.save_new(&mine, "a.psd").unwrap();
    let mut second = server.app("photocraft", &folder.path().join("laptop"));
    server.connect(&mut second, &[]);
    let file = named(&mut second, "a.psd");
    let copy = second.open(&file, false).unwrap().path;
    std::fs::write(&copy, "theirs").unwrap();
    assert_eq!(second.save(&copy, false), Ok(Saved::Current));

    server.connect(&mut first, &[]);
    std::fs::write(&mine, "mine").unwrap();
    assert_eq!(first.save(&mine, false), Err(Error::WouldOverwrite));
    assert_eq!(text(&mine), "mine");
    assert_eq!(server.versions(&file.id).len(), 2);
    let me = server.browser("GET", "/v1/me", &Value::Null);
    assert_eq!(me["reserved"], 0, "the refused save must not hold space");

    // The person can still send it, as a file of its own.
    assert_eq!(first.save_separately(&mine), Ok(Saved::Current));
    assert_ne!(first.link(&mine).unwrap().file, file.id);
    let theirs = first.open(&file, false).unwrap().path;
    assert_eq!((text(&theirs).as_str(), text(&mine).as_str()), ("theirs", "mine"));
}

#[test]
fn saves_made_while_signed_out_are_sent_after_connecting() {
    let Some(server) = Server::start(true) else { return };
    let folder = tempfile::tempdir().unwrap();
    let mut app = server.app("photocraft", folder.path());
    server.connect(&mut app, &[]);
    let large = write(folder.path(), "large.psd", &large("large")[..10_000_000]);
    app.save_new(&large, "large.psd").unwrap();
    app.disconnect();
    std::fs::write(&large, "edited offline").unwrap();
    assert!(app.note_saved(&large).unwrap());
    assert_eq!(app.save(&large, false), Err(Error::SignIn));
    assert!(!app.note_saved(&folder.path().join("unrelated.psd")).unwrap());
    let file = app.link(&large).unwrap().file.clone();
    drop(app);

    // The mark is on disk before the worker gets to it, which may be never.
    edit_links(folder.path(), |links| links[0]["waiting"] = Value::Bool(false));
    let worker = Worker::start(server.options("photocraft", folder.path()), || {}).unwrap();
    worker.send(Request::Noted { path: large.clone() });
    assert!(server.app("photocraft", folder.path()).link(&large).unwrap().waiting);
    worker.send(Request::Connect(Intent::Workspace));
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut saved = None;
    while saved.is_none() {
        assert!(std::time::Instant::now() < deadline);
        for event in worker.events().collect::<Vec<_>>() {
            match event {
                Event::Browse(page) => server.approve(&page, &[]),
                Event::Saved { path, saved: outcome } => saved = Some((path, outcome)),
                Event::Failed { error, .. } => panic!("{error}"),
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(saved, Some((large, Saved::Current)));
    assert_eq!(server.versions(&file).len(), 2);
}

/// Changes the stored links as an earlier run of the app could have left them.
fn edit_links(folder: &Path, edit: impl FnOnce(&mut Value)) {
    let file = folder.join("photocraft/links.json");
    let mut links = serde_json::from_str(&text(&file)).unwrap();
    edit(&mut links);
    std::fs::write(file, links.to_string()).unwrap();
}

#[test]
fn a_local_file_that_was_not_sent_is_never_replaced_or_sent_unasked() {
    let Some(server) = Server::start(true) else { return };
    let folder = tempfile::tempdir().unwrap();
    let mut app = server.app("photocraft", folder.path());
    server.connect(&mut app, &[]);
    let added = write(folder.path(), "a.psd", "stored");
    app.save_new(&added, "a.psd").unwrap();
    let file = named(&mut app, "a.psd");
    std::fs::remove_file(&added).unwrap();
    let copy = app.open(&file, false).unwrap().path;
    assert_ne!(copy, added);

    // An agent or another program wrote it: only the person's own save sends it.
    std::fs::write(&copy, "not mine").unwrap();
    assert!(app.unsent().is_empty());
    assert_eq!(app.refresh(&copy), Err(Error::UnsavedChanges));
    app.note_saved(&copy).unwrap();
    assert_eq!(app.unsent(), std::slice::from_ref(&copy));

    // Without its link the file is unknown, so opening uses another name.
    edit_links(folder.path(), |links| *links = Value::Array(Vec::new()));
    let fresh = app.open(&file, false).unwrap().path;
    assert_eq!((text(&fresh).as_str(), text(&copy).as_str()), ("stored", "not mine"));

    edit_links(folder.path(), |links| links[0]["canEdit"] = Value::Bool(false));
    std::fs::write(&fresh, "refused").unwrap();
    app.note_saved(&fresh).unwrap();
    assert_eq!(app.save(&fresh, false), Err(Error::ViewOnly));
    assert!(app.unsent().is_empty());
}

#[test]
fn a_save_after_a_lost_answer_does_not_conflict_with_itself() {
    let Some(server) = Server::start(true) else { return };
    let folder = tempfile::tempdir().unwrap();
    let mut app = server.app("photocraft", folder.path());
    server.connect(&mut app, &[]);
    let mine = write(folder.path(), "b.psd", "base");
    app.save_new(&mine, "b.psd").unwrap();
    let file = app.link(&mine).unwrap().file.clone();

    // The links as they are on disk while the save runs: what a crash before the answer leaves.
    std::fs::write(&mine, large("b")).unwrap();
    let stored = folder.path().join("photocraft/links.json");
    let (saved, during) = while_sending(&mut app, &mine, &stored, || text(&stored));
    assert_eq!(saved, Ok(Saved::Current));
    std::fs::write(&stored, during).unwrap();

    std::fs::write(&mine, "next").unwrap();
    assert_eq!(app.save(&mine, false), Ok(Saved::Current));
    assert_eq!(server.versions(&file).len(), 3);

    // Going back to the contents before the lost save is a save too.
    std::fs::write(&mine, large("c")).unwrap();
    let (_, during) = while_sending(&mut app, &mine, &stored, || text(&stored));
    std::fs::write(&stored, during).unwrap();
    std::fs::write(&mine, "next").unwrap();
    assert_eq!(app.save(&mine, false), Ok(Saved::Current));
    assert_eq!(app.save(&mine, false), Ok(Saved::Unchanged));
    let mut other = server.app("photocraft", &folder.path().join("laptop"));
    server.connect(&mut other, &[]);
    let copy = named(&mut other, "b.psd");
    assert_eq!(text(&other.open(&copy, false).unwrap().path), "next");
}

/// Contents that take a moment to send.
fn large(text: &str) -> String {
    text.repeat(16_000_000)
}

/// Saves `path`, and runs `then` once its upload has begun.
fn while_sending<T: Send>(app: &mut Desktop, path: &Path, links: &Path, then: impl FnOnce() -> T + Send) -> (lightcraft_storage::Result<Saved>, T) {
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let seen = scope.spawn(move || {
            ready.send(()).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            let sending = |links: Value| links.as_array().is_some_and(|links| links.iter().any(|link| link["attempt"].is_object()));
            while !std::fs::read(links).is_ok_and(|bytes| serde_json::from_slice(&bytes).is_ok_and(sending)) {
                assert!(std::time::Instant::now() < deadline, "the upload was not seen");
            }
            then()
        });
        started.recv().unwrap();
        let saved = app.save(path, false);
        (saved, seen.join().unwrap())
    })
}

#[test]
fn a_file_unlinked_while_it_is_sent_stays_unlinked() {
    let Some(server) = Server::start(true) else { return };
    let folder = tempfile::tempdir().unwrap();
    let mut app = server.app("photocraft", folder.path());
    server.connect(&mut app, &[]);
    let mine = write(folder.path(), "c.psd", "base");
    app.save_new(&mine, "c.psd").unwrap();
    let mut window = server.app("photocraft", folder.path());
    std::fs::write(&mine, large("d")).unwrap();
    let links = folder.path().join("photocraft/links.json");
    let (saved, unlinked) = while_sending(&mut app, &mine, &links, || window.unlink(&mine));
    assert_eq!((saved, unlinked), (Ok(Saved::Current), Ok(())));
    assert!(app.link(&mine).is_none());
    assert_eq!(app.save(&mine, false), Err(Error::NotLinked));
}

#[test]
fn a_file_moved_while_it_is_sent_keeps_its_link() {
    let Some(server) = Server::start(true) else { return };
    let folder = tempfile::tempdir().unwrap();
    let mut app = server.app("photocraft", folder.path());
    server.connect(&mut app, &[]);
    let mine = write(folder.path(), "e.psd", "base");
    app.save_new(&mine, "e.psd").unwrap();
    std::fs::write(&mine, large("f")).unwrap();
    let moved = folder.path().join("moved.psd");
    let options = server.options("photocraft", folder.path());
    let links = folder.path().join("photocraft/links.json");
    let (saved, ()) = while_sending(&mut app, &mine, &links, || {
        let worker = Worker::start(options, || {}).unwrap();
        std::fs::rename(&mine, &moved).unwrap();
        worker.send(Request::Moved { files: vec![(mine.clone(), moved.clone())] });
        assert_eq!(worker.snapshot().links[0].path, moved, "at once, not after the transfer");
    });
    assert_eq!(saved, Ok(Saved::Current));
    assert_eq!(app.save(&moved, false), Ok(Saved::Unchanged));
    let link = app.link(&moved).unwrap().clone();
    assert!(app.links().len() == 1 && !link.waiting);
    assert_eq!(server.versions(&link.file).len(), 2);
}

#[test]
fn edits_made_offline_keep_their_photo_version_through_a_restart_and_a_rename() {
    let Some(server) = Server::start(true) else { return };
    let folder = tempfile::tempdir().unwrap();
    let mut first = server.app("lightcraft", folder.path());
    server.connect(&mut first, &[]);
    let photo = write(folder.path(), "DSC1.ARW", "raw");
    first.save_new(&photo, "DSC1.ARW").unwrap();
    first.disconnect();
    // The first edits of a photo have no link of their own yet.
    let xmp = write(folder.path(), "DSC1.xmp", "<one>");
    assert!(first.note_sidecar(&photo, &xmp, None).unwrap());
    assert_eq!(first.save_sidecar(&photo, &xmp), Err(Error::SignIn));
    drop(first);
    let (photo, xmp) = {
        let moved = [folder.path().join("Trip.ARW"), folder.path().join("Trip.xmp")];
        std::fs::rename(&photo, &moved[0]).unwrap();
        std::fs::rename(&xmp, &moved[1]).unwrap();
        let mut app = server.app("lightcraft", folder.path());
        app.moved(&[(photo, moved[0].clone()), (xmp, moved[1].clone())]).unwrap();
        moved.into()
    };

    let mut first = server.app("lightcraft", folder.path());
    server.connect(&mut first, &[]);
    assert_eq!(first.unsent(), std::slice::from_ref(&xmp));
    assert_eq!(first.save(&xmp, false), Ok(Saved::Current));
    assert!(first.unsent().is_empty());

    // Another computer finds them beside the photo's stored name, and moves the photo on.
    let mut second = server.app("lightcraft", &folder.path().join("laptop"));
    server.connect(&mut second, &[]);
    let file = named(&mut second, "DSC1.ARW");
    let opened = second.open(&file, true).unwrap();
    assert_eq!((opened.sidecar.as_deref().map(text).as_deref(), opened.sidecar_outdated), (Some("<one>"), false));
    std::fs::write(&opened.path, "retouched").unwrap();
    second.save(&opened.path, false).unwrap();

    // Edits made before the new photo arrived here still belong to the old one.
    std::fs::write(&xmp, "<two>").unwrap();
    first.note_sidecar(&photo, &xmp, None).unwrap();
    server.connect(&mut first, &[]);
    assert!(first.open(&file, false).unwrap().replaced);
    assert_eq!(first.save_sidecar(&photo, &xmp).unwrap().saved, Saved::Current);
    let opened = first.open(&file, true).unwrap();
    assert_eq!((opened.sidecar, opened.sidecar_outdated), (Some(xmp.clone()), true));

    // Unlinking the photo leaves nothing behind that a different Craft ID could not use.
    first.unlink(&photo).unwrap();
    assert!(first.links().is_empty() && xmp.exists());
}

#[test]
fn a_failed_answer_from_the_server_ends_the_wait() {
    let folder = tempfile::tempdir().unwrap();
    let mut app = Desktop::new(lightcraft_storage::Options {
        origin: "https://storage.craft.ing".into(),
        app: "photocraft".into(),
        callback: "/storage/callback".into(),
        folder: folder.path().into(),
        page: Default::default(),
    })
    .unwrap();
    let connect = app.begin_connect(Intent::Workspace).unwrap();
    let asked: std::collections::HashMap<_, _> = connect.url.query_pairs().into_owned().collect();
    let answer = url::Url::parse(&asked["redirect"]).unwrap();
    let host = format!("127.0.0.1:{}", answer.port().unwrap());
    let state = asked["state"].clone();
    let browser = std::thread::spawn(move || server::send(&host, "GET", &format!("/storage/callback?state={state}&error=server_error"), "", ""));
    assert!(matches!(app.finish_connect(connect, &AtomicBool::new(false)), Err(Error::Protocol(_))));
    assert_eq!(browser.join().unwrap().0, 200);
    assert!(app.craft_id().is_none());
}
