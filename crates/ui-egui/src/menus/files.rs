use super::{Dialog, LightcraftApp, Value, json};
use lightcraft_engine::KeptRaw;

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
    // (both files of a stacked RAW+JPEG pair go, and are counted)
    let ids = app.session.delete_targets(&Value::Null).unwrap_or_default();
    ask_to_delete(app, "photo.delete", ids, &[], Vec::new())
}

/// [`confirm_delete`] for Delete JPEGs, Keep Raws. With the setting on, the menu's own run never happens: the files are
/// read when the question is answered, and a look taken here that found nothing must not let an unasked one delete.
pub fn confirm_delete_jpegs(app: &mut LightcraftApp) -> bool {
    if !app.ui.settings.confirm_delete {
        return false;
    }
    let raws = app.session.pair_jpegs_to_ask_about(&Value::Null).unwrap_or_default();
    let jpegs = raws.iter().map(|k| k.jpeg).collect();
    let kept: Vec<_> = raws.iter().map(|k| k.raw).collect();
    if !ask_to_delete(app, "photo.deletePairJpegs", jpegs, &kept, raws) {
        // nothing to ask about: run for its notice, allowed to delete no pair
        if let Err(e) = app.run("photo.deletePairJpegs", json!({"reviewed": []})) {
            log::warn!("Delete JPEGs, Keep Raws: {e}");
        }
    }
    true
}

/// What the open Delete Photos question is about.
#[derive(Clone, Debug, PartialEq)]
pub struct DeleteAsked {
    /// The library asked in (`Session::library_generation`).
    pub library: u64,
    pub command: &'static str,
    pub ids: Vec<u64>,
    /// The files the question was about, as they were: those to go, and the raws that stay for them. An answer holds only
    /// while each is there and still that file (a relink keeps the id and changes the file).
    pub files: Vec<AskedFile>,
    /// Delete JPEGs, Keep Raws: the pairs asked about. No other JPEG goes, and none for another raw.
    pub raws: Vec<KeptRaw>,
}

/// A photo's file as a question listed it.
#[derive(Clone, Debug, PartialEq)]
pub struct AskedFile {
    pub id: u64,
    pub source: lightcraft_catalog::Source,
    pub kind: lightcraft_catalog::MediaKind,
    pub size: u64,
    pub hash: Option<String>,
}

impl AskedFile {
    pub fn of(p: &lightcraft_catalog::Photo) -> Self {
        Self { id: p.id.0, source: p.source.clone(), kind: p.kind, size: p.file_size, hash: p.content_hash.clone() }
    }
}

/// Ask before `command` deletes `ids`, keeping `kept`; `false` when none of `ids` is there to delete.
fn ask_to_delete(
    app: &mut LightcraftApp,
    command: &'static str,
    ids: Vec<lightcraft_catalog::PhotoId>,
    kept: &[lightcraft_catalog::PhotoId],
    raws: Vec<KeptRaw>,
) -> bool {
    let ids: Vec<u64> = ids.iter().filter(|id| app.session.catalog.photo(**id).is_some_and(|p| !p.deleted)).map(|id| id.0).collect();
    if ids.is_empty() {
        return false;
    }
    app.ui.dialog = Some(Dialog::ConfirmDelete { count: ids.len() });
    let of = ids.iter().map(|id| lightcraft_catalog::PhotoId(*id)).chain(kept.iter().copied());
    let files = of.filter_map(|id| app.session.catalog.photo(id)).map(|p| AskedFile::of(p)).collect();
    app.ui.delete_asked = Some(DeleteAsked { library: app.session.library_generation(), command, ids, files, raws });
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
/// nowhere to be seen. The reason named is what leaves the photo out: Hide Until Restart, the filter bar, or the Map
/// view's Location Filter. The command's own error stays the untranslated English text.
fn refuse_hidden(app: &mut LightcraftApp, ctx: &egui::Context, photo: lightcraft_catalog::PhotoId) -> String {
    let in_filter = app.session.filter_matches(photo);
    let filtered = !in_filter && app.session.filter != lightcraft_catalog::Filter::default();
    let narrowed = in_filter && !app.session.view_matches(photo);
    let (said, error) = if app.session.is_hidden(photo) {
        (crate::i18n::tr("You hid this photo. Choose View → Show Hidden Photos to see it."), "this photo is hidden (library.showHidden shows it)")
    } else if filtered {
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

/// Why nothing opens in a host without [`crate::Services::open_with`].
const NO_OPENER: &str = "opening another application isn't available here";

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
    // (a script or an agent can ask where the menu row is off, as in `lightcraft-cli snapshot`)
    if app.services.open_with.is_none() {
        return Err(NO_OPENER.into());
    }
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

/// The task that checks the files of an Open Original ([`open_original_in`]), named with words Move Files to Trash
/// already has translations of.
const CHECKING_ORIGINALS: &str = "Checking original files…";

/// A photo asked for in an Open Original: its file's path and name, or why it has no file to open.
type Original = (lightcraft_catalog::PhotoId, Result<(String, String), &'static str>);

/// Photo ▸ Edit In ▸ Open Original in Other Editor: hand each selected photo's original file
/// itself (a raw stays a raw: nothing is rendered, copied or added to the library) to the editor
/// set in Settings ▸ External Editing, e.g. a raw developer. `p` may give `ids`; its `app` may
/// only name that editor again or PhotoCraft. Demo photos and missing files are skipped and
/// listed; when no photo has a file to open, it fails saying why.
///
/// The files are looked at on a worker thread, since a drive that is asleep or gone can take long to
/// answer (#7163), and the editor starts when that is done: the window's own call is told
/// `{background: true}`, a control request is answered with the outcome.
pub(super) fn open_original_in(app: &mut LightcraftApp, ctx: &egui::Context, p: &Value) -> Result<Value, String> {
    let r = open_originals(app, p);
    if !matches!(&r, Ok(v) if v["background"] == true) {
        say_originals_opened(app, ctx, &r);
    }
    r
}

/// The toast for what an Open Original did: what opened and which photos were left out, or why nothing opened.
fn say_originals_opened(app: &mut LightcraftApp, ctx: &egui::Context, r: &Result<Value, String>) {
    let r = match r {
        Ok(r) => r,
        Err(e) => return app.toast(ctx, e.clone()),
    };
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
    let Some(why) = skipped.first().and_then(|s| s["reason"].as_str()) else { return app.toast(ctx, text) };
    let left_out = if skipped.len() == 1 {
        crate::i18n::tr_format!("1 photo skipped: {why}", why = why)
    } else {
        crate::i18n::tr_format!("{n} photos skipped, the first because: {why}", n = skipped.len(), why = why)
    };
    app.toast_error(ctx, format!("{text} · {left_out}"));
}

/// Find what to open and with which editor, then have the files checked and handed over.
fn open_originals(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut ids = app.session.targets(p).map_err(|e| e.to_string())?;
    ids.dedup();
    if ids.is_empty() {
        return Err("no photo selected".into());
    }
    if ids.len() > MAX_ORIGINALS {
        return Err(format!("{} photos selected: open at most {MAX_ORIGINALS} originals at a time", ids.len()));
    }
    let editor = requested_editor(p, app.ui.settings.external_editor.clone(), &app.ui.settings)?;
    if let Some(check) = app.services.check_editor.as_ref() {
        check(&editor)?;
    }
    let photos: Vec<Original> = ids
        .into_iter()
        .map(|id| {
            let file = match app.session.catalog.photo(id) {
                Some(photo) => match &photo.source {
                    lightcraft_engine::catalog::Source::File { path } => Ok((path.clone(), photo.file_name.clone())),
                    _ => Err("a demo photo has no original file"),
                },
                None => Err("no such photo"),
            };
            (id, file)
        })
        .collect();
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    if app.headless_host || photos.iter().all(|(_, file)| file.is_err()) {
        return hand_over_originals(app, check_originals(photos, &cancel, |_, _| {}), &editor);
    }
    let library = app.session.library_generation();
    if app.tasks.is_running_for(CHECKING_ORIGINALS, library) {
        return Err(crate::i18n::tr("The original files are still being checked. Try again when the check finishes.").to_string());
    }
    // a control request waiting for this command is answered when the editor was started, or with the error
    let reply = app.tasks.reply_later.take();
    let (stop, total) = (cancel.clone(), photos.len() as u64);
    let queued: Vec<Queued> = photos
        .iter()
        .filter_map(|(id, file)| {
            let (path, _) = file.as_ref().ok()?;
            let photo = app.session.catalog.photo(*id)?;
            Some(Queued { id: *id, path: path.clone(), deleted: photo.deleted, local: photo.local })
        })
        .collect();
    let (stop_with_library, asked) = (cancel.clone(), p.clone());
    crate::tasks::spawn_tracked(
        app,
        CHECKING_ORIGINALS,
        "openOriginals",
        cancel.clone(),
        move |row| {
            check_originals(photos, &stop, |done, name| {
                row.progress(done, total);
                row.detail(name);
            })
        },
        move |app, ctx, checked| {
            // the library and the editor may have been changed since: the photos' ids are the library's before, and
            // an editor the user took out of Settings is not started
            let editor_now = requested_editor(&asked, app.ui.settings.external_editor.clone(), &app.ui.settings);
            let r = if app.session.library_generation() != library {
                Err(crate::i18n::tr("Another library was opened while the original files were being checked. No original was opened.").to_string())
            } else if cancel.load(Ordering::Relaxed) {
                // (also when it was stopped while the last file was checked)
                Err(crate::i18n::tr("Stopped: no original was opened.").to_string())
            } else if editor_now.as_ref() != Ok(&editor) {
                Err(crate::i18n::tr("The editor was changed in Settings while the original files were being checked. No original was opened.")
                    .to_string())
            } else {
                hand_over_originals(app, without_relinked(&app.session.catalog, checked, &queued), &editor)
            };
            say_originals_opened(app, ctx, &r);
            // (a caller that stopped waiting is not told)
            if let Some(reply) = reply {
                let _ = reply.send(r.map_or_else(crate::control::failure, crate::control::success));
            }
        },
    )?;
    // with another library open the rest of the files needn't be looked at
    crate::tasks::follow(app, library, move |_, open_now| {
        if open_now != library {
            stop_with_library.store(true, Ordering::Relaxed);
        }
    });
    Ok(json!({"background": true}))
}

/// What a photo whose file is to be checked was like when it was asked for.
struct Queued {
    id: lightcraft_catalog::PhotoId,
    path: String,
    deleted: bool,
    local: bool,
}

/// The files an Open Original can hand over (absolute paths), and the photos it leaves out with the reason.
struct CheckedOriginals {
    files: Vec<(lightcraft_catalog::PhotoId, String)>,
    skipped: Vec<Value>,
}

/// Look at each photo's file, until `cancel` is set; `each` is told how many are done and the next one's name.
fn check_originals(photos: Vec<Original>, cancel: &std::sync::atomic::AtomicBool, each: impl Fn(u64, &str)) -> CheckedOriginals {
    let (mut files, mut skipped) = (Vec::new(), Vec::new());
    for (done, (id, file)) in photos.into_iter().enumerate() {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        // the path may come from an imported catalog: only a photo file LightCraft reads is
        // handed to the opener, never a program (#2135)
        let checked = file.map_err(str::to_string).and_then(|(path, name)| {
            each(done as u64, &name);
            lightcraft_engine::open_path::openable(&path, &name)
        });
        match checked {
            Ok(absolute) => files.push((id, absolute)),
            Err(reason) => skipped.push(json!({"id": id.0, "reason": reason})),
        }
    }
    CheckedOriginals { files, skipped }
}

/// `checked` without the photos that were given another file, or removed from the library (for good, to Recently
/// Deleted, or back to Local), while their files were looked at. One asked for while it was already in Recently
/// Deleted, or Local, stays.
fn without_relinked(catalog: &lightcraft_catalog::Catalog, checked: CheckedOriginals, queued: &[Queued]) -> CheckedOriginals {
    let CheckedOriginals { files, mut skipped } = checked;
    let still_its_file = |id: lightcraft_catalog::PhotoId| {
        let Some(photo) = catalog.photo(id) else { return false };
        let lightcraft_engine::catalog::Source::File { path } = &photo.source else { return false };
        queued.iter().any(|q| q.id == id && q.path == *path && (q.deleted || !photo.deleted) && (q.local || !photo.local))
    };
    let (files, changed): (Vec<_>, Vec<_>) = files.into_iter().partition(|(id, _)| still_its_file(*id));
    let why = "it was removed from the library or given another file during the check";
    skipped.extend(changed.iter().map(|(id, _)| json!({"id": id.0, "reason": why})));
    CheckedOriginals { files, skipped }
}

/// Start `editor` with the files that were found.
fn hand_over_originals(app: &mut LightcraftApp, checked: CheckedOriginals, editor: &str) -> Result<Value, String> {
    let CheckedOriginals { files, skipped } = checked;
    if files.is_empty() {
        let why = skipped.first().and_then(|s| s["reason"].as_str()).unwrap_or("no original file");
        return Err(if skipped.len() == 1 {
            format!("nothing to open: {why}")
        } else {
            format!("nothing to open: none of these photos has its original file ({why})")
        });
    }
    // all at once where the host can: an editor that keeps one window (DxO PhotoLab) loses the
    // files that arrive while it is still starting
    if let Some(open_all) = app.services.open_all_with.as_mut() {
        let paths: Vec<String> = files.iter().map(|(_, path)| path.clone()).collect();
        open_all(&paths, editor).map_err(|e| format!("Couldn't open the editor: {e}"))?;
        let opened: Vec<Value> = files.iter().map(|(id, path)| json!({"id": id.0, "path": path})).collect();
        return Ok(json!({"opened": opened, "skipped": skipped, "app": editor, "failed": null}));
    }
    let open = app.services.open_with.as_mut().ok_or(NO_OPENER)?;
    let mut opened = Vec::new();
    let mut failed = None;
    for (id, path) in files {
        match open(&path, editor) {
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
