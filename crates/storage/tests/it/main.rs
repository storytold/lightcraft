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
}

#[test]
fn saves_made_while_signed_out_are_sent_after_connecting() {
    let Some(server) = Server::start(true) else { return };
    let folder = tempfile::tempdir().unwrap();
    let mut app = server.app("photocraft", folder.path());
    server.connect(&mut app, &[]);
    let large = write(folder.path(), "large.psd", &"0123456789abcdef".repeat(600_000));
    app.save_new(&large, "large.psd").unwrap();
    app.disconnect();
    std::fs::write(&large, "edited offline").unwrap();
    assert!(app.note_saved(&large).unwrap());
    assert_eq!(app.save(&large, false), Err(Error::SignIn));
    assert!(!app.note_saved(&folder.path().join("unrelated.psd")).unwrap());
    let file = app.link(&large).unwrap().file.clone();
    drop(app);

    let worker = Worker::start(server.options("photocraft", folder.path()), || {}).unwrap();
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
