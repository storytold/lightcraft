//! `print.*`: the Print module as commands.
//!
//! The module's state is [`Session::print`] (layout, image settings, page, guides, job), so the
//! app, CLI, control channel and MCP share one print. Lengths are inches in page space (origin at
//! the top-left of the page as printed); cell ids and photo ids are numbers. Nothing here touches
//! the catalog, so none of it is journaled or undoable; saved templates live in prefs.json.
//!
//! * `print.get`, `print.set {layout?, image?, page?, guides?, job?}`, `print.reset`
//! * `print.cell.add|move|resize|delete|stack|photo|page`, `print.layout.autoLayout|newPage|clear`
//! * `print.exportPdf {path, ids?}`
//! * `print.template.list|save|apply|delete|move`, `print.template.export|import` (`.lcprint` files)
//! * `print.template.folder.create|rename|delete`: the Template Browser's folders
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, f64_req};
use crate::print::layout::{Layout, MAX_PAGES, Rect, Snap, Stack, paper_names, paper_size};
use crate::print::template::{
    DEFAULT_FOLDER, FILE_EXT, MAX_FILE, MAX_FOLDERS, MAX_TEMPLATES, PrintSettings, PrintTemplate, clean_folder, clean_name, sort_folders, unique_name,
};
use crate::{Result, Session};

fn rect_json(r: &Rect) -> Value {
    json!({"x": r.x, "y": r.y, "w": r.w, "h": r.h})
}

/// The state, with what a front end needs to draw it (page size, printable area, grid cells).
fn state(s: &Session, photos: usize) -> Value {
    let l = &s.print.layout;
    let mut out = json!({
        "settings": s.print,
        "papers": paper_names().filter_map(|n| paper_size(n).map(|(w, h)| json!({"name": n, "width": w, "height": h}))).collect::<Vec<_>>(),
        "overlaps": l.has_overlaps(),
        "photos": photos,
    });
    if let (Ok((w, h)), Ok(area), Some(o)) = (l.page_size(), l.printable(), out.as_object_mut()) {
        o.insert("pageWidth".into(), json!(w));
        o.insert("pageHeight".into(), json!(h));
        o.insert("printable".into(), rect_json(&area));
        o.insert("pageCount".into(), json!(l.page_count(photos)));
        o.insert("cellsPerPage".into(), json!(l.cells_per_page()));
        if !l.style.is_package() {
            o.insert("gridCells".into(), json!(l.grid_rects().unwrap_or_default().iter().map(rect_json).collect::<Vec<_>>()));
        }
    }
    out
}

fn reply(s: &Session) -> Result<Value> {
    Ok(state(s, s.targets(&Value::Null)?.len()))
}

/// Applies `patch` over `dst`: objects merge key by key, anything else replaces.
fn merge(dst: &mut Value, patch: &Value, depth: usize) {
    match (dst, patch) {
        (Value::Object(d), Value::Object(p)) if depth < 8 => {
            for (k, v) in p {
                match d.get_mut(k) {
                    Some(slot) => merge(slot, v, depth + 1),
                    None => {
                        d.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (d, p) => *d = p.clone(),
    }
}

fn get(s: &mut Session, p: &Value) -> Result<Value> {
    Ok(state(s, s.targets(p)?.len()))
}

fn set(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.set";
    let patch = p.as_object().ok_or_else(|| bad(ID, "params must be an object"))?;
    if let Some(k) = patch.keys().find(|k| !matches!(k.as_str(), "layout" | "image" | "page" | "guides" | "job")) {
        return Err(bad(ID, format!("unknown parameter `{k}` (one of layout, image, page, guides, job)")));
    }
    if let Some(l) = patch.get("layout").and_then(Value::as_object)
        && let Some(k) = l.keys().find(|k| matches!(k.as_str(), "cells" | "pages" | "nextId"))
    {
        return Err(bad(ID, format!("`layout.{k}` is changed with the print.cell.* and print.layout.* commands")));
    }
    let mut value = serde_json::to_value(&s.print).map_err(|e| bad(ID, e.to_string()))?;
    merge(&mut value, p, 0);
    let mut next: PrintSettings = serde_json::from_value(value).map_err(|e| bad(ID, e.to_string()))?;
    // A new paper, orientation or margin may leave cells outside the page: pull them back.
    if next.layout.page.printable().is_ok() {
        next.layout.fit_cells().map_err(|e| bad(ID, e))?;
    }
    next.validate().map_err(|e| bad(ID, e))?;
    s.print = next;
    reply(s)
}

fn reset(s: &mut Session, _: &Value) -> Result<Value> {
    s.print = PrintSettings::default();
    reply(s)
}

fn cell_id(p: &Value, id: &str) -> Result<u32> {
    p.get("id").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).ok_or_else(|| bad(id, "missing cell `id`"))
}

fn opt_f64(p: &Value, key: &str, id: &str) -> Result<Option<f64>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_f64().map(Some).ok_or_else(|| bad(id, format!("`{key}` must be a number"))),
    }
}

/// Snaps `r` (a cell being moved or resized) when the call asks for it.
fn snapped(l: &Layout, guides: &crate::print::layout::Guides, id: u32, r: Rect, p: &Value, resize: bool, cmd: &str) -> Result<Rect> {
    let on = match p.get("snap") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(bad(cmd, "`snap` must be true or false")),
    };
    if !on || guides.snap == Snap::Off {
        return Ok(r);
    }
    let threshold = opt_f64(p, "threshold", cmd)?.unwrap_or(0.1);
    let f = if resize { Layout::snap_resize } else { Layout::snap_move };
    f(l, id, r, guides.snap, guides.grid_size, threshold).map_err(|e| bad(cmd, e))
}

fn cell_add(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.cell.add";
    let (w, h) = (f64_req(p, "width", ID)?, f64_req(p, "height", ID)?);
    let mut next = s.print.layout.clone();
    let id = next.add_cell(w, h).map_err(|e| bad(ID, e))?;
    if let (Some(x), Some(y)) = (opt_f64(p, "x", ID)?, opt_f64(p, "y", ID)?) {
        if let Some(page) = p.get("page").and_then(Value::as_u64) {
            let page = u32::try_from(page).map_err(|_| bad(ID, "`page` is too large"))?;
            next.set_cell_page(id, page).map_err(|e| bad(ID, e))?;
        }
        next.move_cell(id, x, y).map_err(|e| bad(ID, e))?;
    }
    if let Some(v) = p.get("photo").filter(|v| !v.is_null()) {
        let photo = v.as_u64().ok_or_else(|| bad(ID, "`photo` must be a photo id"))?;
        next.set_cell_photo(id, Some(photo)).map_err(|e| bad(ID, e))?;
    }
    s.print.layout = next;
    let cell = s.print.layout.cell(id).cloned();
    Ok(json!({"id": id, "cell": cell, "pages": s.print.layout.pages}))
}

fn cell_move(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.cell.move";
    let id = cell_id(p, ID)?;
    let (x, y) = (f64_req(p, "x", ID)?, f64_req(p, "y", ID)?);
    let mut next = s.print.layout.clone();
    let size = next.cell(id).map(|c| c.rect).ok_or_else(|| bad(ID, format!("no cell {id}")))?;
    let target = snapped(&next, &s.print.guides, id, Rect::new(x, y, size.w, size.h), p, false, ID)?;
    let r = next.move_cell(id, target.x, target.y).map_err(|e| bad(ID, e))?;
    s.print.layout = next;
    Ok(json!({"id": id, "rect": r}))
}

fn cell_resize(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.cell.resize";
    let id = cell_id(p, ID)?;
    let mut next = s.print.layout.clone();
    let cur = next.cell(id).map(|c| c.rect).ok_or_else(|| bad(ID, format!("no cell {id}")))?;
    let want = Rect::new(
        opt_f64(p, "x", ID)?.unwrap_or(cur.x),
        opt_f64(p, "y", ID)?.unwrap_or(cur.y),
        opt_f64(p, "width", ID)?.unwrap_or(cur.w),
        opt_f64(p, "height", ID)?.unwrap_or(cur.h),
    );
    let target = snapped(&next, &s.print.guides, id, want, p, true, ID)?;
    let r = next.resize_cell(id, target).map_err(|e| bad(ID, e))?;
    s.print.layout = next;
    Ok(json!({"id": id, "rect": r}))
}

fn cell_delete(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.cell.delete";
    let id = cell_id(p, ID)?;
    s.print.layout.delete_cell(id).map_err(|e| bad(ID, e))?;
    Ok(json!({"deleted": id, "cells": s.print.layout.cells.len()}))
}

fn cell_stack(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.cell.stack";
    let id = cell_id(p, ID)?;
    let how = match p.get("order").and_then(Value::as_str) {
        Some("toBack") => Stack::ToBack,
        Some("backward") => Stack::Backward,
        Some("forward") => Stack::Forward,
        Some("toFront") => Stack::ToFront,
        _ => return Err(bad(ID, "`order` must be toBack, backward, forward or toFront")),
    };
    s.print.layout.restack(id, how).map_err(|e| bad(ID, e))?;
    Ok(json!({"order": s.print.layout.cells.iter().map(|c| c.id).collect::<Vec<_>>()}))
}

fn cell_photo(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.cell.photo";
    let id = cell_id(p, ID)?;
    let photo = match p.get("photo") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let n = v.as_u64().ok_or_else(|| bad(ID, "`photo` must be a photo id or null"))?;
            if s.catalog.photo(lightcraft_catalog::PhotoId(n)).is_none() {
                return Err(bad(ID, format!("no photo {n}")));
            }
            Some(n)
        }
    };
    s.print.layout.set_cell_photo(id, photo).map_err(|e| bad(ID, e))?;
    Ok(json!({"id": id, "photo": photo}))
}

fn cell_page(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.cell.page";
    let id = cell_id(p, ID)?;
    let page = p.get("page").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).ok_or_else(|| bad(ID, "missing zero-based `page`"))?;
    s.print.layout.set_cell_page(id, page).map_err(|e| bad(ID, e))?;
    Ok(json!({"id": id, "page": page}))
}

fn auto_layout(s: &mut Session, _: &Value) -> Result<Value> {
    s.print.layout.auto_layout().map_err(|e| bad("print.layout.autoLayout", e))?;
    Ok(json!({"pages": s.print.layout.pages, "cells": s.print.layout.cells}))
}

fn new_page(s: &mut Session, _: &Value) -> Result<Value> {
    let page = s.print.layout.new_page().map_err(|e| bad("print.layout.newPage", e))?;
    Ok(json!({"page": page, "pages": s.print.layout.pages, "max": MAX_PAGES}))
}

fn clear(s: &mut Session, _: &Value) -> Result<Value> {
    s.print.layout.clear();
    Ok(json!({"pages": 1, "cells": 0}))
}

/// The file or folder an export writes (`key`), after refusing parameters other than it, `extra`,
/// `ids` and `id`, and photo ids that aren't numbers.
fn export_target<'a>(p: &'a Value, id: &str, key: &str, extra: &[&str]) -> Result<&'a str> {
    let target = p.get(key).and_then(Value::as_str).filter(|s| !s.trim().is_empty()).ok_or_else(|| bad(id, format!("missing {key}")))?;
    let known = |k: &str| k == key || extra.contains(&k) || matches!(k, "ids" | "id");
    if let Some(k) = p.as_object().and_then(|o| o.keys().find(|k| !known(k))) {
        let one_of: Vec<&str> = std::iter::once(key).chain(extra.iter().copied()).chain(["ids"]).collect();
        return Err(bad(id, format!("unknown parameter `{k}` (one of {}; change the print with print.set)", one_of.join(", "))));
    }
    if p.get("ids").is_some_and(|v| v.as_array().is_none_or(|a| a.iter().any(|v| v.as_u64().is_none()))) {
        return Err(bad(id, "ids must be an array of photo ids"));
    }
    if p.get("id").is_some_and(|v| v.as_u64().is_none()) {
        return Err(bad(id, "id must be a photo id"));
    }
    Ok(target)
}

fn export_pdf(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.exportPdf";
    let path = export_target(p, ID, "path", &[])?;
    s.check_write_target(path).map_err(|e| bad(ID, e))?;
    let ids = s.targets_in_shown_order(p)?;
    let settings = s.print.clone();
    // a printer profile that can't be used fails the print before anything renders
    crate::print_color::PrintColorJob::new(&settings.job.color).map_err(|e| bad(ID, e))?;
    let title = std::path::Path::new(path).file_stem().and_then(|n| n.to_str()).unwrap_or("Print").to_string();
    let work = crate::print::compose::prepare(s, &settings, &ids).map_err(|e| bad(ID, e))?;
    let total = work.len() as u64;
    let row = s.activity.start("export", "Printing to PDF", crate::activity::Cancel::No);
    row.progress(0, total);
    let pages = work
        .run(&mut |done, name| {
            row.progress(done as u64, total);
            row.detail(name);
            true
        })
        .map_err(|e| bad(ID, e))?;
    let bytes = crate::print::output::write(&pages, &settings.job, &title).map_err(|e| bad(ID, e))?;
    s.check_write_target(path).map_err(|e| bad(ID, e))?;
    crate::export::write_file(path, &bytes).map_err(|e| bad(ID, e))?;
    Ok(json!({"path": path, "pages": pages.len(), "photos": ids.len(), "bytes": bytes.len()}))
}

fn export_jpeg(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.exportJpeg";
    // Print is off in the web build: refuse before anything renders, as slideshow export does
    if cfg!(target_arch = "wasm32") {
        return Err(bad(ID, "printing to JPEG files needs the desktop app or lightcraft-cli"));
    }
    let folder = export_target(p, ID, "folder", &["name", "quality"])?;
    if p.get("name").is_some_and(|v| !v.is_string() && !v.is_null()) {
        return Err(bad(ID, "name must be a string"));
    }
    let quality = crate::print::output::jpeg_quality(p.get("quality")).map_err(|e| bad(ID, e))?;
    let name = crate::print::output::jpeg_name(p.get("name").and_then(Value::as_str), folder).map_err(|e| bad(ID, e))?;
    s.check_write_target(folder).map_err(|e| bad(ID, e))?;
    let ids = s.targets_in_shown_order(p)?;
    let mut settings = s.print.clone();
    if let Some(q) = quality {
        settings.job.jpeg_quality = q;
    }
    // a printer profile that can't be used, or one JPEG files can't hold, fails before anything renders
    crate::print_color::PrintColorJob::new(&settings.job.color).and_then(|c| c.jpeg_ready()).map_err(|e| bad(ID, e))?;
    let work = crate::print::compose::prepare(s, &settings, &ids).map_err(|e| bad(ID, e))?;
    let total = work.len() as u64;
    let row = s.activity.start("export", "Printing to JPEG files", crate::activity::Cancel::No);
    row.progress(0, total);
    let pages = work
        .run(&mut |done, name| {
            row.progress(done as u64, total);
            row.detail(name);
            true
        })
        .map_err(|e| bad(ID, e))?;
    let guard = s.original_guard();
    let written =
        crate::print::output::write_jpegs(&pages, &settings.job, std::path::Path::new(folder), &name, &guard, &|| false).map_err(|e| bad(ID, e))?;
    Ok(
        json!({"folder": folder, "files": written.files, "pages": pages.len(), "photos": ids.len(), "bytes": written.bytes, "warnings": written.warnings}),
    )
}

// ---- templates ------------------------------------------------------------------------------

fn template_list(s: &Session) -> Value {
    let count = |f: Option<&str>| s.print_templates.iter().filter(|t| t.folder.as_deref() == f).count();
    let folders = std::iter::once(json!({"name": DEFAULT_FOLDER, "default": true, "templates": count(None)}))
        .chain(s.print_template_folders.iter().map(|f| json!({"name": f, "default": false, "templates": count(Some(f))})));
    json!({
        "folders": folders.collect::<Vec<_>>(),
        "templates": s.print_templates.iter().map(|t| json!({
            "name": t.name,
            "folder": t.folder.as_deref().unwrap_or(DEFAULT_FOLDER),
            "style": t.settings.pointer("/layout/style"),
            "settings": t.settings,
        })).collect::<Vec<_>>(),
    })
}

fn template_name(p: &Value, id: &str) -> Result<String> {
    clean_name(p.get("name").and_then(Value::as_str).ok_or_else(|| bad(id, "missing `name`"))?).map_err(|e| bad(id, e))
}

/// The folder `name` names: `None` for [`DEFAULT_FOLDER`], else the listed folder's spelling.
fn find_folder(s: &Session, name: &str, id: &str) -> Result<Option<String>> {
    let name = name.trim();
    if name.eq_ignore_ascii_case(DEFAULT_FOLDER) {
        return Ok(None);
    }
    s.print_template_folders
        .iter()
        .find(|f| f.eq_ignore_ascii_case(name))
        .cloned()
        .map(Some)
        .ok_or_else(|| bad(id, format!("no print template folder `{name}` (see print.template.list)")))
}

/// The `folder` parameter: not given (`None`), or the folder it names (see [`find_folder`]).
fn folder_param(s: &Session, p: &Value, id: &str) -> Result<Option<Option<String>>> {
    match p.get("folder") {
        None => Ok(None),
        Some(Value::String(f)) => find_folder(s, f, id).map(Some),
        Some(_) => Err(bad(id, "`folder` must be a folder name")),
    }
}

/// A user folder named by `key`: the listed folder's spelling. [`DEFAULT_FOLDER`] is refused.
fn user_folder(s: &Session, p: &Value, key: &str, id: &str) -> Result<String> {
    let name = p.get(key).and_then(Value::as_str).ok_or_else(|| bad(id, format!("missing `{key}`")))?;
    find_folder(s, name, id)?.ok_or_else(|| bad(id, format!("“{DEFAULT_FOLDER}” can't be renamed or deleted")))
}

/// The templates and folders before a change, put back by [`save_templates`] when it fails.
type Before = (Vec<PrintTemplate>, Vec<String>);

fn before(s: &Session) -> Before {
    (s.print_templates.clone(), s.print_template_folders.clone())
}

/// Save the preferences after a change to the templates or folders; if that fails, both go back
/// to `before`, so the list matches what is saved and a retry does the same thing.
fn save_templates(s: &mut Session, before: Before) -> Result<()> {
    s.save_prefs_or_undo(|s| (s.print_templates, s.print_template_folders) = before)
}

fn template_save(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.template.save";
    let name = template_name(p, ID)?;
    let folder = folder_param(s, p, ID)?;
    let mut t = PrintTemplate::new(&name, &s.print).map_err(|e| bad(ID, e))?;
    let before = before(s);
    match s.print_templates.iter_mut().find(|x| x.name.eq_ignore_ascii_case(&name)) {
        Some(x) => {
            // a replaced template stays in its folder unless the call names another
            t.folder = folder.unwrap_or_else(|| x.folder.clone());
            *x = t;
        }
        None => {
            if s.print_templates.len() >= MAX_TEMPLATES {
                return Err(bad(ID, format!("at most {MAX_TEMPLATES} templates; delete one first")));
            }
            t.folder = folder.flatten();
            s.print_templates.push(t);
        }
    }
    save_templates(s, before)?;
    Ok(template_list(s))
}

fn template_move(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.template.move";
    let name = template_name(p, ID)?;
    let folder = folder_param(s, p, ID)?.ok_or_else(|| bad(ID, "missing `folder`"))?;
    let i = s
        .print_templates
        .iter()
        .position(|x| x.name.eq_ignore_ascii_case(&name))
        .ok_or_else(|| bad(ID, format!("no print template `{name}` (see print.template.list)")))?;
    let moved = s.print_templates.get(i).is_some_and(|t| t.folder != folder);
    if moved {
        let before = before(s);
        if let Some(t) = s.print_templates.get_mut(i) {
            t.folder = folder;
        }
        save_templates(s, before)?;
    }
    let mut out = template_list(s);
    out["moved"] = json!(moved);
    Ok(out)
}

fn folder_create(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.template.folder.create";
    let name = clean_folder(p.get("name").and_then(Value::as_str).ok_or_else(|| bad(ID, "missing `name`"))?).map_err(|e| bad(ID, e))?;
    if s.print_template_folders.iter().any(|f| f.eq_ignore_ascii_case(&name)) {
        return Err(bad(ID, format!("there is already a folder named “{name}”")));
    }
    if s.print_template_folders.len() >= MAX_FOLDERS {
        return Err(bad(ID, format!("at most {MAX_FOLDERS} folders; delete one first")));
    }
    let before = before(s);
    s.print_template_folders.push(name.clone());
    sort_folders(&mut s.print_template_folders);
    save_templates(s, before)?;
    let mut out = template_list(s);
    out["name"] = json!(name);
    Ok(out)
}

fn folder_rename(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.template.folder.rename";
    let from = user_folder(s, p, "name", ID)?;
    let to = clean_folder(p.get("to").and_then(Value::as_str).ok_or_else(|| bad(ID, "missing `to`"))?).map_err(|e| bad(ID, e))?;
    if s.print_template_folders.iter().any(|f| f.eq_ignore_ascii_case(&to) && *f != from) {
        return Err(bad(ID, format!("there is already a folder named “{to}”")));
    }
    if to == from {
        let mut out = template_list(s);
        out["name"] = json!(to);
        return Ok(out);
    }
    let before = before(s);
    for f in &mut s.print_template_folders {
        if *f == from {
            f.clone_from(&to);
        }
    }
    for t in &mut s.print_templates {
        if t.folder.as_deref() == Some(from.as_str()) {
            t.folder = Some(to.clone());
        }
    }
    sort_folders(&mut s.print_template_folders);
    save_templates(s, before)?;
    let mut out = template_list(s);
    out["name"] = json!(to);
    Ok(out)
}

fn folder_delete(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.template.folder.delete";
    let name = user_folder(s, p, "name", ID)?;
    let before = before(s);
    s.print_template_folders.retain(|f| *f != name);
    let mut moved = 0usize;
    for t in &mut s.print_templates {
        if t.folder.as_deref() == Some(name.as_str()) {
            t.folder = None;
            moved += 1;
        }
    }
    save_templates(s, before)?;
    let mut out = template_list(s);
    out["deleted"] = json!(name);
    out["moved"] = json!(moved);
    Ok(out)
}

fn template_apply(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.template.apply";
    let name = template_name(p, ID)?;
    let t = s
        .print_templates
        .iter()
        .find(|x| x.name.eq_ignore_ascii_case(&name))
        .ok_or_else(|| bad(ID, format!("no print template `{name}` (see print.template.list)")))?;
    s.print = t.settings(&s.print.guides).map_err(|e| bad(ID, e))?;
    reply(s)
}

fn template_delete(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.template.delete";
    let name = template_name(p, ID)?;
    let before = before(s);
    s.print_templates.retain(|x| !x.name.eq_ignore_ascii_case(&name));
    if s.print_templates.len() == before.0.len() {
        return Err(bad(ID, format!("no print template `{name}`")));
    }
    save_templates(s, before)?;
    Ok(template_list(s))
}

fn template_path<'a>(p: &'a Value, id: &str) -> Result<&'a str> {
    p.get("path").and_then(Value::as_str).map(str::trim).filter(|x| !x.is_empty()).ok_or_else(|| bad(id, "missing `path`"))
}

fn template_export(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.template.export";
    let name = template_name(p, ID)?;
    let mut path = std::path::PathBuf::from(template_path(p, ID)?);
    if path.extension().is_none() {
        path.set_extension(FILE_EXT);
    }
    let t = s
        .print_templates
        .iter()
        .find(|x| x.name.eq_ignore_ascii_case(&name))
        .ok_or_else(|| bad(ID, format!("no print template `{name}` (see print.template.list)")))?;
    let bytes = serde_json::to_vec_pretty(&t.to_file()).map_err(|e| crate::EngineError::Other(e.to_string()))?;
    let name = t.name.clone();
    let target = path.to_string_lossy();
    s.check_write_target(&target).map_err(|e| bad(ID, e))?;
    crate::export::write_file(&target, &bytes).map_err(|e| bad(ID, e))?;
    Ok(json!({"name": name, "path": target}))
}

fn template_import(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "print.template.import";
    let path = std::path::Path::new(template_path(p, ID)?);
    let folder = folder_param(s, p, ID)?.flatten();
    let meta = std::fs::metadata(path).map_err(|e| bad(ID, format!("{}: {e}", path.display())))?;
    if !meta.is_file() {
        return Err(bad(ID, format!("{}: not a file", path.display())));
    }
    if meta.len() > MAX_FILE {
        return Err(bad(ID, format!("{}: {} bytes is too large for a print template (at most {} KB)", path.display(), meta.len(), MAX_FILE / 1024)));
    }
    let bytes = crate::read_file::read_regular(path, MAX_FILE).map_err(|e| bad(ID, format!("{}: {e}", path.display())))?;
    let mut t = PrintTemplate::from_file(&bytes).map_err(|e| bad(ID, format!("{}: {e}", path.display())))?;
    if s.print_templates.len() >= MAX_TEMPLATES {
        return Err(bad(ID, format!("at most {MAX_TEMPLATES} templates; delete one first")));
    }
    let name = unique_name(&t.name, &s.print_templates);
    let renamed = name != t.name;
    t.name = name.clone();
    t.folder = folder;
    let before = before(s);
    s.print_templates.push(t);
    save_templates(s, before)?;
    let mut out = template_list(s);
    out["name"] = json!(name);
    out["renamed"] = json!(renamed);
    Ok(out)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(read "print.get", "Print Settings", [], None,
            "{ids?} → {settings: {layout, image, page, guides, job}, papers, pageWidth, pageHeight, printable, pageCount, cellsPerPage, gridCells?, overlaps}; lengths are inches",
            always, get),
        cmd!(query "print.set", "Set Print Settings", [], None,
            "{layout?: {style: singleImage|contactSheet|picturePackage|customPackage, page: {paper, customWidth, customHeight, orientation: portrait|landscape, margins: {top,right,bottom,left}}, grid: {columns, rows, spacingX, spacingY, keepSquare}, spacing}, image?: {zoomToFill, rotateToFit, borderEnabled, borderWidth, borderColor: [r,g,b], strokeEnabled, strokeWidthPt, strokeColor}, page?: {background: [r,g,b], pageNumbers, pageInfo, cropMarks} (Page Options: single image and contact sheet only), guides?: {showRulers, units: in|cm|mm|pt, snap: off|cells|grid, gridSize, showMargins, showBleed, showPageGrid, showCells, showDimensions}, job?: {ppi: 72..720, output: pdf|jpeg (where the dialog prints: print.exportPdf or print.exportJpeg), jpegQuality: 1..100, color?: {profile: {kind: managed, space: srgb|adobeRgb} | {kind: icc, path}, intent: perceptual|relative, blackPointCompensation, brightness: -100..100, contrast: -100..100, sharpen: off|low|standard|high, media: matte|glossy, sixteenBit}}} — merges into the current print; cells and pages change with print.cell.* / print.layout.*; → print.get",
            always, set),
        cmd!(query "print.reset", "Reset Print Settings", [], None, "{} → print.get", always, reset),
        cmd!(query "print.cell.add", "Add Print Cell", [], None,
            "{width, height, x?, y?, page?, photo?} inches; picture/custom package → {id, cell, pages}; the cell goes to the first free spot unless x and y are given",
            always, cell_add),
        cmd!(query "print.cell.move", "Move Print Cell", [], None, "{id, x, y, snap?: bool, threshold?: inches} → {id, rect}; snap uses the guides' snap mode", always, cell_move),
        cmd!(query "print.cell.resize", "Resize Print Cell", [], None,
            "{id, width?, height?, x?, y?, snap?: bool, threshold?} → {id, rect}", always, cell_resize),
        cmd!(query "print.cell.delete", "Delete Print Cell", [], None, "{id}", always, cell_delete),
        cmd!(query "print.cell.stack", "Arrange Print Cell", [], None, "{id, order: toBack|backward|forward|toFront} → {order: cell ids back to front}", always, cell_stack),
        cmd!(query "print.cell.photo", "Set Print Cell Photo", [], None, "{id, photo: photo id | null} (custom package: the photo printed in the cell)", always, cell_photo),
        cmd!(query "print.cell.page", "Move Print Cell to Page", [], None, "{id, page: zero-based}", always, cell_page),
        cmd!(query "print.layout.autoLayout", "Auto Layout", [], None, "{} — packs the package's cells onto as few pages as possible → {pages, cells}", always, auto_layout),
        cmd!(query "print.layout.newPage", "New Print Page", [], None, "{} → {page, pages}", always, new_page),
        cmd!(query "print.layout.clear", "Clear Print Layout", [], None, "{} — removes every cell and extra page", always, clear),
        cmd!(query "print.exportPdf", "Print to PDF", [], None,
            "{path, ids?: photo ids, printed in this order (default: the selection, in the grid's order)} → {path, pages, photos, bytes}; prints the current print.get settings; replaces an existing output, never an original",
            always, export_pdf),
        cmd!(query "print.exportJpeg", "Print to JPEG Files", [], None,
            "{folder, name?: file name prefix (default the folder's name: <name>-001.jpg…), quality?: 1..100 (default the job's jpegQuality; this print only), ids?: photo ids (default selection)} → {folder, files, pages, photos, bytes, warnings}; prints the current print.get settings as one JPEG file per page at the job's resolution and JPEG quality, in its colour target with the profile embedded (a CMYK printer profile is refused); the files are written as .part and take their names together once all are done (a file they replace waits at <file>.prev; a failure tries to move it back, and if that fails too the error names each file name it couldn't put back as it was (holding this print's file, or nothing) and the .prev holding what was there before, if anything was; one that can't be removed afterwards is a warning); refused while another JPEG export writes into the folder; replaces existing outputs, never an original; desktop and CLI only",
            always, export_jpeg),
        cmd!(read "print.template.list", "Print Templates", [], None,
            "{} → {folders: [{name, default, templates: count}] (\"User Templates\" first, then the others by name), templates: [{name, folder, style, settings}]}",
            always, |s, _| Ok(template_list(s))),
        cmd!(query "print.template.save", "Save Print Template", [], None,
            "{name, folder?}: saves the layout, image settings, page and job (not the cells' photos or the guides) in `folder` (default \"User Templates\"); an existing name (any case) is replaced and stays in its folder unless `folder` is given → print.template.list",
            always, template_save),
        cmd!(query "print.template.apply", "Apply Print Template", [], None, "{name} → print.get", always, template_apply),
        cmd!(query "print.template.delete", "Delete Print Template", [], None, "{name} → print.template.list", always, template_delete),
        cmd!(query "print.template.move", "Move Print Template to Folder", [], None,
            "{name, folder}: lists the template in another Template Browser folder (\"User Templates\" or one made with print.template.folder.create); its name and settings stay → print.template.list + {moved: false when it was already there}",
            always, template_move),
        cmd!(query "print.template.folder.create", "New Print Template Folder", [], None,
            "{name}: a Template Browser folder (1 to 80 characters without control characters, not \"User Templates\", unique ignoring ASCII case, at most 100); the name is a label, not a path, so `/` and `\\` are kept as typed; kept while empty → print.template.list + {name}",
            always, folder_create),
        cmd!(query "print.template.folder.rename", "Rename Print Template Folder", [], None,
            "{name, to}: renames a folder and keeps its templates in it; \"User Templates\" can't be renamed → print.template.list + {name}",
            always, folder_rename),
        cmd!(query "print.template.folder.delete", "Delete Print Template Folder", [], None,
            "{name}: deletes a folder; its templates move to \"User Templates\", which can't be deleted → print.template.list + {deleted, moved: templates moved}",
            always, folder_delete),
        cmd!(query "print.template.export", "Export Print Template", [], None,
            "{name, path}: writes the template as a .lcprint JSON file ({format, version, name, settings}, without the template's folder; `.lcprint` is added when the path has no extension); replaces an existing file, never an original → {name, path}",
            always, template_export),
        cmd!(query "print.template.import", "Import Print Template", [], None,
            "{path: a .lcprint file (at most 256 KB), folder? (default \"User Templates\")}: checked like a saved template (format, version, name, every setting; cell photos and guides are dropped) and added under its name; a name taken (any case) gets \" (2)\"… → print.template.list + {name, renamed}",
            always, template_import),
    ]
}
