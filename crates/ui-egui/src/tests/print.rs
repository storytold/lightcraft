//! The Print dialog, driven through the control channel: styles, cells dragged and resized with
//! real pointer input, Auto Layout, pages, templates and the PDF.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::Dialog;
use crate::tests_fixtures::SyntheticLibrary;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(30);

fn demo(services: Services) -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.settle(T);
    h
}

fn rect(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no widget {id}"))
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.settle(T);
}

fn drag(h: &mut Headless, id: &str, dx: f32, dy: f32) {
    let r = h.request("ui.dragWidget", json!({"id": id, "dx": dx, "dy": dy, "steps": 8}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.settle(T);
}

/// Scrolls the settings pane until `id` shows (its middle is inside its clipped hit area), as a person scrolls to a
/// control below the pane's edge: the framework's settings rows are taller, and Page Setup starts below the fold of a
/// 900 pt window.
fn reveal(h: &mut Headless, id: &str) {
    for _ in 0..16 {
        let target = rect(h, id);
        let seen = h.app.widget_hits.iter().rev().find(|(w, _)| w == id).map(|(_, hit)| hit.interact_rect).expect("a registered hit");
        if seen.contains(target.center()) {
            return;
        }
        // below the pane's edge: scroll down; above it: up
        let dy = if target.center().y > seen.center().y { -60.0 } else { 60.0 };
        // the wheel over the pane's column, halfway down the window
        let at = egui::pos2(target.center().x, h.size.y * 0.5);
        let r = h.request("ui.move", json!({"x": at.x, "y": at.y}), T);
        assert_eq!(r["ok"], true, "{r}");
        let r = h.request("ui.scroll", json!({"dy": dy}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(T);
    }
    panic!("{id} never scrolled into view");
}

fn cmd(h: &mut Headless, id: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": id, "params": params}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.settle(T);
    r["result"].clone()
}

/// The first page's MediaBox width and height in points.
fn media_box(pdf: &[u8]) -> (f64, f64) {
    let text = String::from_utf8_lossy(pdf);
    let at = text.find("/MediaBox [").expect("a MediaBox") + "/MediaBox [".len();
    let nums: Vec<f64> = text[at..].split(']').next().unwrap().split_whitespace().map(|v| v.parse().unwrap()).collect();
    (nums[2], nums[3])
}

fn open_print(h: &mut Headless) {
    cmd(h, "dialog.print", json!({}));
    assert!(matches!(h.app.ui.dialog, Some(Dialog::Print)));
    assert!(has(h, "print:page"), "the page is on screen");
}

/// Screen points per inch of the page shown.
fn scale(h: &Headless) -> f32 {
    rect(h, "print:page").width() / h.app.session.print.layout.page_size().unwrap().0 as f32
}

fn cell_rect(h: &Headless, id: u32) -> lightcraft_engine::print::layout::Rect {
    h.app.session.print.layout.cell(id).unwrap().rect
}

#[test]
fn the_print_dialog_opens_from_the_menu_command_and_closes() {
    let mut h = demo(Services::default());
    open_print(&mut h);
    assert!(has(&h, "button:printStyle-0") && has(&h, "check:printZoomFill") && has(&h, "button:dialogOk"));
    assert!(rect(&h, "print:pageLabel").width() > 0.0);
    click(&mut h, "button:dialogCancel");
    assert!(h.app.ui.dialog.is_none());
}

#[test]
fn style_buttons_and_checkboxes_run_print_set() {
    let mut h = demo(Services::default());
    open_print(&mut h);
    click(&mut h, "button:printStyle-1");
    assert_eq!(h.app.session.print.layout.style, lightcraft_engine::print::layout::Style::ContactSheet);
    assert!(has(&h, "drag:printColumns") && has(&h, "print:gridcell:0"));
    click(&mut h, "check:printZoomFill");
    click(&mut h, "check:printStroke");
    assert!(h.app.session.print.image.zoom_to_fill && h.app.session.print.image.stroke_enabled);
    reveal(&mut h, "button:printOrientation-1");
    click(&mut h, "button:printOrientation-1");
    assert_eq!(h.app.session.print.layout.page.orientation, lightcraft_engine::print::layout::Orientation::Landscape);
    let p = rect(&h, "print:page");
    assert!(p.width() > p.height(), "the page is drawn landscape");
    reveal(&mut h, "button:printUnits-2");
    click(&mut h, "button:printUnits-2");
    assert_eq!(h.app.session.print.guides.units, lightcraft_engine::print::layout::Unit::Millimeters);
    reveal(&mut h, "check:printShowGrid");
    click(&mut h, "check:printShowGrid");
    assert!(h.app.session.print.guides.show_page_grid);
}

#[test]
fn cells_are_added_dragged_resized_and_arranged() {
    let mut h = demo(Services::default());
    open_print(&mut h);
    click(&mut h, "button:printStyle-3");
    // snapping off, so the pointer maths is exact
    cmd(&mut h, "print.set", json!({"guides": {"snap": "off"}}));
    click(&mut h, "button:printAddCell-4");
    click(&mut h, "button:printAddCell-1");
    let cells: Vec<u32> = h.app.session.print.layout.cells.iter().map(|c| c.id).collect();
    assert_eq!(cells.len(), 2);
    assert_eq!(h.app.session.print.layout.cells[0].rect.w, 4.0);
    assert!(has(&h, &format!("print:cell:{}", cells[0])));

    // drag the first cell with the pointer: the move is in inches, through print.cell.move
    let before = cell_rect(&h, cells[0]);
    let s = scale(&h);
    drag(&mut h, &format!("print:cell:{}", cells[0]), 0.0, 100.0);
    let after = cell_rect(&h, cells[0]);
    assert!((after.y - before.y - f64::from(100.0 / s)).abs() < 0.05, "moved {} in, expected {}", after.y - before.y, 100.0 / s);
    assert!((after.x - before.x).abs() < 0.05);
    assert_eq!(h.app.ui.print.selected, Some(cells[0]));

    // resize with its corner handle
    let r0 = cell_rect(&h, cells[0]);
    drag(&mut h, &format!("print:resize:{}", cells[0]), 30.0, 20.0);
    let r1 = cell_rect(&h, cells[0]);
    assert!((r1.w - r0.w - f64::from(30.0 / s)).abs() < 0.05 && (r1.h - r0.h - f64::from(20.0 / s)).abs() < 0.05, "{r0:?} → {r1:?}");
    assert_eq!((r1.x, r1.y), (r0.x, r0.y), "the top-left corner stays");

    // arrange: Front moves it last
    click(&mut h, "button:printStack-3");
    assert_eq!(h.app.session.print.layout.cells.last().unwrap().id, cells[0]);
    click(&mut h, "button:printStack-0");
    assert_eq!(h.app.session.print.layout.cells.first().unwrap().id, cells[0]);

    // the inspector's delete
    click(&mut h, "button:printCellDelete");
    assert_eq!(h.app.session.print.layout.cells.len(), 1);
    assert_eq!(h.app.ui.print.selected, None);
}

#[test]
fn dragging_a_cell_snaps_to_its_neighbour_when_snap_is_on() {
    let mut h = demo(Services::default());
    open_print(&mut h);
    click(&mut h, "button:printStyle-3");
    cmd(&mut h, "print.set", json!({"layout": {"spacing": 0.0}}));
    click(&mut h, "button:printAddCell-0");
    click(&mut h, "button:printAddCell-0");
    let ids: Vec<u32> = h.app.session.print.layout.cells.iter().map(|c| c.id).collect();
    assert_eq!(h.app.session.print.guides.snap, lightcraft_engine::print::layout::Snap::Cells);
    let a = cell_rect(&h, ids[0]);
    // park the second cell away from the first, then drag it back to 0.06 in from the first's right edge
    cmd(&mut h, "print.cell.move", json!({"id": ids[1], "x": a.right() + 0.8, "y": a.y}));
    let s = scale(&h);
    drag(&mut h, &format!("print:cell:{}", ids[1]), -(0.74 * s), 0.0);
    let r = cell_rect(&h, ids[1]);
    assert!((r.x - a.right()).abs() < 1e-6, "snapped to the neighbour's edge: {} vs {}", r.x, a.right());
    // with snapping off the same drag lands where the pointer put it
    cmd(&mut h, "print.set", json!({"guides": {"snap": "off"}}));
    cmd(&mut h, "print.cell.move", json!({"id": ids[1], "x": a.right() + 0.8, "y": a.y}));
    drag(&mut h, &format!("print:cell:{}", ids[1]), -(0.74 * s), 0.0);
    let r = cell_rect(&h, ids[1]);
    assert!((r.x - (a.right() + 0.06)).abs() < 0.05 && r.x > a.right() + 0.01, "unsnapped: {}", r.x - a.right());
}

#[test]
fn auto_layout_new_page_and_clear_buttons() {
    let mut h = demo(Services::default());
    open_print(&mut h);
    click(&mut h, "button:printStyle-2");
    for _ in 0..3 {
        click(&mut h, "button:printAddCell-4");
    }
    for _ in 0..3 {
        click(&mut h, "button:printAddCell-5");
    }
    let before_pages = h.app.session.print.layout.pages;
    // scramble everything onto one spot, then pack
    cmd(&mut h, "print.layout.autoLayout", json!({}));
    click(&mut h, "button:printAutoLayout");
    assert!(!h.app.session.print.layout.has_overlaps());
    assert!(h.app.session.print.layout.pages >= before_pages.min(2));
    let pages = h.app.session.print.layout.pages;
    click(&mut h, "button:printNewPage");
    assert_eq!(h.app.session.print.layout.pages, pages + 1);
    assert_eq!(h.app.ui.print.page as u32, pages, "the new page is shown");
    // the next-page button stays on the last page
    click(&mut h, "button:printPageNext");
    assert_eq!(h.app.ui.print.page as u32, pages);
    click(&mut h, "button:printPagePrev");
    assert_eq!(h.app.ui.print.page as u32, pages - 1);
    click(&mut h, "button:printClear");
    assert_eq!((h.app.session.print.layout.cells.len(), h.app.session.print.layout.pages), (0, 1));
    assert_eq!(h.app.ui.print.page, 0);
}

#[test]
fn templates_save_apply_and_delete_from_the_dialog() {
    let mut h = demo(Services::default());
    open_print(&mut h);
    click(&mut h, "button:printStyle-1");
    cmd(&mut h, "print.set", json!({"layout": {"grid": {"columns": 5, "rows": 6}}}));
    h.app.ui.print.template_name = "Sheet 5x6".into();
    click(&mut h, "button:printSaveTemplate");
    assert_eq!(h.app.session.print_templates.len(), 1);
    cmd(&mut h, "print.reset", json!({}));
    assert!(has(&h, "button:printTemplateApply-0"));
    click(&mut h, "button:printTemplateApply-0");
    assert_eq!(h.app.session.print.layout.grid.columns, 5);
    click(&mut h, "button:printTemplateDelete-0");
    assert!(h.app.session.print_templates.is_empty());
}

#[test]
fn templates_export_and_import_from_the_dialog() {
    let dir = std::env::temp_dir().join(format!("lightcraft-ui-print-templates-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("Sheet 5x6.lcprint").to_string_lossy().to_string();
    let suggested = Arc::new(Mutex::new(Vec::<String>::new()));
    let names = suggested.clone();
    let (save_to, pick) = (file.clone(), file.clone());
    let services = Services {
        save_print_template: Some(Box::new(move |name: &str| {
            names.lock().unwrap().push(name.to_string());
            Some(save_to.clone())
        })),
        pick_print_templates: Some(Box::new(move || vec![pick.clone()])),
        ..Default::default()
    };
    let mut h = demo(services);
    open_print(&mut h);
    click(&mut h, "button:printStyle-1");
    cmd(&mut h, "print.set", json!({"layout": {"grid": {"columns": 5, "rows": 6}}}));
    h.app.ui.print.template_name = "Sheet 5x6".into();
    click(&mut h, "button:printSaveTemplate");
    click(&mut h, "button:printTemplateExport-0");
    assert_eq!(*suggested.lock().unwrap(), vec!["Sheet 5x6.lcprint".to_string()]);
    assert!(std::path::Path::new(&file).is_file());
    click(&mut h, "button:printTemplateImport");
    let names: Vec<&str> = h.app.session.print_templates.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["Sheet 5x6", "Sheet 5x6 (2)"]);
    assert_eq!(h.app.session.print_templates[1].settings, h.app.session.print_templates[0].settings);
    assert!(has(&h, "button:printTemplateExport-1"), "the imported template is listed");
    let _ = std::fs::remove_dir_all(dir);
}

/// Each template's name and folder (`None`: User Templates).
fn template_folders(h: &Headless) -> Vec<(String, Option<String>)> {
    h.app.session.print_templates.iter().map(|t| (t.name.clone(), t.folder.clone())).collect()
}

/// The text the last frame painted inside the widget `id`.
fn text_in(h: &Headless, id: &str) -> Vec<String> {
    let r = rect(h, id);
    h.view
        .painted_shapes()
        .into_iter()
        .filter_map(|s| match s {
            egui::epaint::Shape::Text(t) if r.contains(t.visual_bounding_rect().center()) => Some(t.galley.job.text.clone()),
            _ => None,
        })
        .collect()
}

/// Drags the widget `from` onto the center of the widget `to`.
fn drag_onto(h: &mut Headless, from: &str, to: &str) {
    let (a, b) = (rect(h, from).center(), rect(h, to).center());
    drag(h, from, b.x - a.x, b.y - a.y);
}

#[test]
fn the_template_browser_makes_folders_and_saves_into_one() {
    let mut h = demo(Services::default());
    open_print(&mut h);
    assert!(has(&h, "printTemplateFolder-0"), "User Templates is listed");
    assert!(!has(&h, "printTemplateFolder-1"));
    click(&mut h, "button:printTemplateNewFolder");
    assert!(has(&h, "field:printFolderName"));
    h.app.ui.print.folder_edit.as_mut().unwrap().name = "Weddings".into();
    click(&mut h, "button:printFolderOk");
    assert_eq!(h.app.session.print_template_folders, ["Weddings"]);
    assert!(h.app.ui.print.folder_edit.is_none());
    assert!(has(&h, "printTemplateFolder-1"));
    assert_eq!(h.app.ui.print.save_folder, SaveFolder::Named("Weddings".into()), "a new folder is where Save goes");
    // a name taken is refused, and the field stays open
    click(&mut h, "button:printTemplateNewFolder");
    h.app.ui.print.folder_edit.as_mut().unwrap().name = "weddings".into();
    click(&mut h, "button:printFolderOk");
    assert!(h.app.ui.print.folder_edit.is_some());
    click(&mut h, "button:printFolderCancel");
    assert!(h.app.ui.print.folder_edit.is_none());
    assert_eq!(h.app.session.print_template_folders.len(), 1);

    h.app.ui.print.template_name = "Sheet".into();
    click(&mut h, "button:printSaveTemplate");
    // nothing picked: Save puts this one where it belongs on its own, User Templates
    h.app.ui.print.save_folder = SaveFolder::Unpicked;
    h.app.ui.print.template_name = "Plain".into();
    click(&mut h, "button:printSaveTemplate");
    assert_eq!(template_folders(&h), [("Sheet".into(), Some("Weddings".into())), ("Plain".into(), None)]);
    // a folder's row opens and closes its list
    assert!(has(&h, "printTemplate-0"));
    click(&mut h, "printTemplateFolder-1");
    assert!(!has(&h, "printTemplate-0"), "a closed folder hides its templates");
    assert!(has(&h, "printTemplate-1"));
    click(&mut h, "printTemplateFolder-1");
    assert!(has(&h, "printTemplate-0"));
}

#[test]
fn saving_over_a_template_keeps_its_folder_until_one_is_picked() {
    let mut h = demo(Services::default());
    open_print(&mut h);
    cmd(&mut h, "print.template.folder.create", json!({"name": "Weddings"}));
    cmd(&mut h, "print.template.save", json!({"name": "Sheet", "folder": "Weddings"}));
    h.app.ui.print.template_name = "Sheet".into();
    click(&mut h, "button:printSaveTemplate");
    assert_eq!(template_folders(&h), [("Sheet".into(), Some("Weddings".into()))], "the Folder selector was not touched");
    assert_eq!(text_in(&h, "combo:printSaveFolder"), ["Weddings"], "the Folder selector shows the template's folder");
    click(&mut h, "combo:printSaveFolder");
    click(&mut h, "item:printSaveFolder-0");
    assert_eq!(text_in(&h, "combo:printSaveFolder"), ["User Templates"], "the Folder selector shows the folder picked");
    click(&mut h, "button:printSaveTemplate");
    assert_eq!(template_folders(&h), [("Sheet".into(), None)], "User Templates was picked");
}

#[test]
fn a_template_dragged_onto_a_folder_moves_there() {
    let mut h = demo(Services::default());
    open_print(&mut h);
    cmd(&mut h, "print.template.folder.create", json!({"name": "Weddings"}));
    cmd(&mut h, "print.template.save", json!({"name": "Plain"}));
    let settings = h.app.session.print_templates[0].settings.clone();
    drag_onto(&mut h, "printTemplate-0", "printTemplateFolder-1");
    assert_eq!(template_folders(&h), [("Plain".into(), Some("Weddings".into()))]);
    assert_eq!(h.app.session.print_templates[0].settings, settings, "only the folder changes");
    assert!(h.app.ui.print.dragging_template.is_none());
    // and back onto User Templates
    drag_onto(&mut h, "printTemplate-0", "printTemplateFolder-0");
    assert_eq!(template_folders(&h), [("Plain".into(), None)]);
    // a drop anywhere else leaves it where it is
    drag(&mut h, "printTemplate-0", 0.0, 300.0);
    assert_eq!(template_folders(&h), [("Plain".into(), None)]);
    assert!(h.app.ui.print.dragging_template.is_none());
}

#[test]
fn a_templates_menu_moves_it_and_a_folders_menu_renames_and_deletes() {
    let mut h = demo(Services::default());
    open_print(&mut h);
    cmd(&mut h, "print.template.folder.create", json!({"name": "Weddings"}));
    cmd(&mut h, "print.template.save", json!({"name": "Plain"}));
    let r = h.request("ui.clickWidget", json!({"id": "printTemplate-0", "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    assert_eq!(h.request("ui.hoverWidget", json!({"id": "item:printTemplateMoveMenu-0"}), T)["ok"], true);
    h.settle(T);
    click(&mut h, "item:printTemplateMove-0-1");
    assert_eq!(template_folders(&h), [("Plain".into(), Some("Weddings".into()))]);

    let r = h.request("ui.clickWidget", json!({"id": "printTemplateFolder-1", "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    click(&mut h, "item:printFolderRename-1");
    assert_eq!(h.app.ui.print.folder_edit.as_ref().and_then(|e| e.from.as_deref()), Some("Weddings"));
    h.app.ui.print.folder_edit.as_mut().unwrap().name = "Family".into();
    click(&mut h, "button:printFolderOk");
    assert_eq!(h.app.session.print_template_folders, ["Family"]);
    assert_eq!(template_folders(&h), [("Plain".into(), Some("Family".into()))]);

    // Delete Folder asks first; its templates then go to User Templates
    let r = h.request("ui.clickWidget", json!({"id": "printTemplateFolder-1", "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    click(&mut h, "item:printFolderDelete-1");
    assert_eq!(h.app.session.print_template_folders, ["Family"], "nothing is deleted before the confirmation");
    click(&mut h, "button:printFolderDeleteCancel");
    assert_eq!(h.app.session.print_template_folders, ["Family"]);
    h.app.ui.print.delete_folder = Some("Family".into());
    h.settle(T);
    click(&mut h, "button:printFolderDeleteConfirm");
    assert!(h.app.session.print_template_folders.is_empty());
    assert_eq!(template_folders(&h), [("Plain".into(), None)]);
    assert!(h.app.ui.print.delete_folder.is_none());

    // User Templates has New Folder… but no Rename or Delete
    let r = h.request("ui.clickWidget", json!({"id": "printTemplateFolder-0", "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    assert!(has(&h, "item:printFolderNew-0"));
    assert!(!has(&h, "item:printFolderRename-0") && !has(&h, "item:printFolderDelete-0"));
}

#[test]
fn template_files_need_the_hosts_file_dialogs() {
    let mut h = demo(Services::default());
    open_print(&mut h);
    h.app.ui.print.template_name = "Plain".into();
    click(&mut h, "button:printSaveTemplate");
    assert!(has(&h, "button:printTemplateApply-0"));
    assert!(!has(&h, "button:printTemplateExport-0"), "no save dialog: no Export…");
    assert!(!has(&h, "button:printTemplateImport"), "no open dialog: no Import…");
}

#[test]
fn print_to_pdf_picks_a_file_and_runs_in_the_background() {
    let asked = Arc::new(Mutex::new(Vec::<crate::pick::PickRequest>::new()));
    let requests = asked.clone();
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let written = bytes.clone();
    let services = Services {
        picker: Some(Box::new(move |req| {
            requests.lock().unwrap().push(req);
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(Ok(vec!["Print.pdf".into()])).unwrap();
            Ok(rx)
        })),
        write_shared: Some(Arc::new(move |path, data| {
            assert_eq!(path, "Print.pdf");
            *written.lock().unwrap() = data.to_vec();
            Ok(())
        })),
        ..Default::default()
    };
    let mut h = demo(services);
    open_print(&mut h);
    cmd(&mut h, "print.set", json!({"layout": {"page": {"paper": "5x7", "orientation": "landscape"}}, "job": {"ppi": 100.0}}));
    click(&mut h, "button:dialogOk");
    assert!(h.app.ui.dialog.is_none(), "the dialog closes once the print has started");
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.last_export_result.is_some()), "the print did not finish");
    let req = asked.lock().unwrap();
    assert_eq!(req[0].file_name.as_deref(), Some("Print.pdf"));
    let b = bytes.lock().unwrap();
    assert!(b.starts_with(b"%PDF-"));
    let (pw, ph) = media_box(&b);
    assert!((pw - 504.0).abs() < 1.0 && (ph - 360.0).abs() < 1.0, "7 x 5 in, got {pw} x {ph} pt");
    assert_eq!(h.app.last_export_result.as_ref().unwrap()["files"][0]["print"], true);
}

/// Print To › JPEG Files (#4675): the dialog's Print button asks for a folder and writes one JPEG
/// file per page there in the background, named after the folder.
#[test]
fn print_to_jpeg_files_picks_a_folder_and_writes_a_file_per_page() {
    let dir = std::env::temp_dir().join(format!("lightcraft-ui-print-jpeg-{}", std::process::id())).join("Lab order");
    let _ = std::fs::remove_dir_all(&dir);
    let folder = dir.to_string_lossy().into_owned();
    let asked = Arc::new(Mutex::new(Vec::<crate::pick::PickRequest>::new()));
    let requests = asked.clone();
    let picked = folder.clone();
    let services = Services {
        picker: Some(Box::new(move |req| {
            requests.lock().unwrap().push(req);
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(Ok(vec![picked.clone()])).unwrap();
            Ok(rx)
        })),
        write_shared: Some(Arc::new(|_, _| Ok(()))),
        ..Default::default()
    };
    let mut h = demo(services);
    open_print(&mut h);
    cmd(&mut h, "print.set", json!({"layout": {"page": {"paper": "5x7", "orientation": "landscape"}}, "job": {"ppi": 100.0}}));
    // the Print Job panel is at the bottom of the settings column: scroll down to it, as a person would
    let r = h.request("ui.hoverWidget", json!({"id": "combo:printPaper"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..4 {
        h.request("ui.scroll", json!({"dy": -600.0}), T);
        h.settle(T);
    }
    assert!(!has(&h, "drag:printJpegQuality"), "a PDF has no JPEG quality");
    click(&mut h, "button:printOutput-1");
    assert_eq!(h.app.session.print.job.output, lightcraft_engine::print::PrintOutput::Jpeg);
    assert!(has(&h, "drag:printJpegQuality"));
    click(&mut h, "button:dialogOk");
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.last_export_result.is_some()), "the print did not finish");
    assert_eq!(asked.lock().unwrap()[0].kind, crate::pick::PickKind::Folder);
    let result = h.app.last_export_result.as_ref().unwrap()["files"][0].clone();
    assert_eq!((result["print"].as_bool(), result["folder"].as_str()), (Some(true), Some(folder.as_str())));
    let files = result["files"].as_array().unwrap();
    assert_eq!(files.len() as u64, result["pages"].as_u64().unwrap());
    assert!(files[0].as_str().unwrap().ends_with("Lab order-001.jpg"), "{result}");
    for f in files {
        let jpg = std::fs::read(f.as_str().unwrap()).unwrap();
        assert!(jpg.starts_with(&[0xFF, 0xD8]), "{f}");
    }
    let _ = std::fs::remove_dir_all(dir.parent().unwrap());
}

#[test]
fn printing_shows_a_row_in_the_activity_stack_and_stops() {
    let mut app = LightcraftApp::new(
        lightcraft_engine::Session::with_demo(),
        Services { write_shared: Some(Arc::new(|_, _| panic!("a stopped print wrote a file"))), ..Default::default() },
    );
    app.session.execute("print.set", &json!({"layout": {"style": "contactSheet"}, "job": {"ppi": 300.0}})).unwrap();
    let ids: Vec<_> = app.session.catalog.photos().take(12).map(|p| p.id.0).collect();
    crate::export_task::start_print(&mut app, &json!({"path": "Stop.pdf", "ids": ids})).unwrap();
    let rows = app.session.activity.list();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!((rows[0].kind, rows[0].label.as_str()), ("export", "Printing to PDF"));
    assert!(rows[0].cancellable);
    app.session.activity.cancel(rows[0].id).unwrap();
    let task = app.export.take().unwrap();
    assert!(task.cancel.load(std::sync::atomic::Ordering::Relaxed));
    drop(task);
    assert!(app.session.activity.list().is_empty(), "the row goes with the print");
}

#[test]
fn the_print_menu_item_needs_a_photo_and_is_listed() {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    assert!(crate::menus::ui_enabled(&app, "dialog.print"));
    let empty = LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
    assert!(!crate::menus::ui_enabled(&empty, "dialog.print"));
}

#[test]
fn the_print_dialog_fits_the_window_with_its_buttons_on_screen() {
    for size in [[1400.0, 900.0], [1100.0, 760.0]] {
        for style in ["singleImage", "customPackage"] {
            let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
            let mut h = Headless::new(app, size, 1.0);
            h.settle(T);
            cmd(&mut h, "print.set", json!({"layout": {"style": style}}));
            if style == "customPackage" {
                cmd(&mut h, "print.cell.add", json!({"width": 4, "height": 6}));
            }
            open_print(&mut h);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, h.size);
            let dialog = rect(&h, "dialog:window");
            assert!(screen.contains_rect(dialog), "{style} at {size:?}: dialog {dialog:?} runs off the window");
            for b in ["button:dialogOk", "button:dialogCancel"] {
                assert!(dialog.contains_rect(rect(&h, b)), "{style} at {size:?}: {b} is outside the dialog");
            }
        }
    }
}

#[test]
fn print_job_colour_controls_reach_the_job_and_the_pdf() {
    use lightcraft_engine::print_color::{PrintIntent, PrintMedia, PrintProfile, PrintSharpen};
    let dir = std::env::temp_dir().join(format!("lightcraft-print-ui-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let icc = dir.join("Baryta Paper.icc");
    std::fs::write(&icc, lightcraft_codecs::icc::write_named(lightcraft_codecs::NamedSpace::AdobeRgb)).unwrap();
    let picked = icc.to_string_lossy().into_owned();
    let services = Services { png: None, pick_display_profile: Some(Box::new(move || vec![picked.clone()])), ..Default::default() };
    let mut h = demo(services);
    open_print(&mut h);
    // the Print Job panel is at the bottom of the settings column: scroll down to it, as a person would
    let r = h.request("ui.hoverWidget", json!({"id": "combo:printPaper"}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..4 {
        h.request("ui.scroll", json!({"dy": -600.0}), T);
        h.settle(T);
    }
    let job = |h: &Headless| h.app.session.print.job.color.clone();
    assert_eq!(job(&h).intent, PrintIntent::Perceptual);
    assert!(!has(&h, "item:printProfile-other"), "the menu is closed");

    click(&mut h, "button:printIntent-1");
    assert_eq!(job(&h).intent, PrintIntent::Relative);
    click(&mut h, "check:printBpc");
    assert!(!job(&h).black_point_compensation);
    click(&mut h, "button:printSharpen-3");
    click(&mut h, "button:printMedia-0");
    assert_eq!((job(&h).sharpen, job(&h).media), (PrintSharpen::High, PrintMedia::Matte));
    click(&mut h, "check:print16bit");
    assert!(!job(&h).sixteen_bit);
    drag(&mut h, "drag:printBrightness", 30.0, 0.0);
    assert!(job(&h).brightness > 0.0, "{}", job(&h).brightness);

    // a printer profile from the picker
    click(&mut h, "combo:printProfile");
    click(&mut h, "item:printProfile-other");
    assert_eq!(job(&h).profile, PrintProfile::Icc { path: icc.clone() });

    // the PDF uses it: converted pages, the profile named as the output intent, 8 bits
    cmd(
        &mut h,
        "print.set",
        json!({"layout": {"style": "contactSheet", "grid": {"columns": 1, "rows": 1}, "page": {"paper": "4x6"}}, "job": {"ppi": 72.0}}),
    );
    let ids: Vec<u64> = h.app.session.catalog.photos().take(1).map(|p| p.id.0).collect();
    let out = dir.join("colour.pdf");
    cmd(&mut h, "print.exportPdf", json!({"path": out, "ids": ids}));
    let text = String::from_utf8_lossy(&std::fs::read(&out).unwrap()).into_owned();
    assert!(text.contains("/OutputIntents") && text.contains("/BitsPerComponent 8") && text.contains("/ICCBased"));

    // back to Managed by Printer
    click(&mut h, "combo:printProfile");
    click(&mut h, "item:printProfile-adobeRgb");
    assert_eq!(job(&h).profile, PrintProfile::Managed { space: lightcraft_engine::print_color::ManagedSpace::AdobeRgb });
}

#[test]
fn the_print_preview_does_not_rebuild_thumbnails_every_frame() {
    // This counts thumbnail requests across print-cell sizes, not native-image throughput.
    // Keep the demo's twelve-photo contact sheet with real files that decode cheaply.
    let library = SyntheticLibrary::with_photos("print-thumbnail-reuse", 12);
    let mut h = Headless::new(library.app(), [1400.0, 900.0], 1.0);
    assert!(h.settle(T), "the print thumbnail fixture settles");
    assert_eq!(h.app.session.catalog.len(), 12, "the contact sheet retains twelve photos");
    let before = h.app.renderer.thumb_jobs_built;
    assert!(before > 0, "the fixture exercises actual thumbnail jobs");
    cmd(&mut h, "dialog.print", json!({}));
    for style in ["contactSheet", "picturePackage", "singleImage"] {
        cmd(&mut h, "print.set", json!({"layout": {"style": style}}));
        if style == "picturePackage" {
            // the same photo in cells of different sizes
            cmd(&mut h, "print.cell.add", json!({"width": 2.0, "height": 2.5}));
            cmd(&mut h, "print.cell.add", json!({"width": 5.0, "height": 7.0}));
        }
        assert!(h.settle(Duration::from_secs(5)), "{style}: the dialog settles");
        let built = h.app.renderer.thumb_jobs_built;
        for _ in 0..60 {
            h.step();
        }
        assert_eq!(h.app.renderer.thumb_jobs_built, built, "{style}: no thumbnail is rebuilt while nothing changes");
        assert_eq!(h.app.renderer.in_flight(), 0, "{style}");
    }
    assert!(h.app.renderer.thumb_jobs_built - before < 50, "{} jobs", h.app.renderer.thumb_jobs_built - before);
}

#[test]
fn page_options_checkboxes_set_the_page_and_hide_for_packages() {
    let mut h = demo(Services::default());
    open_print(&mut h);
    let scroll = |h: &mut Headless, dy: f32| {
        let r = h.request("ui.hoverWidget", json!({"id": "combo:printPaper"}), T);
        assert_eq!(r["ok"], true, "{r}");
        for _ in 0..4 {
            h.request("ui.scroll", json!({"dy": dy}), T);
            h.settle(T);
        }
    };
    // the Page panel is below Page Setup: scroll down to it
    scroll(&mut h, -600.0);
    for (id, on) in [("check:printPageNumbers", 0), ("check:printPageInfo", 1), ("check:printCropMarks", 2)] {
        click(&mut h, id);
        let p = &h.app.session.print.page;
        assert_eq!([p.page_numbers, p.page_info, p.crop_marks].iter().filter(|v| **v).count(), on + 1, "{id}");
    }
    let p = &h.app.session.print.page;
    assert!(p.page_numbers && p.page_info && p.crop_marks);
    scroll(&mut h, 600.0);
    click(&mut h, "button:printStyle-1");
    assert!(has(&h, "check:printCropMarks"), "a contact sheet has Page Options");
    // Lightroom's packages have no page numbers or page info (they have Cut Guides, tested below)
    click(&mut h, "button:printStyle-2");
    assert!(!has(&h, "check:printPageNumbers") && !has(&h, "check:printPageInfo"));
}

#[test]
fn picture_package_and_custom_package_pages_can_print_cut_guide() {
    let mut h = demo(Services::default());
    open_print(&mut h);
    let scroll = |h: &mut Headless, dy: f32| {
        // The pointer position from the last widget interaction stays over the settings column,
        // so scrolling keeps working even after combo:printPaper is out of view.
        for _ in 0..4 {
            h.request("ui.scroll", json!({"dy": dy}), T);
            h.settle(T);
        }
    };
    // picture package (style 2) and custom package (style 3) both offer Cut Guides, not the
    // Page Options: only crop marks, reusing page.cropMarks, labelled for packages
    for style in ["button:printStyle-2", "button:printStyle-3"] {
        click(&mut h, style);
        scroll(&mut h, -600.0);
        assert!(has(&h, "check:printCropMarks"), "{style}: a package has Cut Guides");
        assert!(!has(&h, "check:printPageNumbers") && !has(&h, "check:printPageInfo"), "{style}: packages have no page numbers or page info");
        assert!(h.painted_text().iter().any(|t| t == "Cut Guides"), "{style}: the checkbox is labelled Cut Guides: {:?}", h.painted_text());
        assert!(!h.painted_text().iter().any(|t| t == "Crop Marks"), "{style}: packages do not label it Crop Marks: {:?}", h.painted_text());
        assert!(!h.app.session.print.page.crop_marks);
        click(&mut h, "check:printCropMarks");
        assert!(h.app.session.print.page.crop_marks, "{style}: Cut Guides sets crop_marks");
        click(&mut h, "check:printCropMarks");
        assert!(!h.app.session.print.page.crop_marks, "{style}: the reuse keeps reading page.cropMarks");
        scroll(&mut h, 600.0);
    }
}

/// The mean brightness (0–765) of the photo as the print page paints it: the pixels inside the
/// image the page draws from the photo's thumbnail.
fn page_photo_brightness(h: &Headless, id: lightcraft_catalog::PhotoId) -> f32 {
    let page = rect(h, "print:page");
    let tex = h.app.renderer.thumb(id).expect("the photo has a thumbnail").id();
    let shown = h
        .view
        .painted_shapes()
        .iter()
        .find_map(|s| match s {
            egui::epaint::Shape::Mesh(m) if m.texture_id == tex && page.contains_rect(m.calc_bounds()) => Some(m.calc_bounds()),
            _ => None,
        })
        .expect("the page draws the photo's thumbnail")
        .shrink(2.0);
    let img = h.paint();
    let w = img.size[0];
    let (mut sum, mut n) = (0.0f32, 0.0f32);
    for y in shown.top() as usize..shown.bottom() as usize {
        for x in shown.left() as usize..shown.right() as usize {
            let c = img.pixels[y * w + x];
            sum += f32::from(c.r()) + f32::from(c.g()) + f32::from(c.b());
            n += 1.0;
        }
    }
    assert!(n > 100.0, "the photo covers part of the page: {shown:?}");
    sum / n
}

/// A photo edited where no grid or filmstrip shows it (Detail with the filmstrip hidden) has a
/// thumbnail from before the edit. The print page shows the photo as it is now (#4849).
#[test]
fn the_print_page_shows_an_edit_made_after_the_thumbnail() {
    let mut h = demo(Services::default());
    let id = h.app.session.visible_cloned()[0];
    cmd(&mut h, "library.select", json!({"ids": [id.0]}));
    let before = h.app.renderer.textures.get(&crate::render::Slot::Thumb(id)).map(|t| t.key).expect("the grid drew the photo's thumbnail");
    open_print(&mut h);
    h.settle(T);
    let unedited = page_photo_brightness(&h, id);
    h.app.ui.dialog = None;
    h.settle(T);
    assert_eq!(h.request("ui.set", json!({"view": "detail"}), T)["ok"], true);
    h.app.ui.filmstrip = false;
    h.settle(T);
    cmd(&mut h, "develop.set", json!({"control": "light.exposure", "value": 2.0}));
    let stale = h.app.renderer.textures.get(&crate::render::Slot::Thumb(id)).map(|t| t.key);
    assert_eq!(stale, Some(before), "nothing on screen asked for the edited thumbnail yet");
    open_print(&mut h);
    h.settle(T);
    let edited = page_photo_brightness(&h, id);
    assert!(edited > unedited * 1.2, "the print page shows the photo 2 EV brighter, not as it was before the edit ({edited} vs {unedited})");
}
use crate::dialogs::print_view::SaveFolder;
