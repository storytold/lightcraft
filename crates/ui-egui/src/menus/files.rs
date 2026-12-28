use super::{Dialog, LightcraftApp, Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;

use lightcraft_catalog::Source;
use lightcraft_engine::{CheckedDiskDeletion, DeletionReport, DiskDeletionCheck, DiskOriginal};

use crate::i18n::{tr, tr_format};

const DELETE_CHECK_LABEL: &str = "Checking originals for deletion";

/// Ask before destroying originals. The worker captures their file identities and checks aliases
/// against the catalog paths taken at the time of the request.
pub(crate) fn request_delete_from_disk(app: &mut LightcraftApp, reply: Option<Sender<Value>>) -> Result<Value, String> {
    use std::time::SystemTime;

    if cfg!(target_arch = "wasm32") {
        return Err(tr("Deleting originals from disk is available only in the desktop app").into());
    }
    let selected = app.session.selected();
    if selected.is_empty() {
        return Err(tr("Select at least one photo to delete from disk").into());
    }

    let mut targets = Vec::with_capacity(selected.len());
    let mut skipped_no_original = 0usize;
    for id in selected {
        let Some(photo) = app.session.catalog.photo(id) else {
            return Err(tr_format!("Photo {id} no longer exists in the library", id = id.0));
        };
        let Source::File { path } = &photo.source else {
            skipped_no_original += 1;
            continue;
        };
        if !std::path::Path::new(path).is_absolute() {
            return Err(tr_format!("The original {path} does not have an absolute file path", path = path));
        }
        targets.push((id, path.clone()));
    }

    let count = targets.len();
    if count == 0 {
        return Err(tr("None of the selected photos has an original file on disk").into());
    }
    let previous_dialog = app.ui.dialog.clone();
    let library = app.session.library_generation();
    let control = reply.is_some();
    let check = app.session.disk_deletion_check();
    check_originals_in_background(
        app,
        check,
        move |check, cancel| check.capture(targets, || cancel.load(Ordering::Relaxed)),
        move |app, ctx, result| {
            let result = result.and_then(|checked| {
                app.session.validate_checked_deletion(&checked).map_err(|e| e.to_string())?;
                if app.ui.dialog != previous_dialog {
                    return Err(tr("The open dialog changed while the originals were being checked").into());
                }
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
                let timestamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
                let request_id = format!("{:x}-{timestamp:x}-{sequence:x}", std::process::id());
                app.ui.dialog = Some(Dialog::ConfirmDeleteFromDisk {
                    originals: checked.into_originals(),
                    library,
                    skipped_no_original,
                    request_id: request_id.clone(),
                });
                Ok(json!({"confirmationRequired": true, "requestId": request_id, "count": count, "skippedNoOriginal": skipped_no_original}))
            });
            if !control && let Err(error) = &result {
                app.toast_error(ctx, error.clone());
            }
            reply_with_deletion_result(reply, result);
        },
    )?;
    Ok(json!({"pending": true}))
}

/// Check aliases off the UI thread, then accept that result on the session thread before
/// doing a fresh scan of all owners. Each phase can fail or be cancelled without unlinking.
pub(crate) fn delete_from_disk(
    app: &mut LightcraftApp,
    originals: Arc<[DiskOriginal]>,
    library: u64,
    reply: Option<Sender<Value>>,
) -> Result<Value, String> {
    if cfg!(target_arch = "wasm32") {
        return Err(tr("Deleting originals from disk is available only in the desktop app").into());
    }
    if library != app.session.library_generation() {
        return Err(tr("The library changed since the confirmation was opened. No files were deleted.").into());
    }
    if originals.is_empty() {
        return Err(tr("There are no valid original files to delete").into());
    }
    let check = app.session.disk_deletion_check();
    check_originals_in_background(
        app,
        check,
        move |check, cancel| check.verify(originals, || cancel.load(Ordering::Relaxed)),
        move |app, ctx, result| {
            let started = result.and_then(|approved| {
                let check = app.session.recheck_disk_deletion(&approved).map_err(|e| e.to_string())?;
                let originals = approved.into_originals();
                let final_reply = reply.clone();
                check_originals_in_background(
                    app,
                    check,
                    move |check, cancel| check.verify(originals, || cancel.load(Ordering::Relaxed)),
                    move |app, ctx, result| {
                        let result = result.and_then(|checked| finish_delete_from_disk(app, checked));
                        crate::dialogs::toast_disk_deletion(app, ctx, &result);
                        reply_with_deletion_result(final_reply, result);
                    },
                )
            });
            if let Err(error) = started {
                app.toast_error(ctx, error.clone());
                reply_with_deletion_result(reply, Err(error));
            }
        },
    )?;
    Ok(json!({"pending": true}))
}

fn check_originals_in_background(
    app: &mut LightcraftApp,
    check: DiskDeletionCheck,
    work: impl FnOnce(DiskDeletionCheck, &AtomicBool) -> lightcraft_engine::Result<CheckedDiskDeletion> + Send + 'static,
    done: impl FnOnce(&mut LightcraftApp, &egui::Context, Result<CheckedDiskDeletion, String>) + Send + 'static,
) -> Result<(), String> {
    if app.tasks.is_running(DELETE_CHECK_LABEL) {
        return Err(tr("Originals are already being checked for deletion").into());
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancel.clone();
    crate::tasks::spawn_tracked(
        app,
        DELETE_CHECK_LABEL,
        "deleteFromDiskCheck",
        cancel.clone(),
        move |_| {
            lightcraft_engine::guard::catch(DELETE_CHECK_LABEL, || work(check, &worker_cancel)).and_then(|result| result.map_err(|e| e.to_string()))
        },
        move |app, ctx, checked| {
            let result = if cancel.load(Ordering::Relaxed) { Err(tr("Checking originals for deletion was stopped").into()) } else { checked };
            done(app, ctx, result);
        },
    )
}

fn reply_with_deletion_result(reply: Option<Sender<Value>>, result: Result<Value, String>) {
    if let Some(reply) = reply {
        let answer = match result {
            Ok(value) => crate::control::success(value),
            Err(error) => crate::control::failure(error),
        };
        let _ = reply.send(answer);
    }
}

fn finish_delete_from_disk(app: &mut LightcraftApp, checked: CheckedDiskDeletion) -> Result<Value, String> {
    let DeletionReport { deleted, failed, not_saved } = app.session.delete_checked_originals(checked).map_err(|e| e.to_string())?;
    if deleted > 0 {
        app.full_demand_stale = true;
        app.selection_changes();
    }
    if !failed.is_empty() {
        let paths = failed.join("\n");
        let mut message = tr_format!(
            "Deleted {deleted} original file(s). {count} failed and remain in the library:\n{paths}",
            deleted = deleted,
            count = failed.len(),
            paths = paths
        );
        if let Some(error) = not_saved {
            message.push('\n');
            message.push_str(&error);
        }
        return Err(message);
    }
    let mut result = json!({"deletedFromDisk": deleted});
    if let Some(error) = not_saved {
        result["notSaved"] = json!(error);
    }
    Ok(result)
}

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
/// PhotoCraft. The editor is checked first, so a refused or missing one leaves no copy behind.
/// Once the copies exist, an editor that won't open them is reported in the result's `failed`
/// (and a toast), not as an error. Photos the engine made no copy of (`notMade`: one failed after
/// others got theirs) and a catalog that could not be saved (`notSaved`) are in every toast: the copies
/// made still open.
pub(super) fn edit_in(app: &mut LightcraftApp, ctx: &egui::Context, p: &Value, photocraft: bool) -> Result<Value, String> {
    // every way in (menu, shortcut, context menu, the control channel) says why nothing opened
    edit_in_inner(app, ctx, p, photocraft).inspect_err(|e| app.toast(ctx, crate::i18n::tr_format!("Couldn't open the editor: {e}", e = e)))
}

fn edit_in_inner(app: &mut LightcraftApp, ctx: &egui::Context, p: &Value, photocraft: bool) -> Result<Value, String> {
    let settings = &app.ui.settings;
    let (file, configured) =
        if photocraft { (settings.photocraft_file, self::photocraft(settings)) } else { (settings.external_file, settings.external_editor.clone()) };
    let editor = requested_editor(p, configured, settings)?;
    if let Some(check) = app.services.check_editor.as_ref() {
        check(&editor)?;
    }
    let mut params = file.params();
    if let (Some(o), Some(given)) = (params.as_object_mut(), p.as_object()) {
        for (k, v) in given.iter().filter(|(k, _)| k.as_str() != "app") {
            o.insert(k.clone(), v.clone());
        }
    }
    let r = app.session.execute("photo.editExternal", &params).map_err(|e| e.to_string())?;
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
    let mut problems: Vec<String> = shortfall.clone().into_iter().collect();
    if let Some(e) = r["notSaved"].as_str() {
        problems.push(e.to_string());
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
                if let Some(Err(e)) = app.services.open_with.as_mut().map(|f| f(&absolute, &editor)) {
                    failed = Some(e);
                }
            }
        }
    }
    let mut r = r;
    if let Some(o) = r.as_object_mut() {
        o.insert("failed".into(), json!(failed));
    }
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
        return Ok(r);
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
    Ok(r)
}

/// Most originals one Open Original hands the editor (each starts it once).
const MAX_ORIGINALS: usize = 50;

/// Photo ▸ Edit In ▸ Open Original in Other Editor: hand each selected photo's original file
/// itself (a raw stays a raw: nothing is rendered, copied or added to the library) to the editor
/// set in Settings ▸ External Editing, e.g. a raw developer. `p` may give `ids`; its `app` may
/// only name that editor again or PhotoCraft. Demo photos and missing files are skipped and
/// listed; when no photo has a file to open, it fails saying why.
pub(super) fn open_original_in(app: &mut LightcraftApp, ctx: &egui::Context, p: &Value) -> Result<Value, String> {
    let r = open_originals(app, p);
    if let Err(e) = &r {
        app.toast(ctx, e.clone());
    }
    let r = r?;
    let opened = r["opened"].as_array().map_or(0, Vec::len);
    match (r["failed"].as_str(), r["opened"][0]["path"].as_str()) {
        (Some(e), _) => app.toast(ctx, crate::i18n::tr_format!("Couldn't open the editor: {e}", e = e)),
        (None, Some(path)) if opened == 1 => {
            let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            app.toast(ctx, crate::i18n::tr_format!("{name} opened in the other editor", name = name));
        }
        _ => app.toast(ctx, crate::i18n::tr_format!("{n} originals opened in the other editor", n = opened)),
    }
    Ok(r)
}

fn open_originals(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    let mut ids = app.session.targets(p).map_err(|e| e.to_string())?;
    ids.dedup();
    if ids.is_empty() {
        return Err("no photo selected".into());
    }
    if ids.len() > MAX_ORIGINALS {
        return Err(format!("{} photos selected: open at most {MAX_ORIGINALS} originals at a time", ids.len()));
    }
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    for id in ids {
        // the path may come from an imported catalog: only a photo file LightCraft reads is
        // handed to the opener, never a program (#2135)
        match app.session.catalog.photo(id).map(|ph| (ph.file_name.clone(), ph.source.clone())) {
            Some((name, lightcraft_engine::catalog::Source::File { path })) => match lightcraft_engine::open_path::openable(&path, &name) {
                Ok(absolute) => files.push((id, absolute)),
                Err(reason) => skipped.push(json!({"id": id.0, "reason": reason})),
            },
            Some(_) => skipped.push(json!({"id": id.0, "reason": "a demo photo has no original file"})),
            None => skipped.push(json!({"id": id.0, "reason": "no such photo"})),
        }
    }
    if files.is_empty() {
        let why = skipped.first().and_then(|s| s["reason"].as_str()).unwrap_or("no original file");
        return Err(if skipped.len() == 1 {
            format!("nothing to open: {why}")
        } else {
            format!("nothing to open: none of these photos has its original file ({why})")
        });
    }
    let editor = requested_editor(p, app.ui.settings.external_editor.clone(), &app.ui.settings)?;
    if let Some(check) = app.services.check_editor.as_ref() {
        check(&editor)?;
    }
    // all at once where the host can: an editor that keeps one window (DxO PhotoLab) loses the
    // files that arrive while it is still starting
    if let Some(open_all) = app.services.open_all_with.as_mut() {
        let paths: Vec<String> = files.iter().map(|(_, path)| path.clone()).collect();
        open_all(&paths, &editor).map_err(|e| format!("Couldn't open the editor: {e}"))?;
        let opened: Vec<Value> = files.iter().map(|(id, path)| json!({"id": id.0, "path": path})).collect();
        return Ok(json!({"opened": opened, "skipped": skipped, "app": editor, "failed": null}));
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
    Ok(json!({"opened": opened, "skipped": skipped, "app": editor, "failed": failed}))
}
