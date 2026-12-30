//! File ▸ Storage Craft…: opens photos stored in Storage Craft and sends the edits back as versions
//! (`docs/storage-craft.md`).
//!
//! A photo opens as a linked copy that is added to the library in place. LightCraft never changes
//! it: edits go to the XMP sidecar beside it, and each sidecar the library writes (Save Metadata to
//! File, or the automatic writes) is uploaded with the photo version it was made for. Saves that
//! meet someone else's newer edits keep both versions, and the person picks one here.
//!
//! The network runs on the client's own thread ([`lightcraft_storage::Worker`]); [`tick`] takes in
//! what it finished between frames.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lightcraft_catalog::{PhotoId, Source};
use lightcraft_storage::{
    AnswerPage, Error, Event, Intent, Link, Opened, RemoteFile, Request, Resolution, Saved, Snapshot, Worker, same_file, sidecar_name,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::state::Dialog;
use crate::text_field::TextField;
use crate::theme::Tokens;
use crate::widgets::register;

/// The guide to this window.
const GUIDE: &str = "https://github.com/storytold/lightcraft/blob/main/docs/storage-craft.md";

/// Automatic sidecar writes follow every edit. They are sent once the edits pause this long.
const QUIET: Duration = Duration::from_secs(3);

/// The dialog's own state; the connection is the app's ([`StorageCraft`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct StorageDialog {
    pub query: String,
    /// The ID of the file picked in the list.
    pub picked: String,
}

/// Photo and sidecar paths the library wrote since the last frame.
type Written = Arc<Mutex<Vec<(PathBuf, PathBuf)>>>;

/// The app's connection. Empty until the window opens or a linked photo needs it.
#[derive(Default)]
pub struct StorageCraft {
    connection: Option<Connection>,
    checked: bool,
}

struct Connection {
    worker: Worker,
    snapshot: Snapshot,
    files: Vec<RemoteFile>,
    /// Storage Craft has more files than `files`.
    more: bool,
    status: String,
    failed: bool,
    written: Written,
    /// Sidecars to send, by path: their photo, and when.
    pending: HashMap<PathBuf, (PathBuf, Instant)>,
    /// The library that asked for the photo being downloaded.
    opening: Option<u64>,
    /// A downloaded photo that the library is importing.
    importing: Option<(u64, Opened)>,
    /// A photo whose downloaded edits are read once its new file has been.
    reading: Option<(u64, PhotoId)>,
    places: Places,
}

/// Where the library keeps the linked photos, to notice when it renames or moves one.
#[derive(Default)]
struct Places {
    library: u64,
    /// What `photos` was found from: the linked files, and how many photos the library had.
    linked: Vec<PathBuf>,
    count: usize,
    photos: HashMap<PhotoId, PathBuf>,
}

impl Connection {
    fn link(&self, path: &Path) -> Option<&Link> {
        self.snapshot.links.iter().find(|link| same_file(&link.path, path) && !link.file.is_empty())
    }

    /// The linked sidecar of a linked photo.
    fn sidecar_of(&self, photo: &Link) -> Option<&Link> {
        self.snapshot.links.iter().find(|link| link.craft_id == photo.craft_id && link.photo_id() == Some(&photo.file))
    }

    /// The linked photo a sidecar belongs to.
    fn photo_of(&self, sidecar: &Link) -> Option<&Link> {
        let photo = sidecar.photo_id()?;
        self.snapshot.links.iter().find(|link| link.craft_id == sidecar.craft_id && link.file == photo)
    }
}

/// What a press in the window asks for.
enum Ask {
    Connect(Intent),
    Cancel,
    Disconnect,
    Search,
    Open(RemoteFile),
    Add(PathBuf),
    Resolve(PathBuf, Resolution),
    Send(PathBuf, PathBuf),
    Unlink(PathBuf),
}

pub fn open(app: &mut LightcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    connect_worker(app, ctx)?;
    say(app, String::new());
    app.ui.dialog = Some(Dialog::StorageCraft { opts: StorageDialog::default() });
    Ok(json!({"dialog": "storageCraft"}))
}

/// Starts the worker unless it runs.
fn connect_worker(app: &mut LightcraftApp, ctx: &egui::Context) -> Result<(), String> {
    if app.storage_craft.connection.is_some() {
        return Ok(());
    }
    let mut options = app.services.storage_craft.clone().ok_or_else(|| crate::i18n::tr("Storage Craft is not available here.").to_string())?;
    options.page = AnswerPage {
        received: crate::i18n::tr("Storage Craft has your answer. Return to LightCraft to finish.").to_string(),
        refused: crate::i18n::tr("The connection was not made. You can close this page.").to_string(),
        unknown: crate::i18n::tr("This is not a Storage Craft answer.").to_string(),
    };
    let wake = ctx.clone();
    let worker = Worker::start(options, move || wake.request_repaint()).map_err(|error| explain(&error, false))?;
    app.storage_craft.connection = Some(Connection {
        snapshot: worker.snapshot(),
        worker,
        files: Vec::new(),
        more: false,
        status: String::new(),
        failed: false,
        written: Written::default(),
        pending: HashMap::new(),
        opening: None,
        importing: None,
        reading: None,
        places: Places::default(),
    });
    Ok(())
}

/// Between frames: sends what the library wrote, and acts on what the worker finished.
pub fn tick(app: &mut LightcraftApp, ctx: &egui::Context) {
    // Photos linked in an earlier run are watched from the first frame, before the window opens.
    if !std::mem::replace(&mut app.storage_craft.checked, true)
        && app.services.storage_craft.as_ref().is_some_and(|options| options.folder.join("links.json").exists())
        && let Err(error) = connect_worker(app, ctx)
    {
        // The links may be unreadable, so edits of linked photos would not be sent.
        fail(app, ctx, format!("Storage Craft: {error}"));
    }
    let Some(connection) = app.storage_craft.connection.as_mut() else { return };
    // Another library brings a session without the hook.
    if app.session.on_sidecar_write.is_none() {
        let written = connection.written.clone();
        app.session.on_sidecar_write = Some(Arc::new(move |photo: &Path, sidecar: &Path| {
            written.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push((photo.into(), sidecar.into()));
        }));
    }
    follow_moves(connection, &app.session);
    // Before the news below: these edits were made for the photo versions known until now.
    send_written(connection, ctx);
    let events: Vec<Event> = connection.worker.events().collect();
    connection.snapshot = connection.worker.snapshot();
    for event in events {
        handle(app, ctx, event);
    }
    finish_open(app, ctx);
}

/// Tells the client where the library moved linked photos and their sidecars.
fn follow_moves(connection: &mut Connection, session: &lightcraft_engine::Session) {
    let library = session.library_generation();
    let mut moves = Vec::new();
    if connection.places.library == library {
        for (id, path) in &mut connection.places.photos {
            let Some(Source::File { path: now }) = session.catalog.photo(*id).map(|photo| &photo.source) else { continue };
            let now = Path::new(now);
            if now == path {
                continue;
            }
            let old = std::mem::replace(path, now.into());
            if let Some(sidecar) = connection.snapshot.links.iter().find(|link| same_file(&link.path, &old)).and_then(|photo| {
                connection.snapshot.links.iter().find(|link| link.craft_id == photo.craft_id && link.photo_id() == Some(&photo.file))
            }) {
                let to = now.with_file_name(sidecar_name(&file_name(&old), &file_name(&sidecar.path), &file_name(now)));
                if to.exists() {
                    moves.push((sidecar.path.clone(), to));
                }
            }
            moves.push((old, now.into()));
        }
    }
    if !moves.is_empty() {
        let to = |path: PathBuf| moves.iter().find(|(from, _)| *from == path).map_or(path, |(_, to)| to.clone());
        connection.pending =
            std::mem::take(&mut connection.pending).into_iter().map(|(sidecar, (photo, due))| (to(sidecar), (to(photo), due))).collect();
        for link in &mut connection.snapshot.links {
            link.path = to(std::mem::take(&mut link.path));
        }
        // A request that still names the old place finds nothing there, so what was not sent is asked for again.
        let links = &connection.snapshot.links;
        for sidecar in links.iter().filter(|link| link.is_unsent() && moves.iter().any(|(_, to)| *to == link.path)) {
            if let Some(photo) = links.iter().find(|link| link.craft_id == sidecar.craft_id && sidecar.photo_id() == Some(&link.file)) {
                connection.pending.entry(sidecar.path.clone()).or_insert_with(|| (photo.path.clone(), Instant::now() + QUIET));
            }
        }
        connection.worker.send(Request::Moved { files: moves });
    }
    let photos = || connection.snapshot.links.iter().filter(|link| link.photo_id().is_none()).map(|link| &link.path);
    let places = &connection.places;
    if places.library == library && places.count == session.catalog.len() && photos().eq(&places.linked) {
        return;
    }
    let linked: Vec<PathBuf> = photos().cloned().collect();
    let wanted: HashSet<&Path> = linked.iter().map(PathBuf::as_path).collect();
    let found = session.catalog.photos().filter(|photo| photo.copy_of.is_none()).filter_map(|photo| match &photo.source {
        Source::File { path } if wanted.contains(Path::new(path)) => Some((photo.id, path.into())),
        _ => None,
    });
    connection.places = Places { library, count: session.catalog.len(), photos: found.collect(), linked };
}

fn send_written(connection: &mut Connection, ctx: &egui::Context) {
    let written = std::mem::take(&mut *connection.written.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
    for (photo, sidecar) in written {
        let Some(version) = connection.link(&photo).map(|link| link.version.clone()) else { continue };
        connection.worker.send(Request::NoteSidecar { photo: photo.clone(), sidecar: sidecar.clone(), version: Some(version) });
        connection.pending.insert(sidecar, (photo, Instant::now() + QUIET));
    }
    let now = Instant::now();
    let worker = &connection.worker;
    connection.pending.retain(|sidecar, (photo, due)| {
        let wait = *due > now;
        if !wait {
            worker.send(Request::SaveSidecar { photo: photo.clone(), sidecar: sidecar.clone() });
        }
        wait
    });
    if let Some(next) = connection.pending.values().map(|(_, due)| *due).min() {
        ctx.request_repaint_after(next.saturating_duration_since(now));
    }
}

fn handle(app: &mut LightcraftApp, ctx: &egui::Context, event: Event) {
    match event {
        Event::Browse(url) => match app.services.open_url.as_mut().map(|open| open(&url)) {
            Some(Ok(())) => {}
            Some(Err(_)) => {
                ctx.copy_text(url);
                let line = "The browser could not be opened. The address was copied: paste it into a browser to continue.";
                fail(app, ctx, crate::i18n::tr(line).into());
            }
            None => ctx.open_url(egui::OpenUrl::new_tab(url)),
        },
        Event::Connected => say(app, String::new()),
        Event::Files { files, more } => {
            if files.is_empty() {
                say(app, crate::i18n::tr("No photos were found.").to_string());
            }
            if let Some(connection) = app.storage_craft.connection.as_mut() {
                (connection.files, connection.more) = (files, more);
            }
        }
        Event::Opened(opened) => {
            let library = app.session.library_generation();
            if app.storage_craft.connection.as_mut().and_then(|connection| connection.opening.take()) != Some(library) {
                let line = "{} was downloaded for the library that was open before. Open it from Storage Craft again to add it to this one.";
                return fail(app, ctx, crate::i18n::tr(line).replace("{}", &file_name(&opened.path)));
            }
            match add_to_library(app, library, &opened) {
                Ok(()) => {
                    if matches!(app.ui.dialog, Some(Dialog::StorageCraft { .. })) {
                        app.ui.dialog = None;
                    }
                }
                Err(error) => return fail(app, ctx, error),
            }
            if let Some(connection) = app.storage_craft.connection.as_mut() {
                connection.importing = Some((library, opened));
            }
        }
        // A photo that was just added: its edits follow it. Sidecars that waited for the connection arrive here too.
        Event::Saved { path, saved: Saved::Current } => {
            let sidecar =
                photo_at(app, &path).and_then(|id| lightcraft_engine::sidecar::find_sidecar(&path.to_string_lossy(), app.session.sidecar_naming(id)));
            if let (Some(sidecar), Some(connection)) = (sidecar, app.storage_craft.connection.as_ref())
                && !connection.snapshot.links.iter().any(|link| link.path == path && link.photo.is_some())
            {
                connection.worker.send(Request::SaveSidecar { photo: path.clone(), sidecar });
            }
            app.toast(ctx, crate::i18n::tr_format!("Saved {} to Storage Craft", file_name(&path)));
        }
        Event::Saved { saved: Saved::Unchanged, .. } => {}
        Event::Saved { path, saved: Saved::Conflict } => conflict(app, ctx, &path),
        Event::SidecarSaved { path, saved } => match saved.saved {
            Saved::Unchanged => {}
            Saved::Current => app.toast(ctx, crate::i18n::tr_format!("Saved {} to Storage Craft", file_name(&path))),
            Saved::Conflict => conflict(app, ctx, &path),
        },
        Event::Refreshed(done) | Event::Resolved(done) => {
            if done.replaced
                && let Some(photo) = app.storage_craft.connection.as_ref().and_then(|c| c.photo_of(c.link(&done.path)?)).map(|link| link.path.clone())
                && let Some(id) = photo_at(app, &photo)
                && let Err(error) = app.run("photo.readMetadataFromFile", json!({"ids": [id.0]}))
            {
                return fail(app, ctx, error);
            }
            say(app, crate::i18n::tr("Your choice was saved.").to_string());
        }
        Event::Failed { path, error } => {
            let why = explain(&error, path.is_some());
            fail(app, ctx, path.map_or_else(|| why.clone(), |path| format!("{}: {why}", file_name(&path))));
        }
    }
}

/// Starts adding a linked copy where it is, or bringing the photo the library has up to date. [`finish_open`] goes on.
fn add_to_library(app: &mut LightcraftApp, library: u64, opened: &Opened) -> Result<(), String> {
    let Some(id) = photo_at(app, &opened.path) else {
        return crate::import::start_paths(app, vec![opened.path.to_string_lossy().into_owned()]).map(|_| ());
    };
    if opened.replaced {
        app.run("photo.reload", json!({"ids": [id.0]}))?;
    }
    if opened.sidecar_replaced
        && let Some(connection) = app.storage_craft.connection.as_mut()
    {
        connection.reading = Some((library, id));
    }
    Ok(())
}

/// Once the library has read a photo that was opened: shows it, and says what the person should know about it.
fn finish_open(app: &mut LightcraftApp, ctx: &egui::Context) {
    let library = app.session.library_generation();
    // Reading the edits while the photo's own file is still being read would find a changed photo, and drop them.
    if !app.tasks.is_running(crate::reload::LABEL)
        && let Some((of, id)) = app.storage_craft.connection.as_mut().and_then(|connection| connection.reading.take())
        && of == library
        && let Err(error) = app.run("photo.readMetadataFromFile", json!({"ids": [id.0]}))
    {
        fail(app, ctx, error);
    }
    if app.import.is_some() {
        return;
    }
    let Some((of, opened)) = app.storage_craft.connection.as_mut().and_then(|connection| connection.importing.take()) else { return };
    if of != library {
        return;
    }
    let Some(id) = photo_at(app, &opened.path) else {
        // The library keeps one record of the same picture.
        let line =
            "The library did not add {}, so edits to it are not sent to Storage Craft. The photo may already be in the library from another folder.";
        return fail(app, ctx, crate::i18n::tr(line).replace("{}", &file_name(&opened.path)));
    };
    if let Err(error) = app.run("library.select", json!({"ids": [id.0]})) {
        return fail(app, ctx, error);
    }
    let mut lines = Vec::new();
    if opened.conflict {
        lines.push(conflict_line(&opened.path));
    } else if opened.newer {
        let line = "Storage Craft has newer edits. This copy has changes that were not sent, so it was left as it is.";
        lines.push(crate::i18n::tr(line).to_string());
    }
    if opened.sidecar_outdated {
        lines.push(crate::i18n::tr("The photo changed after these edits were made. Check that they still fit.").to_string());
    }
    if !lines.is_empty() {
        fail(app, ctx, lines.join(" "));
    }
}

fn photo_at(app: &LightcraftApp, path: &Path) -> Option<PhotoId> {
    app.session
        .catalog
        .photos()
        .find(|p| p.copy_of.is_none() && matches!(&p.source, Source::File { path: at } if Path::new(at) == path))
        .map(|p| p.id)
}

/// The active photo's original.
fn active_path(app: &LightcraftApp) -> Option<PathBuf> {
    match &app.session.catalog.photo(app.session.active()?)?.source {
        Source::File { path } => Some(path.into()),
        Source::Demo { .. } => None,
    }
}

fn conflict(app: &mut LightcraftApp, ctx: &egui::Context, path: &Path) {
    fail(app, ctx, conflict_line(path));
}

fn conflict_line(path: &Path) -> String {
    crate::i18n::tr_format!(
        "Someone else also edited {}. Both versions are in Storage Craft. Choose File → Storage Craft… to decide which one is current.",
        file_name(path)
    )
}

fn say(app: &mut LightcraftApp, line: String) {
    if let Some(connection) = app.storage_craft.connection.as_mut() {
        (connection.status, connection.failed) = (line, false);
    }
}

/// In the window while it is open, else over the photos.
fn fail(app: &mut LightcraftApp, ctx: &egui::Context, line: String) {
    if !matches!(app.ui.dialog, Some(Dialog::StorageCraft { .. })) {
        app.toast_error(ctx, line.clone());
    }
    say(app, line);
    if let Some(connection) = app.storage_craft.connection.as_mut() {
        connection.failed = true;
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// The reason in the interface language; `saved` when it is about a file that was saved. Storage Craft words its own
/// refusals.
fn explain(error: &Error, saved: bool) -> String {
    let line = match error {
        Error::SignIn if !saved => "Connect to Storage Craft to continue.",
        Error::Offline(_) if !saved => "Storage Craft could not be reached.",
        Error::ViewOnly => "You can only view this file in Storage Craft. Your edits are on this computer.",
        Error::SignIn => "Connect to Storage Craft to continue. Your edits are on this computer.",
        Error::Cancelled => "The connection was cancelled.",
        Error::OtherAccount => "This photo was opened with a different Craft ID.",
        Error::NotLinked => "This photo is not linked to Storage Craft.",
        Error::WouldOverwrite => "Someone else changed these edits in Storage Craft. Yours are saved on this computer and were not uploaded.",
        Error::UnsavedChanges => "This photo has edits that are not in Storage Craft yet.",
        Error::Offline(_) => "Storage Craft could not be reached. Your edits are on this computer.",
        Error::Refused { message, .. } => return message.clone(),
        Error::Disk(why) => return crate::i18n::tr_format!("The local file could not be used: {}", why),
        Error::Protocol(why) => return crate::i18n::tr_format!("Storage Craft sent an unexpected response: {}", why),
    };
    crate::i18n::tr(line).to_string()
}

fn button(ui: &mut egui::Ui, id: &str, label: &str, enabled: bool) -> bool {
    let r = ui.add_enabled(enabled, egui::Button::new(label));
    register(ui, id, r.rect);
    r.clicked()
}

pub fn body(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut StorageDialog) {
    let t = Tokens::get(ui.ctx());
    let active = active_path(app);
    let Some(connection) = app.storage_craft.connection.as_ref() else { return };
    let idle = !connection.snapshot.busy;
    let mut ask = None;
    match &connection.snapshot.craft_id {
        // Choosing more files connects again, and that can be cancelled too.
        _ if connection.snapshot.connecting => {
            ui.label(egui::RichText::new(crate::i18n::tr("Finish connecting in your browser.")).color(t.text_label));
            if button(ui, "button:storageCancel", crate::i18n::tr("Cancel Connection"), true) {
                ask = Some(Ask::Cancel);
            }
        }
        None => {
            let line = "Connect with your Craft ID to open photos from Storage Craft and keep your saved edits as versions.";
            ui.label(egui::RichText::new(crate::i18n::tr(line)).color(t.text_label));
            if button(ui, "button:storageConnect", crate::i18n::tr("Connect"), idle) {
                ask = Some(Ask::Connect(Intent::Workspace));
            }
        }
        Some(_) => {
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new(crate::i18n::tr("Connected to Storage Craft.")).color(t.text_dim));
                if button(ui, "button:storageDisconnect", crate::i18n::tr("Disconnect"), idle) {
                    ask = Some(Ask::Disconnect);
                }
                // A server without versions cannot protect a file that two apps share.
                if connection.snapshot.versioning && button(ui, "button:storageChoose", crate::i18n::tr("Choose Files from Other Apps…"), idle) {
                    ask = Some(Ask::Connect(Intent::ChooseFiles));
                }
            });
            ui.horizontal(|ui| {
                TextField::singleline("field:storageQuery", &mut d.query)
                    .label(crate::i18n::tr("Find Photos"))
                    .hint(crate::i18n::tr("Find Photos"))
                    .width(300.0)
                    .show(ui);
                if button(ui, "button:storageFind", crate::i18n::tr("Find"), idle) {
                    ask = Some(Ask::Search);
                }
            });
            if connection.more {
                let line = "Storage Craft has more files. Search by name to find them.";
                ui.label(egui::RichText::new(crate::i18n::tr(line)).color(t.text_dim));
            }
            files(ui, connection, d);
            let picked = connection.files.iter().find(|file| file.id == d.picked);
            if button(ui, "button:storageOpen", crate::i18n::tr("Open"), idle && picked.is_some()) {
                ask = picked.cloned().map(Ask::Open);
            }
            ui.separator();
            photo(ui, connection, active, idle, &mut ask);
        }
    }
    if connection.snapshot.busy && !connection.snapshot.connecting {
        live_label(ui, crate::i18n::tr("Working…"), t.text_dim);
    } else if !connection.status.is_empty() {
        live_label(ui, &connection.status, if connection.failed { t.caution } else { t.text_dim });
    }
    let guide = ui.link(crate::i18n::tr("About Storage Craft in LightCraft"));
    register(ui, "link:storageGuide", guide.rect);
    if guide.clicked()
        && let Err(error) = crate::links::open(app, GUIDE)
    {
        app.toast(ui.ctx(), error);
    }
    if let Some(ask) = ask {
        run(app, d, ask);
    }
}

/// The photos in Storage Craft. Sidecars and other files are left out: a photo brings its sidecar.
fn files(ui: &mut egui::Ui, connection: &Connection, d: &mut StorageDialog) {
    let photo = |file: &&RemoteFile| {
        let extension = Path::new(&file.name).extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
        lightcraft_engine::import::EXTENSIONS.contains(&extension.as_str())
    };
    egui::ScrollArea::vertical().id_salt("storage-files").max_height(220.0).min_scrolled_height(220.0).auto_shrink([false, true]).show(ui, |ui| {
        for file in connection.files.iter().filter(photo) {
            let label = if file.granted { crate::i18n::tr_format!("{} (from another app)", file.name) } else { file.name.clone() };
            let id = format!("button:storageFile-{}", file.id);
            if crate::widgets::menu_row(ui, ("storage-file", file.id.as_str()), Some(&id), &label, None, d.picked == file.id, true) {
                d.picked.clone_from(&file.id);
            }
        }
    });
}

/// The active photo: add it, get its latest version, or settle its edits.
fn photo(ui: &mut egui::Ui, connection: &Connection, active: Option<PathBuf>, idle: bool, ask: &mut Option<Ask>) {
    let t = Tokens::get(ui.ctx());
    let linked = active.as_ref().and_then(|path| connection.link(path));
    let unsettled = |link: &&Link| link.conflict.is_some() && Some(&link.craft_id) == connection.snapshot.craft_id.as_ref();
    let conflicted =
        linked.and_then(|link| connection.sidecar_of(link)).filter(unsettled).or_else(|| connection.snapshot.links.iter().find(unsettled));
    if let Some(link) = conflicted {
        let line = crate::i18n::tr_format!(
            "Someone else also edited {}. Both versions are in Storage Craft. Which one should be current?",
            connection.photo_of(link).unwrap_or(link).name
        );
        ui.label(egui::RichText::new(line).color(t.caution));
        ui.horizontal(|ui| {
            // Two sidecars for one photo would leave one that no app reads, so there is no Keep Both: the
            // version not chosen stays in the file's history.
            if button(ui, "button:storageMine", crate::i18n::tr("Use Mine"), idle) {
                *ask = Some(Ask::Resolve(link.path.clone(), Resolution::UseMine));
            }
            if button(ui, "button:storageTheirs", crate::i18n::tr("Use Theirs"), idle) {
                *ask = Some(Ask::Resolve(link.path.clone(), Resolution::UseTheirs));
            }
        });
        // Another photo's question does not hide what the photo in front can do.
        if linked.and_then(|photo| connection.sidecar_of(photo)).is_some_and(|sidecar| sidecar.path == link.path) {
            return;
        }
        ui.separator();
    }
    let Some(path) = active else { return };
    match linked {
        Some(link) if Some(&link.craft_id) != connection.snapshot.craft_id.as_ref() => {
            let line = crate::i18n::tr_format!("{} is linked with a different Craft ID. Unlink it to add it with this one.", link.name);
            ui.label(egui::RichText::new(line).color(t.text_label));
            if button(ui, "button:storageUnlink", crate::i18n::tr("Unlink"), idle) {
                *ask = Some(Ask::Unlink(link.path.clone()));
            }
        }
        Some(link) => {
            let waiting = connection.sidecar_of(link).is_some_and(Link::is_unsent) || connection.pending.values().any(|(photo, _)| *photo == path);
            let line = if waiting { "{} has edits that are not in Storage Craft yet." } else { "{} is linked to Storage Craft." };
            ui.label(egui::RichText::new(crate::i18n::tr(line).replace("{}", &link.name)).color(t.text_label));
            if button(ui, "button:storageLatest", crate::i18n::tr("Get Latest Version"), idle && !waiting) {
                *ask = Some(Ask::Open(RemoteFile {
                    id: link.file.clone(),
                    name: link.name.clone(),
                    version: link.version.clone(),
                    size: 0,
                    parent: link.parent.clone(),
                    can_edit: link.can_edit,
                    granted: link.granted,
                }));
            }
            if let Some(sidecar) = connection.sidecar_of(link).filter(|sidecar| sidecar.is_unsent())
                && button(ui, "button:storageSend", crate::i18n::tr("Send Now"), idle)
            {
                *ask = Some(Ask::Send(link.path.clone(), sidecar.path.clone()));
            }
        }
        None => {
            ui.label(egui::RichText::new(crate::i18n::tr_format!("{} is only on this computer.", file_name(&path))).color(t.text_label));
            if button(ui, "button:storageAdd", crate::i18n::tr("Add to Storage Craft"), idle) {
                *ask = Some(Ask::Add(path));
            }
        }
    }
}

fn live_label(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    let r = ui.push_id("storage-status", |ui| ui.label(egui::RichText::new(text).color(color))).inner;
    crate::widgets::announce_live(&r);
    register(ui, "label:storageStatus", r.rect);
}

fn run(app: &mut LightcraftApp, d: &StorageDialog, ask: Ask) {
    let library = app.session.library_generation();
    let Some(connection) = app.storage_craft.connection.as_mut() else { return };
    connection.status.clear();
    let request = match ask {
        Ask::Cancel => return connection.worker.cancel_connect(),
        Ask::Connect(intent) => Request::Connect(intent),
        Ask::Disconnect => {
            connection.files.clear();
            Request::Disconnect
        }
        Ask::Search => Request::Files { query: d.query.clone() },
        Ask::Open(file) => {
            connection.opening = Some(library);
            Request::Open { file, sidecar: true }
        }
        Ask::Add(path) => Request::SaveNew { name: file_name(&path), path },
        Ask::Resolve(path, action) => Request::Resolve { path, action },
        Ask::Send(photo, sidecar) => Request::SaveSidecar { photo, sidecar },
        Ask::Unlink(path) => Request::Unlink { path },
    };
    connection.worker.send(request);
}

#[cfg(test)]
mod tests;
