//! Native file dialogs for commands, off the UI thread (#191). A synchronous dialog blocks the
//! thread that shows it, and on the desktop that was the UI thread: the window stopped answering
//! the compositor (GNOME marked LightCraft "not responding" and offered to kill it), the menu the
//! command came from stayed drawn, and the control channel went quiet until the dialog closed.
//!
//! A host that can run a dialog elsewhere installs a [`Picker`] in `Services`: it starts the
//! dialog and answers through a channel. A command that needs a path the caller didn't give
//! [`ask`]s for one and returns at once; when the dialog closes, [`poll`] runs the command again
//! with the answer filled in under the parameter it was missing. Hosts without a `Picker` (the
//! web, where browser pickers are asynchronous already; tests) answer through the synchronous
//! services as before.

use crate::{LightcraftApp, Services};
use serde_json::{Value, json};
use std::sync::mpsc::{Receiver, TryRecvError};

/// What a dialog chooses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickKind {
    /// Any number of files.
    Files,
    /// One file.
    File,
    /// One folder.
    Folder,
    /// Where to save one file.
    Save,
}

/// A dialog to show. Texts are translated already.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickRequest {
    pub kind: PickKind,
    /// The dialog's title; the host's default when `None`.
    pub title: Option<String>,
    /// One file-type filter: its name and the extensions it admits (without dots).
    pub filter: Option<(String, &'static [&'static str])>,
    /// [`PickKind::Save`]: the suggested file name.
    pub file_name: Option<String>,
}

impl PickRequest {
    pub fn files(title: Option<String>, filter: impl Into<String>, extensions: &'static [&'static str]) -> Self {
        PickRequest { kind: PickKind::Files, title, filter: Some((filter.into(), extensions)), file_name: None }
    }

    pub fn file(title: impl Into<String>, filter: impl Into<String>, extensions: &'static [&'static str]) -> Self {
        PickRequest { kind: PickKind::File, title: Some(title.into()), filter: Some((filter.into(), extensions)), file_name: None }
    }

    pub fn folder(title: impl Into<String>) -> Self {
        PickRequest { kind: PickKind::Folder, title: Some(title.into()), filter: None, file_name: None }
    }

    pub fn save(title: impl Into<String>, filter: impl Into<String>, extensions: &'static [&'static str], file_name: impl Into<String>) -> Self {
        PickRequest { kind: PickKind::Save, title: Some(title.into()), filter: Some((filter.into(), extensions)), file_name: Some(file_name.into()) }
    }
}

/// What File ▸ Import Profiles & Presets… opens.
pub const PRESET_EXTENSIONS: &[&str] = &["lcpreset", "xmp", "lrtemplate", "zip", "dng", "lmp", "mplumpack", "cube", "dcp", "lceffect"];
/// What Import Profiles… opens: LUTs, camera profiles and look profiles (`.xmp`), alone or in a folder or zip; no
/// presets (an `.xmp` that turns out to be one is reported, not imported).
pub const PROFILE_EXTENSIONS: &[&str] = &["cube", "dcp", "zip", "xmp"];

/// Does `path` name something only profiles come from: a `.cube`, `.dcp` or `.zip` file, or a folder? (An `.xmp` may
/// be a preset or a profile: see [`is_xmp_path`].)
pub fn is_profile_path(path: &str) -> bool {
    let l = path.to_ascii_lowercase();
    ["cube", "dcp", "zip"].iter().any(|e| l.ends_with(&format!(".{e}"))) || std::path::Path::new(path).is_dir()
}

/// Does `path` name an `.xmp` file, which may hold a preset or a look profile?
pub fn is_xmp_path(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".xmp")
}

/// Does `path` name a file Import Presets… takes (by its extension)?
pub fn is_preset_path(path: &str) -> bool {
    let l = path.to_ascii_lowercase();
    PRESET_EXTENSIONS.iter().any(|e| l.ends_with(&format!(".{e}")))
}

/// Can this host ask for the files Import Profiles… takes? (The web build has no file dialog.)
pub fn can_pick_profiles(app: &LightcraftApp) -> bool {
    app.services.picker.is_some() || app.services.pick_preset_files.is_some()
}

/// What Import Point Curve Presets… opens.
pub const CURVE_PRESET_EXTENSIONS: &[&str] = &["lccurve", "json"];

/// What a dialog came to: the chosen paths (none = cancelled), or why what was chosen can't be used.
pub type Answer = Result<Vec<String>, Unusable>;

/// Why what was chosen in a dialog can't be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unusable {
    /// It has no path: files on a camera or phone that Windows lists without a drive letter (issue #4155).
    NoPath,
    /// The system couldn't say what it is: its message.
    Failed(String),
}

impl Unusable {
    /// What the user of `command` is told.
    fn message(&self, command: &str) -> String {
        match self {
            Self::NoPath if matches!(command, "file.addPhotos" | "file.addFolder" | "library.browse") => {
                crate::i18n::tr("What you chose has no path on this computer. To import from a camera or phone, use File → Import from Device.")
                    .to_string()
            }
            Self::NoPath => crate::i18n::tr("What you chose has no path on this computer. Choose something on one of its drives.").to_string(),
            Self::Failed(e) => crate::i18n::tr_format!("What you chose couldn't be read: {e}", e = e),
        }
    }
}

/// The host's dialog starter: shows the request without blocking and answers through the
/// channel. `Err` when no dialog could be started.
pub type Picker = Box<dyn FnMut(PickRequest) -> Result<Receiver<Answer>, String>>;

/// A dialog that is up for a command. When it closes, the command runs again with the answer
/// under `key`.
pub struct Pending {
    pub command: String,
    params: Value,
    key: &'static str,
    kind: PickKind,
    rx: Receiver<Answer>,
    /// The library open when the dialog was asked for ([`lightcraft_engine::Session::library_generation`]): photo
    /// ids in `params` are numbered per library, so in another one they name other photos.
    library: u64,
}

/// How a command's request for a path was answered.
pub enum Picked {
    /// A synchronous dialog answered (an empty list: cancelled).
    Now(Vec<String>),
    /// The dialog is up (or was already); the command runs again when it closes.
    Later,
    /// This host has no such dialog.
    Unavailable,
    /// This host has a background dialog, but it couldn't start (and there is no other to ask): why.
    Failed(String),
}

/// Ask for a path for `command`, which was run with `params` but without `key`. With a [`Picker`]
/// the dialog runs off the UI thread and the command comes back through [`poll`] with `key` filled
/// in; a dialog already up for the command is not opened twice. Without one (or when it couldn't
/// start), `now` asks the synchronous service: `None` only when the host has none, an empty list
/// when it opened and was cancelled, so a cancel stays a cancel after a background start error.
pub fn ask(
    app: &mut LightcraftApp,
    command: &str,
    params: &Value,
    key: &'static str,
    request: PickRequest,
    now: impl FnOnce(&mut Services) -> Option<Vec<String>>,
) -> Picked {
    if app.pending_picks.iter().any(|p| p.command == command) {
        return Picked::Later;
    }
    let mut failed = None;
    if let Some(start) = app.services.picker.as_mut() {
        let kind = request.kind;
        match start(request) {
            Ok(rx) => {
                let library = app.session.library_generation();
                app.pending_picks.push(Pending { command: command.to_string(), params: params.clone(), key, kind, rx, library });
                return Picked::Later;
            }
            Err(e) => {
                log::warn!("{command}: no background file dialog ({e}); asking on the UI thread");
                failed = Some(e.to_string());
            }
        }
    }
    match (now(&mut app.services), failed) {
        (Some(paths), _) => Picked::Now(paths),
        (None, Some(e)) => Picked::Failed(e),
        (None, None) => Picked::Unavailable,
    }
}

/// Is a dialog for `command` up that was asked for another photo than `id`, or in another library than the open one?
/// ([`ask`] opens only one dialog per command, so a request for that other photo would be lost.)
pub fn pending_for_another_photo(app: &LightcraftApp, command: &str, id: u64) -> bool {
    let library = app.session.library_generation();
    app.pending_picks.iter().any(|p| p.command == command && (p.params.get("id").and_then(Value::as_u64) != Some(id) || p.library != library))
}

/// `params` with the dialog's answer under `key`: the whole list for a `paths` key, the first
/// path otherwise.
pub fn with_answer(params: &Value, key: &str, kind: PickKind, paths: &[String]) -> Value {
    let mut p = params.as_object().cloned().unwrap_or_default();
    let answer = match kind {
        PickKind::Files => json!(paths),
        _ => json!(paths.first().cloned().unwrap_or_default()),
    };
    p.insert(key.to_string(), answer);
    Value::Object(p)
}

/// Tell the user why what was just chosen for `command` in a synchronous picker can't be used, if that is why it gave
/// nothing ([`Services::pick_refused`]). Each frame does so for the buttons that don't themselves.
pub fn say_refused(app: &mut LightcraftApp, ctx: &egui::Context, command: &str) {
    if let Some(why) = app.services.pick_refused.as_ref().and_then(|refused| refused.try_iter().last()) {
        tell(app, ctx, command, &why);
    }
}

/// The dialog that owns the top layer, even when a menu inside it takes the keys. Outside a dialog, use the top
/// layer itself.
pub(crate) fn toast_owner(ctx: &egui::Context) -> Option<egui::Id> {
    use craft::ui::runtime::overlay;
    let top = overlay::top(ctx);
    let mut layer = top;
    while let Some(entry) = layer.and_then(|id| overlay::entry(ctx, id)).filter(|entry| !entry.exiting) {
        if entry.rank.is_modal() {
            return Some(entry.id);
        }
        layer = entry.parent;
    }
    top
}

/// Show `why`, over the dialog whose control asked for `command`'s file or folder if one is open.
fn tell(app: &mut LightcraftApp, ctx: &egui::Context, command: &str, why: &Unusable) {
    app.toast_error(ctx, why.message(command));
    // one step past what an ordinary toast set at this instant ends at: the expiry tells this toast from one that
    // replaces it with the same words
    if let Some((_, until, _)) = app.ui.toast.as_mut() {
        *until = until.next_up();
    }
    let owner = toast_owner(ctx);
    app.ui.toast_over_dialogs = app.ui.toast.as_ref().map(|(text, until, _)| (*until, text.clone(), owner));
}

/// Each frame: run the commands whose dialogs have closed with something chosen; forget the
/// cancelled ones and those whose dialog went away without an answer.
pub fn poll(app: &mut LightcraftApp, ctx: &egui::Context) {
    if app.pending_picks.is_empty() {
        return;
    }
    let mut answered = Vec::new();
    let mut waiting = Vec::new();
    for p in std::mem::take(&mut app.pending_picks) {
        match p.rx.try_recv() {
            Ok(Ok(paths)) if paths.is_empty() => {}
            Ok(Ok(paths)) => answered.push((p, paths)),
            Ok(Err(why)) => tell(app, ctx, &p.command, &why),
            Err(TryRecvError::Empty) => waiting.push(p),
            Err(TryRecvError::Disconnected) => log::warn!("{}: the file dialog ended without an answer", p.command),
        }
    }
    if !waiting.is_empty() {
        // the host repaints when a dialog closes; this is the net under it
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    app.pending_picks = waiting;
    for (p, paths) in answered {
        // photos named by id when the dialog opened: in a library opened since, those numbers are other photos
        if (p.params.get("ids").is_some() || p.command == "photo.locate") && p.library != app.session.library_generation() {
            app.toast_error(ctx, crate::i18n::tr("Another library was opened while the dialog was up: nothing was done").to_string());
            continue;
        }
        let params = with_answer(&p.params, p.key, p.kind, &paths);
        if p.command == "folder.move"
            && let (Some(path), Some(into)) = (params["path"].as_str(), params["into"].as_str())
        {
            crate::panels::left::move_folder_to(app, ctx, path, into);
            continue;
        }
        // a library chosen in Open Library opens once the window says so (#2718)
        let r = match crate::library_open::later(app, &p.command, &params) {
            Some(r) => r,
            None => app.run(&p.command, params),
        };
        match r {
            Ok(r) => {
                if p.command == "photo.moveToFolder" {
                    // as when the dialog answers at once: the photos that left the view leave the selection
                    crate::panels::left::keep_selection_visible(app);
                }
                if let Some(text) = answered_message(&p.command, &r) {
                    app.toast(ctx, text);
                }
            }
            Err(e) => app.toast_error(ctx, e),
        }
    }
}

/// What `command`, run with a dialog's answer, says when it worked (`None`: its result shows
/// for itself). The same words whether the dialog answered at once or later.
pub fn answered_message(command: &str, result: &Value) -> Option<String> {
    match command {
        "folder.move" => crate::panels::left::folder_moved_message(result),
        "photo.moveToFolder" => {
            Some(crate::panels::left::moved_text(result["moved"].as_u64().unwrap_or(0), &folder_name(result["folder"].as_str().unwrap_or_default())))
        }
        _ => None,
    }
}

/// The last part of the folder path `path`, as a toast names it.
pub fn folder_name(path: &str) -> String {
    std::path::Path::new(path).file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless::Headless;
    use crate::state::Dialog;
    use std::sync::mpsc::{Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    const SETTLE: Duration = Duration::from_secs(20);

    type Asked = Arc<Mutex<Vec<(PickRequest, Sender<Answer>)>>>;

    /// A windowless app whose host shows dialogs "elsewhere": each request is recorded with the
    /// sender that answers it. Frames run through the headless harness, so [`poll`] and the import
    /// scan happen as in the app.
    fn app_with_picker() -> (Headless, Asked) {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
        let asked: Asked = Default::default();
        let a = asked.clone();
        app.services.picker = Some(Box::new(move |req| {
            let (tx, rx) = channel();
            a.lock().unwrap().push((req, tx));
            Ok(rx)
        }));
        let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
        h.settle(SETTLE);
        (h, asked)
    }

    fn photo_in(dir: &std::path::Path) -> String {
        picture_in(dir, 50)
    }

    /// As [`photo_in`], with `blue` making each file another picture (never a duplicate to an import).
    fn picture_in(dir: &std::path::Path, blue: u8) -> String {
        std::fs::create_dir_all(dir).unwrap();
        let img = lightcraft_raster::Rgba8::from_fn(16, 12, |x, y| [(x * 9) as u8, (y * 11) as u8, blue, 255]);
        let o = lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() };
        let path = dir.join("one.png");
        std::fs::write(&path, lightcraft_engine::export::encode_image(&img, &o).unwrap()).unwrap();
        path.to_string_lossy().to_string()
    }

    /// The import review's sources once frames have run (the review opens after a background
    /// scan of the chosen paths).
    fn import_sources(h: &mut Headless) -> Option<Vec<String>> {
        h.settle(SETTLE);
        match &h.app.ui.dialog {
            Some(Dialog::Import { opts }) => Some(opts.sources.clone()),
            _ => None,
        }
    }

    #[test]
    fn import_photos_waits_for_its_dialog_and_runs_with_the_answer() {
        let dir = std::env::temp_dir().join(format!("lc-pick-{}", std::process::id()));
        let photo = photo_in(&dir);
        let (mut h, asked) = app_with_picker();
        // the command returns at once: no review of its own yet, the native dialog is up
        assert_eq!(h.app.run("file.addPhotos", json!({})).unwrap(), Value::Null);
        assert!(import_sources(&mut h).is_none());
        assert_eq!(h.app.pending_picks.len(), 1);
        {
            let asked = asked.lock().unwrap();
            assert_eq!(asked.len(), 1);
            assert_eq!(asked[0].0.kind, PickKind::Files);
            assert_eq!(asked[0].0.filter.as_ref().map(|f| f.1), Some(lightcraft_engine::import::EXTENSIONS));
        }
        // asking again while it is up opens no second dialog
        assert_eq!(h.app.run("file.addPhotos", json!({})).unwrap(), Value::Null);
        h.settle(SETTLE);
        assert_eq!(asked.lock().unwrap().len(), 1);
        assert_eq!(h.app.pending_picks.len(), 1, "still waiting");
        // the user chooses a photo: the command runs again with it and opens the import review
        asked.lock().unwrap()[0].1.send(Ok(vec![photo.clone()])).unwrap();
        assert_eq!(import_sources(&mut h), Some(vec![photo]));
        assert!(h.app.pending_picks.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cancelled_or_vanished_dialog_runs_nothing() {
        let (mut h, asked) = app_with_picker();
        h.app.run("file.addPhotos", json!({})).unwrap();
        asked.lock().unwrap()[0].1.send(Ok(vec![])).unwrap();
        assert!(import_sources(&mut h).is_none(), "cancelled: no import review");
        assert!(h.app.pending_picks.is_empty());
        // what was chosen can't be used: the user is told why, and sent to Import from Device only where that helps
        let unusable = [
            ("file.addPhotos", Unusable::NoPath, "no path", true),
            ("app.openLibrary", Unusable::NoPath, "no path", false),
            ("file.addPhotos", Unusable::Failed("gone".into()), "gone", false),
        ];
        for (command, why, said, device) in unusable {
            h.app.run(command, json!({})).unwrap();
            asked.lock().unwrap().last().unwrap().1.send(Err(why)).unwrap();
            assert!(import_sources(&mut h).is_none() && h.app.pending_picks.is_empty(), "{command}");
            let text = h.painted_text().into_iter().rfind(|t| t.starts_with("What you chose")).unwrap_or_else(|| panic!("{command} says why"));
            assert!(text.contains(said) && text.contains("Import from Device") == device, "{command}: {text}");
            h.app.ui.toast = None;
        }
        // the dialog thread ends without answering (the host dropped the sender)
        h.app.run("file.addFolder", json!({})).unwrap();
        assert_eq!(h.app.pending_picks.len(), 1);
        asked.lock().unwrap().pop();
        assert!(import_sources(&mut h).is_none());
        assert!(h.app.pending_picks.is_empty());
    }

    #[test]
    fn a_folder_dialog_fills_in_one_path_and_a_save_dialog_names_the_file() {
        let dir = std::env::temp_dir().join(format!("lc-pick-folder-{}", std::process::id()));
        let _photo = photo_in(&dir);
        let (mut h, asked) = app_with_picker();
        h.app.run("file.addFolder", json!({})).unwrap();
        assert_eq!(asked.lock().unwrap()[0].0.kind, PickKind::Folder);
        asked.lock().unwrap()[0].1.send(Ok(vec![dir.to_string_lossy().to_string()])).unwrap();
        assert_eq!(import_sources(&mut h), Some(vec![dir.to_string_lossy().to_string()]));
        // a save dialog carries the suggested name; the command's other parameters survive
        h.app.run("file.exportPresets", json!({"group": "Mine"})).unwrap();
        let req = asked.lock().unwrap().last().map(|(r, _)| r.clone()).unwrap();
        assert_eq!(req.kind, PickKind::Save);
        assert_eq!(req.file_name.as_deref(), Some("Mine.lcpreset"));
        let p = with_answer(&json!({"group": "Mine"}), "path", PickKind::Save, &["/tmp/Mine.lcpreset".to_string(), "/tmp/other".to_string()]);
        assert_eq!(p, json!({"group": "Mine", "path": "/tmp/Mine.lcpreset"}));
        assert_eq!(with_answer(&Value::Null, "paths", PickKind::Files, &["a".to_string(), "b".to_string()]), json!({"paths": ["a", "b"]}));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The preset dialogs are titled after the menu item that opened them: a group's Export
    /// Group… names the group, File ▸ Import Profiles & Presets… says profiles too, a panel's
    /// Import Presets… doesn't.
    #[test]
    fn the_preset_dialogs_are_titled_after_their_menu_item() {
        let (mut h, asked) = app_with_picker();
        let mut title = |command: &str, p: Value| {
            h.app.pending_picks.clear();
            h.app.run(command, p).unwrap();
            asked.lock().unwrap().last().and_then(|(r, _)| r.title.clone()).unwrap_or_default()
        };
        assert_eq!(title("file.exportPresets", json!({})), "Export Presets");
        assert_eq!(title("file.exportPresets", json!({"group": "Portraits"})), "Export Group “Portraits”");
        assert_eq!(title("file.importPresets", json!({})), "Import Profiles & Presets");
        assert_eq!(title("file.importPresets", json!({"from": "panel"})), "Import Presets");
    }

    /// Photo ids are numbered per library: a Move to Folder… whose dialog is answered after another library was
    /// opened would name other photos there. It moves nothing and says why.
    #[test]
    fn a_move_answered_after_another_library_opened_moves_nothing() {
        let dir = std::env::temp_dir().join(format!("lc-pick-move-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let into = dir.join("into");
        std::fs::create_dir_all(&into).unwrap();
        let mut session = lightcraft_engine::Session::new().with_fs();
        session.open_library(dir.join("lib-a"), false).unwrap();
        let first = photo_in(&dir.join("a"));
        session.execute("library.import", &json!({"paths": [first]})).unwrap();
        let id = session.active().unwrap().0;
        let mut app = LightcraftApp::new(session, Default::default());
        let asked: Asked = Default::default();
        let a = asked.clone();
        app.services.picker = Some(Box::new(move |req| {
            let (tx, rx) = channel();
            a.lock().unwrap().push((req, tx));
            Ok(rx)
        }));
        let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
        h.settle(SETTLE);
        assert!(matches!(
            ask(&mut h.app, "photo.moveToFolder", &json!({"ids": [id]}), "folder", PickRequest::folder("Move"), |_| None),
            Picked::Later
        ));
        // while the dialog is up, another library opens, with a photo of the same id
        h.app.session.open_library(dir.join("lib-b"), false).unwrap();
        let second = photo_in(&dir.join("b"));
        h.app.session.execute("library.import", &json!({"paths": [second]})).unwrap();
        assert_eq!(h.app.session.active().map(|p| p.0), Some(id), "the same number names another photo now");
        asked.lock().unwrap()[0].1.send(Ok(vec![into.to_string_lossy().to_string()])).unwrap();
        h.settle(SETTLE);
        assert!(h.app.pending_picks.is_empty());
        assert!(std::path::Path::new(&first).is_file() && std::path::Path::new(&second).is_file(), "nothing moved");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The file photo `id` points at.
    fn source(app: &LightcraftApp, id: u64) -> String {
        match app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).map(|p| p.source.clone()) {
            Some(lightcraft_catalog::Source::File { path }) => path,
            _ => String::new(),
        }
    }

    /// Locate Missing File… relinks the photo it was asked for: the one named by `id` (the photo menu's, which
    /// may not be the active one), and with a dialog the one that was active when it opened, not when it closed.
    #[test]
    fn locate_relinks_the_photo_it_was_asked_for_not_the_active_one() {
        let dir = std::env::temp_dir().join(format!("lc-pick-locate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut session = lightcraft_engine::Session::new().with_fs();
        session.execute("library.import", &json!({"paths": [picture_in(&dir.join("a"), 10)]})).unwrap();
        let a = session.catalog.photos().next().unwrap().id.0;
        session.execute("library.import", &json!({"paths": [picture_in(&dir.join("b"), 20)]})).unwrap();
        let b = session.catalog.photos().map(|p| p.id.0).find(|id| *id != a).unwrap();
        let mut app = LightcraftApp::new(session, Default::default());
        let asked: Asked = Default::default();
        let recorded = asked.clone();
        app.services.picker = Some(Box::new(move |req| {
            let (tx, rx) = channel();
            recorded.lock().unwrap().push((req, tx));
            Ok(rx)
        }));
        let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
        h.settle(SETTLE);
        let (was_a, was_b) = (source(&h.app, a), source(&h.app, b));
        // the photo menu on B, a selected photo that is not the active one
        h.app.session.execute("library.select", &json!({"ids": [a, b], "active": a})).unwrap();
        h.app.run("photo.locate", json!({"id": b, "path": picture_in(&dir.join("c"), 30)})).unwrap();
        let moved_b = source(&h.app, b);
        assert_ne!(moved_b, was_b, "the named photo is relinked");
        assert_eq!(source(&h.app, a), was_a, "the active photo keeps its file");
        // the dialog opens for the active photo B; A is clicked while it is up
        h.app.session.execute("library.select", &json!({"ids": [b]})).unwrap();
        assert_eq!(h.app.run("photo.locate", json!({})).unwrap(), Value::Null);
        // the same photo again is the same dialog; another photo is refused while it is up, and opens no second one
        assert_eq!(h.app.run("photo.locate", json!({"id": b})).unwrap(), Value::Null);
        h.app.session.execute("library.select", &json!({"ids": [a]})).unwrap();
        assert!(h.app.run("photo.locate", json!({"id": a})).is_err(), "A is refused while B's dialog is open");
        assert!(h.app.run("photo.locate", json!({})).is_err(), "so is the active photo, A by now");
        assert_eq!(asked.lock().unwrap().len(), 1, "no second dialog");
        asked.lock().unwrap()[0].1.send(Ok(vec![picture_in(&dir.join("d"), 40)])).unwrap();
        h.settle(SETTLE);
        assert!(h.app.pending_picks.is_empty());
        assert_ne!(source(&h.app, b), moved_b, "the photo the dialog was opened for is relinked");
        assert_eq!(source(&h.app, a), was_a, "the photo active when the dialog closed keeps its file");
        // an id that names no photo is refused before any dialog opens
        assert!(h.app.run("photo.locate", json!({"id": a.max(b) + 1})).is_err());
        assert_eq!(asked.lock().unwrap().len(), 1, "no dialog for a photo that isn't there");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// As a move: a Locate Missing File… answered after another library was opened would relink the photo with
    /// that number there. It relinks nothing.
    #[test]
    fn a_locate_answered_after_another_library_opened_relinks_nothing() {
        let dir = std::env::temp_dir().join(format!("lc-pick-locate-lib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut session = lightcraft_engine::Session::new().with_fs();
        session.open_library(dir.join("lib-a"), false).unwrap();
        session.execute("library.import", &json!({"paths": [picture_in(&dir.join("a"), 10)]})).unwrap();
        let id = session.active().unwrap().0;
        let mut app = LightcraftApp::new(session, Default::default());
        let asked: Asked = Default::default();
        let recorded = asked.clone();
        app.services.picker = Some(Box::new(move |req| {
            let (tx, rx) = channel();
            recorded.lock().unwrap().push((req, tx));
            Ok(rx)
        }));
        let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
        h.settle(SETTLE);
        assert_eq!(h.app.run("photo.locate", json!({})).unwrap(), Value::Null);
        assert_eq!(h.app.pending_picks.len(), 1, "the dialog is up");
        // while it is up, another library opens, with a photo of the same id
        h.app.session.open_library(dir.join("lib-b"), false).unwrap();
        h.app.session.execute("library.import", &json!({"paths": [picture_in(&dir.join("b"), 20)]})).unwrap();
        assert_eq!(h.app.session.active().map(|p| p.0), Some(id), "the same number names another photo now");
        let was = source(&h.app, id);
        assert!(h.app.run("photo.locate", json!({})).is_err(), "a Locate in the new library is refused while the old one's dialog is up");
        assert_eq!(asked.lock().unwrap().len(), 1, "no second dialog");
        asked.lock().unwrap()[0].1.send(Ok(vec![picture_in(&dir.join("c"), 30)])).unwrap();
        h.settle(SETTLE);
        assert!(h.app.pending_picks.is_empty());
        assert_eq!(source(&h.app, id), was, "the other library's photo keeps its file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn without_a_picker_the_synchronous_dialog_answers_at_once() {
        let dir = std::env::temp_dir().join(format!("lc-pick-sync-{}", std::process::id()));
        let photo = photo_in(&dir);
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
        let p = photo.clone();
        app.services.pick_files = Some(Box::new(move || vec![p.clone()]));
        let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
        h.app.run("file.addPhotos", json!({})).unwrap();
        assert!(h.app.pending_picks.is_empty());
        assert_eq!(import_sources(&mut h), Some(vec![photo]));
        // and a host with neither shows nothing, as before
        let mut bare = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
        assert_eq!(bare.run("file.addPhotos", json!({})).unwrap(), Value::Null);
        assert!(bare.run("file.importPresets", json!({})).is_err(), "no dialog on this platform");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Issue #7604: a button that asks at once and gets a phone's folder says why nothing came of it, as a command does.
    #[test]
    fn a_button_says_why_a_choice_cannot_be_used() {
        let dir = std::env::temp_dir().join(format!("lc-pick-refused-{}", std::process::id()));
        let photo = photo_in(&dir);
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo().with_fs(), Default::default());
        let (refused, pick_refused) = channel();
        app.services.pick_refused = Some(pick_refused);
        let refuse = refused.clone();
        app.services.pick_folder = Some(Box::new(move || {
            refuse.send(Unusable::NoPath).unwrap();
            None
        }));
        app.services.pick_display_profile = Some(Box::new(move || {
            refused.send(Unusable::NoPath).unwrap();
            Vec::new()
        }));
        app.ui.left_panel = true;
        let mut h = Headless::new(app, [1400.0, 1400.0], 1.0);
        h.settle(SETTLE);
        let click = |h: &mut Headless, id: &str| {
            let r = h.request("ui.clickWidget", json!({"id": id}), SETTLE);
            assert_eq!(r["ok"], true, "{id}: {r}");
            h.step();
            h.step();
        };
        let said = |h: &mut Headless, button: &str| {
            let text = h.painted_text().into_iter().rfind(|t| t.starts_with("What you chose")).unwrap_or_else(|| panic!("{button} says why"));
            h.app.ui.toast = None;
            text
        };
        // Local's Browse Folder… is for photos: they can be imported from the phone
        click(&mut h, "source:local:browse");
        assert!(said(&mut h, "Browse Folder…").contains("Import from Device"));
        // the import review's Copy to, like every other button, needs another folder
        h.app.run("file.addPhotos", json!({"paths": [photo]})).unwrap();
        assert!(import_sources(&mut h).is_some());
        click(&mut h, "button:importCopy");
        click(&mut h, "button:importDest");
        assert!(!said(&mut h, "Copy to").contains("Import from Device"));
        h.settle(SETTLE);
        assert!(!h.painted_text().iter().any(|t| t.starts_with("What you chose")), "said once");
        // the full-screen preview, which draws its frames by itself, shows dialogs too
        h.app.ui.dialog = None;
        h.app.ui.fullscreen = true;
        h.app.run("app.settings", json!({"tab": "display"})).unwrap();
        h.settle(SETTLE);
        click(&mut h, "button:settingsDisplayProfile");
        assert!(h.app.ui.fullscreen && !said(&mut h, "Choose Profile…").contains("Import from Device"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Review of #3656: the background dialog fails to start, the synchronous one opens and is
    /// cancelled. That is a cancel, not the start error; the start error is only for a host with no
    /// synchronous dialog to fall back to.
    #[test]
    fn a_cancel_after_the_background_dialog_failed_to_start_is_a_cancel() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
        let first = app.session.visible_cloned()[0];
        app.session.selection = lightcraft_engine::Selection::single(first);
        app.services.picker = Some(Box::new(|_| Err("the portal is not running".to_string())));
        let picked = ask(&mut app, "file.addFolder", &json!({}), "folder", PickRequest::folder("Folder"), |_| Some(Vec::new()));
        assert!(matches!(picked, Picked::Now(ref v) if v.is_empty()), "an opened and cancelled fallback is a cancel");
        let picked = ask(&mut app, "file.addFolder", &json!({}), "folder", PickRequest::folder("Folder"), |_| None);
        assert!(matches!(picked, Picked::Failed(ref e) if e == "the portal is not running"), "no fallback: the start error");
        assert!(app.pending_picks.is_empty());
        // through the commands, with the host's Lightroom, folder and tracklog dialogs cancelled
        app.services.pick_lightroom_catalog = Some(Box::new(|| None));
        app.services.pick_folder = Some(Box::new(|| None));
        app.services.pick_tracklog = Some(Box::new(Vec::new));
        for command in ["file.importLightroom", "file.addFolder", "photo.tagFromTracklog"] {
            assert_eq!(app.run(command, json!({})), Ok(Value::Null), "{command}: a cancel, not an error");
        }
        assert!(app.pending_picks.is_empty());
    }
}
