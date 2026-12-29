use super::{Dialog, LightcraftApp, Value, json};

/// The Delete key in an album: a normal album loses the selected photos (`album.removePhotos`),
/// which stay in the library and their folder; a smart album keeps them (its rules decide) and
/// says so. True when the key was handled here, false outside albums (then it deletes the photos
/// from the library). Photo ▸ Delete Photo still deletes from the library everywhere.
pub fn delete_in_album(app: &mut LightcraftApp, ctx: &egui::Context) -> bool {
    let lightcraft_engine::LibrarySource::Album(aid) = app.session.source else { return false };
    let Some(album) = app.session.catalog.album(aid) else { return false };
    if album.is_smart() {
        app.toast(ctx, crate::i18n::tr("Smart albums update automatically: change their rules, or use Photo → Delete Photo"));
        return true;
    }
    if app.session.selected().is_empty() {
        return true;
    }
    match app.run("album.removePhotos", json!({"id": aid.0})) {
        Ok(r) => {
            let n = r["removed"].as_u64().unwrap_or(0);
            let name = r["album"].as_str().unwrap_or_default().to_string();
            let what = crate::i18n::tr_format!("{n} photo{}", if n == 1 { "" } else { "s" }, n = n);
            app.toast(ctx, crate::i18n::tr_format!("Removed {what} from {name}", what = what, name = name));
        }
        Err(e) => app.toast(ctx, e),
    }
    true
}

/// With Settings → General → "Confirm before deleting" on, open the confirmation dialog instead
/// of deleting; true when it did (the dialog's OK runs `photo.delete`). The dialog counts the
/// selected photos that are not in Recently Deleted already, the ones that move.
pub fn confirm_delete(app: &mut LightcraftApp) -> bool {
    if !app.ui.settings.confirm_delete {
        return false;
    }
    let count = app.session.selected().iter().filter(|id| app.session.catalog.photo(**id).is_some_and(|p| !p.deleted)).count();
    if count == 0 {
        return false;
    }
    app.ui.dialog = Some(Dialog::ConfirmDelete { count });
    true
}

/// Platform-appropriate label for revealing a file in the system file manager.
pub fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Show in Finder"
    } else if cfg!(target_os = "windows") {
        "Show in Explorer"
    } else {
        "Show in File Manager"
    }
}

/// Help ▸ Open Log Folder: reveal the host's log file in the system file manager, so it can be
/// attached to a report without hunting for the settings folder (#260).
pub(super) fn open_log_folder(app: &mut LightcraftApp) -> Result<Value, String> {
    let path = app.services.log_file.clone().ok_or("this session keeps no log file")?;
    if reveal_path(app, &path)? {
        return Ok(json!({"path": path, "background": true}));
    }
    Ok(json!({"path": path}))
}

/// Reveal one path, a file or a folder (Open Log Folder, a sidebar folder row's Show in File
/// Manager): on a worker thread where the host has `reveal_many` (Linux, whose D-Bus call and
/// fallback opener can take seconds), else with `reveal` in place. `Ok(true)` when it runs in
/// the background, so it has only started; its error is then a toast.
pub fn reveal_path(app: &mut LightcraftApp, path: &str) -> Result<bool, String> {
    if let Some(reveal) = app.services.reveal_many.clone() {
        reveal_in_background(app, reveal, vec![path.to_string()])?;
        return Ok(true);
    }
    let reveal = app.services.reveal.as_mut().ok_or("not available here")?;
    reveal(path)?;
    Ok(false)
}

/// Run a reveal on a worker thread (the file manager's D-Bus call and fallback opener can take
/// seconds; review on #4653). When it ends, its error is toasted, and so is a fallback that
/// opened one folder while other paths are elsewhere. The command's own result only means the
/// reveal was started.
fn reveal_in_background(app: &mut LightcraftApp, reveal: crate::services::RevealManyFn, paths: Vec<String>) -> Result<(), String> {
    crate::tasks::spawn(
        app,
        "Show in File Manager",
        Some("revealFiles"),
        move || reveal(&paths),
        |app, ctx, result| match result {
            Ok(crate::services::Revealed::All) => {}
            Ok(crate::services::Revealed::OneFolder { folder, missed }) => app.toast(ctx, partial_reveal_text(&folder, missed)),
            Err(e) => app.toast_error(ctx, e),
        },
    )
}

/// The toast for a reveal that opened only `folder`, with `missed` paths in other folders.
fn partial_reveal_text(folder: &str, missed: usize) -> String {
    if missed == 1 {
        crate::i18n::tr_format!(
            "The file manager couldn't select the photos, so only {folder} opened; 1 photo in another folder isn't shown",
            folder = folder
        )
    } else {
        crate::i18n::tr_format!(
            "The file manager couldn't select the photos, so only {folder} opened; {n} photos in other folders aren't shown",
            folder = folder,
            n = missed
        )
    }
}

/// Reveal photos' originals in the system file manager (issue #4652): `{ids}` / `{id}` or, when
/// omitted, the selection. On hosts with `reveal_many` (Linux `FileManager1.ShowItems`) every
/// file is selected in one window, the active photo's first; when the file manager can't select
/// them, only the active photo's folder (or the first listed photo's) opens, and a toast says
/// how many photos in other folders aren't shown. Elsewhere one photo is revealed (macOS
/// `open -R`, Windows `explorer /select`): the active photo when it is among the targets, else
/// the first listed.
pub(super) fn show_in_finder(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    let ids = app.session.targets(p).map_err(|e| e.to_string())?;
    if ids.is_empty() {
        return Err("no photo selected".into());
    }
    let mut paths = Vec::new();
    for id in &ids {
        if let Some(lightcraft_engine::catalog::Source::File { path }) = app.session.catalog.photo(*id).map(|photo| photo.source.clone()) {
            paths.push(path);
        }
    }
    if paths.is_empty() {
        return Err("none of the selected photos has a file (demo scene)".into());
    }
    if let Some(reveal_many) = app.services.reveal_many.clone() {
        // the host opens the first file's folder when it can't select, so that is the active photo's
        if let Some(active) = active_file_path(app).and_then(|active| paths.iter().position(|p| *p == active)) {
            paths[..=active].rotate_right(1);
        }
        reveal_in_background(app, reveal_many, paths.clone())?;
        let first = paths.first().cloned().unwrap_or_default();
        return Ok(json!({"path": first, "paths": paths, "background": true}));
    }
    let active_path =
        active_file_path(app).filter(|active| paths.contains(active)).or_else(|| paths.into_iter().next()).ok_or("no photo selected")?;
    let reveal = app.services.reveal.as_mut().ok_or("not available here")?;
    reveal(&active_path)?;
    Ok(json!({"path": active_path}))
}

/// The active photo's file path, if it has one.
fn active_file_path(app: &LightcraftApp) -> Option<String> {
    let photo = app.session.active().and_then(|id| app.session.catalog.photo(id))?;
    match &photo.source {
        lightcraft_engine::catalog::Source::File { path } => Some(path.clone()),
        _ => None,
    }
}

/// The folder the active photo was imported from, as the sidebar's Folders section counts it (a
/// photo straight in a disk's root is in the root). `None` for a demo scene, a photo only browsed
/// in Local or in Recently Deleted, and one on the startup disk's root, which has no row to show.
fn photo_folder(app: &LightcraftApp, id: Option<lightcraft_catalog::PhotoId>) -> Option<String> {
    let photo = id.or_else(|| app.session.active()).and_then(|id| app.session.catalog.photo(id)).filter(|p| p.in_library())?;
    let lightcraft_engine::catalog::Source::File { path } = &photo.source else { return None };
    let dir = path.rfind(['/', '\\']).and_then(|i| path.get(..i.max(1)))?;
    (!lightcraft_catalog::folders::is_startup_disk(dir)).then(|| dir.to_string())
}

/// Whether Show in Folders has a row to show for photo `id` (the active one when `None`): its
/// folder must be a row of the tree, which stops `MAX_DEPTH` levels down. With no fresh tree to
/// look in, the folder alone decides, and the command still checks.
pub fn show_in_folders_enabled(app: &LightcraftApp, id: Option<lightcraft_catalog::PhotoId>) -> bool {
    let Some(dir) = photo_folder(app, id) else { return false };
    app.caches.folder_tree_if_fresh(&app.session.catalog).is_none_or(|tree| crate::panels::left::folder_row_of(&tree, &dir).is_some())
}

/// Photo ▸ Show in Folders (Lightroom's Go to Folder in Library): show the folder of photo `id` (the active one
/// when `None`; the grid's menu passes the photo right-clicked) as a click on its row in Folders does and bring the
/// row into view, then make the photo active, open a collapsed stack it is hidden in and bring the grid back to it
/// (#3455, #3456, #3457). A photo the folder's view leaves out is refused with a toast before any stack opens.
pub(super) fn show_in_folders(app: &mut LightcraftApp, ctx: &egui::Context, id: Option<lightcraft_catalog::PhotoId>) -> Result<Value, String> {
    let dir = photo_folder(app, id).ok_or("this photo is not in a folder of the library")?;
    let tree = app.caches.folder_tree(&app.session.catalog);
    // the row's own spelling (forward slashes): what its click hands `library.source`, and its id
    let path = crate::panels::left::folder_row_of(&tree, &dir).map(|n| n.path.clone()).ok_or("this photo's folder is not in Folders")?;
    let photo = id.or(app.session.selection.active);
    let selected = app.session.selection.ids.clone();
    app.run("library.source", json!({"kind": "libraryFolder", "path": path}))?;
    app.ui.left_panel = true;
    app.ui.reveal_folder = Some(path.clone());
    if let Some(photo) = photo {
        // a photo with a cell is shown as it is, also one a held view keeps after it stopped matching the filter
        let mut shown: std::collections::HashSet<_> = app.session.visible_cloned().into_iter().collect();
        if !shown.contains(&photo) {
            // the folder is shown, but the filter bar's other rules (or a view's own narrowing) leave the photo
            // out: it isn't made an active photo without a cell, and the filter is the person's to change. Asked
            // before a collapsed stack it is in is opened, so a refusal changes no stack and adds no undo step.
            if !app.session.view_matches(photo) {
                return Err(refuse_hidden(app, ctx, photo));
            }
            // a collapsed stack shows its first member the view has, which isn't always its top: only a photo
            // without a cell of its own opens the stack
            if app.session.catalog.stack_of(photo).is_some_and(|st| st.collapsed) {
                app.run("stack.toggle", json!({"ids": [photo.0], "collapsed": false}))?;
                shown = app.session.visible_cloned().into_iter().collect();
            }
            // not reached while view_matches agrees with what the view shows: should they ever differ, the photo is
            // still refused rather than made active without a cell
            if !shown.contains(&photo) {
                return Err(refuse_hidden(app, ctx, photo));
            }
        }
        // the photos of the selection this folder shows stay selected, with this one active
        let mut ids: Vec<u64> = selected.iter().filter(|p| **p != photo && shown.contains(p)).map(|p| p.0).collect();
        ids.push(photo.0);
        app.run("library.select", json!({"ids": ids, "active": photo.0}))?;
        crate::panels::grid::follow_active_again(ctx);
    }
    Ok(json!({"path": path}))
}

/// Show in Folders' refusal of a photo its folder's view leaves out: said in the window too, whichever way it was
/// asked for (the grid's menu, Photo ▸ Show in Folders), since the folder has changed by then and the photo is
/// nowhere to be seen. The reason named is the part of the view that leaves the photo out: the filter bar, or the
/// Map view's Location Filter. The command's own error stays the untranslated English text.
fn refuse_hidden(app: &mut LightcraftApp, ctx: &egui::Context, photo: lightcraft_catalog::PhotoId) -> String {
    let in_filter = app.session.filter_matches(photo);
    let filtered = !in_filter && app.session.filter != lightcraft_catalog::Filter::default();
    let narrowed = in_filter && !app.session.view_matches(photo);
    let (said, error) = if filtered {
        (
            crate::i18n::tr("The filter hides this photo in its folder. Clear or change the filter to see it."),
            "the filter hides this photo in its folder",
        )
    } else if narrowed {
        (
            crate::i18n::tr("The Map view's Location Filter hides this photo. Set it to None to see it."),
            "the Map view's Location Filter hides this photo",
        )
    } else {
        (crate::i18n::tr("This photo isn't shown in its folder."), "this photo isn't shown in its folder")
    };
    // a reason and what to do about it: kept up long enough to read
    app.toast_error(ctx, said);
    error.into()
}

/// PhotoCraft as Settings ▸ External Editing names it: where the user put it, or found
/// automatically when that is empty.
fn photocraft(settings: &crate::state::AppSettings) -> String {
    let path = settings.photocraft_path.trim();
    if path.is_empty() { crate::state::PHOTOCRAFT.to_string() } else { path.to_string() }
}

/// The editor an Edit In command starts: the one set in Settings ▸ External Editing
/// (`configured`). `p`'s `app` may name it again, or PhotoCraft (by name or where Settings has it),
/// which then is the PhotoCraft Settings names; never another program: a control or MCP client
/// must not choose what runs (#2551). An empty `app` names no editor, so it is the one set there;
/// one that is not a string (`null` too) is refused.
fn requested_editor(p: &Value, configured: String, settings: &crate::state::AppSettings) -> Result<String, String> {
    let photocraft = photocraft(settings);
    match p.get("app") {
        None => Ok(configured),
        Some(Value::String(a)) if a.trim().is_empty() => Ok(configured),
        // PhotoCraft first: an Other editor set to the name PhotoCraft is still the PhotoCraft Settings names
        Some(Value::String(a)) if a.trim().eq_ignore_ascii_case(crate::state::PHOTOCRAFT) || a.trim() == photocraft => Ok(photocraft),
        Some(Value::String(a)) if a.trim() == configured.trim() => Ok(configured),
        Some(_) => Err("Edit In opens only the editor set in Settings → External Editing, or PhotoCraft: choose another one there".into()),
    }
}

/// Photo ▸ Edit In: render a copy of each selected photo with its edits (stacked on its original)
/// as Settings ▸ External Editing asks for that editor, then open them there. `p` may override the
/// file (`format`, `colorSpace`, `bitDepth`); its `app` may only name that editor again or
/// PhotoCraft. The editor is checked first, so a refused or missing one leaves no copy behind
/// (a lookup that can be slow runs on a worker, and the command goes on once it has found the
/// editor: [`look_up_then`]). Once the copies exist, an editor that won't open them is reported
/// in the result's `failed` (and a toast), not as an error. Photos the engine made no copy of (`notMade`: one failed after
/// others got theirs) and a catalog that could not be saved (`notSaved`) are in every toast: the copies
/// made still open.
pub(super) fn edit_in(app: &mut LightcraftApp, ctx: &egui::Context, p: &Value, photocraft: bool) -> Result<Value, String> {
    // every way in (menu, shortcut, context menu, the control channel) says why nothing opened
    edit_in_inner(app, ctx, p, photocraft).inspect_err(|e| edit_in_refused(app, ctx, e))
}

/// The toast for an Edit In that opened nothing.
fn edit_in_refused(app: &mut LightcraftApp, ctx: &egui::Context, e: &str) {
    app.toast(ctx, crate::i18n::tr_format!("Couldn't open the editor: {e}", e = e));
}

fn edit_in_inner(app: &mut LightcraftApp, ctx: &egui::Context, p: &Value, photocraft: bool) -> Result<Value, String> {
    let settings = &app.ui.settings;
    let (file, configured) =
        if photocraft { (settings.photocraft_file, self::photocraft(settings)) } else { (settings.external_file, settings.external_editor.clone()) };
    let editor = requested_editor(p, configured, settings)?;
    let mut params = file.params();
    if let (Some(o), Some(given)) = (params.as_object_mut(), p.as_object()) {
        for (k, v) in given.iter().filter(|(k, _)| k.as_str() != "app") {
            o.insert(k.clone(), v.clone());
        }
    }
    // looked for once: every copy opens in what this found
    match app.services.check_editor.as_ref().map(|check| check(&editor)).transpose()? {
        None => edit_in_with(app, ctx, &editor, &params, None, Vec::new()),
        Some(crate::EditorCheck::Found(found)) => edit_in_with(app, ctx, &editor, &params, found, Vec::new()),
        Some(crate::EditorCheck::Lookup(lookup)) => {
            // no copy is made before the editor is found; the copies are of the photos selected now
            let pinned = pin_targets(app, &mut params)?;
            let asked = app.session.selection.clone();
            let pending = json!({"app": editor});
            look_up_then(app, lookup, pending, move |app, ctx, found| {
                let mut params = params;
                // the copies take the selection they were asked from; one the user chose meanwhile stays theirs (a
                // rating or Delete pressed now goes where they meant it), and the command never moves them off it
                if app.session.selection != asked
                    && let Some(o) = params.as_object_mut()
                {
                    o.insert("select".into(), json!(false));
                }
                found
                    .and_then(|found| {
                        let gone = still_there(app, &mut params, &pinned)?;
                        edit_in_with(app, ctx, &editor, &params, found, gone)
                    })
                    .inspect_err(|e| edit_in_refused(app, ctx, e))
            })
        }
    }
}

/// `params` names the photos it acts on, as `ids`: those selected now, when it named none (a
/// command that goes on once a lookup has finished acts on what was selected when it was asked
/// for). With no photo to act on, it is refused now, in the engine's words, before anything is
/// looked for.
fn pin_targets(app: &mut LightcraftApp, params: &mut Value) -> Result<PinnedPhotos, String> {
    let ids = app.session.targets(params).map_err(|e| e.to_string())?;
    if ids.is_empty() {
        return Err(no_photo_to_edit(app, params));
    }
    let pinned = PinnedPhotos::new(app, ids, names_photos(params));
    if let Some(o) = params.as_object_mut() {
        // (`ids` comes before `id` in the engine's reading of a call: one `id` is this list of one)
        o.insert("ids".into(), json!(pinned.ids.iter().map(|id| id.0).collect::<Vec<_>>()));
    }
    Ok(pinned)
}

/// Leave out of `params`' photos ([`pin_targets`]) those gone while the editor was looked for
/// ([`PinnedPhotos::gone`]); the others go on, whether the call named them or took the selection. Those it named are returned, for the result's `notMade`; those of
/// the selection are left out silently, as the selection leaves them out. When none is left, it
/// is refused as with none selected, whatever the removal selected afterwards.
fn still_there(app: &LightcraftApp, params: &mut Value, pinned: &PinnedPhotos) -> Result<Vec<u64>, String> {
    let gone: Vec<u64> = pinned.gone(app).into_iter().map(|id| id.0).collect();
    let left: Vec<u64> =
        params["ids"].as_array().map(|ids| ids.iter().filter_map(Value::as_u64).filter(|id| !gone.contains(id)).collect()).unwrap_or_default();
    if left.is_empty() {
        // (the engine's words for an Edit In with nothing selected: [`no_photo_to_edit`] would read the selection the
        // removal left, which isn't what was asked for)
        return Err(lightcraft_engine::EngineError::Disabled("photo.editExternal".into(), "no photo selected".into()).to_string());
    }
    if let Some(o) = params.as_object_mut() {
        o.insert("ids".into(), json!(left));
    }
    Ok(if pinned.named { gone } else { Vec::new() })
}

/// The engine's refusal of Edit In (`params`) with no photo to copy.
fn no_photo_to_edit(app: &mut LightcraftApp, params: &Value) -> String {
    let mut none = params.clone();
    if let Some(o) = none.as_object_mut() {
        o.insert("ids".into(), json!([]));
    }
    // with no photo the engine makes no copy: it can only refuse
    app.session.execute("photo.editExternal", &none).err().map_or_else(|| "no active photo".to_string(), |e| e.to_string())
}

/// The task that waits for a slow editor lookup ([`look_up_then`]).
const LOOKING: &str = "Looking for the editor";

/// Why a command that waited for its editor did nothing: another library was opened meanwhile.
const LIBRARY_CHANGED: &str = "another library was opened while the editor was looked for: nothing was opened";

/// What a slow editor lookup found ([`crate::LookupEditor`]).
type Looked = Result<Option<Box<dyn crate::FoundEditor>>, String>;

/// Run `lookup` (a slow editor lookup, [`crate::EditorCheck::Lookup`]) on a worker, so the window
/// keeps answering, then `resume` with what it found on the interface thread; answered at once
/// with `pending` (and `"pending": true`). A control request waiting for the command is answered
/// once, with what `resume` returns (or when `resume` hands it on to a task of its own, by that).
/// When another library was opened meanwhile, `resume` is not run: its photos are not that
/// library's, and the caller is told so.
fn look_up_then(
    app: &mut LightcraftApp,
    lookup: crate::LookupEditor,
    mut pending: Value,
    resume: impl FnOnce(&mut LightcraftApp, &egui::Context, Looked) -> Result<Value, String> + Send + 'static,
) -> Result<Value, String> {
    let library = app.session.library_generation();
    let reply = app.tasks.reply_later.take();
    let kept = reply.clone();
    let started = crate::tasks::spawn(app, LOOKING, Some("editorLookup"), lookup, move |app, ctx, found| {
        let mut reply = reply;
        let r = if app.session.library_generation() == library {
            // what `resume` starts may answer the caller itself (the watch of the editor's start)
            let outer = std::mem::replace(&mut app.tasks.reply_later, reply);
            let r = resume(app, ctx, found);
            reply = std::mem::replace(&mut app.tasks.reply_later, outer);
            r
        } else {
            Err(LIBRARY_CHANGED.to_string())
        };
        if let Some(reply) = reply {
            let _ = reply.send(r.map_or_else(crate::control::failure, crate::control::success));
        }
    });
    if let Err(e) = started {
        // not looked for: the caller is answered now, with why
        app.tasks.reply_later = kept;
        return Err(e);
    }
    if let Some(o) = pending.as_object_mut() {
        o.insert("pending".into(), json!(true));
    }
    Ok(pending)
}

/// Edit In once its editor is known (`found`, see [`crate::EditorCheck`]): make the copies
/// (`params`) and open them in `editor`. `gone` are photos the call named that left the library
/// while the editor was looked for ([`still_there`]): they got no copy, and are in `notMade`.
fn edit_in_with(
    app: &mut LightcraftApp,
    ctx: &egui::Context,
    editor: &str,
    params: &Value,
    mut found: Option<Box<dyn crate::FoundEditor>>,
    gone: Vec<u64>,
) -> Result<Value, String> {
    let mut r = app.session.execute("photo.editExternal", params).map_err(|e| e.to_string())?;
    if !gone.is_empty()
        && let Some(o) = r.as_object_mut()
    {
        let gone = gone.into_iter().map(|id| json!({"id": id, "error": "the photo left the library while the editor was looked for"}));
        let mut not_made: Vec<Value> = o.get("notMade").and_then(Value::as_array).cloned().unwrap_or_default();
        not_made.extend(gone);
        o.insert("notMade".into(), Value::Array(not_made));
    }
    // each copy made opens in the editor (#920)
    let copies: Vec<(String, Option<u64>)> = r["copies"]
        .as_array()
        .map(|c| c.iter().map(|c| (c["path"].as_str().unwrap_or_default().to_string(), c["id"].as_u64())).collect())
        .unwrap_or_else(|| vec![(r["path"].as_str().unwrap_or_default().to_string(), r["id"].as_u64())]);
    // some photos may have got none (#6116): what was opened never reads as all of them
    let shortfall = r["notMade"].as_array().filter(|n| !n.is_empty()).map(|n| {
        let why = n.iter().find_map(|photo| photo["error"].as_str()).unwrap_or_default();
        crate::i18n::tr_format!("{missing} of {total} photos got no copy: {e}", missing = n.len(), total = copies.len() + n.len(), e = why)
    });
    let not_saved = r["notSaved"].as_str().map(str::to_string);
    if not_saved.is_some() {
        // told with the rest here: the app's own notice of it would replace this toast
        app.ui.unsaved_seen = true;
    }
    let mut failed = None;
    for (path, id) in &copies {
        if let Some(id) = id {
            app.ui.external_edits.push(*id);
        }
        // the copy is LightCraft's own render, but it goes through the same gate as any other
        // path handed to the system opener (#2135)
        match lightcraft_engine::open_path::openable(path, "") {
            Err(e) => failed = Some(e),
            Ok(absolute) => {
                let opened = match found.as_mut() {
                    Some(found) => Some(found.open(&absolute)),
                    None => app.services.open_with.as_mut().map(|f| f(&absolute, editor)),
                };
                if let Some(Err(e)) = opened {
                    failed = Some(e);
                }
            }
        }
    }
    let report = EditInReport { copies, shortfall, not_saved, library: app.session.library_generation() };
    let Some(confirm) = found.as_mut().and_then(|found| found.confirm()) else {
        return Ok(report.finish(app, ctx, r, failed));
    };
    // whether the editor really started shows a moment later (#4609): watched on a worker, so the
    // window keeps answering, and told then; a control request waiting for this is answered then
    let reply = app.tasks.reply_later.take();
    let mut now = r.clone();
    if let Some(o) = now.as_object_mut() {
        o.insert("failed".into(), json!(failed));
        o.insert("pending".into(), json!(true));
    }
    let (kept, kept_report, kept_failed, kept_reply) = (r.clone(), report.clone(), failed.clone(), reply.clone());
    let started = crate::tasks::spawn(app, "Starting the editor", None, confirm, move |app, ctx, failures| {
        let failed = failed.or_else(|| failures.into_iter().next().map(|(_, why)| why));
        let r = report.finish(app, ctx, r, failed);
        if let Some(reply) = reply {
            let _ = reply.send(crate::control::success(r));
        }
    });
    if let Err(e) = started {
        // not watched: the starts are not counted as opened, and the caller is answered now
        app.tasks.reply_later = kept_reply;
        return Ok(kept_report.finish(app, ctx, kept, kept_failed.or(Some(e))));
    }
    Ok(now)
}

/// What Edit In tells once its copies have been handed to the editor ([`EditInReport::finish`]).
#[derive(Clone)]
struct EditInReport {
    copies: Vec<(String, Option<u64>)>,
    /// The photos that got no copy, and why.
    shortfall: Option<String>,
    /// Why the library wasn't saved, when it wasn't.
    not_saved: Option<String>,
    /// The library the copies were made in ([`lightcraft_engine::Session::library_generation`]).
    library: u64,
}

impl EditInReport {
    /// The result `r` with `failed` (why the editor didn't open a copy, `None` when it opened
    /// them all), and the toast that says so. Told only while the library the copies were made in
    /// is still open (another one's window has nothing to do with them), and the save's trouble
    /// only while the library still isn't saved: one saved since has said so already.
    fn finish(self, app: &mut LightcraftApp, ctx: &egui::Context, mut r: Value, failed: Option<String>) -> Value {
        let EditInReport { copies, shortfall, not_saved, library } = self;
        if let Some(o) = r.as_object_mut() {
            o.insert("failed".into(), json!(failed));
        }
        if app.session.library_generation() != library {
            return r;
        }
        let mut problems: Vec<String> = shortfall.clone().into_iter().collect();
        problems.extend(not_saved.filter(|_| app.session.unsaved().is_some()));
        if let Some(e) = failed {
            // the copies are in the library already (one undo step): an error would invite a retry
            // that makes another set, so the result says what failed and the toast says why
            let text = crate::i18n::tr_format!("Couldn't open the editor: {e}", e = e);
            if problems.is_empty() {
                app.toast(ctx, text);
            } else {
                let shown = format!("{text} · {}", problems.join(" · "));
                let rest = shortfall.map_or_else(|| text.clone(), |s| format!("{text} · {s}"));
                app.ui.toast_once_saved = Some((shown.clone(), rest));
                app.toast_error(ctx, shown);
            }
            return r;
        }
        // (a copy can be in the library without being stacked: that is not reported as done, #5982)
        let stacked = r["stacked"] != false;
        let text = match copies.as_slice() {
            [(path, _)] => {
                let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                if stacked {
                    crate::i18n::tr_format!("{name} opened for editing; it is stacked with the original", name = name)
                } else {
                    crate::i18n::tr_format!("{name} opened for editing, but it could not be stacked with the original", name = name)
                }
            }
            _ if stacked => crate::i18n::tr_format!("{n} photos opened for editing; each is stacked with its original", n = copies.len()),
            _ => crate::i18n::tr_format!("{n} photos opened for editing, but not all are stacked with their originals", n = copies.len()),
        };
        if !problems.is_empty() {
            let shown = format!("{text} · {}", problems.join(" · "));
            // what saving doesn't put right: a photo without a copy, or a copy left unstacked
            let rest = match shortfall {
                Some(s) => Some(format!("{text} · {s}")),
                None => (!stacked).then_some(text),
            };
            app.ui.toast_once_saved = rest.map(|rest| (shown.clone(), rest));
            app.toast_error(ctx, shown);
        } else if stacked {
            app.toast(ctx, text);
        } else {
            app.toast_error(ctx, text);
        }
        r
    }
}

/// Most originals one Open Original hands the editor (each starts it once).
const MAX_ORIGINALS: usize = 50;

/// Photo ▸ Edit In ▸ Open Original in Other Editor: hand each selected photo's original file
/// itself (a raw stays a raw: nothing is rendered, copied or added to the library) to the editor
/// set in Settings ▸ External Editing, e.g. a raw developer. `p` may give `ids`; its `app` may
/// only name that editor again or PhotoCraft. Demo photos and missing files are skipped and
/// listed (and counted in the toast, with why); when no photo has a file to open, it fails
/// saying why.
pub(super) fn open_original_in(app: &mut LightcraftApp, ctx: &egui::Context, p: &Value) -> Result<Value, String> {
    let r = open_original_inner(app, ctx, p);
    if let Err(e) = &r {
        app.toast(ctx, e.clone());
    }
    r
}

fn open_original_inner(app: &mut LightcraftApp, ctx: &egui::Context, p: &Value) -> Result<Value, String> {
    let photos = pin_originals(app, p)?;
    // the files first, then the editor: nothing to open is refused with why, whatever the editor
    let (files, skipped) = originals(app, &photos)?;
    let editor = requested_editor(p, app.ui.settings.external_editor.clone(), &app.ui.settings)?;
    // looked for once: the files open in what this found
    match app.services.check_editor.as_ref().map(|check| check(&editor)).transpose()? {
        None => open_originals_with(app, ctx, files, skipped, editor, None),
        Some(crate::EditorCheck::Found(found)) => open_originals_with(app, ctx, files, skipped, editor, found),
        Some(crate::EditorCheck::Lookup(lookup)) => {
            // only the photos cross the wait: their files are found again once the editor is (a photo renamed,
            // moved, gone offline or removed meanwhile is taken as it is then)
            let pending = json!({"app": editor});
            look_up_then(app, lookup, pending, move |app, ctx, found| {
                let r = found.and_then(|found| {
                    let (files, skipped) = originals(app, &photos)?;
                    open_originals_with(app, ctx, files, skipped, editor, found)
                });
                if let Err(e) = &r {
                    app.toast(ctx, e.clone());
                }
                r
            })
        }
    }
}

/// Whether the call `p` names its photos (`ids` or `id`) rather than acting on the selection.
fn names_photos(p: &Value) -> bool {
    ["ids", "id"].iter().any(|key| p.get(key).is_some_and(|v| !v.is_null()))
}

/// Open Original once its editor is known (`found`, see [`crate::EditorCheck`]): hand `files`
/// over, and tell it (once it is known whether the editor started).
fn open_originals_with(
    app: &mut LightcraftApp,
    ctx: &egui::Context,
    files: Vec<(lightcraft_engine::catalog::PhotoId, String)>,
    skipped: Vec<Value>,
    editor: String,
    found: Option<Box<dyn crate::FoundEditor>>,
) -> Result<Value, String> {
    let (r, confirm) = open_originals(app, files, skipped, editor, found)?;
    let Some(confirm) = confirm else {
        toast_originals(app, ctx, &r);
        return Ok(r);
    };
    // whether the editor really started shows a moment later (#4609): watched on a worker, so the
    // window keeps answering, and told then; a control request waiting for this is answered then
    let reply = app.tasks.reply_later.take();
    let mut now = r.clone();
    if let Some(o) = now.as_object_mut() {
        o.insert("pending".into(), json!(true));
    }
    let library = app.session.library_generation();
    let (kept, kept_reply) = (r.clone(), reply.clone());
    let started = crate::tasks::spawn(app, "Starting the editor", None, confirm, move |app, ctx, failures| {
        let r = originals_started(r, failures);
        // told in the window of the library they were opened from only; the caller is answered anyway
        if app.session.library_generation() == library {
            match &r {
                Ok(r) => toast_originals(app, ctx, r),
                Err(e) => app.toast(ctx, e.clone()),
            }
        }
        if let Some(reply) = reply {
            let _ = reply.send(r.map_or_else(crate::control::failure, crate::control::success));
        }
    });
    if let Err(e) = started {
        // not watched: the files are not counted as opened, and the caller is answered now
        app.tasks.reply_later = kept_reply;
        return originals_started(kept, vec![(Vec::new(), e)]);
    }
    Ok(now)
}

/// Open Original's result `r` once its starts were watched: the files of a start that failed
/// (`failures`, each with the files it was given; no files: all of them) are not opened, and
/// `failed` says why. An error when none opened, as when the start fails at once.
fn originals_started(mut r: Value, failures: Vec<(Vec<String>, String)>) -> Result<Value, String> {
    let Some((_, why)) = failures.first() else {
        return Ok(r);
    };
    let why = why.clone();
    let failed_path = |path: &str| failures.iter().any(|(paths, _)| paths.is_empty() || paths.iter().any(|p| p == path));
    if let Some(opened) = r["opened"].as_array_mut() {
        opened.retain(|o| !o["path"].as_str().is_some_and(failed_path));
        if opened.is_empty() {
            return Err(format!("Couldn't open the editor: {why}"));
        }
    }
    if let Some(o) = r.as_object_mut() {
        o.insert("failed".into(), json!(why));
    }
    Ok(r)
}

/// The toast for Open Original's result `r`: what opened, and how many originals were skipped and
/// why (the first one's reason), so a photo that didn't open is never left unexplained.
fn toast_originals(app: &mut LightcraftApp, ctx: &egui::Context, r: &Value) {
    let opened = r["opened"].as_array().map_or(0, Vec::len);
    let text = match (r["failed"].as_str(), r["opened"][0]["path"].as_str()) {
        (Some(e), _) => crate::i18n::tr_format!("Couldn't open the editor: {e}", e = e),
        (None, Some(path)) if opened == 1 => {
            let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            crate::i18n::tr_format!("{name} opened in the other editor", name = name)
        }
        _ => crate::i18n::tr_format!("{n} originals opened in the other editor", n = opened),
    };
    let skipped = r["skipped"].as_array().map_or(&[][..], Vec::as_slice);
    let Some(first) = skipped.first() else {
        app.toast(ctx, text);
        return;
    };
    let why = first["reason"].as_str().unwrap_or("no original file");
    let note = if skipped.len() == 1 {
        crate::i18n::tr_format!("1 original skipped: {why}", why = why)
    } else {
        crate::i18n::tr_format!("{n} originals skipped; the first: {why}", n = skipped.len(), why = why)
    };
    // a reason to read: kept up longer
    app.toast_error(ctx, format!("{text} · {note}"));
}

/// Why Open Original has nothing to open, when every photo was `skipped`.
fn nothing_to_open(skipped: &[Value]) -> String {
    let why = skipped.first().and_then(|s| s["reason"].as_str()).unwrap_or("no original file");
    if skipped.len() == 1 {
        format!("nothing to open: {why}")
    } else {
        format!("nothing to open: none of these photos has its original file ({why})")
    }
}

/// The originals Open Original hands over (photo, absolute path), and the photos it skips, each
/// with why; an error when there is none to open.
type Originals = (Vec<(lightcraft_engine::catalog::PhotoId, String)>, Vec<Value>);

/// Why Open Original opens nothing when it has no photo.
const NO_PHOTO: &str = "no photo selected";

/// Why Open Original skips a photo named that isn't in the library.
const NO_SUCH_PHOTO: &str = "no such photo";

/// The photos Open Original (`p`) acts on: those it names, else those selected now (a call that
/// goes on once its editor is found acts on what was selected when it was asked for). Refused
/// with none or too many; their files are worked out by [`originals`].
fn pin_originals(app: &LightcraftApp, p: &Value) -> Result<PinnedPhotos, String> {
    let mut ids = app.session.targets(p).map_err(|e| e.to_string())?;
    ids.dedup();
    if ids.is_empty() {
        return Err(NO_PHOTO.into());
    }
    if ids.len() > MAX_ORIGINALS {
        return Err(format!("{} photos selected: open at most {MAX_ORIGINALS} originals at a time", ids.len()));
    }
    Ok(PinnedPhotos::new(app, ids, names_photos(p)))
}

/// Photos an Edit In or Open Original was asked for ([`pin_targets`], [`pin_originals`]): named by
/// the caller, or taken from the selection, with how they were then.
struct PinnedPhotos {
    ids: Vec<lightcraft_engine::catalog::PhotoId>,
    /// Those of them in the library when it was asked for, and whether each was in Recently Deleted then.
    there: Vec<(lightcraft_engine::catalog::PhotoId, bool)>,
    named: bool,
}

impl PinnedPhotos {
    fn new(app: &LightcraftApp, ids: Vec<lightcraft_engine::catalog::PhotoId>, named: bool) -> Self {
        let there = ids.iter().filter_map(|&id| app.session.catalog.photo(id).map(|p| (id, p.deleted))).collect();
        Self { ids, there, named }
    }

    /// The photos gone since they were asked for (while the editor was looked for), each once: one
    /// that left the library (an undo of its import, a removal), and one moved to Recently Deleted.
    /// One that was in Recently Deleted when it was asked for was chosen there: it goes on.
    fn gone(&self, app: &LightcraftApp) -> Vec<lightcraft_engine::catalog::PhotoId> {
        let mut gone = Vec::new();
        for &(id, was_deleted) in &self.there {
            let now_gone = app.session.catalog.photo(id).is_none_or(|p| p.deleted && !was_deleted);
            if now_gone && !gone.contains(&id) {
                gone.push(id);
            }
        }
        gone
    }
}

/// The original files of `photos` as the library has them now, with the photos skipped and why.
/// A photo not in the library, or gone while the editor was looked for ([`PinnedPhotos::gone`]),
/// is skipped as "no such photo" when the caller named it, and left out as the selection leaves
/// it out when it was taken from the selection; with none left it is refused as with none.
fn originals(app: &LightcraftApp, photos: &PinnedPhotos) -> Result<Originals, String> {
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    let gone = photos.gone(app);
    for &id in &photos.ids {
        if gone.contains(&id) {
            if photos.named {
                skipped.push(json!({"id": id.0, "reason": NO_SUCH_PHOTO}));
            }
            continue;
        }
        // the path may come from an imported catalog: only a photo file LightCraft reads is
        // handed to the opener, never a program (#2135)
        match app.session.catalog.photo(id).map(|ph| (ph.file_name.clone(), ph.source.clone())) {
            Some((name, lightcraft_engine::catalog::Source::File { path })) => match lightcraft_engine::open_path::openable(&path, &name) {
                Ok(absolute) => files.push((id, absolute)),
                Err(reason) => skipped.push(json!({"id": id.0, "reason": reason})),
            },
            Some(_) => skipped.push(json!({"id": id.0, "reason": "a demo photo has no original file"})),
            None if photos.named => skipped.push(json!({"id": id.0, "reason": NO_SUCH_PHOTO})),
            None => {}
        }
    }
    if files.is_empty() {
        return Err(if skipped.is_empty() { NO_PHOTO.to_string() } else { nothing_to_open(&skipped) });
    }
    Ok((files, skipped))
}

/// Hand `files` to `editor` (`found`, when the check found it): the result, and what watches
/// whether its start then failed ([`crate::FoundEditor::confirm`]).
fn open_originals(
    app: &mut LightcraftApp,
    mut files: Vec<(lightcraft_engine::catalog::PhotoId, String)>,
    mut skipped: Vec<Value>,
    editor: String,
    found: Option<Box<dyn crate::FoundEditor>>,
) -> Result<(Value, Option<crate::ConfirmStarts>), String> {
    // a file the editor can't be given is skipped with why, and the others still open
    if let Some(found) = &found {
        files.retain(|(id, path)| match found.refuses(path) {
            Some(why) => {
                skipped.push(json!({"id": id.0, "reason": why}));
                false
            }
            None => true,
        });
        if files.is_empty() {
            return Err(nothing_to_open(&skipped));
        }
    }
    // all at once where the host can: an editor that keeps one window (DxO PhotoLab) loses the
    // files that arrive while it is still starting
    let paths: Vec<String> = files.iter().map(|(_, path)| path.clone()).collect();
    let mut confirm = None;
    let all = match (found, app.services.open_all_with.as_mut()) {
        (Some(mut found), _) => Some(found.open_all(&paths).inspect(|()| confirm = found.confirm())),
        (None, Some(open_all)) => Some(open_all(&paths, &editor)),
        (None, None) => None,
    };
    if let Some(all) = all {
        all.map_err(|e| format!("Couldn't open the editor: {e}"))?;
        let opened: Vec<Value> = files.iter().map(|(id, path)| json!({"id": id.0, "path": path})).collect();
        return Ok((json!({"opened": opened, "skipped": skipped, "app": editor, "failed": null}), confirm));
    }
    let open = app.services.open_with.as_mut().ok_or("opening another application isn't available here")?;
    let mut opened = Vec::new();
    let mut failed = None;
    for (id, path) in files {
        match open(&path, &editor) {
            Ok(()) => opened.push(json!({"id": id.0, "path": path})),
            Err(e) => failed = Some(e),
        }
    }
    if opened.is_empty()
        && let Some(e) = failed
    {
        return Err(format!("Couldn't open the editor: {e}"));
    }
    Ok((json!({"opened": opened, "skipped": skipped, "app": editor, "failed": failed}), None))
}
