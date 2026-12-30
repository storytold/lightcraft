//! The window against a real Storage Craft server (`STORAGE_CRAFT_REPO`; skipped without it), driven
//! through the control protocol only.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use lightcraft_storage::{Desktop, Intent, Options};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

#[path = "../../../storage/tests/it/server.rs"]
mod server;
use server::Server;

const T: Duration = Duration::from_secs(20);

struct Person {
    h: Headless,
    pages: Receiver<String>,
}

impl Person {
    fn new(folder: &Path, options: Option<Options>) -> Self {
        let (opened, pages) = channel();
        let mut session = lightcraft_engine::Session::new().with_fs();
        session.open_library(folder.join("library"), false).unwrap();
        let services = Services {
            storage_craft: options,
            open_url: Some(Box::new(move |url: &str| opened.send(url.to_owned()).map_err(|e| e.to_string()))),
            ..Default::default()
        };
        Self { h: Headless::new(LightcraftApp::new(session, services), [1200.0, 800.0], 1.0), pages }
    }

    fn command(&mut self, id: &str, params: Value) -> Value {
        let r = self.h.request("engine.execute", json!({"command": id, "params": params}), T);
        assert_eq!(r["ok"], true, "{id}: {r}");
        r["result"].clone()
    }

    fn click(&mut self, id: &str) {
        self.h.settle(T);
        let r = self.h.request("ui.clickWidget", json!({"id": id}), T);
        assert_eq!(r["ok"], true, "{id}: {r}");
    }

    fn until(&mut self, what: &str, done: impl Fn(&LightcraftApp) -> bool) {
        let ok = self.h.step_until(T, |h| done(&h.app));
        let status = self.h.app.storage_craft.connection.as_ref().map(|c| c.status.clone());
        assert!(ok, "{what}: {status:?} {:?}", self.h.app.ui.toast);
    }

    fn connect(&mut self, server: &Server) {
        self.command("file.storageCraft", json!({}));
        self.click("button:storageConnect");
        let mut page = None;
        for _ in 0..400 {
            self.h.step();
            page = self.pages.recv_timeout(Duration::from_millis(20)).ok();
            if page.is_some() {
                break;
            }
        }
        server.approve(&page.unwrap(), &[]);
        self.until("connected", |app| idle(app) && connection(app).snapshot.craft_id.is_some());
    }

    /// Edits the photo and saves its metadata, as Cmd+S does.
    fn edit(&mut self, title: &str) {
        self.command("photo.setMeta", json!({"title": title}));
        self.command("photo.saveMetadataToFile", json!({}));
    }

    fn title(&self) -> String {
        let session = &self.h.app.session;
        session.catalog.photo(session.active().unwrap()).unwrap().meta.title.clone()
    }
}

fn connection(app: &LightcraftApp) -> &super::Connection {
    app.storage_craft.connection.as_ref().unwrap()
}

fn idle(app: &LightcraftApp) -> bool {
    let connection = connection(app);
    !connection.snapshot.busy && connection.pending.is_empty()
}

/// The sidecar's link once its last save arrived.
fn sent(app: &LightcraftApp) -> bool {
    idle(app) && connection(app).snapshot.links.iter().any(|link| link.photo.is_some() && !link.waiting)
}

fn picture(width: usize) -> Vec<u8> {
    let data = (0..width * 32).map(|i| [(i % width * 3) as u8, (i / width * 7) as u8, 90, 255]).collect();
    let image = lightcraft_raster::Rgba8 { width, height: 32, data };
    lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &Default::default()).unwrap()
}

fn photo(folder: &Path) -> PathBuf {
    let path = folder.join("beach.png");
    std::fs::write(&path, picture(48)).unwrap();
    path
}

#[test]
fn two_people_edit_one_photo_and_choose_the_current_edits() {
    let Some(server) = Server::start(true) else { return };
    let folder = tempfile::tempdir().unwrap();
    let (at_mine, at_theirs) = (folder.path().join("mine"), folder.path().join("theirs"));
    std::fs::create_dir_all(&at_mine).unwrap();
    std::fs::create_dir_all(&at_theirs).unwrap();

    // I add a photo with its edits.
    let mut mine = Person::new(&at_mine, Some(server.options("lightcraft", &at_mine)));
    let original = photo(folder.path());
    let bytes = std::fs::read(&original).unwrap();
    let id = mine.command("library.import", json!({"paths": [original], "mode": "add"}))["imported"][0].clone();
    mine.command("library.select", json!({"ids": [id]}));
    mine.edit("First");
    mine.connect(&server);
    mine.click("button:storageAdd");
    mine.until("added", sent);

    // They open it with my edits, and save their own.
    let mut theirs = Person::new(&at_theirs, Some(server.options("lightcraft", &at_theirs)));
    theirs.connect(&server);
    let file = connection(&theirs.h.app).files.iter().find(|file| file.name == "beach.png").unwrap().id.clone();
    theirs.click(&format!("button:storageFile-{file}"));
    theirs.click("button:storageOpen");
    theirs.until("opened", |app| app.ui.dialog.is_none() && app.session.active().is_some());
    assert_eq!(theirs.title(), "First");
    theirs.edit("Theirs");
    theirs.until("sent", |app| sent(app) && app.ui.toast.as_ref().is_some_and(|(text, ..)| text.contains("beach")));

    // Connecting there ended the connection here. My edits wait, and are sent once I connect again.
    mine.edit("Mine");
    mine.until("signed out", |app| idle(app) && connection(app).snapshot.craft_id.is_none());
    assert!(connection(&mine.h.app).snapshot.links.iter().any(|link| link.photo.is_some() && link.waiting));
    mine.connect(&server);

    // They started from the first edits: both are kept, and I choose.
    mine.until("conflict", |app| connection(app).snapshot.links.iter().any(|link| link.conflict.is_some()));
    let sidecar = connection(&mine.h.app).snapshot.links.iter().find(|link| link.photo.is_some()).unwrap().file.clone();
    assert_eq!(server.versions(&sidecar).len(), 3);
    assert_eq!(mine.title(), "Mine", "nothing changes here before I choose");
    mine.until("idle", idle);
    mine.click("button:storageTheirs");
    mine.until("replaced", |app| {
        let session = &app.session;
        session.catalog.photo(session.active().unwrap()).unwrap().meta.title == "Theirs"
    });
    assert_eq!(server.versions(&sidecar).len(), 3, "my edits stay in history");
    assert_eq!(server.versions(&file).len(), 1, "the photo itself never changes");
    assert_eq!(std::fs::read(&original).unwrap(), bytes);
}

#[test]
fn a_renamed_photo_keeps_its_link_and_takes_in_a_new_photo_and_its_edits_together() {
    let Some(server) = Server::start(true) else { return };
    let folder = tempfile::tempdir().unwrap();
    let mut mine = Person::new(folder.path(), Some(server.options("lightcraft", folder.path())));
    let id = mine.command("library.import", json!({"paths": [photo(folder.path())], "mode": "add"}))["imported"][0].clone();
    mine.command("library.select", json!({"ids": [id]}));
    mine.edit("First");
    mine.connect(&server);
    mine.click("link:storageGuide");
    assert!(mine.pages.try_recv().unwrap().ends_with("docs/storage-craft.md"));
    mine.click("button:storageAdd");
    mine.until("added", sent);

    // Renamed again before the first rename has settled.
    mine.command("photo.rename", json!({"ids": [id], "template": "cove"}));
    mine.command("photo.rename", json!({"ids": [id], "template": "shore"}));
    mine.edit("Second");
    mine.until("sent again", |app| {
        sent(app) && connection(app).snapshot.links.iter().filter(|link| link.path.with_extension("") == folder.path().join("shore")).count() == 2
    });
    let links = connection(&mine.h.app).snapshot.links.clone();
    let sidecar = links.iter().find(|link| link.photo.is_some()).unwrap();
    mine.until("both versions", |_| server.versions(&sidecar.file).len() == 2);

    // Another computer changes the photo and its edits.
    let mut other = Desktop::new(server.options("lightcraft", &folder.path().join("other"))).unwrap();
    let connect = other.begin_connect(Intent::Workspace).unwrap();
    let page = connect.url.to_string();
    std::thread::scope(|scope| {
        scope.spawn(|| server.approve(&page, &[]));
        other.finish_connect(connect, &Default::default()).unwrap();
    });
    let file = other.files("beach").unwrap().into_iter().find(|file| file.name == "beach.png").unwrap();
    let opened = other.open(&file, true).unwrap();
    let (theirs, edits) = (opened.path, opened.sidecar.unwrap());
    std::fs::write(&theirs, picture(64)).unwrap();
    other.save(&theirs, false).unwrap();
    std::fs::write(&edits, std::fs::read_to_string(&edits).unwrap().replace("Second", "Third")).unwrap();
    other.save_sidecar(&theirs, &edits).unwrap();

    mine.click("button:storageDisconnect");
    mine.connect(&server);
    mine.click("button:storageLatest");
    mine.until("both arrive", |app| {
        let photo = app.session.catalog.photo(app.session.active().unwrap()).unwrap();
        photo.meta.title == "Third" && photo.width == 64
    });
}

#[test]
fn edits_to_ordinary_photos_start_no_connection() {
    let folder = tempfile::tempdir().unwrap();
    let options = Options {
        origin: "https://storage.craft.ing".into(),
        app: "lightcraft".into(),
        callback: "/storage/callback".into(),
        folder: folder.path().join("links"),
        page: Default::default(),
    };
    let mut person = Person::new(folder.path(), Some(options));
    let id = person.command("library.import", json!({"paths": [photo(folder.path())], "mode": "add"}))["imported"][0].clone();
    person.command("library.select", json!({"ids": [id]}));
    person.edit("Local");
    person.h.settle(T);
    assert!(person.h.app.storage_craft.connection.is_none());
    assert!(!folder.path().join("links").exists());
}

#[test]
fn the_command_needs_a_connection_to_use() {
    let folder = tempfile::tempdir().unwrap();
    let mut person = Person::new(folder.path(), None);
    let r = person.h.request("engine.execute", json!({"command": "file.storageCraft"}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(!matches!(person.h.app.ui.dialog, Some(Dialog::StorageCraft { .. })));
}
