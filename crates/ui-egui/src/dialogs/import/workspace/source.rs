//! Where the photos come from: the connected cards and cameras, the folders imported from lately and the computer's
//! folders as a tree. A click scans the folder; Ctrl- or ⌘-click adds it to the ones already chosen.

use std::collections::BTreeSet;

use craft::theme::TypeRole;
use egui::{Rect, pos2, vec2};
use serde_json::json;

use super::super::{ImportDialog, controls};
use crate::LightcraftApp;
use crate::i18n::tr;
use crate::icons::Icon;
use crate::panels::detail::host::{Target, target};
use crate::theme::Tokens;

const ROW: f32 = 24.0;
/// Folders listed under one folder at most: a tree is no way through more.
const MOST: usize = 2000;
/// How often (seconds) an open folder is listed again.
const LIST_EVERY: f64 = 4.0;

pub(super) fn panel(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog) {
    let mut chosen: Option<(String, bool)> = None;
    egui::ScrollArea::vertical().id_salt("import-ws-sources").auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let devices = super::devices();
        heading(ui, "Cards and Cameras");
        if devices.is_empty() {
            note(ui, "No card connected");
        }
        for device in &devices {
            let on = d.sources.iter().any(|s| on_device(std::path::Path::new(s), device));
            let id = format!("importDevice:{}", device.camera.as_ref().unwrap_or(&device.root));
            let tip = if device.camera.is_some() { &device.name } else { &device.path };
            let clicked = row(ui, Row { id: &id, depth: 0, open: None, icon: Icon::Photos, name: &device.name, on, tip }).name;
            if clicked && device.camera.is_some() {
                // (it has no folder to scan: its new photos are fetched, and the screen shows them when they are here)
                report(app, ui, |app| app.run("file.addFromDevice", crate::camera_import::device_params(device)).map(|_| ()));
            } else if clicked {
                chosen = Some((device.path.clone(), extend(ui)));
            }
        }
        if !app.ui.import_recent.is_empty() {
            heading(ui, "Recent");
            for path in &app.ui.import_recent {
                let name = folder_name(path);
                let (id, on) = (format!("importRecent:{path}"), d.sources.contains(path));
                if row(ui, Row { id: &id, depth: 0, open: None, icon: Icon::Clock, name: &name, on, tip: path }).name {
                    chosen = Some((path.clone(), extend(ui)));
                }
            }
        }
        heading(ui, "Folders");
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            let mut deep = d.subfolders != Some(false);
            controls::check(ui, "check:importSubfolders", "Include subfolders", &mut deep);
            if deep != (d.subfolders != Some(false)) {
                // (a refused scan leaves the box as the photos listed were read)
                let before = d.subfolders.replace(deep);
                let sources = d.sources.clone();
                if !report(app, ui, |app| super::choose(app, d, sources)) {
                    d.subfolders = before;
                }
            }
        });
        ui.add_space(4.0);
        if let Some(path) = tree(ui, "importFolder", &d.sources) {
            chosen = Some((path, extend(ui)));
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            for (id, label, command, params) in [
                ("importChooseFolder", "Folder…", "file.addFolder", json!({(crate::pick::REVIEW_PICK): true})),
                ("importChooseFiles", "Files…", "file.addPhotos", json!({"pick": true, (crate::pick::REVIEW_PICK): true})),
            ] {
                if controls::button(ui, id, label, false).clicked() {
                    report(app, ui, |app| app.run(command, params).map(|_| ()));
                }
            }
        });
    });
    if let Some((path, add)) = chosen {
        let mut sources = if add { d.sources.clone() } else { Vec::new() };
        let had = sources.contains(&path);
        sources.retain(|s| *s != path);
        if !had {
            sources.push(path);
        }
        report(app, ui, |app| super::choose(app, d, sources));
    }
}

/// Whether `path` is on `device`. A camera that isn't a disk has no folder, so nothing is.
pub(super) fn on_device(path: &std::path::Path, device: &lightcraft_engine::devices::Device) -> bool {
    device.camera.is_none() && path.starts_with(&device.root)
}

/// Run `run`, saying why it was refused when it was; `false` then.
fn report(app: &mut LightcraftApp, ui: &egui::Ui, run: impl FnOnce(&mut LightcraftApp) -> Result<(), String>) -> bool {
    let r = run(app);
    if let Err(e) = &r {
        app.toast_error(ui.ctx(), e.clone());
    }
    r.is_ok()
}

/// Whether the click adds to the chosen folders instead of replacing them.
fn extend(ui: &egui::Ui) -> bool {
    ui.input(|i| i.modifiers.command)
}

fn heading(ui: &mut egui::Ui, text: &str) {
    ui.add_space(8.0);
    let t = Tokens::get(ui.ctx());
    ui.horizontal(|ui| {
        ui.add_space(12.0);
        ui.label(egui::RichText::new(tr(text)).font(Tokens::role(ui, TypeRole::Label)).color(t.text_dim));
    });
    ui.add_space(4.0);
}

fn note(ui: &mut egui::Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    ui.horizontal(|ui| {
        ui.add_space(12.0);
        ui.label(egui::RichText::new(tr(text)).small().color(t.text_dim));
    });
}

pub(super) fn folder_name(path: &str) -> String {
    std::path::Path::new(path).file_name().map_or_else(|| path.to_owned(), |n| n.to_string_lossy().into_owned())
}

/// What was clicked in a row: its name, or the arrow that opens the folder.
struct Clicked {
    name: bool,
    arrow: bool,
}

/// One row of the source list: `open` for a folder that can be opened, `on` when it is chosen.
struct Row<'a> {
    id: &'a str,
    depth: usize,
    open: Option<bool>,
    icon: Icon,
    name: &'a str,
    on: bool,
    tip: &'a str,
}

fn row(ui: &mut egui::Ui, row: Row<'_>) -> Clicked {
    let Row { id, depth, open, icon, name, on, tip } = row;
    let t = Tokens::get(ui.ctx());
    let (_, r) = ui.allocate_space(vec2(ui.available_width(), ROW));
    if !ui.is_rect_visible(r) {
        return Clicked { name: false, arrow: false };
    }
    let out = target(ui, ("import-source-row", id), r, Target::new(name).tooltip(tip).selected(on).list_item());
    crate::widgets::register_response(id, r, &out.response);
    let p = ui.painter();
    if on {
        p.rect_filled(r, 0.0, t.pressed);
    } else if out.hovered() {
        p.rect_filled(r, 0.0, t.hover);
    }
    let x = r.left() + 8.0 + 12.0 * depth as f32;
    let arrow = Rect::from_center_size(pos2(x + 8.0, r.center().y), vec2(16.0, ROW));
    let mut toggled = false;
    if let Some(open) = open {
        // (a Tab stop of its own: the keyboard opens and closes the folder with it too)
        let hit = target(ui, ("import-source-arrow", id), arrow, Target::new(tr(if open { "Collapse" } else { "Expand" })));
        crate::widgets::register_response(format!("{id}:arrow"), arrow, &hit.response);
        toggled = hit.clicked();
        let chevron = if open { Icon::ChevronDown } else { Icon::ChevronRight };
        crate::icons::paint(ui.painter(), Rect::from_center_size(arrow.center(), vec2(12.0, 12.0)), chevron, t.text_label);
    }
    let glyph = Rect::from_center_size(pos2(x + 25.0, r.center().y), vec2(14.0, 14.0));
    crate::icons::paint(ui.painter(), glyph, icon, if on { t.text } else { t.icon });
    let colour = if on { t.text } else { t.text_label };
    let text = crate::widgets::one_line(ui.painter(), name, Tokens::role(ui, TypeRole::Body), colour, r.right() - x - 42.0);
    ui.painter().galley(pos2(x + 37.0, r.center().y - text.size().y / 2.0), text, colour);
    Clicked { name: out.clicked() && !toggled, arrow: toggled }
}

/// The folders found in one, as (name, path).
#[derive(Clone, Default)]
pub(super) struct Listing {
    pub folders: Vec<(String, String)>,
    /// The folder, or some of it, could not be read.
    pub unreadable: bool,
}

/// The folders in `path` a photo could be in: not the hidden ones, in name order.
pub(super) fn folders_in(path: &str) -> Listing {
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(e) => {
            log::warn!("import: can't list {path}: {e}");
            return Listing { folders: Vec::new(), unreadable: true };
        }
    };
    let mut unreadable = false;
    let mut folders: Vec<(String, String)> = entries
        .filter_map(|e| {
            unreadable |= e.is_err();
            e.ok()
        })
        .filter(|e| !lightcraft_engine::walk::is_hidden_entry(e) && e.path().is_dir())
        .take(MOST)
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path().to_string_lossy().into_owned()))
        .collect();
    folders.sort_by(|a, b| lightcraft_engine::cmd::mask_effects::natural_cmp(&a.0, &b.0));
    Listing { folders, unreadable }
}

/// The disks and shares mounted beside the system's own disk, by name.
fn volumes(_: &str) -> Vec<(String, String)> {
    let user = std::env::var("USER").unwrap_or_default();
    let parents = if cfg!(target_os = "macos") {
        vec!["/Volumes".to_owned()]
    } else if cfg!(windows) {
        return (b'C'..=b'Z').map(|c| format!("{}:\\", c as char)).filter(|p| std::path::Path::new(p).is_dir()).map(|p| (p.clone(), p)).collect();
    } else {
        vec![format!("/run/media/{user}"), format!("/media/{user}"), "/mnt".to_owned()]
    };
    // (most systems have only some of these)
    parents.iter().filter(|p| std::path::Path::new(p).is_dir()).flat_map(|p| folders_in(p).folders).collect()
}

/// The computer's folders: the home folder, its pictures, the other disks, and everything. Returns the one clicked.
/// `id` tells the source tree and the destination tree apart, also in their automation names (`{id}:{path}`).
pub(super) fn tree(ui: &mut egui::Ui, id: &'static str, chosen: &[String]) -> Option<String> {
    let open_id = egui::Id::unique((id, "open-folders"));
    let before = ui.ctx().data(|m| m.get_temp::<BTreeSet<String>>(open_id)).unwrap_or_default();
    let mut tree = Tree { id, chosen, open: before.clone(), clicked: None };
    let mut roots: Vec<(String, String)> = Vec::new();
    if let Some(home) = lightcraft_engine::library::home_folder().map(|h| h.to_string_lossy().into_owned()) {
        roots.push((tr("Home").to_owned(), home));
    }
    roots.extend(crate::panels::left::fs_cached(ui, "import-volumes", "", LIST_EVERY, volumes).unwrap_or_default());
    if !cfg!(windows) {
        roots.push((tr("Computer").to_owned(), "/".to_owned()));
    }
    for (name, path) in roots {
        tree.node(ui, 0, &name, &path);
    }
    if tree.open != before {
        ui.ctx().data_mut(|m| m.insert_temp(open_id, tree.open));
    }
    tree.clicked
}

/// A folder tree being drawn: what is chosen and open in it, and the folder clicked.
struct Tree<'a> {
    id: &'static str,
    chosen: &'a [String],
    open: BTreeSet<String>,
    clicked: Option<String>,
}

impl Tree<'_> {
    fn node(&mut self, ui: &mut egui::Ui, depth: usize, name: &str, path: &str) {
        let is_open = self.open.contains(path);
        let id = format!("{}:{path}", self.id);
        let on = self.chosen.iter().any(|c| c == path);
        let hit = row(ui, Row { id: &id, depth, open: Some(is_open), icon: Icon::Folder, name, on, tip: path });
        if hit.name {
            self.clicked = Some(path.to_owned());
        }
        if hit.arrow {
            if is_open {
                self.open.remove(path)
            } else {
                self.open.insert(path.to_owned())
            };
        }
        if !is_open {
            return;
        }
        match crate::panels::left::fs_cached(ui, "import-tree", path, LIST_EVERY, folders_in) {
            None => note(ui, "Reading…"),
            Some(listing) => {
                if listing.unreadable {
                    note(ui, "This folder can't be read completely");
                }
                for (name, path) in listing.folders {
                    self.node(ui, depth.saturating_add(1), &name, &path);
                }
            }
        }
    }
}
