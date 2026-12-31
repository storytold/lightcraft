use std::collections::HashMap;

use super::FocusedFolder;
use super::albums::pointer_over_row;
use super::local::is_builtin_place;
use super::rows::{
    LIBFOLDER_REVEALED, MAX_DEPTH, MenuAt, Said, SideEvent, SideRow, SideSpec, entry, host_menu, rule, set_tree_open, set_tree_open_at,
    set_tree_open_with, side_list, submenu, tree_inside, tree_open,
};
use super::{FolderNode, LibrarySource, LightcraftApp, Rect, Tokens, json, vec2};

pub(super) fn same_folder(a: &str, b: &str) -> bool {
    a == b || lightcraft_catalog::query::folder_key(a) == lightcraft_catalog::query::folder_key(b)
}

pub(super) fn focused_target(node: &FolderNode) -> FocusedFolder {
    if node.children.is_empty() { FocusedFolder::Leaf } else { FocusedFolder::Library(node.path.clone()) }
}

/// What a Folders row stands for, by the row's key.
struct Meta<'a> {
    node: &'a FolderNode,
    open_id: egui::Id,
    open: bool,
}

pub(super) fn open_id_for(path: &str) -> egui::Id {
    egui::Id::unique(("libfolder-open", lightcraft_catalog::query::folder_key(path)))
}

/// The rows of `nodes` and, for the open ones, of the folders inside them.
fn flatten<'a>(
    app: &LightcraftApp,
    ui: &egui::Ui,
    nodes: &'a [FolderNode],
    depth: usize,
    rows: &mut Vec<SideRow>,
    meta: &mut HashMap<String, Meta<'a>>,
    above: Option<Said>,
) {
    for n in nodes {
        let open_id = open_id_for(&n.path);
        // a disk starts open, and so does a folder that holds nothing itself and leads to one
        // folder (`Users` → `me`): the first row where the library branches is what you look for
        let leads_on = n.own == 0 && n.children.len() == 1;
        let open = tree_open(ui, open_id, n.volume || leads_on, above);
        // what an Alt-click on this row's triangle said of the folders inside it
        let inside = tree_inside(ui, open_id, above);
        // a row whose path would cover other disks' photos too only opens and closes
        let name = if n.selectable { n.name.clone() } else { crate::i18n::tr("This Computer").to_string() };
        let id = format!("libfolder:{}", n.path);
        // the label is said with the name, as it is shown beside it
        let spoken = match n.label {
            Some(l) => format!("{name}, {}", crate::i18n::color_label(&app.session.catalog, l)),
            None => name.clone(),
        };
        let mut row =
            SideRow::new(id.clone(), "folder", name).spoken(spoken).count(Some(n.count)).depth(depth).mark(n.label.map(crate::theme::label_color));
        if !n.children.is_empty() {
            row = row.group(open, format!("libraryFolderToggle:{}", n.path));
        }
        rows.push(row);
        meta.insert(id, Meta { node: n, open_id, open });
        if open && !n.children.is_empty() && depth < MAX_DEPTH {
            flatten(app, ui, &n.children, depth + 1, rows, meta, inside);
        }
    }
}

pub(super) fn folder_rows(app: &mut LightcraftApp, ui: &mut egui::Ui, nodes: &[FolderNode]) {
    let mut rows = Vec::new();
    let mut meta = HashMap::new();
    flatten(app, ui, nodes, 0, &mut rows, &mut meta, None);
    let selected = meta
        .iter()
        .find(|(_, m)| {
            m.node.selectable
                && app.session.source == LibrarySource::LibraryFolder
                && app.session.library_folder.as_deref().is_some_and(|f| same_folder(f, &m.node.path))
        })
        .map(|(key, _)| key.clone());
    let spec = SideSpec::new("folders", crate::i18n::tr("Folders"), app.ui.show_counts).selected(selected.as_deref());
    let out = side_list(ui, spec, rows);
    if let Some(key) = out.focused_key.as_deref()
        && let Some(m) = meta.get(key)
    {
        super::set_focused_folder(ui.ctx(), FocusedFolder::Library(m.node.path.clone()));
    }
    let mut request = None;
    for event in &out.events {
        match event {
            SideEvent::Open { key, open } => {
                if let Some(m) = meta.get(key) {
                    // Imported folders are already in the catalog, so Alt-click opens or folds the whole branch.
                    let all = ui.input(|i| i.modifiers.alt);
                    set_tree_open_with(ui, m.open_id, *open, all);
                }
            }
            SideEvent::Activate(key) => {
                let Some(m) = meta.get(key) else { continue };
                if m.node.selectable {
                    // a source like an album or a Local folder: it replaces what the grid showed
                    let _ = app.run("library.source", json!({"kind": "libraryFolder", "path": m.node.path}));
                } else {
                    set_tree_open(ui, m.open_id, !m.open);
                }
            }
            SideEvent::Menu { key, at } => {
                // (the startup disk has no menu)
                if meta.get(key).is_some_and(|m| !(m.node.volume && m.node.path == "/")) {
                    request = Some((key.clone(), MenuAt::Point(*at)));
                }
            }
        }
    }
    if app.ui.dragging_photos.is_some() {
        for row in &out.shown {
            if let Some(m) = meta.get(&row.key) {
                let closed = !m.open && !m.node.children.is_empty();
                photo_drop_target(app, ui, row.rect, DropRow::Folders(m.node), m.open_id, closed);
            }
        }
    }
    host_menu(ui, "folders", crate::i18n::tr("Folder"), out.response.as_ref(), request, |ui, key| {
        if let Some(m) = meta.get(key) {
            row_menu(app, ui, m.node);
        }
    });
}

// "Folders" (drawn in `show`): where on disk the library's photos were imported from, with photo counts (see
// `lightcraft_catalog::folders`). A click makes that folder the source, like an album or a Local
// folder: its photos and those of the folders inside it fill the grid. The triangle opens a
// level. Only folders holding imported photos, and the ones made with New Folder on Disk…, are listed;
// every folder on disk is under Local.

/// Whenever the shown folder changes (a click, an agent, a rename or its undo), open the rows
/// above it so it is on screen; folding one by hand afterwards sticks until the choice changes.
pub(super) fn reveal_chosen(app: &LightcraftApp, ctx: &egui::Context, tree: &[FolderNode]) {
    let shown = app.session.library_folder.clone().filter(|_| app.session.source == LibrarySource::LibraryFolder);
    let chosen = shown.filter(|c| !lightcraft_catalog::query::folder_key(c).is_empty());
    let seen = egui::Id::unique(LIBFOLDER_REVEALED);
    let now = chosen.as_deref().map(lightcraft_catalog::query::folder_key);
    if ctx.data(|d| d.get_temp::<Option<String>>(seen)) == Some(now.clone()) {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(seen, now));
    let Some(chosen) = chosen else { return };
    reveal_folder_path(ctx, tree, &chosen);
}

/// Open this path's ancestors without changing the last revealed selection.
pub(super) fn reveal_folder_path(ctx: &egui::Context, tree: &[FolderNode], chosen: &str) {
    for node in tree {
        if lightcraft_catalog::query::folder_within(chosen, &node.path) && !same_folder(chosen, &node.path) {
            set_tree_open_at(ctx, open_id_for(&node.path), true, false);
            reveal_folder_path(ctx, &node.children, chosen);
        }
    }
}

/// The Folders row that stands for folder `dir`, however it is spelled. `None` when no row is that
/// folder.
pub(crate) fn folder_row_of<'a>(tree: &'a [FolderNode], dir: &str) -> Option<&'a FolderNode> {
    // only the rows that hold `dir` are opened (the startup disk's holds the other disks' paths
    // too, so more than one may), and the tree is at most `MAX_DEPTH` deep
    tree.iter()
        .filter(|n| lightcraft_catalog::query::folder_within(dir, &n.path))
        .find_map(|n| if same_folder(&n.path, dir) { Some(n) } else { folder_row_of(&n.children, dir) })
}

/// How long photos dragged over a closed Folders row wait before it opens, so a folder inside it
/// can be reached.
const SPRING_OPEN_SECONDS: f64 = 0.7;

/// A sidebar row photos dragged from the grid can be dropped on: one of Folders (the library's
/// folders) or one of Local (the folders on disk).
#[derive(Clone, Copy)]
pub(super) enum DropRow<'a> {
    Folders(&'a FolderNode),
    Local(&'a str),
}

impl DropRow<'_> {
    fn path(&self) -> &str {
        match self {
            DropRow::Folders(n) => &n.path,
            DropRow::Local(path) => path,
        }
    }

    /// Whether the photo's file is directly in this row's folder.
    fn holds(&self, p: &lightcraft_catalog::Photo) -> bool {
        // Local keeps the host's own path identity (a backslash is part of a name on Unix)
        let same = match self {
            DropRow::Folders(_) => same_folder,
            DropRow::Local(_) => super::local::same_folder,
        };
        match &p.source {
            lightcraft_catalog::Source::File { path } => std::path::Path::new(path).parent().is_some_and(|d| same(&d.to_string_lossy(), self.path())),
            _ => false,
        }
    }

    /// Why `photos` can't be dropped here: demo photos have no file, and a Folders row takes neither
    /// Local photos (it lists library photos only) nor anything when it covers several disks.
    fn refusal(&self, photos: &[&std::sync::Arc<lightcraft_catalog::Photo>]) -> Option<&'static str> {
        let library = matches!(self, DropRow::Folders(_));
        if matches!(self, DropRow::Folders(n) if !n.selectable) {
            Some(crate::i18n::tr("This row covers more than one disk: drop on a folder inside it"))
        } else if library && photos.iter().any(|p| p.local) {
            Some(crate::i18n::tr("Local photos aren't in the library yet: Add to My Photos first, then move them"))
        } else if photos.iter().any(|p| !matches!(p.source, lightcraft_catalog::Source::File { .. })) {
            // `photo.moveToFolder` refuses a photo with no file
            Some(crate::i18n::tr("Demo photos have no file on disk, so they can't be moved"))
        } else {
            None
        }
    }

    /// What the label, the question and the toast call the folder: enough to tell it from another
    /// of the same name.
    fn name(&self, app: &mut LightcraftApp) -> String {
        match self {
            DropRow::Folders(n) => crate::destination::folder(&app.caches.folder_tree(&app.session.catalog), &n.path),
            DropRow::Local(path) => lightcraft_catalog::folders::folder_label(path),
        }
    }
}

/// How many files a drop of `photos` on `row` moves (`photo.moveToFolder`): the photos already
/// there stay, and virtual copies of one file move it once.
fn files_moved(photos: &[&std::sync::Arc<lightcraft_catalog::Photo>], row: DropRow) -> usize {
    let mut paths = std::collections::HashSet::new();
    for p in photos.iter().filter(|p| !row.holds(p)) {
        if let lightcraft_catalog::Source::File { path } = &p.source {
            paths.insert(path.as_str());
        }
    }
    paths.len()
}

/// A Folders or Local row while photos are dragged from the grid: a release moves their files there
/// on disk (`photo.moveToFolder`, one undo step). The row lights up and the dragged label says where
/// they will go, as the same gesture onto an album only adds them to it. Held over a row that is
/// `closed` (with folders to show), it opens. Photos that can't go there ([`DropRow::refusal`])
/// leave it dark and a release says why. Photos already there say so.
pub(super) fn photo_drop_target(app: &mut LightcraftApp, ui: &mut egui::Ui, rect: Rect, row: DropRow, open_id: egui::Id, closed: bool) {
    let Some(ids) = app.ui.dragging_photos.clone() else { return };
    // only where the row can be seen: not scrolled out of the sidebar or beneath the pinned header
    if !pointer_over_row(ui, rect) {
        return;
    }
    if closed {
        spring_open(ui, open_id);
    }
    let name = row.name(app);
    let photos: Vec<_> = ids.iter().filter_map(|id| app.session.catalog.photo(lightcraft_catalog::PhotoId(*id))).collect();
    let count = files_moved(&photos, row);
    let all_here = !photos.is_empty() && photos.iter().all(|p| row.holds(p));
    let released = ui.input(|i| i.pointer.primary_released());
    if let Some(why) = row.refusal(&photos) {
        crate::panels::grid::refuse_drop(app, ui.ctx(), crate::i18n::tr("Can't be moved here").to_string(), why, released);
        return;
    }
    let hint = if all_here {
        crate::i18n::tr_format!("Already in “{}”", name)
    } else {
        crate::i18n::tr_format!("Move {n} file{} to “{}”", if count == 1 { "" } else { "s" }, name, n = count)
    };
    crate::panels::grid::drag_hint(ui.ctx(), hint);
    if all_here {
        if released {
            app.ui.dragging_photos = None;
        }
        return;
    }
    let t = Tokens::get(ui.ctx());
    ui.painter().rect_stroke(rect.shrink2(vec2(8.0, 1.0)), 4.0, egui::Stroke::new(1.5, t.accent), egui::StrokeKind::Inside);
    if released {
        app.ui.dragging_photos = None;
        // a drop moves files on disk: asked first (as Lightroom Classic does), unless the person
        // said not to; the menu's Move Selected Photos Here is asked for by name and goes at once
        if app.ui.settings.ask_before_move {
            let library = app.session.library_generation();
            let folder = row.path().to_string();
            app.ui.dialog = Some(crate::state::Dialog::MovePhotos { ids, folder, name, files: count, dont_ask: false, library });
        } else {
            move_photos_here(app, ui.ctx(), Some(&ids), row.path(), &name);
        }
    }
}

/// Photos dragged over a closed row (its open state is `open_id`) for [`SPRING_OPEN_SECONDS`] open
/// it. Restarts on each row the pointer comes to, and when it comes back to one after leaving it
/// (or after another drag).
fn spring_open(ui: &egui::Ui, open_id: egui::Id) {
    let key = egui::Id::unique("folder-spring-open");
    let (now, frame) = (ui.input(|i| i.time), ui.ctx().cumulative_frame_nr());
    // held without a break: over this row last frame too
    let since = match ui.data(|d| d.get_temp::<(egui::Id, f64, u64)>(key)) {
        Some((row, since, seen)) if row == open_id && seen.saturating_add(1) >= frame => since,
        _ => now,
    };
    ui.data_mut(|d| d.insert_temp(key, (open_id, since, frame)));
    if now - since >= SPRING_OPEN_SECONDS {
        set_tree_open(ui, open_id, true);
        ui.data_mut(|d| d.remove::<(egui::Id, f64, u64)>(key));
    } else {
        // keep the clock running while the pointer rests
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    }
}

/// Move photos (`ids`, else the selection) into the folder `path` on disk (`photo.moveToFolder`).
/// Photos that leave the view leave the selection, so nothing done next (Delete, an edit) reaches
/// photos no longer on screen. How many moved, or why none did.
pub(crate) fn move_photos(app: &mut LightcraftApp, ids: Option<&[u64]>, path: &str) -> Result<u64, String> {
    let mut params = json!({"folder": path});
    if let Some(ids) = ids {
        params["ids"] = json!(ids);
    }
    let r = app.run("photo.moveToFolder", params)?;
    keep_selection_visible(app);
    Ok(r["moved"].as_u64().unwrap_or(0))
}

/// After a move: the photos no longer in the view leave the selection, and the active photo
/// with them.
pub(crate) fn keep_selection_visible(app: &mut LightcraftApp) {
    let visible: std::collections::HashSet<lightcraft_catalog::PhotoId> = app.session.visible_cloned().into_iter().collect();
    let sel = &mut app.session.selection;
    sel.ids.retain(|id| visible.contains(id));
    if sel.active.is_some_and(|a| !visible.contains(&a)) {
        sel.active = sel.ids.first().copied();
    }
}

/// What a move of `n` photos into the folder `name` says: how many moved and that Undo moves them
/// back, or that they were there already.
pub(crate) fn moved_text(n: u64, name: &str) -> String {
    if n == 0 {
        crate::i18n::tr_format!("Already in “{}”", name)
    } else {
        crate::i18n::tr_format!("Moved {n} file{} to “{}”. Edit → Undo moves them back.", if n == 1 { "" } else { "s" }, name, n = n)
    }
}

/// What `folder.create` of the folder at `path` inside `parent` says when it succeeds.
pub(crate) fn created_text(path: &str, parent: &str) -> String {
    let name = std::path::Path::new(path).file_name().map_or_else(|| path.to_string(), |f| f.to_string_lossy().to_string());
    crate::i18n::tr_format!("Created folder “{name}” in “{parent}”", name = name, parent = lightcraft_catalog::folders::folder_label(parent))
}

/// [`move_photos`], saying how it went in a toast.
fn move_photos_here(app: &mut LightcraftApp, ctx: &egui::Context, ids: Option<&[u64]>, path: &str, name: &str) {
    match move_photos(app, ids, path) {
        Ok(n) => app.toast(ctx, moved_text(n, name)),
        Err(e) => app.toast(ctx, e),
    }
}

/// What moving the folder `name` into the folder `into` says: where it went, how many library
/// photos went with it (only when some did), and that Undo puts it back.
pub(crate) fn folder_moved_text(name: &str, into: &str, photos: u64) -> String {
    if photos == 0 {
        crate::i18n::tr_format!("Moved “{name}” into “{into}”. Edit → Undo moves it back.", name = name, into = into)
    } else {
        crate::i18n::tr_format!("Moved “{name}” into “{into}”. Photos: {n}. Edit → Undo moves it back.", name = name, into = into, n = photos)
    }
}

/// The last name of a path, or the whole path when it has none (a disk's root).
fn last_name(path: &str) -> String {
    std::path::Path::new(path.trim_end_matches(['/', '\\'])).file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().to_string())
}

/// What a finished `folder.move` (its result `r`: the folder's new `path` and the photos that went
/// along) says, whether its destination was asked for at once or later
/// ([`crate::pick::answered_message`]).
pub(crate) fn folder_moved_message(r: &serde_json::Value) -> Option<String> {
    let to = r["path"].as_str()?;
    let into = std::path::Path::new(to).parent().map_or_else(String::new, |p| p.to_string_lossy().to_string());
    Some(folder_moved_text(&last_name(to), &last_name(&into), r["inLibrary"].as_u64().unwrap_or(0)))
}

/// Move Folder To…, from the Folders tree and from Local: move the folder `path` into `into`
/// on disk (photos follow, one undo step) and say in a toast where it went.
pub(crate) fn move_folder_to(app: &mut LightcraftApp, ctx: &egui::Context, path: &str, into: &str) {
    match app.run("folder.move", json!({"path": path, "into": into})) {
        Ok(r) => {
            if let Some(text) = folder_moved_message(&r) {
                app.toast(ctx, text);
            }
        }
        Err(e) => app.toast(ctx, e),
    }
}

/// The context menu of a Folders row: a folder's own, a disk's.
fn row_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, n: &FolderNode) {
    let row = if n.volume { FolderRow::Disk } else { FolderRow::Library };
    disk_folder_menu(app, ui, row, &n.path, Some(n));
}

/// Locate Missing Files… of a Folders row: choose where this folder moved, then let the existing
/// background finder relink only this folder's photos (including the folders inside it).
fn locate_missing_item(app: &mut LightcraftApp, ui: &mut egui::Ui, n: &FolderNode) {
    if entry("folder", crate::i18n::tr("Locate Missing Files…")).widget("folderLocateMissing").show(ui)
        && let Err(e) = app.run("file.findMissing", json!({"within": n.path}))
    {
        app.toast(ui.ctx(), e);
    }
}

/// Find Missing Photos Here of a folder's menu: the library's photos whose files are gone are looked for in this folder
/// and the folders inside it (File ▸ Find Missing Photos… with this folder chosen), for files moved here outside
/// LightCraft.
/// `locate_on_menu` says whether Locate Missing Files… is on the same menu, so the "not on disk" toast may point to it.
fn find_missing_here_item(app: &mut LightcraftApp, ui: &mut egui::Ui, path: &str, locate_on_menu: bool) {
    if entry("folder", crate::i18n::tr("Find Missing Photos Here"))
        .tip(crate::i18n::tr("Looks in this folder and the folders inside it for the library's missing photos, and relinks them"))
        .widget("folderFindMissingHere")
        .show(ui)
    {
        // The search says so when the folder moved or was deleted outside
        // LightCraft. It looks on its worker thread: a share that doesn't
        // answer must not hold the window.
        let gone = if locate_on_menu {
            crate::i18n::tr("This folder is not on disk. Use Locate Missing Files… to choose where its files went")
        } else {
            crate::i18n::tr("This folder is not on disk")
        };
        if let Err(e) = crate::menus::find_missing_here(app, path, gone) {
            app.toast(ui.ctx(), e);
        }
    }
}

/// The node Synchronize Folder… of a Local folder `path` works on, with the name its dialog shows:
/// the Folders row for that very folder, else (a folder above rows) the folder itself, as a folder
/// holding other folders. `None` when no library photo lies in `path` or inside it and `path` is
/// not itself a Folders row (a folder made through LightCraft stays a row while empty). Reads the
/// cached Folders tree only; the disk is not touched.
fn library_node_for(tree: &[FolderNode], path: &str) -> Option<(FolderNode, String)> {
    use lightcraft_catalog::query::folder_within;
    fn exact<'a>(tree: &'a [FolderNode], path: &str) -> Option<&'a FolderNode> {
        tree.iter().find_map(|n| if same_folder(&n.path, path) { Some(n) } else { exact(&n.children, path) })
    }
    fn any_inside(tree: &[FolderNode], path: &str) -> bool {
        tree.iter().any(|n| (n.count > 0 && folder_within(&n.path, path)) || any_inside(&n.children, path))
    }
    // (a row with no photo is a folder made through LightCraft, or one above it: the scan finds what was put in it)
    if let Some(n) = exact(tree, path) {
        return Some((n.clone(), lightcraft_catalog::folders::folder_label(&n.path)));
    }
    if !any_inside(tree, path) {
        return None;
    }
    let name = std::path::Path::new(path).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
    let node = FolderNode {
        name: name.clone(),
        path: path.to_string(),
        count: 0,
        own: 0,
        volume: false,
        selectable: false,
        label: None,
        children: Vec::new(),
    };
    Some((node, name))
}

/// Move Folder To… can't start while Open Library… or New Library… waits for its folder: the
/// dialogs answer in the order they were opened ([`crate::pick::poll`]), so the library could
/// switch first and the move then run in the other library, moving the folder on disk with
/// nothing to relink (issue #3140).
fn can_move_folder(app: &LightcraftApp) -> Result<(), String> {
    for (command, label) in [("app.openLibrary", "Open Library…"), ("app.newLibrary", "New Library…")] {
        if app.pending_picks.iter().any(|p| p.command == command) {
            return Err(format!("wait for {label} to finish before moving a folder"));
        }
    }
    Ok(())
}

/// Move Folder To… of a folder row (widget `folderMoveTo`): asks for the destination through the
/// shared folder dialog, off the UI thread where the host has one (issue #3140: a dialog on the UI
/// thread froze the window); `folder.move` then runs when it closes ([`crate::pick::poll`]).
/// Disabled while a library dialog is up ([`can_move_folder`]), with the reason as its tooltip.
fn move_folder_item(app: &mut LightcraftApp, ui: &mut egui::Ui, path: &str) {
    let shown = entry("folder", crate::i18n::tr("Move Folder To…"))
        .disabled_tip(crate::i18n::tr("Wait for Open Library… or New Library… to finish before moving a folder"))
        .enabled(can_move_folder(app).is_ok())
        .widget("folderMoveTo")
        .show(ui);
    if !shown {
        return;
    }
    if let Err(e) = can_move_folder(app) {
        app.toast(ui.ctx(), e);
        return;
    }
    let req = crate::pick::PickRequest::folder(crate::i18n::tr("Move Folder To…"));
    let params = json!({"path": path});
    let picked = crate::pick::ask(app, "folder.move", &params, "into", req, |s| s.pick_folder.as_mut().and_then(|f| f()).map(|x| vec![x]));
    if let crate::pick::Picked::Now(v) = picked
        && let Some(into) = v.into_iter().next()
    {
        move_folder_to(app, ui.ctx(), path, &into);
    }
}

/// Synchronize Folder… of a folder's menu (widget `folderSynchronize`): opens its dialog, which
/// scans the folder in the background. `target`: the Folders node it works on and the name its
/// dialog shows; `None` (a Local folder holding no library photo) draws it grayed out.
fn synchronize_item(app: &mut LightcraftApp, ui: &mut egui::Ui, target: Option<(&FolderNode, &str)>) {
    let run = entry("folder", crate::i18n::tr("Synchronize Folder…"))
        .tip(crate::i18n::tr("Find photos added to or missing from this folder on disk, and XMP sidecars changed by other apps"))
        .disabled_tip(crate::i18n::tr("No photo in this folder is in the library yet"))
        .enabled(target.is_some())
        .widget("folderSynchronize")
        .show(ui);
    // a disk, or a folder holding disks, was chosen as such
    if run
        && let Some((n, name)) = target
        && let Err(e) = crate::sync::open(app, &n.path, name, n.volume || !n.selectable)
    {
        app.toast(ui.ctx(), e);
    }
}

/// Set Color Label ▸ of a Folders row (`folder.label`; the submenu is widget `folderLabelMenu`,
/// its colours `folderLabel:<colour>`).
fn folder_label_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, n: &FolderNode) {
    submenu(ui, crate::i18n::tr("Set Color Label"), Some("folderLabelMenu"), true, |ui, menu| {
        if let Some(l) = crate::panels::grid::label_items(app, ui, n.label, "folderLabel") {
            if let Err(e) = app.run("folder.label", json!({"path": n.path, "label": crate::panels::grid::label_param(l)})) {
                app.toast(ui.ctx(), e);
            }
            menu.request_close();
        }
    });
}

/// Which row a folder's context menu is opened on; it decides the menu's groups.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FolderRow {
    /// A folder in the Folders tree.
    Library,
    /// A disk's row in the Folders tree.
    Disk,
    /// A Local row: `top` when it is a place at the top of Local, `transient` when that place is
    /// listed for this session only.
    Local { top: bool, transient: bool },
}

/// One row of a folder's context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FolderItem {
    Synchronize,
    LocateMissing,
    FindMissingHere,
    NewFolder,
    Rename,
    Move,
    MovePhotosHere,
    ColorLabel,
    Reveal,
    KeepInLocal,
    RemoveFromLocal,
    RemoveFromLibrary,
    RemoveDisk,
}

/// The groups of a folder's context menu, in the order they are drawn with a separator between
/// two: what it does with the library's photos, how it reorganizes the disk, how the row looks,
/// the way out to the file manager, and last what lists or removes it. Every row of a folder
/// takes the same order; a row leaves out only the groups that can't apply to it.
fn folder_menu_groups(row: FolderRow) -> &'static [&'static [FolderItem]] {
    use FolderItem::*;
    match row {
        FolderRow::Library => &[
            &[Synchronize, LocateMissing, FindMissingHere],
            &[NewFolder, Rename, Move, MovePhotosHere],
            &[ColorLabel],
            &[Reveal],
            &[RemoveFromLibrary],
        ],
        FolderRow::Disk => &[&[Synchronize, LocateMissing], &[ColorLabel], &[RemoveDisk]],
        FolderRow::Local { .. } => &[&[Synchronize, FindMissingHere], &[Rename, Move, MovePhotosHere], &[Reveal], &[KeepInLocal, RemoveFromLocal]],
    }
}

/// The context menu of the folder at `path`, laid out by [`folder_menu_groups`]. `node`: its
/// Folders node (`None` on a Local row). A row that depends on the moment (nothing selected to
/// move here, no library photo to synchronize) is grayed out with the reason rather than left
/// out, so the menu keeps its shape; only what this host can't do (no folder picker, no file
/// manager) is left out.
pub(super) fn disk_folder_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, row: FolderRow, path: &str, node: Option<&FolderNode>) {
    let name = std::path::Path::new(path).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
    // what dialogs call it: the last two names, so same-named folders are told apart
    let label = lightcraft_catalog::folders::folder_label(path);
    let mut drawn = false;
    for group in folder_menu_groups(row) {
        if !group.iter().any(|i| folder_item_available(app, row, *i, path, node)) {
            continue;
        }
        if drawn {
            rule(ui);
        }
        drawn = true;
        for &item in group.iter() {
            if folder_item_available(app, row, item, path, node) {
                folder_item(app, ui, row, item, path, node, (&name, &label));
            }
        }
    }
}

/// Whether `item` is drawn at all: what this host can't do, a row that needs a Folders node when it
/// has none, and Move Selected Photos Here on a row that holds other disks, are left out.
fn folder_item_available(app: &LightcraftApp, row: FolderRow, item: FolderItem, path: &str, node: Option<&FolderNode>) -> bool {
    match item {
        // a built-in place is one of the computer's own folders under a translated label (Home is
        // the user's whole home): Local offers no Rename or Move for it (the other items stay)
        FolderItem::Rename | FolderItem::Move if matches!(row, FolderRow::Local { top: true, .. }) && is_builtin_place(app, path) => false,
        // a row that holds other disks is no place to move photos to: dropping them on it is refused
        // (`folder_drop_target`), so the menu doesn't offer it either
        FolderItem::MovePhotosHere if node.is_some_and(|n| !n.selectable) => false,
        FolderItem::Move => app.services.pick_folder.is_some() || app.services.picker.is_some(),
        FolderItem::Reveal => app.services.reveal.is_some(),
        FolderItem::LocateMissing | FolderItem::ColorLabel | FolderItem::RemoveFromLibrary | FolderItem::RemoveDisk => node.is_some(),
        _ => true,
    }
}

/// Draws one row of [`disk_folder_menu`] and does what it says when clicked. `names`: the
/// folder's own name on disk, and what dialogs call it.
fn folder_item(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    row: FolderRow,
    item: FolderItem,
    path: &str,
    node: Option<&FolderNode>,
    names: (&str, &str),
) {
    let (name, label) = names;
    match item {
        FolderItem::Synchronize => match (row, node) {
            (FolderRow::Disk, Some(n)) => synchronize_item(app, ui, Some((n, &n.name))),
            (_, Some(n)) => synchronize_item(app, ui, Some((n, label))),
            // a Local row: the Folders node for this folder, or for the library folders inside it
            (_, None) => {
                let library = app.caches.folder_tree(&app.session.catalog);
                let held = library_node_for(&library, path);
                synchronize_item(app, ui, held.as_ref().map(|(n, name)| (n, name.as_str())));
            }
        },
        FolderItem::LocateMissing => {
            if let Some(n) = node {
                locate_missing_item(app, ui, n);
            }
        }
        FolderItem::FindMissingHere => find_missing_here_item(app, ui, path, row == FolderRow::Library),
        FolderItem::NewFolder => {
            if entry("folder", crate::i18n::tr("New Folder on Disk…")).widget("folderNewFolder").show(ui) {
                app.ui.dialog = Some(crate::state::Dialog::TextPrompt {
                    title: crate::i18n::tr_format!("New Folder in “{name}”", name = label),
                    hint: "Folder name (created on disk)".into(),
                    value: String::new(),
                    command: "folder.create".into(),
                    params: json!({"parent": path}),
                    key: "name".into(),
                });
            }
        }
        FolderItem::Rename => {
            if entry("folder", crate::i18n::tr("Rename Folder…")).widget("folderRename").show(ui) {
                app.ui.dialog = Some(crate::state::Dialog::TextPrompt {
                    title: crate::i18n::tr_format!("Rename “{name}”", name = label),
                    hint: "Folder name (renamed on disk; its photos follow)".into(),
                    value: name.to_string(),
                    command: "folder.rename".into(),
                    params: json!({"path": path}),
                    key: "name".into(),
                });
            }
        }
        FolderItem::Move => move_folder_item(app, ui, path),
        FolderItem::MovePhotosHere => {
            // a Folders row lists library photos only: a drop of Local photos on it is refused too
            let local =
                row == FolderRow::Library && app.session.selection.ids.iter().any(|id| app.session.catalog.photo(*id).is_some_and(|p| p.local));
            if entry("folder", crate::i18n::tr("Move Selected Photos Here"))
                .tip(crate::i18n::tr("Moves the files and their XMP sidecars into this folder; never overwrites"))
                .disabled_tip(crate::i18n::tr(if local {
                    "Local photos aren't in the library yet: Add to My Photos first, then move them"
                } else {
                    "Select the photos to move in the grid first"
                }))
                .enabled(!local && !app.session.selection.ids.is_empty())
                .widget("folderMovePhotosHere")
                .show(ui)
            {
                let row = node.map_or(DropRow::Local(path), DropRow::Folders);
                let named = row.name(app);
                move_photos_here(app, ui.ctx(), None, path, &named);
            }
        }
        FolderItem::ColorLabel => {
            if let Some(n) = node {
                folder_label_menu(app, ui, n);
            }
        }
        FolderItem::Reveal => reveal_item(app, ui, path),
        FolderItem::KeepInLocal => {
            let (top, transient) = match row {
                FolderRow::Local { top, transient } => (top, transient),
                _ => (false, false),
            };
            // a place already kept at the top of Local has nothing to add
            if entry("folder", crate::i18n::tr(if top { "Keep in Local" } else { "Add to Local" }))
                .tip(crate::i18n::tr("List this folder in Local from now on"))
                .disabled_tip(crate::i18n::tr("This place is kept in Local already"))
                .enabled(!top || transient)
                .widget("folderKeepInLocal")
                .show(ui)
                && let Err(e) = app.run("local.addRoot", json!({"path": path}))
            {
                app.toast(ui.ctx(), e);
            }
        }
        FolderItem::RemoveFromLocal => {
            if entry("folder", crate::i18n::tr("Remove from Local"))
                .tip(crate::i18n::tr("Hides this shortcut only; the folder and its photos stay as they are"))
                .disabled_tip(crate::i18n::tr("Only a place at the top of Local can be removed from it"))
                .enabled(matches!(row, FolderRow::Local { top: true, .. }))
                .widget("folderRemoveFromLocal")
                .show(ui)
                && let Err(e) = app.run("local.hide", json!({"path": path}))
            {
                app.toast(ui.ctx(), e);
            }
        }
        FolderItem::RemoveFromLibrary | FolderItem::RemoveDisk => {
            let Some(n) = node else { return };
            let disk = item == FolderItem::RemoveDisk;
            let (text, hint) = if disk {
                (
                    crate::i18n::tr("Remove Disk from Library…"),
                    crate::i18n::tr("Moves every photo imported from this disk to Recently Deleted; no file is touched"),
                )
            } else {
                (
                    crate::i18n::tr("Remove from Library…"),
                    crate::i18n::tr("Moves the photos imported from this folder to Recently Deleted; no file is touched"),
                )
            };
            if entry("folder", text).tip(hint).widget("folderRemove").show(ui) {
                let name = if disk { n.name.clone() } else { label.to_string() };
                app.ui.dialog = Some(crate::state::Dialog::RemoveFolder { path: n.path.clone(), name, count: n.count, disk });
            }
        }
    }
}

/// Show in Finder / Explorer, where the host can. On Linux the reveal runs on a worker thread
/// (`menus::reveal_path`), so a slow D-Bus call or opener never holds the window, and its error
/// is toasted; elsewhere it runs in place, and its error is toasted too.
fn reveal_item(app: &mut LightcraftApp, ui: &mut egui::Ui, path: &str) {
    if entry("folder", crate::i18n::tr(crate::menus::reveal_label())).widget("folder:showInFileManager").show(ui)
        && let Err(e) = crate::menus::reveal_path(app, path)
    {
        app.toast(ui.ctx(), e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue #7476: library folder rows must not set a path/subfolder tooltip, so hovering only
    /// shows a tooltip when the row's label is truncated (and then only its full folder name).
    #[test]
    fn folder_rows_omit_path_and_subfolder_tooltip() {
        let child = FolderNode {
            name: "Studio".into(),
            path: "/PhotoDemo/Studio".into(),
            count: 3,
            own: 3,
            volume: false,
            selectable: true,
            label: None,
            children: Vec::new(),
        };
        let parent = FolderNode {
            name: "PhotoDemo".into(),
            path: "/PhotoDemo".into(),
            count: 5,
            own: 2,
            volume: true,
            selectable: true,
            label: None,
            children: vec![child],
        };
        let app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        let ctx = egui::Context::default();
        let nodes = [parent];
        let mut rows = Vec::new();
        let mut meta = HashMap::new();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            flatten(&app, ui, &nodes, 0, &mut rows, &mut meta, None);
        });
        output.textures_delta.clear();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.tip.is_none()), "folder rows should not carry a path/subfolder tip");
    }
}
