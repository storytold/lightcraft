//! The Print dialog (File ▸ Print…): settings on the left, the pages drawn to scale on the right.
//!
//! Every change goes through a `print.*` command ([`lightcraft_engine::cmd`]); this file only draws
//! the session's print ([`lightcraft_engine::Session::print`]) and turns pointer input into
//! commands: dragging a cell is `print.cell.move`, its corner handle `print.cell.resize`, with
//! the guides' snapping done by the command. Widgets register under `print:*`, `button:print*`
//! and `drag:print*` ids for the control channel and the headless tests.
use std::ops::RangeInclusive;

use craft::theme::TypeRole;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Entry, Props as _, Show as _};
use craft::ui::pickers::Select;
use craft::ui::text::NumberField;

use egui::{Align2, Color32, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_engine::export::ExportOptions;
use lightcraft_engine::print::compose::{self, place};
use lightcraft_engine::print::layout::{self, Snap, Style, Unit};
use lightcraft_engine::print::template::{DEFAULT_FOLDER, PrintSettings};
use lightcraft_engine::print::{JPEG_QUALITY, PrintOutput};
use lightcraft_engine::print_color::{ManagedSpace, PrintColorSettings, PrintIntent, PrintMedia, PrintProfile, PrintSharpen};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::theme::Tokens;
use crate::widgets::{register, text_button};

/// Width of the settings column.
const SETTINGS_W: f32 = 290.0;
/// Handle for resizing the selected cell, screen points.
const HANDLE: f32 = 12.0;
/// Snap distance while dragging, screen points.
const SNAP_PX: f32 = 8.0;
/// Cell sizes offered as buttons, inches (width, height).
const CELL_SIZES: &[(f64, f64)] = &[(2.0, 2.0), (2.5, 3.5), (3.5, 5.0), (4.0, 5.0), (4.0, 6.0), (5.0, 7.0), (8.0, 10.0), (3.0, 3.0)];

/// A drag of a cell in progress: the cell's rectangle when it began and how far the pointer went.
#[derive(Clone, Debug)]
pub struct Drag {
    cell: u32,
    origin: layout::Rect,
    resize: bool,
    /// Where the pointer was pressed; the distance dragged is measured from it, so the first few
    /// points egui spends deciding between a click and a drag are not lost.
    press: Pos2,
    total: Vec2,
}

/// What the Print dialog remembers between frames (not saved).
#[derive(Clone, Debug, Default)]
pub struct PrintUi {
    /// The page being shown, zero-based.
    pub page: usize,
    /// The selected cell.
    pub selected: Option<u32>,
    drag: Option<Drag>,
    /// The name typed for Save Template.
    pub template_name: String,
    /// The folder Save and Import… put a template in, as the user last chose it: `Unpicked` until the Folder selector is
    /// used (Save over an existing name then leaves that template in its folder), `User` for User Templates (an explicit
    /// choice, which moves an overwritten template out of its folder), `Named` for one of the user's folders.
    pub save_folder: SaveFolder,
    /// A folder name being typed in the Template Browser.
    pub folder_edit: Option<FolderEdit>,
    /// The folder whose Delete Folder waits for a confirmation.
    pub delete_folder: Option<String>,
    /// Template Browser folders shown closed, by [`folder_key`].
    pub closed_folders: Vec<String>,
    /// The template being dragged onto a folder.
    pub dragging_template: Option<String>,
    /// Size of the next cell added, inches.
    pub new_cell: Option<(f64, f64)>,
}

/// New Folder… (`from: None`) or Rename Folder… of the folder `from`, with the name typed so far.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FolderEdit {
    pub from: Option<String>,
    pub name: String,
}

fn run(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, params: Value) -> Option<Value> {
    match app.run(id, params) {
        Ok(v) => Some(v),
        Err(e) => {
            app.toast(ctx, e);
            None
        }
    }
}

fn patch(app: &mut LightcraftApp, ctx: &egui::Context, params: Value) {
    run(app, ctx, "print.set", params);
}

fn heading(ui: &mut Ui, t: &Tokens, text: &str) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    ui.add_space(gap.item);
    ui.label(egui::RichText::new(crate::i18n::tr(text)).font(Tokens::role(ui, TypeRole::BodyStrong)).color(t.text));
    ui.add_space(gap.tight);
}

fn row<R>(ui: &mut Ui, t: &Tokens, label: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(86.0, 22.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.label(egui::RichText::new(crate::i18n::tr(label)).color(t.text_label));
        });
        add(ui)
    })
    .inner
}

fn decimals(unit: Unit) -> usize {
    match unit {
        Unit::Inches | Unit::Centimeters => 2,
        Unit::Millimeters => 1,
        Unit::Points => 0,
    }
}

fn fmt_len(inches: f64, unit: Unit) -> String {
    format!("{:.*} {}", decimals(unit), unit.from_inches(inches), unit.label())
}

fn measuring(ui: &Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

/// One number row: the id it registers for automation, the label it shows, and the field's own
/// range, scrub step, displayed decimals and unit.
struct NumberSpec<'a> {
    id: &'a str,
    label: &'a str,
    range: RangeInclusive<f64>,
    step: f64,
    decimals: usize,
    unit: &'a str,
}

/// Mount fields in the native settings rows, not an inherited SDK column width.
/// The engine owns inches; only the displayed value and scrub step use the ruler unit.
fn number(ui: &mut Ui, spec: NumberSpec<'_>, value: f64) -> Option<f64> {
    let NumberSpec { id, label, range, step, decimals, unit } = spec;
    let mut typed = Some(value);
    let (rect, _) = ui.allocate_exact_size(vec2(76.0, 24.0), Sense::hover());
    let shown = NumberField::new(crate::i18n::tr(label).to_owned(), Bind::bound(&mut typed))
        .id_salt(("print-number", id))
        .range(range)
        .step(step)
        .commit_decimals(decimals)
        .fixed_decimals(decimals)
        .unit(unit.to_owned())
        .show_at(ui, rect);
    if measuring(ui) {
        return None;
    }
    // Return applies the value and gives up the keyboard, as the app's fields do: a focused number field keeps
    // taking the wheel, so the settings column would not scroll.
    let returned = ui.input(|i| i.raw.events.iter().any(|e| matches!(e, egui::Event::Key { key: egui::Key::Enter, pressed: true, .. })));
    if returned && crate::text_field::has_focus_id(ui.ctx(), shown.response.id) {
        crate::text_field::blur_id(ui.ctx(), shown.response.id);
    }
    // (the rect it was laid out at: below the column's visible part too)
    crate::widgets::register_response(format!("drag:{id}"), rect, &shown.response);
    typed.filter(|v| ui.is_enabled() && v.is_finite() && *v != value)
}

/// A length field in the ruler's unit; the new value in inches when it changed.
fn length(ui: &mut Ui, id: &str, inches: f64, unit: Unit, min_in: f64, max_in: f64) -> Option<f64> {
    let spec = NumberSpec {
        id,
        label: id,
        range: unit.from_inches(min_in)..=unit.from_inches(max_in),
        step: unit.per_inch() * 0.01,
        decimals: decimals(unit),
        unit: unit.label(),
    };
    number(ui, spec, unit.from_inches(inches)).map(|v| unit.to_inches(v))
}

fn check(ui: &mut Ui, id: &str, label: &str, value: bool) -> Option<bool> {
    let shown = Checkbox::new(Bind::given(value)).id_salt(("print-check", id)).label(crate::i18n::tr(label).to_owned()).show(ui);
    if measuring(ui) {
        return None;
    }
    crate::widgets::register_response(format!("check:{id}"), shown.response.rect, &shown.response);
    shown.events.committed().copied().filter(|v| ui.is_enabled() && *v != value)
}

fn choice<V: PartialEq + Copy>(ui: &mut Ui, id: &str, options: &[(V, &str)], current: V) -> Option<V> {
    let mut out = None;
    ui.spacing_mut().item_spacing.x = craft::ui::runtime::env::Env::of(ui).tokens.space.gap.inline;
    for (i, (v, l)) in options.iter().enumerate() {
        if text_button(ui, &format!("{id}-{i}"), l, current == *v).clicked() && current != *v {
            out = Some(*v);
        }
    }
    out
}

fn colour(ui: &mut Ui, id: &str, rgb: [u8; 3]) -> Option<[u8; 3]> {
    let mut c = rgb;
    let r = ui.color_edit_button_srgb(&mut c);
    register(ui, format!("color:{id}"), r.rect);
    (c != rgb).then_some(c)
}

fn paper_label(name: &str) -> String {
    match name {
        "a3" | "a4" | "a5" => name.to_uppercase(),
        "letter" => "Letter".into(),
        "legal" => "Legal".into(),
        "tabloid" => "Tabloid".into(),
        "custom" => "Custom".into(),
        // Japanese photo and postcard papers: the customary name and its metric size.
        "l" => "L判 (89 × 127 mm)".into(),
        "2l" => "2L判 (127 × 178 mm)".into(),
        "kg" => "KG判 (102 × 152 mm)".into(),
        "postcard" => "はがき (100 × 148 mm)".into(),
        "double-postcard" => "往復はがき (148 × 200 mm)".into(),
        "6cut" => "六切 (203 × 254 mm)".into(),
        "4cut" => "四切 (254 × 305 mm)".into(),
        "business-card" => "名刺 (55 × 91 mm)".into(),
        other => other.replace('x', " × ") + " in",
    }
}

/// The paper the selector shows as current: `custom`, or the canonical name an alias stands for,
/// so a `print.set` with `はがき` still selects the `postcard` option.
fn current_paper(paper: &str) -> &str {
    if paper.eq_ignore_ascii_case("custom") { "custom" } else { layout::paper_name(paper).unwrap_or(paper) }
}

/// The dialog's body: the settings column and the page preview side by side.
pub fn body(app: &mut LightcraftApp, ui: &mut Ui, t: &Tokens) -> bool {
    let ctx = ui.ctx().clone();
    let screen = ctx.content_rect();
    let width = (screen.width() - 80.0).clamp(640.0, 1180.0);
    let height = (screen.height() - 190.0).clamp(280.0, 780.0);
    let mut pu = std::mem::take(&mut app.ui.print);
    let mut close = false;
    let st = app.session.print.clone();
    // (no `id`/`ids` given: the selection, which never fails to parse)
    let ids = app.session.targets_in_shown_order(&json!({})).unwrap_or_default();
    // the page shown stays inside the print
    let pages = st.layout.page_count(ids.len());
    pu.page = pu.page.min(pages.saturating_sub(1));
    if pu.selected.is_some_and(|c| st.layout.cell(c).is_none_or(|c| c.page as usize != pu.page)) && pu.drag.is_none() {
        pu.selected = pu.selected.filter(|c| st.layout.cell(*c).is_some());
    }
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(vec2(SETTINGS_W, height), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.set_min_size(vec2(SETTINGS_W, height));
            egui::ScrollArea::vertical().id_salt("print-settings").max_height(height).auto_shrink([false, false]).show(ui, |ui| {
                ui.set_width(SETTINGS_W - 14.0);
                close = settings(app, ui, t, &mut pu, &st, ids.len());
            });
        });
        // (a `separator` would take the dialog's whole free height)
        let (line, _) = ui.allocate_exact_size(vec2(1.0, height), Sense::hover());
        ui.painter().line_segment([line.center_top(), line.center_bottom()], Stroke::new(1.0, t.divider));
        let w = (width - SETTINGS_W - 24.0).max(300.0);
        ui.allocate_ui_with_layout(vec2(w, height), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.set_min_size(vec2(w, height));
            preview(app, ui, t, &mut pu, &st, &ids, pages);
        });
    });
    app.ui.print = pu;
    close
}

/// The folder the Folder selector was set to, and whether it was set at all.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SaveFolder {
    /// Nothing picked yet: Save over an existing name keeps that template's folder.
    #[default]
    Unpicked,
    /// User Templates, picked: the template has no folder of its own.
    User,
    /// One of the user's folders, picked.
    Named(String),
}

impl SaveFolder {
    /// The folder a Save sends: `None` when nothing was picked (the engine then keeps a replaced template's folder, or
    /// makes a new one with none), a name when one was, and `Some(None)` for User Templates — the explicit clear.
    fn sent(&self) -> Option<Option<&str>> {
        match self {
            SaveFolder::Unpicked => None,
            SaveFolder::User => Some(None),
            SaveFolder::Named(name) => Some(Some(name.as_str())),
        }
    }
}

/// The folder a command names for `folder` (`None`: User Templates).
fn folder_param(folder: Option<&str>) -> &str {
    folder.unwrap_or(DEFAULT_FOLDER)
}

/// The key a folder's open or closed state is kept under: its name in ASCII lowercase, the case the
/// engine ignores when it keeps folder names unique.
fn folder_key(folder: &str) -> String {
    folder.to_ascii_lowercase()
}

/// How the Template Browser names `folder`: User Templates in the interface's language, a folder
/// of the user's as it was typed.
fn folder_label(folder: Option<&str>) -> String {
    folder.map_or_else(|| crate::i18n::tr("User Templates").to_string(), str::to_string)
}

/// The folder the Folder selector shows, where Save puts the template: the one picked, or until a
/// folder is picked, the folder of the saved template with the typed name (any ASCII case).
fn shown_save_folder(app: &LightcraftApp, pu: &PrintUi) -> Option<String> {
    match &pu.save_folder {
        SaveFolder::Named(name) => return Some(name.clone()),
        SaveFolder::User => return None,
        SaveFolder::Unpicked => {}
    }
    let name = pu.template_name.trim();
    app.session.print_templates.iter().find(|x| x.name.eq_ignore_ascii_case(name)).and_then(|x| x.folder.clone())
}

/// The print templates: save the settings as one into a folder, import, and the Template Browser:
/// its folders (New Folder…, Rename Folder…, Delete Folder) and in each the saved templates to
/// apply, export, delete, and drag onto another folder or move there from their menu.
fn templates_section(app: &mut LightcraftApp, ui: &mut Ui, t: &Tokens, pu: &mut PrintUi) -> bool {
    let ctx = ui.ctx().clone();
    heading(ui, t, "Templates");
    // a folder deleted or renamed by a command is no longer the one Save uses
    if let SaveFolder::Named(name) = &pu.save_folder
        && !app.session.print_template_folders.contains(name)
    {
        pu.save_folder = SaveFolder::Unpicked;
    }
    ui.horizontal(|ui| {
        let name = crate::text_field::TextField::singleline("field:printTemplateName", &mut pu.template_name)
            .hint(crate::i18n::tr("Template name"))
            .width(140.0)
            .show(ui);
        // The field resets its draft on Escape; the same key also dismisses uncovered Print.
        if name.cancelled() {
            crate::dialogs::field_escape_closes(ui);
        }
        let folder = folder_param(shown_save_folder(app, pu).as_deref()).to_string();
        let sent = pu.save_folder.sent().map(|f| f.map(str::to_string));
        if text_button(ui, "printSaveTemplate", "Save", false).clicked() && !pu.template_name.trim().is_empty() {
            let mut params = json!({"name": pu.template_name});
            // The engine names User Templates by its label and reads that as "no folder" (`find_folder`), so an
            // explicit User Templates is sent as the label: that is the clear. A null is refused there.
            match &sent {
                Some(Some(name)) => params["folder"] = json!(name),
                Some(None) => params["folder"] = json!(crate::dialogs::print_view::DEFAULT_FOLDER),
                None => {}
            }
            run(app, &ctx, "print.template.save", params);
        }
        if app.services.pick_print_templates.is_some() && text_button(ui, "printTemplateImport", "Import…", false).clicked() {
            let paths = app.services.pick_print_templates.as_mut().map(|pick| pick()).unwrap_or_default();
            for path in paths {
                if let Some(r) = run(app, &ctx, "print.template.import", json!({"path": path, "folder": folder})) {
                    app.toast(&ctx, crate::i18n::tr_format!("Imported {name}", name = r["name"].as_str().unwrap_or_default()));
                }
            }
        }
    });
    let folders: Vec<Option<String>> = std::iter::once(None).chain(app.session.print_template_folders.iter().cloned().map(Some)).collect();
    let shown = shown_save_folder(app, pu);
    // (a framework dropdown opens a menu, and a menu opened twice in one pass is two open stages with the same id: the
    // measuring and sizing passes draw this column too, so only the real pass opens it)
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(crate::i18n::tr("Folder")).color(t.text_label));
        if !real {
            // (the face only, painted whole: a label here would be squeezed and cut to "User Tem…")
            let (rect, _) = ui.allocate_exact_size(vec2(160.0, 24.0), egui::Sense::hover());
            ui.painter().text(
                rect.left_center() + vec2(8.0, 0.0),
                egui::Align2::LEFT_CENTER,
                folder_label(shown.as_deref()),
                Tokens::role(ui, TypeRole::Body),
                t.text,
            );
            return;
        }
        // A folder pick closes its popup before Save can receive the next click. Take the picked value only after
        // the menu body has returned; measuring the menu does not commit a pick.
        let picked: std::cell::Cell<Option<Option<String>>> = std::cell::Cell::new(None);
        crate::widgets::dropdown_menu(ui, "combo:printSaveFolder", crate::i18n::tr("Folder"), &folder_label(shown.as_deref()), Some(160.0), |ui| {
            for (j, f) in folders.iter().enumerate() {
                let id = format!("item:printSaveFolder-{j}");
                if crate::widgets::menu_row(ui, j, Some(&id), &folder_label(f.as_deref()), None, shown == *f, true) {
                    picked.set(Some(f.clone()));
                }
            }
        });
        if let Some(folder) = picked.into_inner() {
            pu.save_folder = folder.map_or(SaveFolder::User, SaveFolder::Named);
        }
        if text_button(ui, "printTemplateNewFolder", "New Folder…", false).clicked() {
            pu.folder_edit = Some(FolderEdit::default());
            pu.delete_folder = None;
        }
    });
    folder_editor(app, ui, &ctx, pu);
    folder_delete_confirmation(app, ui, t, &ctx, pu);
    // Moving or deleting a template during the loop would change later rows' indices or draw a moved row twice.
    let mut change = None;
    for (j, _) in folders.iter().enumerate() {
        folder_rows(app, ui, t, pu, j, &folders, &mut change);
    }
    match change {
        Some(TemplateChange::Move { name, folder }) => move_template(app, &ctx, &name, folder.as_deref()),
        Some(TemplateChange::Delete { name }) => {
            run(app, &ctx, "print.template.delete", json!({"name": name}));
        }
        None => {}
    }
    template_drag_feedback(&ctx, t, pu);
    // nothing in the Templates column closes the dialog
    false
}

/// The New Folder… / Rename Folder… field under the Save row, while one is open: Return or its
/// button runs the command, Esc or Cancel closes it. A refused name keeps it open, with the reason
/// in a toast.
fn folder_editor(app: &mut LightcraftApp, ui: &mut Ui, ctx: &egui::Context, pu: &mut PrintUi) {
    let Some(mut edit) = pu.folder_edit.take() else { return };
    let (mut confirm, mut cancel) = (false, false);
    ui.horizontal(|ui| {
        let r = crate::text_field::TextField::singleline("field:printFolderName", &mut edit.name)
            .hint(crate::i18n::tr("Folder name"))
            .width(140.0)
            .select_on_focus(true)
            .show(ui);
        if super::frame::just_opened(ui, "printFolderName") {
            r.response.request_focus();
        }
        match r.ending {
            Some(crate::text_field::Ending::Return) => confirm = true,
            Some(crate::text_field::Ending::Escape) => cancel = true,
            _ => {}
        }
        confirm |= text_button(ui, "printFolderOk", if edit.from.is_some() { "Rename" } else { "Create" }, false).clicked();
        cancel |= text_button(ui, "printFolderCancel", "Cancel", false).clicked();
    });
    if cancel {
        return;
    }
    if confirm {
        let (id, params) = match &edit.from {
            None => ("print.template.folder.create", json!({"name": edit.name})),
            Some(from) => ("print.template.folder.rename", json!({"name": from, "to": edit.name})),
        };
        if let Some(r) = run(app, ctx, id, params) {
            let made = r["name"].as_str().map(str::to_string);
            // a new folder is where the next Save goes; a renamed one keeps its place there and its closed state
            if edit.from.is_none() || pu.save_folder == SaveFolder::Named(edit.from.clone().unwrap_or_default()) {
                pu.save_folder = made.as_deref().map_or(SaveFolder::User, |n| SaveFolder::Named(n.to_string()));
            }
            if edit.from.is_none() {
                // (a new folder is where the next Save goes)
            }
            if let (Some(from), Some(to)) = (&edit.from, &made) {
                for c in &mut pu.closed_folders {
                    if *c == folder_key(from) {
                        *c = folder_key(to);
                    }
                }
            }
            return;
        }
    }
    pu.folder_edit = Some(edit);
}

/// Delete Folder's question, while it is asked: the folder's templates move to User Templates.
fn folder_delete_confirmation(app: &mut LightcraftApp, ui: &mut Ui, t: &Tokens, ctx: &egui::Context, pu: &mut PrintUi) {
    let Some(name) = pu.delete_folder.clone() else { return };
    let question =
        format!("{} {}", crate::i18n::tr_format!("Delete “{name}”?", name = name), crate::i18n::tr("Its templates move to User Templates."));
    ui.label(egui::RichText::new(question).color(t.text_label));
    ui.horizontal(|ui| {
        if text_button(ui, "printFolderDeleteConfirm", "Delete Folder", false).clicked()
            && run(app, ctx, "print.template.folder.delete", json!({"name": name})).is_some()
        {
            pu.delete_folder = None;
            pu.closed_folders.retain(|c| *c != folder_key(&name));
        }
        if text_button(ui, "printFolderDeleteCancel", "Cancel", false).clicked() {
            pu.delete_folder = None;
        }
    });
}

/// Moves the template `name` to `folder` and says so; nothing when it is there already.
fn move_template(app: &mut LightcraftApp, ctx: &egui::Context, name: &str, folder: Option<&str>) {
    if let Some(r) = run(app, ctx, "print.template.move", json!({"name": name, "folder": folder_param(folder)}))
        && r["moved"] == true
    {
        app.toast(ctx, crate::i18n::tr_format!("Moved {name} to {folder}", name = name, folder = folder_label(folder)));
    }
}

enum TemplateChange {
    Move { name: String, folder: Option<String> },
    Delete { name: String },
}

/// One Template Browser folder: its row (a click opens or closes it, a template dropped on it moves
/// there, its menu has New Folder… and, for the user's folders, Rename Folder… and Delete Folder),
/// then, while it is open, its templates.
fn folder_rows(
    app: &mut LightcraftApp,
    ui: &mut Ui,
    t: &Tokens,
    pu: &mut PrintUi,
    j: usize,
    folders: &[Option<String>],
    change: &mut Option<TemplateChange>,
) {
    let folder = folders[j].as_deref();
    let ctx = ui.ctx().clone();
    let label = folder_label(folder);
    let key = folder_key(folder_param(folder));
    let open = !pu.closed_folders.contains(&key);
    let count = app.session.print_templates.iter().filter(|x| x.folder.as_deref() == folder).count();
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
    crate::widgets::announce_disclosure(&resp, true, open, &label);
    register(ui, format!("printTemplateFolder-{j}"), r);
    let pointer = ui.input(|i| i.pointer.latest_pos());
    let under_drag = pu.dragging_template.is_some() && crate::docking::drop_target(ui, r, pointer);
    if under_drag {
        ui.painter().rect_stroke(r.shrink(1.0), 4.0, Stroke::new(1.5, t.accent), StrokeKind::Inside);
    } else if resp.hovered() {
        ui.painter().rect_filled(r, 4.0, t.hover.gamma_multiply(0.6));
    }
    crate::icons::paint(
        ui.painter(),
        Rect::from_center_size(pos2(r.left() + 8.0, r.center().y), vec2(14.0, 14.0)),
        if open { crate::icons::Icon::ChevronDown } else { crate::icons::Icon::ChevronRight },
        t.text_label,
    );
    ui.painter().text(pos2(r.left() + 20.0, r.center().y), Align2::LEFT_CENTER, &label, Tokens::role(ui, TypeRole::BodyStrong), t.text);
    ui.painter().text(pos2(r.right() - 4.0, r.center().y), Align2::RIGHT_CENTER, count.to_string(), Tokens::role(ui, TypeRole::Caption), t.text_dim);
    if resp.clicked() {
        if open {
            pu.closed_folders.push(key);
        } else {
            pu.closed_folders.retain(|c| *c != key);
        }
    }
    if !measuring(ui)
        && under_drag
        && ui.input(|i| i.pointer.primary_released())
        && let Some(name) = pu.dragging_template.take()
    {
        *change = Some(TemplateChange::Move { name, folder: folder.map(str::to_owned) });
    }
    crate::panels::detail::host::context_menu(ui, &resp, &label, |ui| {
        use crate::widgets::menu_row;
        let new = format!("item:printFolderNew-{j}");
        if menu_row(ui, "new", Some(&new), crate::i18n::tr("New Folder…"), None, false, true) {
            pu.folder_edit = Some(FolderEdit::default());
            pu.delete_folder = None;
        }
        if let Some(f) = folder {
            let rename = format!("item:printFolderRename-{j}");
            if menu_row(ui, "rename", Some(&rename), crate::i18n::tr("Rename Folder…"), None, false, true) {
                pu.folder_edit = Some(FolderEdit { from: Some(f.to_string()), name: f.to_string() });
                pu.delete_folder = None;
            }
            let delete = format!("item:printFolderDelete-{j}");
            if menu_row(ui, "delete", Some(&delete), crate::i18n::tr("Delete Folder"), None, false, true) {
                pu.delete_folder = Some(f.to_string());
                pu.folder_edit = None;
            }
        }
    });
    if !open {
        return;
    }
    let rows: Vec<(usize, String)> =
        app.session.print_templates.iter().enumerate().filter(|(_, x)| x.folder.as_deref() == folder).map(|(i, x)| (i, x.name.clone())).collect();
    for (i, name) in &rows {
        let (i, name) = (*i, name.as_str());
        ui.horizontal(|ui| {
            ui.add_space(craft::theme::Space::S20.px());
            let resp = ui.add(egui::Label::new(egui::RichText::new(name).color(t.text_label)).sense(Sense::click_and_drag()));
            register(ui, format!("printTemplate-{i}"), resp.rect);
            if resp.drag_started() {
                pu.dragging_template = Some(name.to_string());
            }
            crate::panels::detail::host::context_menu(ui, &resp, name, |ui| {
                let header = ui.label(crate::i18n::tr("Move to Folder"));
                if !measuring(ui) {
                    register(ui, format!("item:printTemplateMoveMenu-{i}"), header.rect);
                }
                for (k, f) in folders.iter().enumerate().filter(|(_, f)| f.as_deref() != folder) {
                    let item = format!("item:printTemplateMove-{i}-{k}");
                    if crate::widgets::menu_row(ui, k, Some(&item), &folder_label(f.as_deref()), None, false, true) {
                        *change = Some(TemplateChange::Move { name: name.to_owned(), folder: f.clone() });
                    }
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if text_button(ui, &format!("printTemplateDelete-{i}"), "Delete", false).clicked() {
                    *change = Some(TemplateChange::Delete { name: name.to_owned() });
                }
                if app.services.save_print_template.is_some() && text_button(ui, &format!("printTemplateExport-{i}"), "Export…", false).clicked() {
                    let stem = lightcraft_engine::slide_template::file_stem(name).unwrap_or_else(|| "Print Template".into());
                    let file = format!("{stem}.{}", lightcraft_engine::print::template::FILE_EXT);
                    if let Some(path) = app.services.save_print_template.as_mut().and_then(|save| save(&file))
                        && let Some(r) = run(app, &ctx, "print.template.export", json!({"name": name, "path": path}))
                    {
                        app.toast(&ctx, crate::i18n::tr_format!("Exported to {path}", path = r["path"].as_str().unwrap_or_default()));
                    }
                }
                if text_button(ui, &format!("printTemplateApply-{i}"), "Apply", false).clicked() {
                    run(app, &ctx, "print.template.apply", json!({"name": name}));
                    pu.page = 0;
                    pu.selected = None;
                }
            });
        });
    }
}

/// A template being dragged: its name follows the pointer, and the drag ends with the button's
/// release (after the folder rows, which take the drop) or with Esc.
fn template_drag_feedback(ctx: &egui::Context, t: &Tokens, pu: &mut PrintUi) {
    let Some(name) = pu.dragging_template.clone() else { return };
    let (released, down, at, esc) =
        ctx.input(|i| (i.pointer.any_released(), i.pointer.any_down(), i.pointer.latest_pos(), i.key_pressed(egui::Key::Escape)));
    if released || !down || esc {
        pu.dragging_template = None;
        return;
    }
    let Some(at) = at else { return };
    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
    egui::Area::new(egui::Id::unique("drag-print-template")).order(egui::Order::Tooltip).interactable(false).fixed_pos(at + vec2(14.0, 10.0)).show(
        ctx,
        |ui| {
            // Drag ghost: the same fixed pill shape as every drag ghost, not a layout gap.
            egui::Frame::NONE.fill(t.accent).corner_radius(10.0).inner_margin(egui::Margin::symmetric(9, 3)).show(ui, |ui| {
                ui.label(egui::RichText::new(name).color(t.on_accent).font(Tokens::role(ui, TypeRole::BodyStrong)));
            });
        },
    );
}

/// The image settings: zoom, rotation, border and stroke.
fn image_section(app: &mut LightcraftApp, ui: &mut Ui, t: &Tokens, st: &PrintSettings) {
    let ctx = ui.ctx().clone();
    let l = &st.layout;
    let unit = st.guides.units;
    heading(ui, t, "Image Settings");
    let im = &st.image;
    if let Some(v) = check(ui, "printZoomFill", "Zoom to Fill Frame", im.zoom_to_fill) {
        patch(app, &ctx, json!({"image": {"zoomToFill": v}}));
    }
    if let Some(v) = check(ui, "printRotateFit", "Rotate to Fit", im.rotate_to_fit) {
        patch(app, &ctx, json!({"image": {"rotateToFit": v}}));
    }
    if l.style.is_package() {
        ui.horizontal(|ui| {
            if let Some(v) = check(ui, "printBorder", "Photo Border", im.border_enabled) {
                patch(app, &ctx, json!({"image": {"borderEnabled": v}}));
            }
            if let Some(w) = length(ui, "printBorderWidth", im.border_width, unit, 0.0, 2.0) {
                patch(app, &ctx, json!({"image": {"borderWidth": w}}));
            }
            if let Some(c) = colour(ui, "printBorderColor", im.border_color) {
                patch(app, &ctx, json!({"image": {"borderColor": c}}));
            }
        });
    }
    ui.horizontal(|ui| {
        if let Some(v) = check(ui, "printStroke", "Inner Stroke", im.stroke_enabled) {
            patch(app, &ctx, json!({"image": {"strokeEnabled": v}}));
        }
        let width = NumberSpec { id: "printStrokeWidth", label: "Inner stroke width", range: 0.0..=36.0, step: 0.05, decimals: 2, unit: "pt" };
        if let Some(pt) = number(ui, width, im.stroke_width_pt) {
            patch(app, &ctx, json!({"image": {"strokeWidthPt": pt}}));
        }
        if let Some(c) = colour(ui, "printStrokeColor", im.stroke_color) {
            patch(app, &ctx, json!({"image": {"strokeColor": c}}));
        }
    });
}

/// The Page panel: the background, and the Page Options or, on a package, Cut Guides.
fn page_section(app: &mut LightcraftApp, ui: &mut Ui, t: &Tokens, st: &PrintSettings) {
    let ctx = ui.ctx().clone();
    heading(ui, t, "Page");
    row(ui, t, "Background", |ui| {
        if let Some(c) = colour(ui, "printBackground", st.page.background) {
            patch(app, &ctx, json!({"page": {"background": c}}));
        }
    });
    if compose::has_page_options(st.layout.style) {
        ui.label(egui::RichText::new(crate::i18n::tr("Page Options")).color(t.text_label));
        let p = &st.page;
        for (id, label, on, key) in [
            ("printPageNumbers", "Page Numbers", p.page_numbers, "pageNumbers"),
            ("printPageInfo", "Page Info", p.page_info, "pageInfo"),
            ("printCropMarks", "Crop Marks", p.crop_marks, "cropMarks"),
        ] {
            if let Some(v) = check(ui, id, label, on) {
                patch(app, &ctx, json!({"page": {(key): v}}));
            }
        }
    } else if let Some(v) = check(ui, "printCropMarks", "Cut Guides", st.page.crop_marks) {
        patch(app, &ctx, json!({"page": {"cropMarks": v}}));
    }
}

fn settings(app: &mut LightcraftApp, ui: &mut Ui, t: &Tokens, pu: &mut PrintUi, st: &PrintSettings, photos: usize) -> bool {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let ctx = ui.ctx().clone();
    let l = &st.layout;
    let unit = st.guides.units;
    // main's density: the SDK rows are a little taller than the old native ones, so a 5 pt gap pushed the last
    // margin row (Bottom) out of the column
    ui.spacing_mut().item_spacing.y = gap.tight;
    ui.label(egui::RichText::new(crate::i18n::tr_format!("{n} photo{}", if photos == 1 { "" } else { "s" }, n = photos)).color(t.text_dim));

    let close = templates_section(app, ui, t, pu);

    heading(ui, t, "Layout Style");
    let styles =
        [(Style::SingleImage, "Single"), (Style::ContactSheet, "Contact"), (Style::PicturePackage, "Package"), (Style::CustomPackage, "Custom")];
    ui.horizontal_wrapped(|ui| {
        if let Some(s) = choice(ui, "printStyle", &styles, l.style) {
            patch(app, &ctx, json!({"layout": {"style": s}}));
            pu.page = 0;
        }
    });

    image_section(app, ui, t, st);

    heading(ui, t, "Layout");
    match l.style {
        Style::SingleImage => {
            ui.label(egui::RichText::new(crate::i18n::tr("One photo fills each page inside the margins.")).color(t.text_dim));
        }
        Style::ContactSheet => {
            let g = &l.grid;
            row(ui, t, "Grid", |ui| {
                let cells = 1.0..=layout::MAX_GRID as f64;
                let columns = NumberSpec { id: "printColumns", label: "Columns", range: cells.clone(), step: 1.0, decimals: 0, unit: "cols" };
                let rows = NumberSpec { id: "printRows", label: "Rows", range: cells, step: 1.0, decimals: 0, unit: "rows" };
                let c = number(ui, columns, g.columns as f64);
                let r = number(ui, rows, g.rows as f64);
                if c.is_some() || r.is_some() {
                    patch(
                        app,
                        &ctx,
                        json!({"layout": {"grid": {"columns": c.unwrap_or(g.columns as f64) as usize, "rows": r.unwrap_or(g.rows as f64) as usize}}}),
                    );
                }
            });
            row(ui, t, "Spacing", |ui| {
                if let Some(v) = length(ui, "printSpacingX", g.spacing_x, unit, 0.0, 2.0) {
                    patch(app, &ctx, json!({"layout": {"grid": {"spacingX": v}}}));
                }
                if let Some(v) = length(ui, "printSpacingY", g.spacing_y, unit, 0.0, 2.0) {
                    patch(app, &ctx, json!({"layout": {"grid": {"spacingY": v}}}));
                }
            });
            if let Some(v) = check(ui, "printKeepSquare", "Keep Square", g.keep_square) {
                patch(app, &ctx, json!({"layout": {"grid": {"keepSquare": v}}}));
            }
        }
        Style::PicturePackage | Style::CustomPackage => {
            ui.label(egui::RichText::new(crate::i18n::tr("Add a cell")).color(t.text_label));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(gap.inline, gap.tight);
                for (i, (w, h)) in CELL_SIZES.iter().enumerate() {
                    if text_button(ui, &format!("printAddCell-{i}"), &format!("{} × {}", trim(*w), trim(*h)), false).clicked() {
                        add_cell(app, &ctx, pu, *w, *h);
                    }
                }
            });
            let (mut w, mut h) = pu.new_cell.unwrap_or((3.0, 2.0));
            row(ui, t, "Custom size", |ui| {
                if let Some(v) = length(ui, "printNewCellW", w, unit, layout::MIN_CELL_IN, 30.0) {
                    w = v;
                }
                if let Some(v) = length(ui, "printNewCellH", h, unit, layout::MIN_CELL_IN, 30.0) {
                    h = v;
                }
            });
            pu.new_cell = Some((w, h));
            ui.horizontal(|ui| {
                if text_button(ui, "printAddCustom", "Add Cell", false).clicked() {
                    add_cell(app, &ctx, pu, w, h);
                }
                if l.style == Style::PicturePackage && text_button(ui, "printAutoLayout", "Auto Layout", false).clicked() {
                    run(app, &ctx, "print.layout.autoLayout", json!({}));
                    pu.page = 0;
                }
            });
            ui.horizontal(|ui| {
                if text_button(ui, "printNewPage", "New Page", false).clicked()
                    && let Some(r) = run(app, &ctx, "print.layout.newPage", json!({}))
                {
                    pu.page = r["page"].as_u64().unwrap_or(0) as usize;
                }
                if text_button(ui, "printClear", "Clear Layout", false).clicked() {
                    run(app, &ctx, "print.layout.clear", json!({}));
                    pu.page = 0;
                    pu.selected = None;
                }
            });
            row(ui, t, "Gap", |ui| {
                if let Some(v) = length(ui, "printGap", l.spacing, unit, 0.0, 2.0) {
                    patch(app, &ctx, json!({"layout": {"spacing": v}}));
                }
            });
        }
    }

    heading(ui, t, "Rulers, Grid & Guides");
    let g = &st.guides;
    if let Some(v) = check(ui, "printRulers", "Show Rulers", g.show_rulers) {
        patch(app, &ctx, json!({"guides": {"showRulers": v}}));
    }
    row(ui, t, "Units", |ui| {
        let units = [(Unit::Inches, "in"), (Unit::Centimeters, "cm"), (Unit::Millimeters, "mm"), (Unit::Points, "pt")];
        if let Some(u) = choice(ui, "printUnits", &units, g.units) {
            patch(app, &ctx, json!({"guides": {"units": u}}));
        }
    });
    row(ui, t, "Snap", |ui| {
        if let Some(s) = choice(ui, "printSnap", &[(Snap::Off, "Off"), (Snap::Cells, "Cells"), (Snap::Grid, "Grid")], g.snap) {
            patch(app, &ctx, json!({"guides": {"snap": s}}));
        }
    });
    row(ui, t, "Grid size", |ui| {
        if let Some(v) = length(ui, "printGridSize", g.grid_size, unit, 0.05, 10.0) {
            patch(app, &ctx, json!({"guides": {"gridSize": v}}));
        }
    });
    for (id, label, on, key) in [
        ("printShowMargins", "Page Margins", g.show_margins, "showMargins"),
        ("printShowBleed", "Page Bleed", g.show_bleed, "showBleed"),
        ("printShowGrid", "Page Grid", g.show_page_grid, "showPageGrid"),
        ("printShowCells", "Image Cells", g.show_cells, "showCells"),
        ("printShowDims", "Dimensions", g.show_dimensions, "showDimensions"),
    ] {
        if let Some(v) = check(ui, id, label, on) {
            patch(app, &ctx, json!({"guides": {(key): v}}));
        }
    }

    heading(ui, t, "Page Setup");
    row(ui, t, "Paper", |ui| {
        let current = current_paper(&l.page.paper).to_owned();
        let entries: Vec<_> =
            layout::paper_names().chain(std::iter::once("custom")).map(|name| Entry::new(name.to_owned(), paper_label(name))).collect();
        let (rect, _) = ui.allocate_exact_size(vec2(170.0, 24.0), Sense::hover());
        let shown = Select::new(crate::i18n::tr("Paper"), Bind::given(current.clone()), &entries).id_salt("printPaper").show_at(ui, rect);
        if !measuring(ui) {
            crate::widgets::register_response("combo:printPaper", shown.response.rect, &shown.response);
            if let Some(name) = shown.events.committed().filter(|name| **name != current) {
                patch(app, &ctx, json!({"layout": {"page": {"paper": name}}}));
            }
        }
    });
    if l.page.paper.eq_ignore_ascii_case("custom") {
        row(ui, t, "Size", |ui| {
            if let Some(v) = length(ui, "printCustomW", l.page.custom_width, unit, layout::MIN_PAGE_IN, layout::MAX_PAGE_IN) {
                patch(app, &ctx, json!({"layout": {"page": {"customWidth": v}}}));
            }
            if let Some(v) = length(ui, "printCustomH", l.page.custom_height, unit, layout::MIN_PAGE_IN, layout::MAX_PAGE_IN) {
                patch(app, &ctx, json!({"layout": {"page": {"customHeight": v}}}));
            }
        });
    }
    row(ui, t, "Orientation", |ui| {
        let o = [(layout::Orientation::Portrait, "Portrait"), (layout::Orientation::Landscape, "Landscape")];
        if let Some(v) = choice(ui, "printOrientation", &o, l.page.orientation) {
            patch(app, &ctx, json!({"layout": {"page": {"orientation": v}}}));
        }
    });
    let m = &l.page.margins;
    for (label, id, key, v) in [
        ("Left", "printMarginLeft", "left", m.left),
        ("Right", "printMarginRight", "right", m.right),
        ("Top", "printMarginTop", "top", m.top),
        ("Bottom", "printMarginBottom", "bottom", m.bottom),
    ] {
        row(ui, t, label, |ui| {
            if let Some(v) = length(ui, id, v, unit, 0.0, layout::MAX_MARGIN_IN) {
                patch(app, &ctx, json!({"layout": {"page": {"margins": {(key): v}}}}));
            }
        });
    }

    page_section(app, ui, t, st);

    heading(ui, t, "Print Job");
    row(ui, t, "Resolution", |ui| {
        let spec = NumberSpec { id: "printPpi", label: "Resolution", range: 72.0..=720.0, step: 1.0, decimals: 0, unit: "ppi" };
        if let Some(ppi) = number(ui, spec, f64::from(st.job.ppi)) {
            patch(app, &ctx, json!({"job": {"ppi": ppi}}));
        }
    });
    // JPEG files go into a folder, which the web build can't write (#4675).
    if !cfg!(target_arch = "wasm32") {
        row(ui, t, "Print To", |ui| {
            if let Some(v) = choice(ui, "printOutput", &[(PrintOutput::Pdf, "PDF"), (PrintOutput::Jpeg, "JPEG Files")], st.job.output) {
                patch(app, &ctx, json!({"job": {"output": to_value(v)}}));
            }
        });
        if st.job.output == PrintOutput::Jpeg {
            row(ui, t, "JPEG Quality", |ui| {
                let mut q = st.job.jpeg_quality;
                let r = ui.add(egui::DragValue::new(&mut q).range(JPEG_QUALITY).speed(0.5));
                register(ui, "drag:printJpegQuality", r.rect);
                if r.changed() {
                    patch(app, &ctx, json!({"job": {"jpegQuality": q}}));
                }
            });
        }
    }
    print_job_color(app, ui, t, &st.job.color, st.job.output, st.job.jpeg_quality);
    close
}

/// Send one colour setting of the print job (the rest stay as they are).
fn patch_color(app: &mut LightcraftApp, ctx: &egui::Context, key: &str, value: Value) {
    patch(app, ctx, json!({"job": {"color": {(key): value}}}));
}

fn to_value<V: serde::Serialize>(v: V) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

/// The Print Job panel's colour management, print adjustment, print sharpening and depth, and the
/// summary of what the print writes (`output`, at `quality` for JPEG files).
fn print_job_color(app: &mut LightcraftApp, ui: &mut Ui, t: &Tokens, color: &PrintColorSettings, output: PrintOutput, quality: u8) {
    let ctx = ui.ctx().clone();
    let managed = |space| PrintProfile::Managed { space };
    let shown = match &color.profile {
        PrintProfile::Managed { space: ManagedSpace::Srgb } => crate::i18n::tr("Managed by Printer (sRGB)").to_string(),
        PrintProfile::Managed { space: ManagedSpace::AdobeRgb } => crate::i18n::tr("Managed by Printer (Adobe RGB)").to_string(),
        PrintProfile::Icc { path } => path.file_stem().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned()),
    };
    let mut pick = false;
    row(ui, t, "Profile", |ui| {
        crate::widgets::dropdown_menu(ui, "combo:printProfile", crate::i18n::tr("Profile"), &shown, Some(190.0), |ui| {
            for (space, label) in [(ManagedSpace::Srgb, "Managed by Printer (sRGB)"), (ManagedSpace::AdobeRgb, "Managed by Printer (Adobe RGB)")] {
                let name = format!("item:printProfile-{}", to_value(space).as_str().unwrap_or_default());
                let current = color.profile == managed(space);
                if crate::widgets::menu_row(ui, ("printProfile", label), Some(&name), crate::i18n::tr(label), None, current, true) && !current {
                    patch_color(app, &ctx, "profile", to_value(managed(space)));
                }
            }
            if let PrintProfile::Icc { .. } = &color.profile {
                let _ = crate::widgets::menu_row(ui, ("printProfile", "icc"), None, &shown, None, true, true);
            }
            if app.services.pick_display_profile.is_some() {
                pick |= crate::widgets::menu_row(
                    ui,
                    ("printProfile", "other"),
                    Some("item:printProfile-other"),
                    crate::i18n::tr("Other…"),
                    None,
                    false,
                    true,
                );
            }
        });
    });
    if pick && let Some(path) = app.services.pick_display_profile.as_mut().and_then(|pick| pick().into_iter().next()) {
        patch_color(app, &ctx, "profile", json!({"kind": "icc", "path": path}));
    }
    row(ui, t, "Intent", |ui| {
        if let Some(v) = choice(ui, "printIntent", &[(PrintIntent::Perceptual, "Perceptual"), (PrintIntent::Relative, "Relative")], color.intent) {
            patch_color(app, &ctx, "intent", to_value(v));
        }
    });
    ui.add_enabled_ui(color.intent == PrintIntent::Relative, |ui| {
        if let Some(v) = check(ui, "printBpc", "Black Point Compensation", color.black_point_compensation) {
            patch_color(app, &ctx, "blackPointCompensation", json!(v));
        }
    });
    for (key, label, value) in [("brightness", "Brightness", color.brightness), ("contrast", "Contrast", color.contrast)] {
        row(ui, t, label, |ui| {
            let id = format!("print{label}");
            let spec = NumberSpec { id: &id, label, range: -100.0..=100.0, step: 0.5, decimals: 0, unit: "" };
            if let Some(v) = number(ui, spec, f64::from(value)) {
                patch_color(app, &ctx, key, json!(v));
            }
        });
    }
    row(ui, t, "Sharpening", |ui| {
        let options = [(PrintSharpen::Off, "Off"), (PrintSharpen::Low, "Low"), (PrintSharpen::Standard, "Standard"), (PrintSharpen::High, "High")];
        if let Some(v) = choice(ui, "printSharpen", &options, color.sharpen) {
            patch_color(app, &ctx, "sharpen", to_value(v));
        }
    });
    ui.add_enabled_ui(color.sharpen != PrintSharpen::Off, |ui| {
        row(ui, t, "Media", |ui| {
            if let Some(v) = choice(ui, "printMedia", &[(PrintMedia::Matte, "Matte"), (PrintMedia::Glossy, "Glossy")], color.media) {
                patch_color(app, &ctx, "media", to_value(v));
            }
        });
    });
    // JPEG files are 8-bit: the depth is for the PDF
    ui.add_enabled_ui(output == PrintOutput::Pdf, |ui| {
        if let Some(v) = check(ui, "print16bit", "16 bits per channel", color.sixteen_bit) {
            patch_color(app, &ctx, "sixteenBit", json!(v));
        }
    });
    let summary = match output {
        PrintOutput::Pdf => format!("PDF · {shown} · {} · {}", if color.sixteen_bit { "16-bit" } else { "8-bit" }, crate::i18n::tr("current edits")),
        PrintOutput::Jpeg => format!("JPEG · {shown} · 8-bit · {} {quality} · {}", crate::i18n::tr("quality"), crate::i18n::tr("current edits")),
    };
    ui.label(egui::RichText::new(summary).color(t.text_dim));
}

fn trim(v: f64) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn add_cell(app: &mut LightcraftApp, ctx: &egui::Context, pu: &mut PrintUi, w: f64, h: f64) {
    if let Some(r) = run(app, ctx, "print.cell.add", json!({"width": w, "height": h})) {
        pu.selected = r["id"].as_u64().and_then(|v| u32::try_from(v).ok());
        pu.page = r["cell"]["page"].as_u64().unwrap_or(0) as usize;
    }
}

// ---- preview -------------------------------------------------------------------------------

/// Screen geometry of the page on show.
struct Sheet {
    page: Rect,
    /// Screen points per inch.
    scale: f32,
}

impl Sheet {
    fn rect(&self, r: &layout::Rect) -> Rect {
        Rect::from_min_size(self.page.min + vec2(r.x as f32, r.y as f32) * self.scale, vec2(r.w as f32, r.h as f32) * self.scale)
    }
}

fn preview(app: &mut LightcraftApp, ui: &mut Ui, t: &Tokens, pu: &mut PrintUi, st: &PrintSettings, ids: &[PhotoId], pages: usize) {
    // room for the page buttons and, for a package, the selected cell's row (which may wrap)
    let footer = if st.layout.style.is_package() { 104.0 } else { 44.0 };
    let size = vec2(ui.available_width(), (ui.available_height() - footer).max(120.0));
    let (area, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter_at(area);
    painter.rect_filled(area, 4.0, t.canvas);
    let Ok((pw, ph)) = st.layout.page_size() else {
        painter.text(
            area.center(),
            Align2::CENTER_CENTER,
            crate::i18n::tr("This page setup is not valid"),
            Tokens::role(ui, TypeRole::Body),
            t.caution,
        );
        return;
    };
    let g = &st.guides;
    let ruler = if g.show_rulers { 22.0 } else { 0.0 };
    let inner = Rect::from_min_max(area.min + vec2(ruler, ruler), area.max).shrink(14.0);
    let scale = ((inner.width() as f64 / pw).min(inner.height() as f64 / ph) as f32).max(1.0);
    let sheet = Sheet { page: Rect::from_center_size(inner.center(), vec2(pw as f32, ph as f32) * scale), scale };
    register(ui, "print:page", sheet.page);

    painter.rect_filled(sheet.page.translate(vec2(2.0, 3.0)), 0.0, t.shade(70));
    // data: the page, border, stroke and mark colours are the print's own settings
    let bg = st.page.background;
    painter.rect_filled(sheet.page, 0.0, Color32::from_rgb(bg[0], bg[1], bg[2]));
    let guide = Stroke::new(1.0, t.page_guide);
    if g.show_rulers {
        rulers(&painter, t, &sheet, area, pw, ph, g.units);
    }
    let area_in = st.layout.printable().ok();
    if g.show_bleed {
        let b = 0.125;
        dashed(&painter, sheet.page.expand(b as f32 * scale), Stroke::new(1.0, t.caution));
    }
    if g.show_page_grid
        && let Some(a) = area_in
    {
        let faint = Stroke::new(1.0, t.page_grid);
        let step = g.grid_size.max(0.05);
        let mut x = 0.0;
        while a.x + x <= a.right() + 1e-9 && x < 200.0 {
            let sx = sheet.page.left() + (a.x + x) as f32 * scale;
            painter.line_segment([pos2(sx, sheet.page.top()), pos2(sx, sheet.page.bottom())], faint);
            x += step;
        }
        let mut y = 0.0;
        while a.y + y <= a.bottom() + 1e-9 && y < 200.0 {
            let sy = sheet.page.top() + (a.y + y) as f32 * scale;
            painter.line_segment([pos2(sheet.page.left(), sy), pos2(sheet.page.right(), sy)], faint);
            y += step;
        }
    }
    if g.show_margins
        && let Some(a) = area_in
    {
        dashed(&painter, sheet.rect(&layout::Rect::new(a.x, a.y, a.w, a.h)), guide);
    }

    let package = st.layout.style.is_package();
    if package {
        package_cells(app, ui, &painter, t, pu, st, ids, &sheet);
    } else {
        let plan = compose::plan_cells(&st.layout, ids).ok();
        let cells: Vec<(layout::Rect, Option<PhotoId>)> = match plan.as_ref().and_then(|p| p.get(pu.page)) {
            Some(page) => page.iter().map(|(r, id)| (*r, Some(*id))).collect(),
            None => st.layout.grid_rects().unwrap_or_default().into_iter().map(|r| (r, None)).collect(),
        };
        let mut shown = Vec::new();
        for (i, (r, photo)) in cells.iter().enumerate() {
            let rect = sheet.rect(r);
            register(ui, format!("print:gridcell:{i}"), rect);
            shown.extend(paint_cell(app, ui, &painter, st, rect, *photo, &sheet, r));
        }
        page_options(&painter, st, &sheet, &shown, pu.page + 1);
    }

    // footer: page navigation and the selected cell
    ui.horizontal(|ui| {
        if text_button(ui, "printPagePrev", "◀", false).clicked() && pu.page > 0 {
            pu.page -= 1;
            pu.selected = None;
        }
        let label = ui.label(egui::RichText::new(format!("{} {} / {}", crate::i18n::tr("Page"), pu.page + 1, pages)).color(t.text));
        register(ui, "print:pageLabel", label.rect);
        if text_button(ui, "printPageNext", "▶", false).clicked() && pu.page + 1 < pages {
            pu.page += 1;
            pu.selected = None;
        }
        ui.label(egui::RichText::new(fmt_len(pw, g.units) + " × " + &fmt_len(ph, g.units)).color(t.text_dim));
        if package {
            ui.label(egui::RichText::new(format!("{} {}", st.layout.cells.len(), crate::i18n::tr("cells"))).color(t.text_dim));
            if st.layout.has_overlaps() {
                ui.label(egui::RichText::new(crate::i18n::tr("cells overlap")).color(t.caution));
            }
        }
    });
    if package {
        inspector(app, ui, t, pu, st);
    }
}

fn press_origin(ui: &Ui, resp: &egui::Response) -> Pos2 {
    ui.input(|i| i.pointer.press_origin()).or_else(|| resp.interact_pointer_pos()).unwrap_or_default()
}

/// Draws and handles every cell of a package page, back to front.
#[allow(clippy::too_many_arguments)]
fn package_cells(
    app: &mut LightcraftApp,
    ui: &mut Ui,
    painter: &egui::Painter,
    t: &Tokens,
    pu: &mut PrintUi,
    st: &PrintSettings,
    ids: &[PhotoId],
    sheet: &Sheet,
) {
    let ctx = ui.ctx().clone();
    let first = ids.first().copied();
    let cells: Vec<layout::Cell> = st.layout.cells_on_page(pu.page as u32).cloned().collect();
    let mut shown = Vec::new();
    for c in &cells {
        let photo = if st.layout.style == Style::CustomPackage { c.photo.map(PhotoId).or(first) } else { first };
        let rect = sheet.rect(&c.rect);
        paint_cell(app, ui, painter, st, rect, photo, sheet, &c.rect);
        shown.push(rect);
        // A cell is host-painted; the framework senses it (click, drag, its accessible node), as the raw cell did, no Tab stop.
        if !crate::panels::detail::host::live(ui) {
            continue;
        }
        let label = format!("{} {}", crate::i18n::tr("Cell"), c.id);
        let out = crate::panels::detail::host::target(
            ui,
            ("print-cell", c.id),
            rect,
            crate::panels::detail::host::Target::new(label).drag().selected(pu.selected == Some(c.id)).pointer_only(),
        );
        let resp = out.response.clone();
        crate::widgets::register_response(format!("print:cell:{}", c.id), rect, &resp);
        if out.clicked() || resp.drag_started() {
            pu.selected = Some(c.id);
        }
        if resp.drag_started() {
            pu.drag = Some(Drag { cell: c.id, origin: c.rect, resize: false, press: press_origin(ui, &resp), total: Vec2::ZERO });
        }
        if resp.dragged()
            && let Some(d) = pu.drag.as_mut().filter(|d| d.cell == c.id && !d.resize)
        {
            d.total = resp.interact_pointer_pos().map_or(d.total, |p| p - d.press);
            let (x, y) = (d.origin.x + f64::from(d.total.x / sheet.scale), d.origin.y + f64::from(d.total.y / sheet.scale));
            let threshold = f64::from(SNAP_PX / sheet.scale);
            run(app, &ctx, "print.cell.move", json!({"id": c.id, "x": x, "y": y, "snap": true, "threshold": threshold}));
        }
        if resp.drag_stopped() {
            pu.drag = None;
        }
        let id = c.id;
        crate::panels::detail::host::context_menu(ui, &resp, crate::i18n::tr("Cell"), |ui| {
            use craft::ui::contract::{Props as _, Show as _};
            use craft::ui::menu::MenuItem;
            for (how, label) in
                [("toFront", "Bring to Front"), ("forward", "Bring Forward"), ("backward", "Send Backward"), ("toBack", "Send to Back")]
            {
                if MenuItem::new(crate::i18n::tr(label).to_owned()).id_salt(("print-cell-order", id, how)).show(ui).ran {
                    run(app, &ctx, "print.cell.stack", json!({"id": id, "order": how}));
                }
            }
            craft::ui::display::Divider::horizontal().show(ui);
            if MenuItem::new(crate::i18n::tr("Delete Cell").to_owned()).id_salt(("print-cell-delete", id)).show(ui).ran {
                run(app, &ctx, "print.cell.delete", json!({"id": id}));
            }
        });
    }
    page_options(painter, st, sheet, &shown, pu.page + 1);
    // the selected cell's outline and resize handle go over everything
    let Some(sel) = pu.selected.and_then(|s| cells.iter().find(|c| c.id == s)) else { return };
    let rect = sheet.rect(&sel.rect);
    painter.rect_stroke(rect, 0.0, Stroke::new(2.0, t.accent), StrokeKind::Outside);
    let handle = Rect::from_center_size(rect.right_bottom(), Vec2::splat(HANDLE));
    painter.rect_filled(handle, 2.0, t.accent);
    if !crate::panels::detail::host::live(ui) {
        return;
    }
    let out = crate::panels::detail::host::target(
        ui,
        ("print-resize", sel.id),
        handle,
        crate::panels::detail::host::Target::new(crate::i18n::tr("Resize Cell")).drag().pointer_only(),
    );
    let resp = out.response.clone();
    crate::widgets::register_response(format!("print:resize:{}", sel.id), handle, &resp);
    if resp.drag_started() {
        pu.drag = Some(Drag { cell: sel.id, origin: sel.rect, resize: true, press: press_origin(ui, &resp), total: Vec2::ZERO });
    }
    if resp.dragged()
        && let Some(d) = pu.drag.as_mut().filter(|d| d.cell == sel.id && d.resize)
    {
        d.total = resp.interact_pointer_pos().map_or(d.total, |p| p - d.press);
        let (w, h) = (d.origin.w + f64::from(d.total.x / sheet.scale), d.origin.h + f64::from(d.total.y / sheet.scale));
        let threshold = f64::from(SNAP_PX / sheet.scale);
        run(
            app,
            &ctx,
            "print.cell.resize",
            json!({"id": sel.id, "width": w.max(layout::MIN_CELL_IN), "height": h.max(layout::MIN_CELL_IN), "snap": true, "threshold": threshold}),
        );
    }
    if resp.drag_stopped() {
        pu.drag = None;
    }
}

/// The selected cell's numbers, its place in the stack and its photo.
fn inspector(app: &mut LightcraftApp, ui: &mut Ui, t: &Tokens, pu: &mut PrintUi, st: &PrintSettings) {
    let ctx = ui.ctx().clone();
    let Some(cell) = pu.selected.and_then(|id| st.layout.cell(id)) else {
        ui.label(egui::RichText::new(crate::i18n::tr("Click a cell to move, resize or arrange it")).color(t.text_dim));
        return;
    };
    let (id, r, unit) = (cell.id, cell.rect, st.guides.units);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = craft::ui::runtime::env::Env::of(ui).tokens.space.gap.inline;
        if let Some(v) = length(ui, "printCellX", r.x, unit, 0.0, 60.0) {
            run(app, &ctx, "print.cell.move", json!({"id": id, "x": v, "y": r.y}));
        }
        if let Some(v) = length(ui, "printCellY", r.y, unit, 0.0, 60.0) {
            run(app, &ctx, "print.cell.move", json!({"id": id, "x": r.x, "y": v}));
        }
        if let Some(v) = length(ui, "printCellW", r.w, unit, layout::MIN_CELL_IN, 60.0) {
            run(app, &ctx, "print.cell.resize", json!({"id": id, "width": v, "height": r.h}));
        }
        if let Some(v) = length(ui, "printCellH", r.h, unit, layout::MIN_CELL_IN, 60.0) {
            run(app, &ctx, "print.cell.resize", json!({"id": id, "width": r.w, "height": v}));
        }
        for (i, (how, label)) in [("toBack", "Back"), ("backward", "Backward"), ("forward", "Forward"), ("toFront", "Front")].into_iter().enumerate()
        {
            if text_button(ui, &format!("printStack-{i}"), label, false).clicked() {
                run(app, &ctx, "print.cell.stack", json!({"id": id, "order": how}));
            }
        }
        if st.layout.style == Style::CustomPackage {
            if text_button(ui, "printCellPhoto", "Use Active Photo", false).clicked() {
                let active = app.session.active().map(|p| p.0);
                run(app, &ctx, "print.cell.photo", json!({"id": id, "photo": active}));
            }
            if cell.photo.is_some() && text_button(ui, "printCellPhotoClear", "Clear Photo", false).clicked() {
                run(app, &ctx, "print.cell.photo", json!({"id": id, "photo": null}));
            }
        }
        if text_button(ui, "printCellDelete", "Delete", false).clicked() {
            run(app, &ctx, "print.cell.delete", json!({"id": id}));
            pu.selected = None;
        }
    });
}

/// One cell on screen: the photo as it will print (fit or fill, turned, border, stroke).
#[allow(clippy::too_many_arguments)]
fn paint_cell(
    app: &mut LightcraftApp,
    ui: &Ui,
    painter: &egui::Painter,
    st: &PrintSettings,
    cell: Rect,
    photo: Option<PhotoId>,
    sheet: &Sheet,
    inches: &layout::Rect,
) -> Option<Rect> {
    let im = &st.image;
    let t = Tokens::get(ui.ctx());
    if st.guides.show_cells {
        painter.rect_stroke(cell, 0.0, Stroke::new(1.0, t.page_cell), StrokeKind::Inside);
    }
    let border = if st.layout.style.is_package() && im.border_enabled {
        (im.border_width as f32 * sheet.scale).min(cell.width().min(cell.height()).max(2.0) / 2.0 - 1.0).max(0.0)
    } else {
        0.0
    };
    let avail = cell.shrink(border);
    if avail.width() < 1.0 || avail.height() < 1.0 {
        return None;
    }
    // the photo's shape: its cropped size, or 3:2 for a placeholder
    let (nw, nh) = photo.and_then(|id| app.session.catalog.photo(id)).map_or((3.0, 2.0), |p| {
        let (w, h) = lightcraft_engine::export::output_size(p, &ExportOptions::default());
        (w as f64, h as f64)
    });
    let scale = 8.0; // sub-point resolution for the rounding in `place`
    let aw = (f64::from(avail.width()) * scale).round() as usize;
    let ah = (f64::from(avail.height()) * scale).round() as usize;
    let p = place(nw, nh, aw, ah, im.zoom_to_fill, im.rotate_to_fit)?;
    let shown = Rect::from_center_size(avail.center(), vec2(p.w as f32, p.h as f32) / scale as f32);
    let visible = shown.intersect(avail);
    if border > 0.0 {
        let frame = visible.expand(border);
        let c = im.border_color;
        painter.rect_filled(frame.intersect(cell), 0.0, Color32::from_rgb(c[0], c[1], c[2]));
    }
    let clip = painter.with_clip_rect(avail.intersect(painter.clip_rect()));
    let px = (shown.width().max(shown.height()) * 2.0).clamp(64.0, 1024.0) as usize;
    let tex = photo.and_then(|id| cell_thumbnail(app, id, px));
    match tex {
        Some(id) => {
            let mut mesh = egui::Mesh::with_texture(id);
            // an unturned quad maps the texture straight; a turned one (a quarter clockwise) takes
            // the left edge to the top
            let uv: [Pos2; 4] = if p.rotated {
                [pos2(0.0, 1.0), pos2(0.0, 0.0), pos2(1.0, 0.0), pos2(1.0, 1.0)]
            } else {
                [pos2(0.0, 0.0), pos2(1.0, 0.0), pos2(1.0, 1.0), pos2(0.0, 1.0)]
            };
            let corners = [shown.left_top(), shown.right_top(), shown.right_bottom(), shown.left_bottom()];
            for (pos, uv) in corners.into_iter().zip(uv) {
                mesh.vertices.push(egui::epaint::Vertex { pos, uv, color: Color32::WHITE });
            }
            mesh.indices.extend([0, 1, 2, 0, 2, 3]);
            clip.add(egui::Shape::mesh(mesh));
        }
        None => {
            // a photo still to come, and an empty cell
            clip.rect_filled(shown, 0.0, if photo.is_some() { t.page_photo } else { t.page_empty });
        }
    }
    if im.stroke_enabled && im.stroke_width_pt > 0.0 {
        let w = (im.stroke_width_pt as f32 / 72.0 * sheet.scale).max(1.0).min(visible.width().min(visible.height()) / 2.0);
        let c = im.stroke_color;
        painter.rect_stroke(visible, 0.0, Stroke::new(w, Color32::from_rgb(c[0], c[1], c[2])), StrokeKind::Inside);
    }
    if st.guides.show_dimensions {
        let text = format!("{} × {}", fmt_len(inches.w, st.guides.units), fmt_len(inches.h, st.guides.units));
        let galley = painter.layout_no_wrap(text, Tokens::role(ui, TypeRole::Caption), t.photo_mark);
        let at = pos2(cell.center().x - galley.size().x / 2.0, cell.bottom() - galley.size().y - 3.0);
        painter.rect_filled(Rect::from_min_size(at, galley.size()).expand(2.0), 2.0, t.shade(160));
        painter.galley(at, galley, t.photo_mark);
    }
    Some(visible)
}

/// Ask every frame so edits refresh the print preview. Reuse the existing size bucket so the
/// print cell and the grid share one thumbnail. The request also protects the cell's thumbnail
/// from the grid's trim, which runs before the dialog draws.
pub(crate) fn cell_thumbnail(app: &mut LightcraftApp, id: PhotoId, px: usize) -> Option<egui::TextureId> {
    let px = app.renderer.thumb_bucket(id).unwrap_or(px);
    crate::panels::grid::request_thumb(app, id, px, 10);
    app.renderer.thumb(id).map(|tex| tex.id())
}

/// The Page Options as the print draws them ([`compose`]): crop marks at the corners of each
/// photo, the page number at the bottom right and the print settings at the bottom left.
/// Packages draw only the crop marks, as their Cut Guides at each cell's corners
/// ([`compose::has_page_options`]).
fn page_options(painter: &egui::Painter, st: &PrintSettings, sheet: &Sheet, photos: &[Rect], number: usize) {
    let p = &st.page;
    let ink = compose::mark_ink(p.background);
    let ink = Color32::from_rgb(ink[0], ink[1], ink[2]);
    if p.crop_marks {
        let (len, gap) = (compose::CROP_MARK_IN as f32 * sheet.scale, compose::CROP_MARK_GAP_IN as f32 * sheet.scale);
        let stroke = Stroke::new(1.0, ink);
        for r in photos {
            for (corner, dx, dy) in
                [(r.left_top(), -1.0, -1.0), (r.right_top(), 1.0, -1.0), (r.left_bottom(), -1.0, 1.0), (r.right_bottom(), 1.0, 1.0)]
            {
                painter.line_segment([corner + vec2(dx * gap, 0.0), corner + vec2(dx * (gap + len), 0.0)], stroke);
                painter.line_segment([corner + vec2(0.0, dy * gap), corner + vec2(0.0, dy * (gap + len))], stroke);
            }
        }
    }
    let Ok(area) = st.layout.printable() else { return };
    if !compose::has_page_options(st.layout.style) {
        return;
    }
    let area = sheet.rect(&area);
    // an exact size, not a role: page text is scaled to its printed size, so it is not UI text
    let font = egui::FontId::proportional((compose::PAGE_TEXT_PT as f32 / 72.0 * sheet.scale).max(4.0));
    let y = (area.bottom() + sheet.page.bottom()) / 2.0;
    if p.page_numbers {
        painter.text(pos2(area.right(), y), Align2::RIGHT_CENTER, number.to_string(), font.clone(), ink);
    }
    if p.page_info {
        painter.text(pos2(area.left(), y), Align2::LEFT_CENTER, compose::page_info_text(st), font, ink);
    }
}

fn dashed(painter: &egui::Painter, r: Rect, stroke: Stroke) {
    let pts = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
    painter.extend(egui::Shape::dashed_line(&pts, stroke, 5.0, 4.0));
}

/// Rulers along the top and left of the preview, in `unit`, zero at the page's corner.
fn rulers(painter: &egui::Painter, t: &Tokens, sheet: &Sheet, area: Rect, pw: f64, ph: f64, unit: Unit) {
    // a drawn ruler: the numbers stay this exact size to fit between the ticks, not a type role
    let (major, minor) = match unit {
        Unit::Inches => (1.0, 0.25),
        Unit::Centimeters => (1.0, 0.5),
        Unit::Millimeters => (10.0, 5.0),
        Unit::Points => (72.0, 18.0),
    };
    let tick = Stroke::new(1.0, t.text_dim);
    let ink = t.text_dim;
    let top = Rect::from_min_max(area.min, pos2(area.max.x, area.min.y + 20.0));
    let left = Rect::from_min_max(area.min, pos2(area.min.x + 20.0, area.max.y));
    painter.rect_filled(top, 0.0, t.chrome);
    painter.rect_filled(left, 0.0, t.chrome);
    let ticks = |len_in: f64| (0..).map(move |k| f64::from(k) * minor).take_while(move |v| *v <= unit.from_inches(len_in) + 1e-9).take(2000);
    for v in ticks(pw) {
        let x = sheet.page.left() + unit.to_inches(v) as f32 * sheet.scale;
        let is_major = (v / major - (v / major).round()).abs() < 1e-9;
        painter.line_segment([pos2(x, top.bottom()), pos2(x, top.bottom() - if is_major { 10.0 } else { 5.0 })], tick);
        if is_major {
            painter.text(pos2(x + 2.0, top.top() + 1.0), Align2::LEFT_TOP, format!("{}", v.round() as i64), t.font(9.0), ink);
        }
    }
    for v in ticks(ph) {
        let y = sheet.page.top() + unit.to_inches(v) as f32 * sheet.scale;
        let is_major = (v / major - (v / major).round()).abs() < 1e-9;
        painter.line_segment([pos2(left.right(), y), pos2(left.right() - if is_major { 10.0 } else { 5.0 }, y)], tick);
        if is_major {
            painter.text(pos2(left.left() + 1.0, y + 1.0), Align2::LEFT_TOP, format!("{}", v.round() as i64), t.font(9.0), ink);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_read_in_the_ruler_unit() {
        assert_eq!(fmt_len(1.0, Unit::Inches), "1.00 in");
        assert_eq!(fmt_len(1.0, Unit::Millimeters), "25.4 mm");
        assert_eq!(fmt_len(1.0, Unit::Points), "72 pt");
        assert_eq!(trim(4.0), "4");
        assert_eq!(trim(2.5), "2.5");
        assert_eq!(paper_label("a4"), "A4");
        assert_eq!(paper_label("4x6"), "4 × 6 in");
        // The Japanese photo and postcard papers show their customary name and metric size.
        assert_eq!(paper_label("l"), "L判 (89 × 127 mm)");
        assert_eq!(paper_label("postcard"), "はがき (100 × 148 mm)");
        assert_eq!(paper_label("double-postcard"), "往復はがき (148 × 200 mm)");
        assert_eq!(paper_label("6cut"), "六切 (203 × 254 mm)");
        assert_eq!(paper_label("4cut"), "四切 (254 × 305 mm)");
        // The selector resolves an alias stored by print.set to the canonical option.
        assert_eq!(current_paper("はがき"), "postcard");
        assert_eq!(current_paper("L判"), "l");
        assert_eq!(current_paper("Custom"), "custom");
        assert_eq!(paper_label(current_paper("はがき")), "はがき (100 × 148 mm)");
        assert_eq!(paper_label(current_paper("a4")), "A4");
    }
}

#[cfg(test)]
#[path = "print_view_wave110_tests.rs"]
mod wave110_tests;

#[cfg(test)]
#[path = "print_template_flow_tests.rs"]
mod print_template_flow_tests;
