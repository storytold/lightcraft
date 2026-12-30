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

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lightcraft_catalog::{PhotoId, Source};
use lightcraft_storage::{AnswerPage, Error, Event, Intent, Link, RemoteFile, Request, Resolution, Saved, Snapshot, Worker, same_file};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::state::Dialog;
use crate::text_field::TextField;
use crate::theme::Tokens;
use crate::widgets::register;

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
}

impl Connection {
    fn link(&self, path: &Path) -> Option<&Link> {
        self.snapshot.links.iter().find(|link| same_file(&link.path, path) && !link.file.is_empty())
    }

    /// The linked sidecar of a linked photo.
    fn sidecar_of(&self, photo: &Link) -> Option<&Link> {
        self.snapshot.links.iter().find(|link| link.craft_id == photo.craft_id && link.photo.as_ref().is_some_and(|of| of.file == photo.file))
    }

    /// The linked photo a sidecar belongs to.
    fn photo_of(&self, sidecar: &Link) -> Option<&Link> {
        let of = sidecar.photo.as_ref()?;
        self.snapshot.links.iter().find(|link| link.craft_id == sidecar.craft_id && link.file == of.file)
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
    let events: Vec<Event> = connection.worker.events().collect();
    connection.snapshot = connection.worker.snapshot();
    send_written(connection, ctx);
    for event in events {
        handle(app, ctx, event);
    }
}

fn send_written(connection: &mut Connection, ctx: &egui::Context) {
    let written = std::mem::take(&mut *connection.written.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
    for (photo, sidecar) in written {
        if connection.link(&photo).is_none() {
            continue;
        }
        // The first upload creates the link that later saves are remembered by, so it does not wait.
        let due = if connection.link(&sidecar).is_some() {
            connection.worker.send(Request::Noted { path: sidecar.clone() });
            Instant::now() + QUIET
        } else {
            Instant::now()
        };
        connection.pending.insert(sidecar, (photo, due));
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
            let changed = (opened.replaced, opened.sidecar_replaced);
            match add_to_library(app, &opened.path, changed) {
                Ok(()) => {
                    if matches!(app.ui.dialog, Some(Dialog::StorageCraft { .. })) {
                        app.ui.dialog = None;
                    }
                }
                Err(error) => return fail(app, ctx, error),
            }
            if opened.conflict {
                conflict(app, ctx, &opened.path);
            } else if opened.newer {
                fail(
                    app,
                    ctx,
                    crate::i18n::tr("Storage Craft has newer edits. This copy has changes that were not sent, so it was left as it is.").into(),
                );
            } else if opened.sidecar_outdated {
                fail(app, ctx, crate::i18n::tr("The photo changed after these edits were made. Check that they still fit.").into());
            }
        }
        // The only file saved this way is a photo that was just added; its edits follow it.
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

/// Adds a linked copy where it is, or brings the photo the library has up to date, and shows it.
fn add_to_library(app: &mut LightcraftApp, path: &Path, (photo, sidecar): (bool, bool)) -> Result<(), String> {
    let id = match photo_at(app, path) {
        Some(id) => {
            if photo {
                app.run("photo.reload", json!({"ids": [id.0]}))?;
            }
            if sidecar {
                app.run("photo.readMetadataFromFile", json!({"ids": [id.0]}))?;
            }
            id
        }
        None => {
            let report = app.run("library.import", json!({"paths": [path.to_string_lossy()], "mode": "add"}))?;
            photo_at(app, path).ok_or_else(|| match report["failed"][0][1].as_str() {
                Some(why) => why.to_string(),
                // The library keeps one record of the same picture.
                None => crate::i18n::tr("This photo is already in the library from another folder. Edits to that one are not sent to Storage Craft.")
                    .into(),
            })?
        }
    };
    app.run("library.select", json!({"ids": [id.0]})).map(|_| ())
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
    let line = crate::i18n::tr_format!(
        "Someone else also edited {}. Both versions are in Storage Craft. Choose File → Storage Craft… to decide which one is current.",
        file_name(path)
    );
    fail(app, ctx, line);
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
            let line = "Connect with your Craft ID to open photos from Storage Craft and keep every saved edit as a version.";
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
            let waiting =
                connection.sidecar_of(link).is_some_and(|sidecar| sidecar.waiting) || connection.pending.values().any(|(photo, _)| *photo == path);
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
            if let Some(sidecar) = connection.sidecar_of(link).filter(|sidecar| sidecar.waiting)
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
        Ask::Open(file) => Request::Open { file, sidecar: true },
        Ask::Add(path) => Request::SaveNew { name: file_name(&path), path },
        Ask::Resolve(path, action) => Request::Resolve { path, action },
        Ask::Send(photo, sidecar) => Request::SaveSidecar { photo, sidecar },
        Ask::Unlink(path) => Request::Unlink { path },
    };
    connection.worker.send(request);
}

#[cfg(test)]
mod tests;
