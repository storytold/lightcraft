//! File ▸ Import Lightroom Catalog…: where the catalog goes (issue #2672).
//!
//! Before the import starts, a window asks whether the catalog's photos, collections and edits
//! merge into the library open now or go into a new library, named after the catalog and put next
//! to the open one. The new library is made and opened as File ▸ New Library… does
//! (`app.newLibrary`: refused in a folder that isn't empty, or while another import runs), then the
//! catalog is imported into it. Settings ▸ General ▸ Library (or the window's "Don't ask again")
//! turns the question off: the catalog then merges into the open library, as it always did.
//!
//! `file.importLightroom` takes `{into?: "open" | "new", name?, location?, fileTypes?}` so the
//! control channel can choose the destination and file types without the window. A session with no
//! library on disk (in memory) has nothing to put a new library next to: it merges without asking.

use crate::theme::Tokens;
use craft::theme::TypeRole;
use std::path::{Path, PathBuf};

use craft::behavior::Proposal;
use craft::ui::buttons::Button;
use craft::ui::choice::{Checkbox, Radio, RadioGroup};
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _};
use craft::ui::text::TextField;
use lightcraft_engine::lightroom_catalog::{FileTypes, parse_file_types};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::state::{Dialog, LightroomImport};

/// The chooser lives with one destination window. A later import starts unfiltered.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FileTypePicker {
    selected: Option<FileTypes>,
    counts: std::collections::BTreeMap<String, usize>,
    loading: bool,
    #[serde(skip)]
    count: crate::lightroom_import::InspectionResult,
    error: Option<String>,
    /// The count just ended: the button that started it is gone, so focus goes to what replaced it.
    #[serde(skip)]
    refocus: bool,
    /// The button that started the count: focus it held may move on, focus anywhere else may not.
    #[serde(skip)]
    starter: Option<egui::Id>,
}

/// Whether the chooser may take keyboard focus: nothing has it, or the button that started the
/// count did (and is gone). A field the user is typing in keeps it.
fn focus_is_free(ui: &egui::Ui, starter: Option<egui::Id>) -> bool {
    let focused = ui.memory(|m| m.focused());
    focused.is_none() || focused == starter
}

impl FileTypePicker {
    fn finish(&mut self, result: Option<&Value>, path: &str) -> Result<(), String> {
        let report = result.filter(|r| r["path"] == path);
        if report.is_some_and(|r| r["cancelled"] == true) {
            return Ok(());
        }
        let Some(counts) = report.and_then(|r| r.get("fileTypes")).and_then(Value::as_object) else {
            let why = report.and_then(|r| r["error"].as_str()).unwrap_or_else(|| crate::i18n::tr("The file types could not be read."));
            return Err(why.to_owned());
        };
        self.counts = counts.iter().filter_map(|(ext, n)| Some((ext.clone(), usize::try_from(n.as_u64()?).ok()?))).collect();
        if self.counts.is_empty() {
            return Err(crate::i18n::tr("No supported originals found in this catalog.").to_owned());
        }
        let selected = self.selected.get_or_insert_with(|| self.counts.keys().cloned().collect());
        selected.retain(|ext| self.counts.contains_key(ext));
        Ok(())
    }

    fn show(&mut self, app: &mut LightcraftApp, ui: &mut egui::Ui, path: &str) {
        let tr = crate::i18n::tr;
        if self.loading && (self.count.get().is_some() || app.lightroom.is_none()) {
            self.loading = false;
            let count = std::mem::take(&mut self.count);
            self.error = self.finish(count.get(), path).err();
            self.refocus = true;
        }
        if self.loading {
            crate::widgets::announce_live(&ui.label(tr("Counting file types…")));
            return;
        }
        if self.counts.is_empty() {
            let choose = Button::new(tr("Choose File Types…").to_owned()).id_salt("lightroomFileTypes").show(ui);
            register(ui, "button:lightroomFileTypes", &choose.response);
            if !measuring(ui) && std::mem::take(&mut self.refocus) && focus_is_free(ui, self.starter) {
                choose.response.request_focus();
            }
            if !measuring(ui) && choose.clicked() {
                match crate::lightroom_import::inspect_for_dialog(app, json!({"path": path, "typesOnly": true})) {
                    Ok(count) => {
                        self.count = count;
                        self.starter = Some(choose.response.id);
                        self.error = None;
                        self.loading = true;
                    }
                    Err(e) => self.error = Some(e),
                }
            }
            if let Some(error) = &self.error {
                crate::widgets::announce_live(&ui.label(error));
                let label = if self.selected.is_some() { tr("Keep Selected File Types") } else { tr("Use All File Types") };
                let keep = Button::new(label.to_owned()).id_salt("lightroomKeepTypes").show(ui);
                register(ui, "button:lightroomKeepTypes", &keep.response);
                if !measuring(ui) && keep.clicked() {
                    self.error = None;
                    choose.response.request_focus();
                }
            }
            if let Some(types) = &self.selected {
                ui.label(crate::i18n::tr_format!("Selected file types: {types}", types = types.iter().cloned().collect::<Vec<_>>().join(", ")));
            }
            return;
        }
        let Some(selected) = &mut self.selected else { return };
        crate::widgets::announce_live(&ui.label(tr("File types to import (originals)")));
        let mut refocus = !measuring(ui) && std::mem::take(&mut self.refocus) && focus_is_free(ui, self.starter);
        egui::ScrollArea::vertical().id_salt("lightroomTypes").max_height(ui.spacing().interact_size.y * 5.0).show(ui, |ui| {
            for (ext, count) in &self.counts {
                let mut include = selected.contains(ext);
                let label = format!("{} ({count})", ext.to_ascii_uppercase());
                let checked = Checkbox::new(Bind::bound(&mut include)).id_salt(("lightroomType", ext)).label(label).show(ui);
                register(ui, &format!("check:lightroomType-{ext}"), &checked.response);
                if std::mem::take(&mut refocus) {
                    checked.response.request_focus();
                }
                if !measuring(ui) && include != selected.contains(ext) {
                    if include {
                        selected.insert(ext.clone());
                    } else {
                        selected.remove(ext);
                    }
                }
            }
            crate::panels::scroll_focus::reveal_focus(ui, egui::Id::unique("lightroom-type-focus"));
        });
        if selected.is_empty() {
            crate::widgets::announce_live(&ui.label(tr("Select at least one file type.")));
        }
    }
}

/// Where `file.importLightroom {into}` puts the catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    /// `"open"`: merge into the library open now.
    Open,
    /// `"new"`: a new library, opened before the import.
    New,
}

/// The destination params of `file.importLightroom`, checked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
    /// `into`; `None`: ask (or merge, as the setting says).
    pub into: Option<Destination>,
    /// `name`: the new library's name (default: the catalog file's name without `.lrcat`).
    pub name: Option<String>,
    /// `location`: the folder the new library goes in (default: the open library's parent folder).
    pub location: Option<String>,
    /// Original formats to import when only one catalog is chosen.
    pub file_types: Option<FileTypes>,
}

impl Request {
    /// Read `{into?, name?, location?, fileTypes?}` from `file.importLightroom`'s params. A wrong type or an
    /// unknown `into` is an error, before any file dialog opens.
    pub fn parse(p: &Value) -> Result<Request, String> {
        let into = match p.get("into") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s == "open" => Some(Destination::Open),
            Some(Value::String(s)) if s == "new" => Some(Destination::New),
            Some(v) => return Err(format!("file.importLightroom: `into` must be \"open\" or \"new\", not {v}")),
        };
        let text = |key: &str| match p.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(v) => Err(format!("file.importLightroom: `{key}` must be a string, not {v}")),
        };
        Ok(Request { into, name: text("name")?, location: text("location")?, file_types: parse_file_types(p)? })
    }

    fn import_params(&self, path: &str) -> Value {
        let mut p = json!({"path": path});
        if let Some(types) = &self.file_types {
            p["fileTypes"] = json!(types);
        }
        p
    }
}

/// What `file.importLightroom` does with a catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Import into the library open now.
    Merge,
    /// Make a new library, open it, import into it.
    NewLibrary,
    /// Show the window; `new_library`: "Create a new library" is the choice it opens with.
    Ask { new_library: bool },
}

/// The decision, from the setting, the open library (`on_disk`: saved in a folder, not in memory;
/// `photos`: how many it holds) and the command's `into`. `into` always wins; without it a library
/// in memory, or the setting "Always merge", merges; otherwise the window asks, opening on "Merge"
/// when the library is empty (there is nothing to merge with) and on "Create a new library" when
/// it holds photos.
pub fn decide(setting: LightroomImport, on_disk: bool, photos: usize, into: Option<Destination>) -> Plan {
    match into {
        Some(Destination::Open) => Plan::Merge,
        Some(Destination::New) => Plan::NewLibrary,
        None if !on_disk || setting == LightroomImport::AlwaysMerge => Plan::Merge,
        None => Plan::Ask { new_library: photos > 0 },
    }
}

/// The photos in the open library (not those in Recently Deleted or browsed under Local).
fn library_photos(app: &LightcraftApp) -> usize {
    app.session.catalog.photos().filter(|p| p.in_library()).count()
}

/// The open library's folder, when it is saved on disk.
fn library_dir(app: &LightcraftApp) -> Option<PathBuf> {
    app.session.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone())
}

/// Where a new library goes by default: next to the open one (its parent folder).
pub fn default_location(app: &LightcraftApp) -> Option<PathBuf> {
    library_dir(app).and_then(|d| d.parent().map(Path::to_path_buf))
}

/// The new library's default name: the catalog's file name without `.lrcat` (`Travel.lrcat` →
/// `Travel`; a backup's `Travel.zip` gives `Travel` too), or `Travel 2`, `Travel 3`… when `location` has something by that name already.
pub fn default_name(catalog: &Path, location: Option<&Path>) -> String {
    let stem = catalog.file_stem().map(|s| s.to_string_lossy().trim().to_string()).filter(|s| !s.is_empty());
    let stem = stem.unwrap_or_else(|| "Lightroom Catalog".to_string());
    match location {
        Some(loc) => crate::panels::settings::free_name(loc, &stem).file_name().map_or(stem.clone(), |n| n.to_string_lossy().into_owned()),
        None => stem,
    }
}

/// Refuse while a Lightroom catalog task or another import runs (as the import itself would),
/// before a window asks a question whose answer couldn't be carried out.
fn busy(app: &LightcraftApp) -> Result<(), String> {
    if crate::lightroom_import::is_running(app) {
        return Err("a Lightroom catalog task is already running; wait for it to finish".into());
    }
    if crate::import::importing(app) || app.scan.is_some() {
        return Err("an import is running; wait for it to finish before importing a Lightroom catalog".into());
    }
    Ok(())
}

/// `file.importLightroom` once the catalog `path` is known: merge, make a new library first, or
/// ask, as [`decide`] says. Returns the import's start (`{running, kind, path}`), with
/// `library: {path, name, photos}` when a new library was made, or `{asking: true, path, into}`
/// while the window asks (`into`: the choice it opens with).
pub fn import(app: &mut LightcraftApp, path: &str, req: &Request) -> Result<Value, String> {
    // the browser build can't import a catalog at all: the import says so (and no library is made)
    if cfg!(target_arch = "wasm32") {
        return app.run("library.importLightroom", req.import_params(path));
    }
    let on_disk = library_dir(app).is_some();
    match decide(app.ui.settings.lightroom_import, on_disk, library_photos(app), req.into) {
        Plan::Merge => app.run("library.importLightroom", req.import_params(path)),
        Plan::NewLibrary => into_new_library(app, path, req),
        Plan::Ask { new_library } => {
            busy(app)?;
            if !Path::new(path).is_file() {
                return Err(format!("{path}: there is no Lightroom catalog file here"));
            }
            let location = req.location.clone().or_else(|| default_location(app).map(|d| d.to_string_lossy().into_owned())).unwrap_or_default();
            let name = req.name.clone().unwrap_or_else(|| default_name(Path::new(path), (!location.is_empty()).then_some(Path::new(&location))));
            app.ui.dialog = Some(Dialog::LightroomDestination {
                catalog: path.to_string(),
                library: crate::panels::settings::open_library_name(app).unwrap_or_default(),
                photos: library_photos(app),
                new_library,
                name,
                location,
                dont_ask: false,
                file_types: Box::new(FileTypePicker { selected: req.file_types.clone(), ..Default::default() }),
                migration_check: Default::default(),
                generation: app.session.library_generation(),
                then: Vec::new(),
            });
            Ok(json!({"asking": true, "path": path, "into": if new_library { "new" } else { "open" }}))
        }
    }
}

/// Make the new library (`app.newLibrary {path: location, name}`: its rules, its errors), open it
/// and import the catalog there. The catalog is checked first (that it is there and, with
/// `fileTypes`, that some original matches: read on a worker, the library follows when it does), so a
/// mistyped path or a filter that matches nothing doesn't leave an empty library behind.
fn into_new_library(app: &mut LightcraftApp, path: &str, req: &Request) -> Result<Value, String> {
    busy(app)?;
    if !Path::new(path).is_file() {
        return Err(format!("{path}: there is no Lightroom catalog file here"));
    }
    let (location, name) = new_library_details(app, path, req)?;
    if req.file_types.is_some() {
        // A filter that matches no original would fail the import after the library exists.
        crate::panels::settings::check_new_library(app, &location, &name)?;
        return crate::lightroom_import::check_types_then_new_library(app, path, req, &location, &name);
    }
    create_and_import(app, path, req, &location, &name)
}

fn new_library_details(app: &LightcraftApp, path: &str, req: &Request) -> Result<(PathBuf, String), String> {
    let location = match req.location.as_deref().map(str::trim) {
        Some("") => return Err("file.importLightroom: choose where to put the new library (`location`)".into()),
        Some(l) => PathBuf::from(l),
        None => default_location(app).ok_or("file.importLightroom: no library is open on disk to put the new one next to; give `location`")?,
    };
    if !location.is_absolute() {
        return Err(format!("file.importLightroom: {}: the location must be a full folder path", location.display()));
    }
    let name = req.name.clone().unwrap_or_else(|| default_name(Path::new(path), Some(&location)));
    Ok((location, name))
}

/// Make the library `name` in `location`, open it and start the import there.
pub(crate) fn create_and_import(app: &mut LightcraftApp, path: &str, req: &Request, location: &Path, name: &str) -> Result<Value, String> {
    let library = app.run("app.newLibrary", json!({"path": location.to_string_lossy(), "name": name}))?;
    let mut started = app.run("library.importLightroom", req.import_params(path))?;
    if let Some(o) = started.as_object_mut() {
        o.insert("library".into(), library);
    }
    Ok(started)
}

/// The window's current import parameters, also used to tie a check to the choices it describes.
fn selection(catalog: &str, new_library: bool, name: &str, location: &str, file_types: &FileTypePicker) -> Value {
    let mut request = if new_library {
        json!({"path": catalog, "into": "new", "name": name, "location": location})
    } else {
        json!({"path": catalog, "into": "open"})
    };
    if let Some(types) = &file_types.selected {
        request["fileTypes"] = json!(types);
    }
    request
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MigrationCheck {
    request: Value,
    result: crate::lightroom_import::InspectionResult,
    details: Option<std::sync::Arc<str>>,
    /// The open catalog's revision the check read, for a merge. Another revision means photos were
    /// added, removed or changed since, so the predicted additions and existing records may differ.
    revision: u64,
}

/// What a check of `request` depends on in the open library: a merge reads its catalog, a new library starts empty.
fn destination_revision(app: &LightcraftApp, request: &Value) -> u64 {
    if request["into"] == "new" { 0 } else { app.session.catalog.revision }
}

impl MigrationCheck {
    fn import_block(&self, request: &Value, revision: u64) -> Option<&'static str> {
        if self.request != *request || self.revision != revision {
            return None;
        }
        match self.result.get() {
            None => Some("Wait for the check before import to finish, or cancel it."),
            Some(result) if result["migrationPreview"]["blockingErrors"].as_array().is_some_and(|errors| !errors.is_empty()) => {
                Some("Resolve the blocking errors and check again before importing.")
            }
            _ => None,
        }
    }

    fn show(&mut self, app: &mut LightcraftApp, ui: &mut egui::Ui, request: Value, ready: bool) {
        let tr = crate::i18n::tr;
        let revision = destination_revision(app, &request);
        if self.request != request || self.revision != revision {
            // A check still running is dropped with its result and cancels itself.
            *self = Self::default();
        }
        if !measuring(ui) && self.request == request && self.result.get().is_none() && app.lightroom.is_none() {
            let _ = self.result.set(json!({"cancelled": true}));
        }
        let running = self.request == request && self.result.get().is_none();
        let label = if running { tr("Cancel Check") } else { tr("Check before import") };
        let button = Button::new(label.to_owned()).id_salt("lightroomCheck").enabled(running || (ready && app.lightroom.is_none())).show(ui);
        register(ui, "button:lightroomCheck", &button.response);
        if !measuring(ui) && ui.is_enabled() && button.clicked() {
            if running {
                crate::lightroom_import::cancel_dialog_inspection(app, &self.result);
            } else {
                let result =
                    start_check(app, &request).unwrap_or_else(|error| std::sync::Arc::new(std::sync::OnceLock::from(json!({"error": error}))));
                *self = Self { request, result, details: None, revision };
            }
        }
        if self.request.is_null() {
            return;
        }
        let Some(result) = self.result.get() else {
            crate::widgets::announce_live(&ui.label(tr("Checking before import…")));
            return;
        };
        if result["cancelled"] == true {
            crate::widgets::announce_live(&ui.label(tr("Check before import cancelled.")));
            return;
        }
        let report = &result["migrationPreview"];
        let (Some(additions), Some(existing)) = (report["additions"].as_u64(), report["existing"].as_u64()) else {
            let error = result["error"].as_str().unwrap_or_else(|| tr("The check before import did not return a report."));
            crate::widgets::announce_live(&ui.add(egui::Label::new(error).wrap()));
            return;
        };
        let warnings = report["warnings"].as_array().map_or(0, Vec::len);
        let errors = report["blockingErrors"].as_array().map_or(0, Vec::len);
        let summary = crate::i18n::tr_format!(
            "Expected photo records: {additions} additions, {existing} already in the library. Warnings: {warnings}. Blocking errors: {errors}.",
            additions = additions,
            existing = existing,
            warnings = warnings,
            errors = errors
        );
        crate::widgets::announce_live(&ui.add(egui::Label::new(summary).wrap()));
        let details = self.details.get_or_insert_with(|| report_details(report).into());
        if !details.is_empty() {
            let label = tr("Check details");
            ui.label(label);
            let mut text: &str = details;
            let shown = ui.add(
                egui::TextEdit::multiline(&mut text)
                    .id_salt("lightroomCheckDetails")
                    .desired_width(f32::INFINITY)
                    .desired_rows(1)
                    .cursor_at_end(false),
            );
            let shown = crate::widgets::named(shown, label);
            register(ui, "field:lightroomCheckDetails", &shown);
        }
    }
}

fn report_details(report: &Value) -> String {
    let mut details = String::new();
    for (key, title) in [("blockingErrors", "Blocking errors"), ("warnings", "Warnings")] {
        let Some(messages) = report[key].as_array().filter(|messages| !messages.is_empty()) else { continue };
        details.push_str(crate::i18n::tr(title));
        details.push('\n');
        for message in messages.iter().filter_map(Value::as_str) {
            details.push_str(message);
            details.push('\n');
        }
    }
    details
}

fn start_check(app: &mut LightcraftApp, selection: &Value) -> Result<crate::lightroom_import::InspectionResult, String> {
    let req = Request::parse(selection)?;
    let path = selection["path"].as_str().ok_or("missing catalog path")?;
    let mut params = req.import_params(path);
    params["migrationPreview"] = json!(true);
    if req.into == Some(Destination::New) {
        let (location, name) = new_library_details(app, path, &req)?;
        let destination = crate::panels::settings::new_library_target(&location, &name)?;
        params["into"] = json!("new");
        params["destination"] = json!(destination);
    }
    crate::lightroom_import::inspect_for_dialog(app, params)
}

pub(crate) fn check_blocks_confirm(app: &LightcraftApp, dialog: &Dialog) -> bool {
    let Dialog::LightroomDestination { catalog, new_library, name, location, file_types, migration_check, then, .. } = dialog else { return false };
    let request = selection(catalog, *new_library, name, location, file_types);
    then.is_empty() && migration_check.import_block(&request, destination_revision(app, &request)).is_some()
}

/// The window's confirm button: import as chosen. "Don't ask again" is kept once a merge has
/// started (it only applies to merging). Another library opened while the window was up (by an
/// agent, the control channel) makes the window stale for both choices: nothing is merged into
/// it, and no new library is made from defaults that described the library it replaced.
pub fn confirm(app: &mut LightcraftApp, dialog: &Dialog) -> Result<Value, String> {
    let Dialog::LightroomDestination { catalog, new_library, name, location, dont_ask, file_types, migration_check, generation, then, .. } = dialog
    else {
        return Err("not the Lightroom catalog destination window".into());
    };
    if *generation != app.session.library_generation() {
        return Err(crate::i18n::tr("Another library was opened since this window appeared: nothing was imported").to_string());
    }
    let mut p = selection(catalog, *new_library, name, location, file_types);
    if file_types.loading {
        return Err(crate::i18n::tr("Wait for the file types to load.").to_owned());
    }
    if let Some(why) = &file_types.error {
        return Err(why.clone());
    }
    if file_types.selected.as_ref().is_some_and(FileTypes::is_empty) {
        return Err(crate::i18n::tr("Select at least one file type.").to_owned());
    }
    if then.is_empty()
        && let Some(reason) = migration_check.import_block(&p, destination_revision(app, &p))
    {
        return Err(crate::i18n::tr(reason).to_owned());
    }
    // several catalogs chosen: the others follow this one
    if !then.is_empty() {
        p["paths"] = json!(std::iter::once(catalog.clone()).chain(then.iter().cloned()).collect::<Vec<_>>());
    }
    let r = app.run("file.importLightroom", p)?;
    if *new_library && let Some(task) = &mut app.lightroom {
        task.keep_destination(dialog);
    }
    if !*new_library && *dont_ask {
        app.ui.settings.lightroom_import = LightroomImport::AlwaysMerge;
    }
    Ok(r)
}

/// After a failed confirm the window stays open to be corrected (a folder that isn't empty, a
/// name a folder can't have), unless the library it named has gone.
pub fn keeps_open_on_error(app: &LightcraftApp, dialog: &Dialog) -> bool {
    matches!(dialog, Dialog::LightroomDestination { generation, .. } if *generation == app.session.library_generation())
}

/// The confirm button's label.
pub fn ok_label(dialog: &Dialog) -> &'static str {
    match dialog {
        Dialog::LightroomDestination { new_library: true, .. } => "Create Library and Import",
        _ => "Import",
    }
}

fn measuring(ui: &egui::Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

/// Register only actual mounted SDK controls, never speculative measurement hits.
fn register(ui: &egui::Ui, id: &str, response: &egui::Response) {
    if !measuring(ui) {
        crate::widgets::register_response(id, response.rect, response);
    }
}

/// Native caption rows have already spent their width; mount fields in their real remainder.
fn text(ui: &mut egui::Ui, id: &str, label: &str, value: &mut String, width: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width.max(1.0), 24.0), egui::Sense::hover());
    let shown = TextField::new(label.to_owned(), Bind::bound(value)).id_salt(id).limit(None).submits().show_at(ui, rect);
    register(ui, id, &shown.response);
}

/// The window's body: the two choices, the new library's name and location, and "Don't ask again".
pub fn body(app: &mut LightcraftApp, ui: &mut egui::Ui, dialog: &mut Dialog) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let Dialog::LightroomDestination {
        catalog,
        library,
        photos,
        new_library,
        name,
        location,
        dont_ask,
        file_types,
        migration_check,
        then,
        generation,
    } = dialog
    else {
        return;
    };
    let t = crate::theme::Tokens::get(ui.ctx());
    let tr = crate::i18n::tr;
    let file = Path::new(catalog.as_str()).file_name().map_or_else(|| catalog.clone(), |n| n.to_string_lossy().into_owned());
    let question = crate::i18n::tr_format!("Where should the Lightroom catalog “{catalog}” go?", catalog = file);
    ui.label(&question);
    ui.label(egui::RichText::new(catalog.as_str()).color(t.text_dim));
    ui.add_space(gap.row);
    let n = *photos;
    let merge = crate::i18n::tr_format!(
        "Merge into the open library “{library}” ({count} photo{})",
        if n == 1 { "" } else { "s" },
        library = library,
        count = n
    );
    let indent = ui.spacing().icon_width + ui.spacing().icon_spacing;
    let note = |ui: &mut egui::Ui, text: &str| {
        ui.horizontal(|ui| {
            ui.add_space(indent);
            ui.add(egui::Label::new(egui::RichText::new(text).color(t.text_dim)).wrap());
        });
    };
    let choices = |ui: &mut egui::Ui, _: &mut craft::ui::contract::BodyCx<'_>| {
        let open = Radio::new(false).id_salt("lightroomDestination-open").label(merge.clone()).show(ui);
        register(ui, "radio:lightroomDestination-open", &open);
        note(
            ui,
            if n == 0 {
                tr("The library is empty: the catalog's photos, collections and edits become its first.")
            } else {
                tr("The catalog's photos, collections and edits join the ones already in this library.")
            },
        );
        let new = Radio::new(true).id_salt("lightroomDestination-new").label(tr("Create a new library").to_owned()).show(ui);
        register(ui, "radio:lightroomDestination-new", &new);
    };
    // The legacy dialog owns the outer row. Measure in its actual width, not the enclosing SDK column.
    let width = ui.available_width().max(1.0);
    let mut measuring_value = *new_library;
    let child = ui.new_child(
        egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(ui.cursor().min, egui::vec2(width, f32::INFINITY))).sizing_pass().invisible(),
    );
    let size = RadioGroup::new(question.clone(), Bind::bound(&mut measuring_value)).id_salt("lightroomDestination").measure_in(
        &child,
        Proposal::Width(width),
        choices,
    );
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, size.y.max(24.0)), egui::Sense::hover());
    RadioGroup::new(question.clone(), Bind::bound(new_library)).id_salt("lightroomDestination").show_at(ui, rect, choices);
    ui.add_enabled_ui(*new_library, |ui| {
        // a field's caption, left-aligned in a column as wide as the longer one (in any language)
        let font = egui::TextStyle::Body.resolve(ui.style());
        let caption_w = [tr("Library name"), tr("Location")]
            .iter()
            .map(|c| ui.painter().layout_no_wrap(c.to_string(), font.clone(), t.text_label).size().x)
            .fold(60.0_f32, f32::max)
            + 8.0;
        let caption = |ui: &mut egui::Ui, text: &str| {
            ui.allocate_ui_with_layout(egui::vec2(caption_w, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_min_width(caption_w);
                ui.label(egui::RichText::new(text).color(t.text_label));
            });
        };
        ui.horizontal(|ui| {
            ui.add_space(indent);
            caption(ui, tr("Library name"));
            text(ui, "field:lightroomLibraryName", tr("Library name"), name, ui.available_width().max(120.0));
        });
        ui.horizontal(|ui| {
            ui.add_space(indent);
            caption(ui, tr("Location"));
            let choose = app.services.pick_folder.is_some();
            let mut button = Button::new(tr("Choose…").to_owned()).id_salt("lightroomLibraryChoose");
            let button_w = if choose { button.measure_in(ui, Proposal::Ideal).x.max(80.0) + ui.spacing().item_spacing.x } else { 0.0 };
            text(ui, "field:lightroomLibraryLocation", tr("Location"), location, (ui.available_width() - button_w).max(120.0));
            if choose {
                let shown = button.show(ui);
                register(ui, "button:lightroomLibraryChoose", &shown.response);
                if !measuring(ui)
                    && shown.clicked()
                    && let Some(pick) = app.services.pick_folder.as_mut()
                    && let Some(d) = pick()
                {
                    *location = d;
                }
            }
        });
        note(ui, tr("LightCraft opens the new library, then imports the catalog into it. Its folder must be new or empty."));
    });
    ui.add_space(gap.row);
    // (it only speaks of merging: unticked and greyed out while a new library is chosen)
    if then.is_empty() {
        file_types.show(app, ui, catalog);
    } else {
        ui.label(tr("Choose one catalog at a time to filter by file type."));
    }
    let mut ticked = *dont_ask && !*new_library;
    let c = Checkbox::new(Bind::bound(&mut ticked))
        .id_salt("lightroomDontAsk")
        .label(tr("Don't ask again (always merge into the open library)").to_owned())
        .enabled(!*new_library)
        .show(ui);
    register(ui, "check:lightroomDontAsk", &c.response);
    if !*new_library {
        *dont_ask = ticked;
    }
    ui.label(
        egui::RichText::new(tr("To be asked again: Settings → General → When importing a Lightroom catalog."))
            .font(Tokens::role(ui, TypeRole::Caption))
            .color(t.text_dim),
    );
    ui.add_space(gap.row);
    if then.is_empty() {
        let request = selection(catalog, *new_library, name, location, file_types);
        let ready = *generation == app.session.library_generation()
            && !file_types.loading
            && file_types.error.is_none()
            && file_types.selected.as_ref().is_none_or(|types| !types.is_empty());
        migration_check.show(app, ui, request, ready);
    } else {
        ui.label(tr("Choose one catalog at a time to check before importing."));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelling_a_file_type_count_keeps_the_current_import_choice() {
        let cancelled = json!({"path": "Travel.lrcat", "cancelled": true});
        for selected in [None, Some(FileTypes::from(["dng".into()]))] {
            let mut picker = FileTypePicker { selected: selected.clone(), ..Default::default() };
            picker.finish(Some(&cancelled), "Travel.lrcat").expect("cancelling the optional count must not block Import");
            assert_eq!(picker.selected, selected, "the current choice must not be widened");
        }
    }

    #[test]
    fn migration_details_include_every_affected_record() {
        let warnings: Vec<_> = (1..=12).map(|id| format!("Image {id}: missing original")).collect();
        let blocking = "Collection 13: missing parent";
        let details = report_details(&json!({"warnings": warnings, "blockingErrors": [blocking]}));
        assert!(details.lines().any(|line| line == blocking));
        for warning in warnings {
            assert!(details.lines().any(|line| line == warning));
        }
    }

    /// Every combination of the setting, an empty or full library on disk or in memory, and `into`.
    #[test]
    fn the_setting_the_library_and_into_decide() {
        use Destination::{New, Open};
        use LightroomImport::{AlwaysMerge, Ask};
        for setting in [Ask, AlwaysMerge] {
            for on_disk in [true, false] {
                for photos in [0, 5] {
                    // `into` always wins: the control channel acts without asking
                    assert_eq!(decide(setting, on_disk, photos, Some(Open)), Plan::Merge);
                    assert_eq!(decide(setting, on_disk, photos, Some(New)), Plan::NewLibrary);
                }
            }
        }
        // without it: ask, opening on Merge for an empty library and on a new library for a full one
        assert_eq!(decide(Ask, true, 0, None), Plan::Ask { new_library: false });
        assert_eq!(decide(Ask, true, 5, None), Plan::Ask { new_library: true });
        // "Always merge" doesn't ask
        assert_eq!(decide(AlwaysMerge, true, 0, None), Plan::Merge);
        assert_eq!(decide(AlwaysMerge, true, 5, None), Plan::Merge);
        // a library in memory has no folder to put a new one next to: it merges, as before
        assert_eq!(decide(Ask, false, 0, None), Plan::Merge);
        assert_eq!(decide(Ask, false, 5, None), Plan::Merge);
    }

    /// `into`, `name` and `location` are read, and a wrong one is an error naming the command.
    #[test]
    fn params_are_checked_before_anything_happens() {
        assert_eq!(Request::parse(&json!({})).unwrap(), Request::default());
        assert_eq!(Request::parse(&json!({"into": null})).unwrap(), Request::default());
        let r = Request::parse(&json!({"into": "new", "name": "Travel", "location": "/photos"})).unwrap();
        assert_eq!(r, Request { into: Some(Destination::New), name: Some("Travel".into()), location: Some("/photos".into()), file_types: None });
        assert_eq!(Request::parse(&json!({"into": "open"})).unwrap().into, Some(Destination::Open));
        for bad in [json!({"into": "elsewhere"}), json!({"into": 1}), json!({"name": 3}), json!({"location": ["a"]})] {
            let err = Request::parse(&bad).unwrap_err();
            assert!(err.starts_with("file.importLightroom:"), "{err}");
        }
    }

    /// The catalog's file name, or the next free one in the location.
    #[test]
    fn the_new_library_is_named_after_the_catalog() {
        assert_eq!(default_name(Path::new("/x/Travel.lrcat"), None), "Travel");
        assert_eq!(default_name(Path::new("/x/Lightroom Catalog-v13-3.lrcat"), None), "Lightroom Catalog-v13-3");
        assert_eq!(default_name(Path::new("/x/Backups/2026-10-22 1200/Travel.zip"), None), "Travel");
        // nothing to name it after
        assert_eq!(default_name(Path::new(""), None), "Lightroom Catalog");
        // a name taken in the location: the next free one
        let dir = std::env::temp_dir().join(format!("lc-ui-lrdest-name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Travel")).unwrap();
        assert_eq!(default_name(Path::new("/x/Travel.lrcat"), Some(&dir)), "Travel 2");
        assert_eq!(default_name(Path::new("/x/Family.lrcat"), Some(&dir)), "Family");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
#[path = "lightroom_destination_wave110_tests.rs"]
mod lightroom_destination_wave110_tests;
