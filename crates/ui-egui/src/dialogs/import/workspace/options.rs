//! What the import does with the photos, in sections that fold: how files are handled, their names, what is applied to
//! them and where they go.

use craft::theme::TypeRole;
use egui::{pos2, vec2};

use super::super::body::{album_row, applied_rows, backup_row, example_destination, field, folder_rows, recipe_section, rename_rows, trashed_row};
use super::super::{ImportDialog, controls};
use super::{grid, source};
use crate::LightcraftApp;
use crate::i18n::tr;
use crate::theme::Tokens;

const PAD: f32 = 12.0;

pub(super) fn panel(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog) {
    egui::ScrollArea::vertical().id_salt("import-ws-options").auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        section(app, ui, d, "importHandling", "Files", handling);
        if d.copy {
            section(app, ui, d, "importNaming", "File Names", |app, ui, d| {
                name_choice(ui, d);
                rename_rows(app, ui, d);
                if d.rename.contains("{seq") {
                    start_number(ui, d);
                }
                example_name(app, ui, d);
            });
        }
        section(app, ui, d, "importApply", "Apply to the Photos", |app, ui, d| {
            applied_rows(app, ui, d);
            recipe_section(app, ui, d);
        });
        if d.copy {
            section(app, ui, d, "importDestination", "Destination", destination);
        }
    });
}

/// A folding section: its heading, and `rows` under it while it is open.
fn section(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    d: &mut ImportDialog,
    id: &str,
    title: &str,
    rows: impl FnOnce(&mut LightcraftApp, &mut egui::Ui, &mut ImportDialog),
) {
    let open = !app.ui.import_folded.iter().any(|f| f == id);
    let (header, _) = crate::widgets::section_header(ui, id, title, open, None, false);
    if header.clicked() {
        app.ui.import_folded.retain(|f| f != id);
        if open {
            app.ui.import_folded.push(id.to_owned());
        }
    }
    if open {
        egui::Frame::NONE.inner_margin(egui::Margin { left: PAD as i8, right: PAD as i8 + 4, top: 0, bottom: 8 }).show(ui, |ui| {
            rows(app, ui, d);
        });
    }
    crate::widgets::divider(ui);
}

fn handling(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog) {
    if d.copy {
        backup_row(app, ui, d);
    }
    trashed_row(ui, d);
    album_row(app, ui, d);
}

/// Ready-made ways to name the copies; the field under it holds the chosen one's template, to be changed at will.
fn name_choice(ui: &mut egui::Ui, d: &mut ImportDialog) {
    const NAMES: &[(&str, &str)] = &[
        ("", "Keep the file names"),
        ("{date:%Y-%m-%d}_{name}", "Date and file name"),
        ("{date:%Y%m%d}_{seq:4}", "Date and number"),
        ("{event}_{seq:3}", "Event name and number"),
        ("{event}_{num}", "Event name and original number"),
    ];
    let now = d.rename.trim();
    let mut names = NAMES.to_vec();
    if !NAMES.iter().any(|(template, _)| *template == now) {
        names.push((now, "Custom"));
    }
    let mut picked = None;
    field(ui, "Names", |ui| picked = controls::select(ui, "importNames", "Name the copies", now, &names, true));
    if let Some(template) = picked {
        d.rename = template;
    }
}

fn start_number(ui: &mut egui::Ui, d: &mut ImportDialog) {
    use craft::ui::contract::{Bind, Props as _, Show as _};
    field(ui, "Start number", |ui| {
        let mut n = Some(d.rename_start.max(1) as f64);
        let (_, rect) = ui.allocate_space(vec2(80.0, 24.0));
        let shown = craft::ui::text::NumberField::new(tr("Start number").to_owned(), Bind::bound(&mut n))
            .id_salt("import-rename-start")
            .range(1.0..=999_999.0)
            .step(1.0)
            .commit_decimals(0)
            .fixed_decimals(0)
            .show_at(ui, rect);
        crate::widgets::register_response("field:importRenameStart", rect, &shown.response);
        controls::blur_on_return(ui, &shown.response);
        if let Some(n) = n.filter(|n| n.is_finite()) {
            d.rename_start = n.clamp(1.0, 999_999.0) as usize;
        }
    });
}

fn example_name(app: &LightcraftApp, ui: &mut egui::Ui, d: &ImportDialog) {
    let Some(example) = example_destination(app, d) else { return };
    let name = source::folder_name(&example);
    let t = Tokens::get(ui.ctx());
    let r = ui.label(egui::RichText::new(crate::i18n::tr_format!("Example: {example}", example = name)).color(t.text_dim));
    controls::register(ui, "label:importExample", r.rect);
}

/// Where the copies go, in a line.
pub(super) fn destination_name(app: &LightcraftApp, d: &ImportDialog) -> String {
    d.destination_root(app).unwrap_or_else(|| tr("Library Originals").to_owned())
}

fn destination(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog) {
    let t = Tokens::get(ui.ctx());
    let body = Tokens::role(ui, TypeRole::Body);
    let (_, line) = ui.allocate_space(vec2(ui.available_width(), 20.0));
    let measure = |s: &str| ui.painter().layout_no_wrap(s.to_owned(), body.clone(), t.text).size().x;
    let full = destination_name(app, d);
    let shown = crate::widgets::elide_head(&full, line.width(), measure);
    ui.painter().text(pos2(line.left(), line.center().y), egui::Align2::LEFT_CENTER, shown, body.clone(), t.text);
    controls::register(ui, "label:importDestination", line);
    ui.horizontal(|ui| {
        if app.services.pick_folder.is_some()
            && controls::button(ui, "importDest", "Choose…", false).clicked()
            && let Some(f) = app.services.pick_folder.as_mut().and_then(|f| f())
        {
            d.destination = f;
        }
        if !d.destination.is_empty()
            && controls::button(ui, "importDestReset", "Library", false).on_hover_text(tr("Back to the library's own folder")).clicked()
        {
            d.destination.clear();
        }
    });
    field(ui, "Subfolder", |ui| {
        controls::text(ui, "field:importSubfolder", "Subfolder", &mut d.subfolder, "none", f32::INFINITY);
    });
    folder_rows(ui, d);
    created(app, ui, d, &full);
    ui.add_space(4.0);
    ui.label(egui::RichText::new(tr("Or choose a folder:")).color(t.text_dim).small());
    let chosen = [d.destination.clone()];
    if let Some(path) = source::tree(ui, "importDestFolder", &chosen) {
        d.destination = path;
    }
}

/// The folders this import fills, with how many photos go to each and which of them it makes.
fn created(app: &LightcraftApp, ui: &mut egui::Ui, d: &ImportDialog, root: &str) {
    const SHOWN: usize = 12;
    let folders = grid::folders(app, ui, d);
    let counts = filled(d, &folders);
    if counts.is_empty() || (counts.len() == 1 && counts.contains_key("")) {
        return;
    }
    let t = Tokens::get(ui.ctx());
    for (folder, n) in counts.iter().take(SHOWN) {
        let path = std::path::Path::new(root).join(folder).to_string_lossy().into_owned();
        let there = crate::panels::left::fs_cached(ui, "import-folder-there", &path, 4.0, |p| std::path::Path::new(p).is_dir()).unwrap_or(true);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(*folder).color(t.text_label));
            ui.label(egui::RichText::new(n.to_string()).color(t.text_dim));
            if !there {
                ui.label(egui::RichText::new(tr("new folder")).color(t.text_dim).italics().small());
            }
        });
    }
    if counts.len() > SHOWN {
        let more = counts.len().saturating_sub(SHOWN);
        ui.label(egui::RichText::new(crate::i18n::tr_format!("and {n} more folders", n = more)).color(t.text_dim).small());
    }
}

/// How many of the photos to import each of `folders` (the destination folder of each candidate) receives. A photo
/// restored from Recently Deleted keeps its file where it is: it fills none.
pub(super) fn filled<'a>(d: &ImportDialog, folders: &'a [String]) -> std::collections::BTreeMap<&'a str, usize> {
    let mut counts: std::collections::BTreeMap<&str, usize> = Default::default();
    for (i, folder) in folders.iter().enumerate() {
        if d.importable(i) && d.checked.get(i).copied().unwrap_or(false) && !d.restores(i) {
            *counts.entry(folder.as_str()).or_default() += 1;
        }
    }
    counts
}
