//! Export presets: built-in ones ([`crate::export::builtin_presets`]) and the user's, saved with the
//! library. `app.export {preset}` (desktop app, MCP, `lightcraft-cli run`) starts from a preset's
//! params; the call's own params override them, and a size it names replaces the preset's whole size
//! (see [`Session::export_params`]).

use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd};
use crate::export::{ExportPreset, builtin_presets};
use crate::{Result, Session};

impl Session {
    /// Built-in presets followed by the user's.
    pub fn all_export_presets(&self) -> Vec<(ExportPreset, bool)> {
        builtin_presets().into_iter().map(|p| (p, true)).chain(self.export_presets.iter().cloned().map(|p| (p, false))).collect()
    }

    /// The user's export presets, renamed where they shadow a built-in: the built-ins are looked up
    /// first, so a preset whose name matches one of them (in any case) could never be selected or
    /// exported, and the save path refuses a built-in's name. Such a preset gets a free name of its
    /// own (`<name> (mine)`, then a number when that is taken too), keeping its settings.
    pub(crate) fn rename_shadowing_export_presets(&mut self) {
        let builtins: Vec<String> = builtin_presets().into_iter().map(|p| p.name).collect();
        // the names that may not be taken: the built-ins', and every user preset's own
        let mut taken: Vec<String> = builtins.clone();
        taken.extend(self.export_presets.iter().map(|p| p.name.clone()));
        for preset in self.export_presets.iter_mut() {
            if !builtins.iter().any(|b| b.eq_ignore_ascii_case(&preset.name)) {
                continue;
            }
            let base = format!("{} (mine)", preset.name);
            let mut name = base.clone();
            let mut n = 2;
            while taken.iter().any(|t| t.eq_ignore_ascii_case(&name)) {
                name = format!("{base} {n}");
                n += 1;
            }
            taken.push(name.clone());
            preset.name = name;
        }
    }

    /// `app.export` params with a named `preset` expanded: the preset's params, overridden by the
    /// call's own (`preset` itself removed). A size the call names replaces the preset's whole size,
    /// whichever size param each uses. Unknown preset names are an error.
    pub fn export_params(&self, p: &Value) -> std::result::Result<Value, String> {
        self.export_params_or(p, crate::export::ExportFormat::default())
    }

    /// [`Session::export_params`] for a caller that writes `fallback` to a `path` naming no format
    /// (see [`crate::export::ExportOptions::export_format`]).
    pub fn export_params_or(&self, p: &Value, fallback: crate::export::ExportFormat) -> std::result::Result<Value, String> {
        let Some(name) = p.get("preset").and_then(Value::as_str) else { return Ok(p.clone()) };
        let (preset, _) = self
            .all_export_presets()
            .into_iter()
            .find(|(x, _)| x.name.eq_ignore_ascii_case(name.trim()))
            .ok_or_else(|| format!("unknown export preset `{name}` (see export.presets)"))?;
        // a preset saved by another version may hold keys this one doesn't know: not the caller's typo
        let mut out = crate::export::ExportOptions::known_keys(&preset.params);
        let size = |k: &str| crate::export::ExportOptions::SIZE_PARAMS.contains(&k);
        if let (Some(o), Some(own)) = (out.as_object_mut(), p.as_object()) {
            // the size params are read in a fixed order, not "the call's first": a preset's `resize`
            // or `longEdge` left in place would win over the call's `percent`
            if own.iter().any(|(k, v)| size(k) && !v.is_null()) {
                // `dontEnlarge` isn't part of the size: the preset's stays, also one inside its `resize`,
                // unless the call's `resize` has its own (one beside `resize` would win over it)
                let flag = |v: Option<&Value>| v.and_then(|v| v.get("dontEnlarge")).and_then(Value::as_bool);
                if flag(own.get("resize")).is_some() {
                    o.remove("dontEnlarge");
                } else if let (Some(nested), None | Some(Value::Null)) = (flag(o.get("resize")), o.get("dontEnlarge")) {
                    o.insert("dontEnlarge".to_string(), json!(nested));
                }
                // (a `fit` beside a size of the preset's is about that size; one alone is about whatever the call asks for)
                let sized = o.iter().any(|(k, v)| size(k) && !v.is_null());
                o.retain(|k, _| !size(k) && !(sized && k == "fit"));
            }
            for (k, v) in own.iter().filter(|(k, _)| *k != "preset") {
                // a null size or `dontEnlarge` is "not given": it leaves the preset's as it is
                if (size(k) || k == "dontEnlarge") && v.is_null() && o.contains_key(k) {
                    continue;
                }
                o.insert(k.clone(), v.clone());
            }
        }
        // the preset's depth is judged against the format written, known only now (`path`); a
        // depth the call passes itself is the caller's, and validated as such
        if p.get("bitDepth").is_none_or(|d| d.is_null()) {
            crate::export::ExportOptions::drop_unfit_depth(&mut out, fallback);
        }
        Ok(out)
    }
}

fn list(s: &Session) -> Value {
    Value::Array(s.all_export_presets().into_iter().map(|(p, builtin)| json!({"name": p.name, "builtin": builtin, "params": p.params})).collect())
}

/// Params that describe a destination or a selection, not the export settings.
const NOT_SETTINGS: &[&str] = &["ids", "path", "dir", "preset"];

fn save(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "export.savePreset";
    let name = p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(ID, "missing `name`"))?;
    if builtin_presets().iter().any(|b| b.name.eq_ignore_ascii_case(name)) {
        return Err(bad(ID, format!("`{name}` is a built-in preset; choose another name")));
    }
    let mut params = match p.get("params") {
        Some(v @ Value::Object(_)) => v.clone(),
        Some(_) => return Err(bad(ID, "`params` must be an object of app.export params")),
        // a stored setting, not the caller's typo: a depth it holds that its `format` lacks was
        // written before #1952 and is dropped, as Export with Previous does; without `format`
        // it is judged when the preset exports
        None => {
            let last = s.last_export.as_ref().ok_or_else(|| bad(ID, "no `params` and no previous export to save"))?;
            let mut last = crate::export::ExportOptions::known_keys(last);
            if last.get("format").is_some_and(Value::is_string) {
                crate::export::ExportOptions::drop_unfit_depth(&mut last, Default::default());
            }
            last
        }
    };
    if let Some(o) = params.as_object_mut() {
        o.retain(|k, _| !NOT_SETTINGS.contains(&k.as_str()));
    }
    // a preset that app.export would refuse is refused here, where the typo is on screen; without
    // `format`, its `bitDepth` is judged when it exports, against the format written then
    let format = params.get("format").and_then(Value::as_str).map(|_| crate::export::ExportOptions::export_format(&params, Default::default()));
    crate::export::ExportOptions::validate_as(ID, &params, format)?;
    let preset = ExportPreset { name: name.to_string(), params };
    match s.export_presets.iter_mut().find(|x| x.name.eq_ignore_ascii_case(name)) {
        Some(x) => *x = preset,
        None => s.export_presets.push(preset),
    }
    s.save_prefs()?;
    Ok(list(s))
}

fn delete(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "export.deletePreset";
    let name = p.get("name").and_then(Value::as_str).ok_or_else(|| bad(ID, "missing `name`"))?;
    let before = s.export_presets.len();
    s.export_presets.retain(|x| !x.name.eq_ignore_ascii_case(name.trim()));
    if s.export_presets.len() == before {
        return Err(bad(ID, format!("no user export preset `{name}`")));
    }
    s.save_prefs()?;
    Ok(list(s))
}

/// `export.addToPhotos`: there is a runner (the desktop app and lightcraft-cli on macOS).
#[cfg(not(target_arch = "wasm32"))]
fn photos_enabled(s: &Session) -> std::result::Result<(), String> {
    match &s.apple_photos {
        Some(_) => Ok(()),
        None => Err(crate::apple_photos::unavailable().into()),
    }
}

/// `export.addToPhotos {paths, album?, wait?}`: add files already on disk to Apple Photos, as a
/// job: here (the default without a window: lightcraft-cli, the MCP server, scripts), or on a
/// worker thread (the default in the desktop app, which answers control requests on its UI
/// thread and must not wait minutes for Photos; see [`Session::apple_photos_background`]).
#[cfg(not(target_arch = "wasm32"))]
fn add_to_photos(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "export.addToPhotos";
    let runner = s.apple_photos.clone().ok_or_else(|| bad(ID, crate::apple_photos::unavailable()))?;
    if let Some(k) = p.as_object().and_then(|o| o.keys().find(|k| !matches!(k.as_str(), "paths" | "album" | "wait"))) {
        return Err(bad(ID, format!("unknown parameter `{k}` (one of paths, album, wait)")));
    }
    let paths: Vec<String> = match p.get("paths") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().map(str::to_string))
            .collect::<Option<_>>()
            .ok_or_else(|| bad(ID, "`paths` must be an array of file paths"))?,
        _ => return Err(bad(ID, "missing `paths` (an array of absolute file paths)")),
    };
    let album = match p.get("album") {
        None | Some(Value::Null) => "",
        Some(Value::String(a)) => a.as_str(),
        Some(_) => return Err(bad(ID, "`album` must be a string")),
    };
    // a window (UI thread) doesn't wait by default; a one-shot process must, or it would end
    // in the middle of the import
    let wait = match p.get("wait") {
        None | Some(Value::Null) => !s.apple_photos_background,
        // the desktop app answers on its window's thread, which never waits for Photos
        Some(Value::Bool(true)) if s.apple_photos_background => {
            return Err(bad(
                ID,
                "`wait: true` isn't available in the desktop app: the import runs in the background; its outcome comes from export.photosImports {job}",
            ));
        }
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(bad(ID, "`wait` must be true or false")),
    };
    let job = crate::apple_photos::import_job(&runner, &s.apple_photos_imports, paths, album, !wait, Some(&s.activity)).map_err(|e| bad(ID, e))?;
    match job.outcome() {
        Some(crate::apple_photos::Outcome::Failed(e)) => Err(bad(ID, e)),
        _ => Ok(job.json()),
    }
}

/// `export.photosImports {job?}`: this session's Apple Photos imports, or one of them.
#[cfg(not(target_arch = "wasm32"))]
fn photos_imports(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "export.photosImports";
    match p.get("job") {
        None | Some(Value::Null) => Ok(json!({"imports": s.apple_photos_imports.all().iter().map(|j| j.json()).collect::<Vec<_>>()})),
        Some(v) => {
            let id = v.as_u64().ok_or_else(|| bad(ID, "`job` must be an import number"))?;
            s.apple_photos_imports.get(id).map(|j| j.json()).ok_or_else(|| bad(ID, format!("no import {id} (see export.photosImports)")))
        }
    }
}

/// `export.queue`: the kept exports, each with what stands in its way.
fn queue(s: &mut Session, _: &Value) -> Result<Value> {
    let queue = s.export_queue();
    let batches: Vec<Value> = queue
        .batches()
        .map(|(b, waiting)| {
            let mut v = json!({
                "id": b.id,
                "state": if waiting { "waiting" } else { "held" },
                "queuedAt": b.queued_at,
                "photos": b.photos.len(),
                "format": b.options.format,
                "dir": b.dir,
                "problems": s.export_problems(b),
            });
            if let Some(path) = &b.exact {
                v["exact"] = json!(path);
            }
            v
        })
        .collect();
    let mut reply = json!({"batches": batches});
    if let Some(why) = queue.not_read() {
        reply["notRead"] = json!(why);
    }
    Ok(reply)
}

/// An export is kept: one that waits, or one held from an earlier session.
fn has_kept_export(s: &Session) -> std::result::Result<(), String> {
    let queue = s.export_queue();
    if queue.batches().next().is_some() { Ok(()) } else { Err(queue.not_read().unwrap_or("no exports are waiting").to_string()) }
}

/// `export.queue.clear {id?}`.
fn clear_queue(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "export.queue.clear";
    // (a mistyped `id` must not clear everything)
    if let Some(k) = p.as_object().and_then(|o| o.keys().find(|k| *k != "id")) {
        return Err(bad(ID, format!("unknown parameter `{k}` (only id)")));
    }
    let id = match p.get("id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or_else(|| bad(ID, "`id` must be a batch number"))?),
    };
    let cleared = s.clear_exports(id);
    if let Some(id) = id.filter(|_| cleared == 0) {
        return Err(bad(ID, format!("no waiting export {id} (see export.queue)")));
    }
    let mut reply = json!({"cleared": cleared});
    if let Some(why) = s.export_queue_unsaved() {
        reply["notSaved"] = json!(why);
    }
    Ok(reply)
}

pub fn specs() -> Vec<CommandSpec> {
    #[allow(unused_mut)]
    let mut v = vec![
        cmd!(query "export.contactSheet", "Export Contact Sheet PDF", [], None,
            "{path, ids?: photo ids (default selection), paper?: a4|letter, landscape?: bool, columns?: 1..8, rows?: 1..10, captions?: bool} → {path, pages, photos, bytes, notSaved?}; replaces an existing output, never an original; `notSaved` is the error when the History boundaries of the sheet's photos could not be saved (the sheet is written)",
            always, |s, p| {
                let path = p.get("path").and_then(Value::as_str).filter(|s| !s.trim().is_empty()).ok_or_else(|| bad("export.contactSheet", "missing path"))?;
                s.check_write_target(path).map_err(|e| bad("export.contactSheet", e))?;
                let mut work = crate::contact_sheet::prepare(s, p).map_err(|e| bad("export.contactSheet", e))?;
                let history = std::mem::take(&mut work.history);
                let doc = work.run(&mut |_, _| true).map_err(|e| bad("export.contactSheet", e))?;
                s.check_write_target(path).map_err(|e| bad("export.contactSheet", e))?;
                crate::export::write_file(path, &doc.bytes).map_err(|e| bad("export.contactSheet", e))?;
                // The sheet is written: a boundary that can't be recorded or saved is told beside the reply, not instead
                // of it. Here the save is the one after the command (`not_saved_in_result`), the record the rest.
                s.not_saved_in_result = true;
                let saved = s.record_history_exports(history);
                let mut reply = json!({"path": path, "pages": doc.pages, "photos": doc.photos, "bytes": doc.bytes.len()});
                if let Err(e) = saved {
                    reply["notSaved"] = json!(e.to_string());
                }
                Ok(reply)
            }
        ),
        cmd!(
            "export.presets",
            "Export Presets",
            [],
            None,
            "{} → [{name, builtin, params}] (use with app.export {preset: name, …overrides})",
            always,
            |s, _| Ok(list(s))
        ),
        cmd!(
            "export.savePreset",
            "Save Export Preset",
            [],
            None,
            "{name, params?: app.export params (default: the last export's)} — adds or replaces a user preset, saved with the library → presets",
            always,
            save
        ),
        cmd!("export.deletePreset", "Delete Export Preset", [], None, "{name} — removes a user preset → presets", always, delete),
        cmd!(
            query "export.checkTarget",
            "Check Output Path",
            [],
            None,
            "{path} — fails when writing `path` would replace a photo's original (or its XMP sidecar) in the library; front ends call it before saving a render or screenshot to a user-given path → {path}",
            always,
            |s, p| {
                let path = p.get("path").and_then(Value::as_str).ok_or_else(|| bad("export.checkTarget", "missing `path`"))?;
                s.check_write_target(path).map_err(|e| bad("export.checkTarget", e))?;
                Ok(json!({"path": path}))
            }
        ),
        cmd!(
            read "export.queue",
            "Waiting Exports",
            [],
            None,
            "{} → {batches: [{id, state: waiting|held, queuedAt, photos: count, format, dir, exact?, problems: [{kind: photoGone|originalMissing|destinationMissing, photo?, path}]}], notRead?: why} (oldest first; waiting: behind an export of this session, held: kept from an earlier one, starts only when asked; notRead: the library's export-queue.json couldn't be read or replaced, so waiting exports aren't kept)",
            always,
            queue
        ),
        cmd!(
            query "export.queue.clear",
            "Discard Waiting Exports",
            ["File"],
            None,
            "{id?: batch (default all)} → {cleared, notSaved?}: removes waiting and held exports; one that waits behind an export of this session no longer starts. `notSaved` is the error when the library's export-queue.json couldn't be written (tried again with the next change)",
            has_kept_export,
            clear_queue
        ),
    ];
    // Apple Events to Photos' import command (macOS); not in the web build. Not journaled: a
    // replay must not import again.
    #[cfg(not(target_arch = "wasm32"))]
    v.push(cmd!(
        query "export.addToPhotos",
        "Add to Apple Photos",
        [],
        None,
        "{paths: [absolute file paths], album?: name (an album at the top level of Photos, made when missing; default none), wait?} → once Photos is done, {job, running: false, requested, album, imported, ids: [Photos media item ids], warning?}; with wait: false, at once {job, running: true, requested, album} and the outcome later from export.photosImports {job}. wait defaults to true without a window (lightcraft-cli, the MCP server) and to false in the desktop app, where wait: true is refused (its control requests are answered on the UI thread, which never waits for Photos). macOS: asks Photos to import the files (the first time, macOS asks the user to allow LightCraft to control Photos). One import runs at a time, and an export adding to Photos reserves it before writing: another is refused until it ends. app.export does this for the files it writes with `addToPhotos: true`",
        photos_enabled,
        add_to_photos
    ));
    #[cfg(not(target_arch = "wasm32"))]
    v.push(cmd!(
        query "export.photosImports",
        "Apple Photos Imports",
        [],
        None,
        "{job?} → {imports: [{job, running, exporting?, requested, album, imported?, ids?, warning?, error?, skipped?}]} (this session's, oldest first), or the one job: how Add to Apple Photos is getting on (exporting: reserved by an export still writing its files)",
        always,
        photos_imports
    ));
    v
}
