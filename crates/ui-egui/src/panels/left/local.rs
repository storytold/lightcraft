use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use super::folders::{FolderRow, disk_folder_menu};
use super::rows::{
    MAX_DEPTH, MenuAt, Said, SideEvent, SideOut, SideRow, SideSpec, cached_list, entry, host_menu, rule, set_tree_open_at, set_tree_open_with,
    tree_open_at,
};
use super::{FocusedFolder, LibrarySource, LightcraftApp, SidebarSection, json};

/// Local's folders as they stand this frame, and the folder being browsed among them.
pub(super) struct LocalNow {
    pub(super) places: LocalPlaces,
    current: Option<String>,
    visit: u64,
    /// The places removed from Local, as (name, path), in the order they were hidden.
    hidden: Vec<(String, String)>,
}

/// Folders on this computer to browse without adding (Lightroom's Local): Pictures, Desktop,
/// Downloads, the home folder, the folder being browsed, and the folders kept with Browse
/// Folder…. Worked out every frame the sidebar shows, drawn or not: the row listed for this
/// session only (`local_browse_root`) follows the browsing. `None` where there is no Local (web).
pub(super) fn local_now(app: &mut LightcraftApp, ui: &egui::Ui) -> Option<LocalNow> {
    if !SidebarSection::Local.available() {
        return None;
    }
    let (builtin, _) = builtin_places(app, ui.ctx(), None);
    let browsing = app.session.browse.clone().filter(|_| app.session.source == LibrarySource::Folder);
    let current = browsing.as_ref().map(|b| b.path.clone());
    let visit = observe_browse(app, ui.ctx());
    // a hidden built-in place keeps its name (Home, not the user's folder name)
    let name_of = |path: &str| builtin.iter().find(|(_, p)| same_folder(p, path)).map_or_else(|| folder_label(path), |(n, _)| n.clone());
    let hidden = app.ui.hidden_locations.iter().map(|h| (name_of(h), h.clone())).collect();
    let unlisted = current.as_deref().and_then(|path| fs_cached(ui, "unlisted-ancestors", path, 2.0, unlisted_ancestors));
    ui.data_mut(|d| {
        let prev = d.get_temp::<CachedLocalPlaces>(local_places_cache_id());
        let cached_unlisted = match (&current, &unlisted) {
            (Some(_), Some(u)) => u.clone(),
            (Some(_), None) => prev.map_or_else(Vec::new, |c| c.unlisted),
            (None, _) => Vec::new(),
        };
        d.insert_temp(local_places_cache_id(), CachedLocalPlaces { unlisted: cached_unlisted });
    });
    let mut places = local_places_with_unlisted(
        builtin,
        &app.ui.local_roots,
        current.as_deref(),
        app.ui.local_browse_root.as_deref(),
        &app.ui.hidden_locations,
        unlisted.as_deref().unwrap_or(&[]),
    );
    if current.is_some() && unlisted.is_none() {
        places.owner = None;
    }
    if current.is_some() && unlisted.is_some() {
        app.ui.local_browse_root = places.browse_root.clone();
    }
    Some(LocalNow { places, current, visit, hidden })
}

/// The user's home folder, the engine's own reading of it (so the menu and the rename/move guard
/// agree); empty when the host has none.
fn home_folder() -> String {
    lightcraft_engine::library::home_folder().map(|h| h.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Local's built-in places under `home` as (English name, path), in order. The names are keys for
/// `tr`, never folder names: the folders on disk keep their own (Pictures, not "Bilder").
fn default_places(home: &str) -> Vec<(&'static str, String)> {
    if home.is_empty() {
        return Vec::new();
    }
    [("Pictures", "Pictures"), ("Desktop", "Desktop"), ("Downloads", "Downloads"), ("Home", "")]
        .into_iter()
        // joined with the platform's separator, like the paths browsing gives back
        .map(|(name, sub)| (name, if sub.is_empty() { home.to_string() } else { std::path::Path::new(home).join(sub).to_string_lossy().to_string() }))
        .collect()
}

type PlaceList = Vec<(String, String)>;

/// The confirmed built-ins and the defaults whose first directory check is still running.
fn builtin_places(app: &LightcraftApp, ctx: &egui::Context, work: Option<ReadLane>) -> (PlaceList, PlaceList) {
    if let Some(places) = &app.services.local_places {
        return (places.clone(), Vec::new());
    }
    let (mut confirmed, mut pending) = (Vec::new(), Vec::new());
    for (name, path) in default_places(&home_folder()) {
        match fs_cached_with_lane(ctx, "is-dir", &path, 5.0, |p| Path::new(p).is_dir(), work) {
            Some(true) => confirmed.push((crate::i18n::tr(name).to_string(), path)),
            Some(false) => {}
            None => pending.push((crate::i18n::tr(name).to_string(), path)),
        }
    }
    (confirmed, pending)
}

/// Whether `path` is one of Local's built-in places (the home folder, Pictures, Desktop,
/// Downloads, or a place the host listed itself). They are the computer's own folders, shown under
/// a translated label, so Local offers no Rename or Move for them.
pub(super) fn is_builtin_place(app: &LightcraftApp, path: &str) -> bool {
    builtin_place_in(app.services.local_places.as_deref(), &home_folder(), path)
}

/// [`is_builtin_place`] for the places the host listed (`injected`, which replace the defaults) or,
/// without them, the ones under `home`.
fn builtin_place_in(injected: Option<&[(String, String)]>, home: &str, path: &str) -> bool {
    match injected {
        Some(places) => places.iter().any(|(_, p)| same_folder(p, path)),
        None => default_places(home).iter().any(|(_, p)| same_folder(p, path)),
    }
}

/// What a Local row stands for, by the row's key.
struct Meta {
    path: String,
    depth: usize,
    transient: bool,
    /// The place the row's tree hangs from (the same folder can be listed in more than one tree).
    place: String,
    /// The row is open: its listing gives the rows below it.
    open: bool,
    /// Its listing was there when the rows were last built.
    listed: bool,
    /// The lane its listing is read on.
    lane: Option<ReadLane>,
    /// The expansion (its origin row) whose walk lists this folder.
    walked_by: Option<egui::Id>,
    /// The key of the row above whose listing gives this one.
    parent: Option<String>,
}

/// The key of the Browse Folder… row, and of the one that brings hidden places back.
const BROWSE: &str = "local:browse";
const RESTORE: &str = "local:restoreHidden";

/// How many folders one expansion's walk lists at a time. A folder that hangs holds only its own worker.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
const EXPANSION_WORKERS: usize = 8;
/// Bound concurrent filesystem work even when several recursive expansions overlap.
const MAX_LOCAL_FS_WORKERS: usize = 32;
// Refreshes cannot take these slots, even if they are encountered first in the tree.
const LOCAL_FIRST_LISTING_SLOTS: usize = 8;
// A stalled branch must leave room for another origin. Key this by row, not
// the expansion timestamp, so closing and reopening a branch shares its limit.
const LOCAL_FIRST_LISTINGS_PER_ORIGIN: usize = LOCAL_FIRST_LISTING_SLOTS / 2;

/// How many levels below its place a Local folder still gets a row.
const MAX_ROW_DEPTH: usize = if MAX_DEPTH < 8 { MAX_DEPTH } else { 8 };

/// The recursive expansions accepted at each origin row, by its key: a hidden one can still be cancelled, and an
/// unreadable ancestor can report the expansion it hides.
#[derive(Clone, Default)]
struct LocalExpandRequests {
    requested: Arc<HashMap<egui::Id, (String, String)>>,
}

fn local_expand_requests_id() -> egui::Id {
    egui::Id::unique("local-expand-requests")
}

fn expansion_requests(ctx: &egui::Context) -> LocalExpandRequests {
    ctx.data(|d| d.get_temp::<LocalExpandRequests>(local_expand_requests_id())).unwrap_or_default()
}

#[derive(Clone)]
struct CachedLocalPlaces {
    unlisted: Vec<String>,
}

fn local_places_cache_id() -> egui::Id {
    egui::Id::unique("local-places-cache")
}

pub(super) fn open_key(place: &str, path: &str) -> egui::Id {
    egui::Id::unique(("folder-open", place.to_string(), path.to_string()))
}

fn dot_ancestors(path: &str) -> Vec<String> {
    std::path::Path::new(path)
        .ancestors()
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')))
        .map(|p| p.to_string_lossy().to_string())
        .collect()
}

/// Recompute ownership for the current browse and saved places, using the same default checks
/// as the sidebar. Pending defaults participate in target selection so a command won't open
/// the occurrence inside Home while a more specific default place is still being checked.
fn known_places(app: &LightcraftApp, ctx: &egui::Context) -> (PlaceList, Vec<String>) {
    let cached = ctx.data(|d| d.get_temp::<CachedLocalPlaces>(local_places_cache_id()));
    let browsing = app.session.browse.as_ref().filter(|_| app.session.source == LibrarySource::Folder).map(|b| b.path.as_str());
    let (mut builtin, pending) = builtin_places(app, ctx, Some(ReadLane::PlaceValidation));
    // A differently spelled saved root may be replaced by the built-in row when this check
    // completes. Wait for that check before writing disclosure state under either spelling.
    let pending: PlaceList = pending.into_iter().filter(|(_, p)| !app.ui.local_roots.iter().any(|r| r == p)).collect();
    let pending_paths = pending.iter().map(|(_, p)| p.clone()).collect();
    builtin.extend(pending);
    let mut unlisted: Vec<String> = match (browsing, cached.as_ref()) {
        (Some(cur), Some(c)) => c.unlisted.iter().filter(|u| folder_within(cur, u)).cloned().collect(),
        _ => Vec::new(),
    };
    if let Some(cur) = browsing {
        for dot in dot_ancestors(cur) {
            if !unlisted.iter().any(|u| same_folder(u, &dot)) {
                unlisted.push(dot);
            }
        }
    }
    let places =
        local_places_with_unlisted(builtin, &app.ui.local_roots, browsing, app.ui.local_browse_root.as_deref(), &app.ui.hidden_locations, &unlisted);
    (places.places, pending_paths)
}

/// What [`row_for`] says of a folder whose listing has not landed yet.
pub(super) const LISTING_PENDING: &str = "still being listed in Local";

#[derive(Debug)]
pub(super) enum RowLookupError {
    Pending(String),
    Refused(String),
    Failure(String),
}

impl From<String> for RowLookupError {
    fn from(message: String) -> Self {
        Self::Refused(message)
    }
}

impl From<&str> for RowLookupError {
    fn from(message: &str) -> Self {
        Self::Refused(message.to_owned())
    }
}

impl From<RowLookupError> for String {
    fn from(error: RowLookupError) -> Self {
        match error {
            RowLookupError::Pending(message) | RowLookupError::Refused(message) | RowLookupError::Failure(message) => message,
        }
    }
}

fn pending_listing(path: &str) -> RowLookupError {
    RowLookupError::Pending(format!("`{path}` is {LISTING_PENDING}; try again in a moment"))
}

/// The (place, path) a Local row for `path` is keyed by: the place as it is listed and the folder
/// as its listing spells it, however the caller spelled either. `place` picks one occurrence of a
/// folder that several places hold (e.g. Pictures at top level vs. inside Home); without it, the
/// most specific place holding `path` is used.
pub(super) fn row_for(
    app: &LightcraftApp,
    ctx: &egui::Context,
    path: &str,
    place: Option<&str>,
    lookup: Lookup,
) -> Result<(String, String), RowLookupError> {
    if !SidebarSection::Local.available() {
        return Err("Local folders are not available here".into());
    }
    let (places, pending) = known_places(app, ctx);
    let places = places.into_iter().map(|(_, p)| p);
    let place = match place {
        Some(place) => {
            if !folder_within(path, place) {
                return Err(format!("path `{path}` is not within place `{place}`").into());
            }
            places.into_iter().find(|p| same_folder(p, place)).ok_or_else(|| format!("`{place}` is not a Local place"))?
        }
        None => places
            .into_iter()
            .filter(|p| folder_within(path, p))
            .max_by_key(|p| folder_key(p).len())
            .ok_or_else(|| format!("`{path}` is not in any Local place"))?,
    };
    if pending.iter().any(|p| same_folder(p, &place)) {
        return Err(pending_listing(&place));
    }
    let names = folder_rest(path, &place).ok_or_else(|| format!("path `{path}` is not within place `{place}`"))?;
    let unlisted = || format!("`{path}` is not a folder listed in Local");
    if names.len() > MAX_ROW_DEPTH {
        return Err(unlisted().into());
    }
    let mut row = place.clone();
    for name in names {
        // only what the sidebar's own listing holds has a row (not a file, a hidden folder or a
        // missing one), keyed as that listing spells it
        let joined = std::path::Path::new(&row).join(name).to_string_lossy().into_owned();
        // (the listings the sidebar holds, never the disk: this runs on the UI thread, where a sleeping
        // NAS or a dropped share would freeze the window. A listing not held yet is started on a
        // worker, and the command asks to be tried again)
        let listed = command_listing(ctx, &row, lookup)?;
        row = listed
            .children
            .iter()
            .find(|(_, p)| same_folder(p, &joined))
            .ok_or_else(|| listed.error.clone().map_or_else(|| unlisted().into(), RowLookupError::Failure))?
            .1
            .clone();
    }
    Ok((place, row))
}

/// Wait for the target's own listing, including when the row itself is a saved root.
pub(super) fn require_listing(ctx: &egui::Context, path: &str, lookup: Lookup) -> Result<(), RowLookupError> {
    let listed = command_listing(ctx, path, lookup)?;
    listed.error.clone().map_or(Ok(()), |error| Err(RowLookupError::Failure(error)))
}

pub(crate) fn observe_browse(app: &LightcraftApp, ctx: &egui::Context) -> u64 {
    let current = app.session.browse.as_ref().filter(|_| app.session.source == LibrarySource::Folder);
    browse_visit(ctx, current.map(|browse| browse.path.as_str()))
}

/// The same path on a later browse visit must be revealed again, even if the same
/// row never recorded a reveal for the intervening selection.
fn browse_visit(ctx: &egui::Context, current: Option<&str>) -> u64 {
    ctx.data_mut(|d| {
        let state = d.get_temp_mut_or_default::<(Option<String>, u64)>(egui::Id::unique("local-browse-visit"));
        if state.0.as_deref() != current {
            *state = (current.map(str::to_owned), state.1.wrapping_add(1));
        }
        state.1
    })
}

pub(super) fn focused_target(ctx: &egui::Context, place: String, path: String, open: bool, lookup: Lookup) -> FocusedFolder {
    if at_disclosure_limit(&place, &path) {
        return FocusedFolder::Failure(disclosure_limit_message(&path));
    }
    // An accepted expansion can be canceled even if an ancestor is folded and the
    // target's listing is now pending or has failed.
    if !open && requested_branch(ctx, &path, Some(&place)).is_some() {
        return FocusedFolder::Local { place, path };
    }
    match command_listing(ctx, &path, lookup) {
        Ok(listed) => match &listed.error {
            Some(error) if open || !branch_is_open(ctx, &place, &path) => FocusedFolder::Failure(error.clone()),
            None if listed.children.is_empty() => FocusedFolder::Leaf,
            _ => FocusedFolder::Local { place, path },
        },
        _ if !open && branch_is_open(ctx, &place, &path) => FocusedFolder::Local { place, path },
        Err(RowLookupError::Pending(error)) => FocusedFolder::Pending(error),
        Err(error) => FocusedFolder::Failure(error.into()),
    }
}

pub(super) fn at_disclosure_limit(place: &str, path: &str) -> bool {
    folder_rest(path, place).is_some_and(|names| names.len() >= MAX_ROW_DEPTH)
}

pub(super) fn disclosure_limit_message(path: &str) -> String {
    crate::i18n::tr_format!("`{path}` is at the deepest level Local shows", path = path)
}

pub(super) fn is_descendant(path: &str, parent: &str) -> bool {
    !same_folder(path, parent) && folder_within(path, parent)
}

/// The recursive instruction a row inherits when all its ancestors are open.
fn open_ancestors(ctx: &egui::Context, place: &str, path: &str) -> Option<LocalAbove> {
    let names = folder_rest(path, place)?;
    let mut row = Path::new(place).to_path_buf();
    let mut above = LocalAbove::default();
    for name in names {
        let key = open_key(place, &row.to_string_lossy());
        if !tree_open_at(ctx, key, false, above.open) {
            return None;
        }
        above = above.inside(ctx, key);
        row.push(name);
    }
    Some(above)
}

/// Whether disclosure state already opens this branch, including an inherited expansion.
pub(super) fn branch_is_open(ctx: &egui::Context, place: &str, path: &str) -> bool {
    let key = open_key(place, path);
    open_ancestors(ctx, place, path).is_some_and(|above| tree_open_at(ctx, key, false, above.open))
}

fn revealed_key(place: &str, path: &str) -> egui::Id {
    egui::Id::unique(("folder-revealed", folder_key(place), folder_key(path)))
}

/// A previously accepted expansion remains addressable even while an ancestor listing hides it.
pub(super) fn requested_branch(ctx: &egui::Context, path: &str, place: Option<&str>) -> Option<(String, String)> {
    expansion_requests(ctx)
        .requested
        .values()
        .filter(|(root, branch)| same_folder(branch, path) && place.is_none_or(|place| same_folder(root, place)))
        .max_by_key(|(root, _)| folder_key(root).len())
        .cloned()
}

/// With no explicit place, keep the normal most-specific-place rule when recovering a saved root.
pub(super) fn requested_collapse_target(app: &LightcraftApp, ctx: &egui::Context, path: &str, place: Option<&str>) -> Option<(String, String)> {
    let requested = requested_branch(ctx, path, place)?;
    if place.is_none() {
        let (places, _) = known_places(app, ctx);
        if let Some((_, selected)) = places.into_iter().filter(|(_, root)| folder_within(path, root)).max_by_key(|(_, root)| folder_key(root).len())
            && !same_folder(&requested.0, &selected)
        {
            return None;
        }
    }
    Some(requested)
}

/// Change the branch and report whether it was reachable through its ancestors.
pub(super) fn set_branch_open(app: &LightcraftApp, ctx: &egui::Context, place: &str, path: &str, open: bool) -> bool {
    let key = open_key(place, path);
    let ancestors = open_ancestors(ctx, place, path);
    set_tree_open_at(ctx, key, open, true);
    ctx.data_mut(|d| {
        // Inspect may run before the next draw has seen the changed tree.
        d.insert_temp(LocalListings::id(), LocalListings { pending: true, ..LocalListings::default() });
        let requests = d.get_temp_mut_or_default::<LocalExpandRequests>(local_expand_requests_id());
        let requested = Arc::make_mut(&mut requests.requested);
        if open {
            requested.insert(key, (place.to_owned(), path.to_owned()));
        } else {
            requested.retain(|_, (root, branch)| !(same_folder(root, place) && folder_within(branch, path)));
        }
    });
    if !open
        && app.session.source == LibrarySource::Folder
        && let Some(browse) = &app.session.browse
        && let Some(names) = folder_rest(&browse.path, path)
    {
        // Treat the current browse reveal as handled on this branch. It must not undo a
        // newer explicit collapse, including below this row when it is opened one level later.
        let visit = browse_visit(ctx, Some(&browse.path));
        let mut ancestor = Path::new(path).to_path_buf();
        ctx.data_mut(|d| {
            for name in names {
                d.insert_temp(revealed_key(place, &ancestor.to_string_lossy()), visit);
                ancestor.push(name);
            }
        });
    }
    ancestors.is_some()
}

/// What was said of the rows inside a row's ancestors: the newest open or close of all of them (`open`), and the
/// newest close of all of them, even one a later expansion overrides (`close`).
#[derive(Clone, Copy, Default)]
struct LocalAbove {
    open: Option<Said>,
    close: Option<Said>,
}

impl LocalAbove {
    fn inside(self, ctx: &egui::Context, key: egui::Id) -> Self {
        Self { open: super::rows::tree_inside_at(ctx, key, self.open), close: super::rows::tree_inside_close_at(ctx, key, self.close) }
    }
}

fn expansion_below(ctx: &egui::Context, place: &str, path: &str, requests: &LocalExpandRequests) -> bool {
    requests.requested.iter().any(|(&key, (root, branch))| {
        if !same_folder(place, root) || !is_descendant(branch, path) {
            return false;
        }
        // The saved expansion can still be active even when the filesystem listing hides it.
        open_ancestors(ctx, place, branch).is_some_and(|above| {
            tree_open_at(ctx, key, false, above.open)
                && super::rows::tree_inside_at(ctx, key, above.open).is_some_and(|said| said.is_open() && said.origin() == key)
        })
    })
}

/// An expansion said at a row that is drawn open: its walk lists every folder below it.
#[derive(Clone)]
struct Origin {
    at: u64,
    path: String,
    depth: usize,
    /// The place the origin row's tree hangs from.
    place: String,
    /// The folders below the origin that are drawn closed, with their depth: the walk lists nothing in them.
    closed: HashMap<String, usize>,
}

/// Local's rows as built from the disclosure state, the listings held and the places; built again only when one of
/// them changes ([`tree_signature`]), never for a frame alone.
#[derive(Clone, Default)]
struct LocalTree {
    signature: u64,
    rows: Arc<Vec<SideRow>>,
    meta: Arc<HashMap<String, Meta>>,
    /// The browsed folder's row.
    selected: Option<String>,
    listings: LocalListings,
    /// Keys of open rows whose listing has not come yet.
    unlisted: Arc<Vec<String>>,
}

fn local_tree_id() -> egui::Id {
    egui::Id::unique("local-tree")
}

/// Everything the rows are built from: what was said of the tree, the listings held, the places and the browsed
/// folder, the hidden places, and the language of the labels.
/// `listed`: the count of changed listings ([`listing_generation`]) the rows were built from.
fn tree_signature(app: &LightcraftApp, ctx: &egui::Context, now: &LocalNow, listed: u64) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    super::rows::tree_generation(ctx).hash(&mut h);
    listed.hash(&mut h);
    (&now.places.places, now.places.owner, &now.places.browse_root, &now.current, now.visit, &now.hidden).hash(&mut h);
    app.services.pick_folder.is_some().hash(&mut h);
    crate::i18n::tr("Browse Folder…").hash(&mut h);
    h.finish()
}

/// What building the rows gathers.
struct Build<'a> {
    ctx: &'a egui::Context,
    now: &'a LocalNow,
    requests: LocalExpandRequests,
    rows: Vec<SideRow>,
    meta: HashMap<String, Meta>,
    listings: LocalListings,
    origins: HashMap<egui::Id, Origin>,
    unlisted: Vec<String>,
    selected: Option<String>,
}

/// A folder on disk with a disclosure triangle: click browses it, the triangle lists its
/// subfolders. In the tree that holds the folder being browsed (`reveal`), the folders on the
/// way down to it open whenever the browsed folder changes, so it shows highlighted in place.
/// `transient`: a top-level row listed for this session only (it offers Keep in Local).
/// `place`: the top-level folder this tree hangs from. A folder can be listed in more than one
/// tree (Pictures on its own and inside Home): each row opens and closes by itself, and has a key
/// of its own (#1093). Reads only the listings held: what is listed, and when, is decided per frame
/// ([`keep_listed`]) and by an expansion's walk.
#[allow(clippy::too_many_arguments)]
fn flatten(
    b: &mut Build<'_>,
    place: &str,
    name: &str,
    path: &str,
    depth: usize,
    reveal: bool,
    transient: bool,
    parent: Option<&str>,
    above: LocalAbove,
) {
    let ctx = b.ctx;
    let open_id = open_key(place, path);
    let current = b.now.current.as_deref();
    let sel = current.is_some_and(|c| same_folder(c, path));
    let on_the_way = !sel && current.is_some_and(|c| folder_within(c, path));
    let can_disclose = depth < MAX_ROW_DEPTH;
    let mut open = can_disclose && tree_open_at(ctx, open_id, false, above.open);
    // what an Alt-click on this folder's triangle (or folder.expandAll/collapseAll) said of the folders inside it
    let inside = above.inside(ctx, open_id);
    if can_disclose && reveal && on_the_way {
        // opened once per browsed folder: collapsing it again afterwards sticks
        let revealed_id = revealed_key(place, path);
        if ctx.data(|d| d.get_temp::<u64>(revealed_id)) != Some(b.now.visit) {
            open = true;
            set_tree_open_at(ctx, open_id, true, false);
            ctx.data_mut(|d| d.insert_temp(revealed_id, b.now.visit));
        }
    }
    let key = format!("local:{place}\u{1f}{path}");
    if sel && b.selected.is_none() {
        b.selected = Some(key.clone());
    }
    b.rows.push(
        SideRow::new(format!("local:{path}"), "folder", name).key(key.clone()).depth(depth).group(open, format!("folderToggle:{path}")).tip(path),
    );
    // An expansion said at this row is walked by a job of its own; the folders below it are that walk's to list.
    let own = inside.open.filter(|said| said.is_open() && said.origin() == open_id);
    if open && let Some(said) = own {
        let origin = Origin { at: said.at(), path: path.to_owned(), depth, place: place.to_owned(), closed: HashMap::new() };
        b.origins.insert(open_id, origin);
    }
    let walked_by = own.or(above.open).filter(|said| said.is_open()).map(Said::origin).filter(|origin| b.origins.contains_key(origin));
    // An expansion owns the listing at its origin as well as the rows it opened.
    // Rows opened independently by navigation still use the ordinary filesystem lane.
    let own_expansion = own.filter(|_| b.requests.requested.contains_key(&open_id));
    let lane = own_expansion
        .or_else(|| above.open.filter(|_| !tree_open_at(ctx, open_id, false, above.close)))
        .map(|said| ReadLane::Recursive(said.origin()));
    let listing = if open { fs_cache_peek::<Listing>(ctx, "subfolders", path) } else { None };
    b.meta.insert(
        key.clone(),
        Meta {
            path: path.to_string(),
            depth,
            transient,
            place: place.to_string(),
            open,
            listed: listing.is_some(),
            lane,
            walked_by,
            parent: parent.map(str::to_owned),
        },
    );
    if !open {
        return;
    }
    let affects_expansion = |b: &Build<'_>| {
        inside.open.is_some_and(Said::is_open) || above.open.is_some_and(Said::is_open) || expansion_below(ctx, place, path, &b.requests)
    };
    match &listing {
        None => {
            if affects_expansion(b) {
                b.listings.pending = true;
            }
            b.unlisted.push(key);
        }
        Some(Ok(listed)) => {
            if let Some(error) = listed.error.clone().filter(|_| affects_expansion(b)) {
                b.listings.errors.insert(path.to_owned(), error);
            }
            for (n, p) in &listed.children {
                flatten(b, place, n, p, depth + 1, reveal, false, Some(&key), inside);
            }
        }
        Some(Err(error)) => {
            if affects_expansion(b) {
                b.listings.errors.insert(path.to_owned(), error.clone());
            }
        }
    }
}

/// The rows for this frame: the ones built last while nothing they are built from has changed, else built again.
/// A build outside a measuring pass is kept, and starts and stops the expansions' walks to match it.
fn local_tree(app: &LightcraftApp, ui: &egui::Ui, now: &LocalNow) -> LocalTree {
    let ctx = ui.ctx();
    // read before the listings are: one that lands while the rows are built makes the next frame build them again
    let listed = listing_generation(ctx).load(Ordering::Acquire);
    let signature = tree_signature(app, ctx, now, listed);
    if let Some(tree) = ctx.data(|d| d.get_temp::<LocalTree>(local_tree_id())).filter(|tree| tree.signature == signature) {
        return tree;
    }
    let mut b = Build {
        ctx,
        now,
        requests: expansion_requests(ctx),
        rows: Vec::new(),
        meta: HashMap::new(),
        listings: LocalListings::default(),
        origins: HashMap::new(),
        unlisted: Vec::new(),
        selected: None,
    };
    for (i, (name, path)) in now.places.places.iter().enumerate() {
        let transient = now.places.browse_root.as_deref() == Some(path.as_str());
        let reveal = now.places.owner == Some(i);
        flatten(&mut b, path, name, path, 0, reveal, transient, None, LocalAbove::default());
    }
    if app.services.pick_folder.is_some() {
        b.rows.push(SideRow::new("local:browse", "plus", crate::i18n::tr("Browse Folder…")).key(BROWSE));
    }
    // the way back for hidden places: one comes back from the row itself; several are listed, so
    // each comes back on its own, or all at once (issue #2114: the row used to bring every one back)
    let hidden = now.hidden.len();
    if hidden > 0 {
        let label = crate::i18n::tr_format!("Show {hidden} hidden location{}", if hidden == 1 { "" } else { "s" }, hidden = hidden);
        b.rows.push(
            SideRow::new("local:restoreHidden", "folder", label)
                .key(RESTORE)
                .tip(crate::i18n::tr("Put the locations you removed from Local back (no files change)")),
        );
    }
    // a walk lists only the folders drawn open: one closed below its origin (collapsed while the origin stays
    // expanded) is left out, with everything below it
    for origin in b.origins.values_mut() {
        origin.closed = b
            .meta
            .values()
            .filter(|m| !m.open && m.depth < MAX_ROW_DEPTH && m.place == origin.place && m.depth > origin.depth)
            .filter(|m| folder_within(&m.path, &origin.path))
            .map(|m| (m.path.clone(), m.depth))
            .collect();
    }
    // (the reveal above may have opened rows: the signature is taken after it, so the next frame keeps this build)
    let tree = LocalTree {
        signature: tree_signature(app, ctx, now, listed),
        rows: Arc::new(b.rows),
        meta: Arc::new(b.meta),
        selected: b.selected,
        listings: b.listings,
        unlisted: Arc::new(b.unlisted),
    };
    if !super::rows::measuring(ui) {
        walks(ctx).follow(ctx, &b.origins);
        ctx.data_mut(|d| d.insert_temp(local_tree_id(), tree.clone()));
    }
    tree
}

/// Start the listings the rows need this frame: the first listing of every open row that has none and that no walk
/// is listing, and a fresh one (every two seconds) of each open row on screen and of the row above each row on
/// screen, whose listing names it. Rows off screen are not read again: a folder added below one appears when it
/// comes on screen.
fn keep_listed(ui: &egui::Ui, tree: &LocalTree) {
    let ctx = ui.ctx();
    let walks = walks(ctx);
    let list = |m: &Meta| {
        if m.walked_by.is_some_and(|origin| walks.running(origin)) && !m.listed {
            return; // the walk lists it
        }
        let _ = fs_cached_with_lane(ctx, "subfolders", &m.path, 2.0, list_subfolders, m.lane);
    };
    for key in tree.unlisted.iter() {
        if let Some(m) = tree.meta.get(key) {
            list(m);
        }
    }
    let (shown, _, _) = super::rows::rows_in_view(ui, tree.rows.len(), super::rows::row_height(ui, "local"), None);
    let mut parents: Vec<&str> = Vec::new();
    for row in tree.rows.get(shown).unwrap_or_default() {
        let Some(m) = tree.meta.get(&row.key) else { continue };
        if m.open && m.listed {
            list(m);
        }
        if let Some(parent) = m.parent.as_deref()
            && parents.last() != Some(&parent)
        {
            parents.push(parent);
            if let Some(above) = tree.meta.get(parent) {
                list(above);
            }
        }
    }
}

/// Local's rows: each place as a folder tree, Browse Folder…, and the way back for hidden places.
pub(super) fn local_rows(app: &mut LightcraftApp, ui: &mut egui::Ui, now: &LocalNow) {
    let measuring = super::rows::measuring(ui);
    if !measuring {
        let walks = walks(ui.ctx());
        walks.drawn.store(ui.ctx().cumulative_pass_nr(), Ordering::Release);
        walks.resume(ui.ctx());
        walks.take_found(ui.ctx());
    }
    let tree = local_tree(app, ui, now);
    if !measuring {
        keep_listed(ui, &tree);
        if !tree.unlisted.is_empty() {
            ui.data_mut(|d| d.insert_temp(local_listing_pending_id(), true));
        }
        let mut listings = tree.listings.clone();
        listings.pending |= walks(ui.ctx()).any_running();
        listings.publish(app, ui.ctx());
    }
    let spec = SideSpec::new("local", crate::i18n::tr("Local"), app.ui.show_counts).selected(tree.selected.as_deref());
    let out = cached_list(ui, spec, &tree.rows);
    let meta = &tree.meta;
    if let Some(key) = out.focused_key.as_deref() {
        // Start the first listing as soon as focus lands; a shortcut can then distinguish
        // a leaf from a branch without needing to open the row first.
        let target = meta.get(key).map_or(FocusedFolder::SectionLeaf(SidebarSection::Local), |m| {
            if m.depth < MAX_ROW_DEPTH {
                let _ = fs_cached_with_lane(ui.ctx(), "subfolders", &m.path, f64::INFINITY, list_subfolders, Some(ReadLane::FocusPrefetch));
            }
            FocusedFolder::Local { place: m.place.clone(), path: m.path.clone() }
        });
        super::set_focused_folder(ui.ctx(), target);
    }
    let request = apply_row_events(app, ui, &out, meta, &now.hidden);
    host_menu(ui, "local", crate::i18n::tr("Local"), out.response.as_ref(), request, |ui, key| {
        if key == RESTORE {
            hidden_menu(app, ui, &now.hidden);
        } else if let Some(m) = meta.get(key) {
            folder_menu(app, ui, m);
        }
    });
}

/// Apply the list's row events: open or close a folder's tree, Browse Folder…, bring the hidden
/// places back, or ask for a folder's menu. Returns the menu a row asked for, if one did.
fn apply_row_events(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    out: &SideOut,
    meta: &HashMap<String, Meta>,
    hidden: &[(String, String)],
) -> Option<(String, MenuAt)> {
    let mut request = None;
    for event in &out.events {
        match event {
            SideEvent::Open { key, open } => {
                if let Some(m) = meta.get(key) {
                    {
                        // Alt-click opens or folds every folder inside this one; opening it alone stays its own click,
                        // else every folder on the disk would be read at once
                        let all = ui.input(|i| i.modifiers.alt) && !*open;
                        set_tree_open_with(ui, open_key(&m.place, &m.path), *open, all);
                    }
                }
            }
            SideEvent::Activate(key) if key == BROWSE => {
                let picked = app.services.pick_folder.as_mut().and_then(|f| f());
                if let Some(path) = picked {
                    match app.run("library.browse", json!({"path": path})) {
                        // the picked folder stays in Local (and comes back if it was hidden)
                        Ok(r) => {
                            let dir = r["path"].as_str().unwrap_or(&path).to_string();
                            let _ = app.run("local.addRoot", json!({"path": dir}));
                        }
                        Err(e) => app.toast(ui.ctx(), e),
                    }
                }
            }
            SideEvent::Activate(key) if key == RESTORE => {
                if let [(_, only)] = hidden {
                    let _ = app.run("local.restoreHidden", json!({"path": only}));
                } else if let Some(rect) = out.rect_of(RESTORE) {
                    request = Some((key.clone(), MenuAt::Rect(rect)));
                }
            }
            SideEvent::Activate(key) => {
                if let Some(m) = meta.get(key)
                    && let Err(e) = app.run("library.browse", json!({"path": m.path}))
                {
                    app.toast(ui.ctx(), e);
                }
            }
            SideEvent::Menu { key, at } => {
                if meta.contains_key(key) {
                    request = Some((key.clone(), MenuAt::Point(*at)));
                }
            }
        }
    }
    request
}

/// The context menu of a Local folder row.
fn folder_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &Meta) {
    let row = FolderRow::Local { top: m.depth == 0, transient: m.transient };
    disk_folder_menu(app, ui, row, &m.path, None);
}

/// The list behind "Show N hidden locations": each place by name (its path on hover), then
/// Restore All.
fn hidden_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, hidden: &[(String, String)]) {
    for (name, path) in hidden {
        if entry(path, name).tip(path).widget(format!("local:restoreHidden:{path}")).show(ui) {
            let _ = app.run("local.restoreHidden", json!({"path": path}));
        }
    }
    rule(ui);
    if entry("all", crate::i18n::tr("Restore All")).widget("local:restoreHidden:all").show(ui) {
        let _ = app.run("local.restoreHidden", json!({}));
    }
}

/// Local uses native path identity. The catalog's cross-platform normalization would
/// reinterpret a literal backslash as a separator on Unix.
pub(crate) fn same_folder(a: &str, b: &str) -> bool {
    a == b || folder_key(a) == folder_key(b)
}

#[cfg(windows)]
use lightcraft_catalog::query::{folder_key, folder_rest, folder_within};

#[cfg(not(windows))]
fn folder_key(path: &str) -> String {
    use std::path::Component;
    // Keep the older aliases that have no native Unix root. A real Unix path
    // starts with '/', so backslashes inside it are always literal.
    if path.starts_with('\\') || matches!(path.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic()) {
        return lightcraft_catalog::query::folder_key(path);
    }
    let path = Path::new(path);
    let mut normal = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir if normal.file_name().is_some_and(|n| n != "..") => {
                normal.pop();
            }
            Component::ParentDir if path.has_root() => {}
            other => normal.push(other),
        }
    }
    normal.to_string_lossy().into_owned()
}

#[cfg(not(windows))]
fn folder_rest(path: &str, root: &str) -> Option<Vec<String>> {
    let root = folder_key(root);
    if root.is_empty() {
        return None;
    }
    Some(Path::new(&folder_key(path)).strip_prefix(root).ok()?.iter().map(|part| part.to_string_lossy().into_owned()).collect())
}

#[cfg(not(windows))]
fn folder_within(path: &str, root: &str) -> bool {
    let root = folder_key(root);
    !root.is_empty() && Path::new(&folder_key(path)).starts_with(root)
}

/// Local's top-level folders and how the folder being browsed sits among them.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct LocalPlaces {
    /// (label, path) of each top-level folder, in order.
    pub places: Vec<(String, String)>,
    /// The top-level folder the browsed folder lies in (the innermost one): its tree opens on
    /// the way down to it. None when that way passes through a hidden folder.
    pub owner: Option<usize>,
    /// A folder listed only for this session because the browsed folder is in no saved
    /// location (browsed from a breadcrumb, the CLI…); it stays while browsing below it.
    pub browse_root: Option<String>,
}

fn folder_label(path: &str) -> String {
    std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string())
}

/// Local's top-level folders, in order: the built-in places, the folders kept with Browse
/// Folder… / Keep in Local (`saved`), then — only when the browsed folder lies in none of those —
/// a session root for it: the previous one (`browse_root`) while browsing stays below it, else
/// the browsed folder itself. A folder inside a listed one is shown inside that one's tree (the
/// root stays; its siblings stay reachable), never as a root of its own. Each folder is listed
/// once however its path is spelled (the first spelling wins), and hidden ones are left out —
/// they stay reachable through breadcrumbs and Browse Folder….
#[cfg(test)]
fn local_places(
    builtin: Vec<(String, String)>,
    saved: &[String],
    browsing: Option<&str>,
    browse_root: Option<&str>,
    hidden: &[String],
) -> LocalPlaces {
    local_places_with_unlisted(builtin, saved, browsing, browse_root, hidden, &[])
}

fn local_places_with_unlisted(
    builtin: Vec<(String, String)>,
    saved: &[String],
    browsing: Option<&str>,
    browse_root: Option<&str>,
    hidden: &[String],
    unlisted: &[String],
) -> LocalPlaces {
    let is_hidden = |p: &str| hidden.iter().any(|h| same_folder(h, p));
    let listed_below = |current: &str, root: &str| {
        folder_within(current, root) && !unlisted.iter().any(|h| !same_folder(h, root) && folder_within(current, h) && folder_within(h, root))
    };
    let mut places = builtin;
    for path in saved {
        if !places.iter().any(|(_, p)| same_folder(p, path)) {
            places.push((folder_label(path), path.clone()));
        }
    }
    places.retain(|(_, p)| !is_hidden(p));
    let mut out = LocalPlaces::default();
    if let Some(c) = browsing
        && !places.iter().any(|(_, p)| listed_below(c, p))
    {
        let root = browse_root.filter(|r| listed_below(c, r)).unwrap_or(c);
        if !is_hidden(root) {
            places.push((folder_label(root), root.to_string()));
            out.browse_root = Some(root.to_string());
        }
    }
    if let Some(c) = browsing {
        // A tree never opens on the way down through a hidden folder: hiding a kept folder
        // beneath Home would otherwise reveal it again inside Home's (possibly huge) tree.
        let through_hidden = |p: &str| hidden.iter().any(|h| folder_within(c, h) && folder_within(h, p));
        out.owner = places
            .iter()
            .enumerate()
            .filter(|(_, (_, p))| listed_below(c, p) && !through_hidden(p))
            .max_by_key(|(_, (_, p))| folder_key(p).len())
            .map(|(i, _)| i);
    }
    out.places = places;
    out
}

fn unlisted_ancestors(path: &str) -> Vec<String> {
    std::path::Path::new(path).ancestors().filter(|p| lightcraft_engine::walk::is_hidden_path(p)).map(|p| p.to_string_lossy().to_string()).collect()
}

/// Keep usable rows even when enumeration is incomplete. Command validation can
/// still distinguish a partial result from a complete listing with no children.
#[derive(Default, PartialEq)]
struct Subfolders {
    children: Vec<(String, String)>,
    error: Option<String>,
}

type Listing = Result<Arc<Subfolders>, String>;

fn collect_subfolders(path: &str, entries: impl IntoIterator<Item = std::io::Result<Option<(String, String)>>>) -> Subfolders {
    let mut listed = Subfolders::default();
    for entry in entries {
        match entry {
            Ok(Some(child)) => listed.children.push(child),
            Ok(None) => {}
            Err(error) => {
                listed.error.get_or_insert_with(|| format!("cannot list all subfolders of `{path}`: {error}"));
            }
        }
    }
    listed.children.sort_by_key(|(name, _)| name.to_lowercase());
    listed
}

fn list_subfolders(path: &str) -> Listing {
    let entries = std::fs::read_dir(path).map_err(|error| format!("cannot list subfolders of `{path}`: {error}"))?;
    let entries = entries.map(|entry| {
        let entry = entry?;
        Ok((entry.file_type()?.is_dir() && !lightcraft_engine::walk::is_hidden_entry(&entry))
            .then(|| (entry.file_name().to_string_lossy().into_owned(), entry.path().to_string_lossy().into_owned())))
    });
    Ok(Arc::new(collect_subfolders(path, entries)))
}

#[derive(Clone, Copy)]
pub(super) enum Lookup {
    Named,
    Interactive,
}

fn command_listing(ctx: &egui::Context, path: &str, lookup: Lookup) -> Result<Arc<Subfolders>, RowLookupError> {
    let lane = match lookup {
        Lookup::Named => ReadLane::Command,
        Lookup::Interactive => ReadLane::Interactive,
    };
    match fs_cached_read(ctx, "subfolders", path, 2.0, list_subfolders, Some(lane)) {
        Ok(Some(listing)) => listing.map_err(RowLookupError::Failure),
        Ok(None) => Err(pending_listing(path)),
        Err(ReadUnavailable::Capacity) => Err(RowLookupError::Pending(format!("Local listing workers are busy; retry `{path}` in a moment"))),
        Err(ReadUnavailable::Spawn) => Err(RowLookupError::Pending(format!("Could not start listing `{path}` in Local; try again in a moment"))),
    }
}

#[derive(Clone, Default)]
struct LocalListings {
    pending: bool,
    errors: std::collections::BTreeMap<String, String>,
}

impl LocalListings {
    fn id() -> egui::Id {
        egui::Id::unique("local-expansion-listings")
    }

    fn publish(self, app: &mut LightcraftApp, ctx: &egui::Context) {
        let notify = ctx.data_mut(|d| {
            let noticed = d.get_temp_mut_or_default::<std::collections::BTreeMap<String, String>>(Self::id().with("noticed"));
            // A listing that hangs keeps `pending` set, so the toast follows the errors alone: one for each newly failing folder.
            let notify = self.errors.keys().any(|path| !noticed.contains_key(path));
            if *noticed != self.errors {
                noticed.clone_from(&self.errors);
            }
            d.insert_temp(Self::id(), self);
            notify
        });
        if notify {
            app.toast(ctx, crate::i18n::tr("Some Local folders could not be listed"));
        }
    }
}

/// Status of recursive listings in the last drawn Local tree. The command
/// acknowledges expansion immediately; callers can inspect the partial result.
pub(in crate::panels) fn listing_status(ctx: &egui::Context) -> serde_json::Value {
    let status = ctx.data(|d| d.get_temp::<LocalListings>(LocalListings::id())).unwrap_or_default();
    serde_json::json!({"pending": status.pending, "errors": status.errors})
}

fn local_listing_pending_id() -> egui::Id {
    egui::Id::unique("local-visible-listing-pending")
}

pub(crate) fn reset_local_listing_pending(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<bool>(local_listing_pending_id()));
}

/// A visible open Local row still needs its first listing, even if its read has
/// not started. Hidden or closed rows and background refreshes do not hold up settling.
pub(crate) fn local_listing_pending(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp(local_listing_pending_id())).unwrap_or_default()
}

/// Filesystem checks that headless waits for regardless of the visible Local tree:
/// direct checks. Inherited recursive work uses separate slots;
/// only its first listings for currently visible rows affect settling.
pub(crate) fn fs_cached_running(ctx: &egui::Context) -> usize {
    fs_running_counter(ctx).load(std::sync::atomic::Ordering::Acquire)
}

/// The counter behind [`fs_cached_running`]: a worker adds one before it starts and takes it off
/// after its answer is stored.
pub(crate) fn fs_running_counter(ctx: &egui::Context) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<std::sync::Arc<std::sync::atomic::AtomicUsize>>(egui::Id::unique("fs-cached-running")).clone())
}

/// A file-system answer for `path` (`f(path)`), kept per `kind` and path and refreshed on a worker
/// thread at most every `every` seconds: a folder on a sleeping NAS, a dropped share or a
/// spinning-up drive never blocks a frame. `None` until the first answer arrives.
pub(crate) fn fs_cached<T: Clone + Send + PartialEq + 'static>(
    ui: &egui::Ui,
    kind: &'static str,
    path: &str,
    every: f64,
    f: fn(&str) -> T,
) -> Option<T> {
    fs_cached_ctx(ui.ctx(), kind, path, every, f)
}

/// [`fs_cached`] without a `Ui`: the same answers, kept and refreshed the same way, for code that
/// runs between frames (a command) and must not read the disk itself.
fn fs_cached_ctx<T: Clone + Send + PartialEq + 'static>(
    ctx: &egui::Context,
    kind: &'static str,
    path: &str,
    every: f64,
    f: fn(&str) -> T,
) -> Option<T> {
    fs_cached_with_lane(ctx, kind, path, every, f, None)
}

#[derive(Clone, Copy)]
enum RecursiveLane {
    FirstListing,
    Refresh,
    FocusPrefetch,
    Command,
    Interactive,
    PlaceValidation,
}

impl RecursiveLane {
    fn slot(self, ctx: &egui::Context) -> (Arc<std::sync::atomic::AtomicUsize>, usize) {
        let (id, limit) = match self {
            Self::FirstListing => ("local-recursive-first-listings", LOCAL_FIRST_LISTING_SLOTS),
            Self::Refresh => ("local-recursive-refreshes", MAX_LOCAL_FS_WORKERS - LOCAL_FIRST_LISTING_SLOTS),
            Self::FocusPrefetch => ("local-focus-prefetches", 4),
            Self::Command => ("local-command-listings", 4),
            Self::Interactive => ("local-interactive-listings", 4),
            Self::PlaceValidation => ("local-place-validation", 4),
        };
        (ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<std::sync::atomic::AtomicUsize>>(egui::Id::unique(id)).clone()), limit)
    }
}

/// The counts of listings running in each lane, and of expansion walk workers alive.
pub(crate) fn fs_lane_counters(ctx: &egui::Context) -> [Arc<std::sync::atomic::AtomicUsize>; 7] {
    use RecursiveLane::*;
    let [first, refresh, focus, command, interactive, places] =
        [FirstListing, Refresh, FocusPrefetch, Command, Interactive, PlaceValidation].map(|lane| lane.slot(ctx).0);
    [first, refresh, focus, command, interactive, places, walks(ctx).workers]
}

#[derive(Clone, Copy)]
enum ReadLane {
    Recursive(egui::Id),
    FocusPrefetch,
    Command,
    Interactive,
    PlaceValidation,
}

fn first_listing_origin(ctx: &egui::Context, origin: egui::Id) -> Arc<std::sync::atomic::AtomicUsize> {
    let id = origin.with("local-first-listing-workers");
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<std::sync::atomic::AtomicUsize>>(id).clone())
}

fn fs_cached_with_lane<T: Clone + Send + PartialEq + 'static>(
    ctx: &egui::Context,
    kind: &'static str,
    path: &str,
    every: f64,
    f: fn(&str) -> T,
    work: Option<ReadLane>,
) -> Option<T> {
    fs_cached_read(ctx, kind, path, every, f, work).ok().flatten()
}

enum ReadUnavailable {
    Capacity,
    Spawn,
}

/// One cached file-system answer ([`fs_cached`]).
struct FsEntry<T> {
    value: Option<T>,
    at: Option<f64>,
    running: bool,
    priority: u8,
    generation: u64,
}

type FsCell<T> = Arc<Mutex<FsEntry<T>>>;

fn fs_cell_id(kind: &'static str, path: &str) -> egui::Id {
    egui::Id::unique(("fs-cached", kind, path.to_string()))
}

/// Counts the cached answers that changed: Local builds its rows again when it moves.
fn listing_generation(ctx: &egui::Context) -> Arc<AtomicU64> {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<AtomicU64>>(egui::Id::unique("fs-cached-changes")).clone())
}

/// The answer held for `path`, without starting a read.
fn fs_cache_peek<T: Clone + Send + 'static>(ctx: &egui::Context, kind: &'static str, path: &str) -> Option<T> {
    let cell = ctx.data(|d| d.get_temp::<FsCell<T>>(fs_cell_id(kind, path)))?;
    cell.lock().unwrap_or_else(PoisonError::into_inner).value.clone()
}

/// When the answer held for `path` was last asked for (`ui.input` time), for tests of what is read again.
#[cfg(test)]
fn fs_cache_at<T: Clone + Send + 'static>(ctx: &egui::Context, kind: &'static str, path: &str) -> Option<f64> {
    let cell = ctx.data(|d| d.get_temp::<FsCell<T>>(fs_cell_id(kind, path)))?;
    cell.lock().unwrap_or_else(PoisonError::into_inner).at
}

/// Keep an answer read elsewhere (an expansion's walk) as if this cache had read it now. A read of the cache's own
/// still running lands after it, as the newer answer.
fn fs_cache_store<T: Clone + Send + PartialEq + 'static>(ctx: &egui::Context, kind: &'static str, path: &str, value: T) {
    let id = fs_cell_id(kind, path);
    let now = ctx.input(|i| i.time);
    let cell = ctx.data_mut(|d| {
        d.get_temp_mut_or_insert_with::<FsCell<T>>(id, || {
            Arc::new(Mutex::new(FsEntry { value: None, at: None, running: false, priority: 0, generation: 0 }))
        })
        .clone()
    });
    let mut entry = cell.lock().unwrap_or_else(PoisonError::into_inner);
    if entry.value.as_ref() != Some(&value) {
        listing_generation(ctx).fetch_add(1, Ordering::AcqRel);
        entry.value = Some(value);
    }
    entry.at = Some(now);
}

fn fs_cached_read<T: Clone + Send + PartialEq + 'static>(
    ctx: &egui::Context,
    kind: &'static str,
    path: &str,
    every: f64,
    f: fn(&str) -> T,
    work: Option<ReadLane>,
) -> Result<Option<T>, ReadUnavailable> {
    type Cell<T> = FsCell<T>;
    let id = fs_cell_id(kind, path);
    let now = ctx.input(|i| i.time);
    let cell: Cell<T> = match ctx.data(|d| d.get_temp::<Cell<T>>(id)) {
        Some(c) => c,
        None => {
            let c: Cell<T> = Arc::new(Mutex::new(FsEntry { value: None, at: None, running: false, priority: 0, generation: 0 }));
            ctx.data_mut(|d| d.insert_temp(id, c.clone()));
            c
        }
    };
    let mut e = cell.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // Open rows outrank validation reads, which may never be retried.
    const RECURSIVE_PRIORITY: u8 = 3;
    let priority = match work {
        Some(ReadLane::FocusPrefetch | ReadLane::PlaceValidation) => 0,
        Some(ReadLane::Command) => 1,
        Some(ReadLane::Interactive) => 2,
        Some(ReadLane::Recursive(_)) => RECURSIVE_PRIORITY,
        None => 4,
    };
    if kind == "subfolders"
        && matches!(work, Some(ReadLane::Command | ReadLane::Interactive))
        && e.running
        && e.value.is_none()
        && e.priority == RECURSIVE_PRIORITY
    {
        // A stalled first listing must not prevent validation, and validation must
        // not take ownership from the open branch. Reuse the main cache once ready.
        drop(e);
        return fs_cached_read(ctx, "subfolders-validation", path, every, f, work);
    }
    let replacing = e.running && priority > e.priority && e.value.is_none();
    if !replacing && (e.running || e.at.is_some_and(|at| now >= at && now - at < every)) {
        return Ok(e.value.clone());
    }
    let (running, origin_running) = if let Some(work) = work {
        let lane = match work {
            ReadLane::FocusPrefetch => RecursiveLane::FocusPrefetch,
            ReadLane::Command => RecursiveLane::Command,
            ReadLane::Interactive => RecursiveLane::Interactive,
            ReadLane::PlaceValidation => RecursiveLane::PlaceValidation,
            ReadLane::Recursive(_) if e.value.is_none() => RecursiveLane::FirstListing,
            ReadLane::Recursive(_) => RecursiveLane::Refresh,
        };
        let (running, limit) = lane.slot(ctx);
        // Leave a deferred entry due; the next completing worker requests a repaint.
        if running.try_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < limit).then(|| n + 1)).is_err() {
            return e.value.clone().map_or(Err(ReadUnavailable::Capacity), |value| Ok(Some(value)));
        }
        let origin_running = if let ReadLane::Recursive(origin) = work
            && e.value.is_none()
        {
            let count = first_listing_origin(ctx, origin);
            if count.try_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < LOCAL_FIRST_LISTINGS_PER_ORIGIN).then(|| n + 1)).is_err() {
                running.fetch_sub(1, Ordering::AcqRel);
                return e.value.clone().map_or(Err(ReadUnavailable::Capacity), |value| Ok(Some(value)));
            }
            Some(count)
        } else {
            None
        };
        (running, origin_running)
    } else {
        let running = fs_running_counter(ctx);
        running.fetch_add(1, Ordering::AcqRel);
        (running, None)
    };
    // These reservations can be dropped on a failed spawn while the entry is locked.
    struct Reservation {
        count: Arc<std::sync::atomic::AtomicUsize>,
        origin_count: Option<Arc<std::sync::atomic::AtomicUsize>>,
        repaint: egui::Context,
    }
    impl Drop for Reservation {
        fn drop(&mut self) {
            if let Some(count) = &self.origin_count {
                count.fetch_sub(1, Ordering::AcqRel);
            }
            self.count.fetch_sub(1, Ordering::AcqRel);
            self.repaint.request_repaint();
        }
    }
    struct Settle<T> {
        cell: Cell<T>,
        generation: u64,
        _reservation: Reservation,
    }
    impl<T> Drop for Settle<T> {
        fn drop(&mut self) {
            let mut entry = self.cell.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if entry.generation == self.generation {
                entry.running = false;
            }
        }
    }

    let generation = e.generation.wrapping_add(1);
    let path = path.to_string();
    let worker_cell = cell.clone();
    let reservation = Reservation { count: running, origin_count: origin_running, repaint: ctx.clone() };
    let changes = listing_generation(ctx);
    let work = move || {
        let settle = Settle { cell: worker_cell, generation, _reservation: reservation };
        let v = f(&path);
        let mut entry = settle.cell.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if entry.generation == generation && entry.value.as_ref() != Some(&v) {
            changes.fetch_add(1, Ordering::AcqRel);
            entry.value = Some(v);
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    // The worker cannot publish until we release the lock. If spawn fails, the old read
    // keeps its generation and retry interval, and the closure releases the new slot.
    if std::thread::Builder::new().name("lc-fs-list".into()).spawn(work).is_err() {
        return e.value.clone().map_or(Err(ReadUnavailable::Spawn), |value| Ok(Some(value)));
    }
    e.running = true;
    e.priority = priority;
    e.generation = generation;
    e.at = Some(now);
    drop(e);
    #[cfg(target_arch = "wasm32")]
    work();
    let value = cell.lock().unwrap_or_else(std::sync::PoisonError::into_inner).value.clone();
    Ok(value)
}

/// One expansion's walk: a few workers list the folders below its origin, breadth first, down to the deepest level
/// Local shows, without the frame. What they find waits in `found` until a frame takes it into the cache the rows
/// read ([`Walks::take_found`]); the workers never take the `Context` lock for it.
struct Walk {
    stop: AtomicBool,
    queue: Mutex<WalkQueue>,
    wake: Condvar,
    found: Mutex<Vec<(String, Listing)>>,
}

#[derive(Default)]
struct WalkQueue {
    /// Folders still to list, with their depth below the place.
    todo: VecDeque<(String, usize)>,
    /// Folders being listed now.
    busy: usize,
    /// Every folder is listed (or the walk could not start).
    done: bool,
    /// Folders drawn closed, with their depth: nothing in them is listed ([`Origin::closed`]).
    closed: HashMap<String, usize>,
    /// Local's rows are not drawn: no folder is taken from `todo`, and the workers leave once their listing in hand
    /// is queued, until the rows are drawn again ([`hold_walks_not_drawn`], [`Walks::resume`]).
    paused: bool,
    /// The walk's workers alive.
    workers: usize,
}

/// Whether `path` is one of the `closed` folders or inside one.
fn in_closed(closed: &HashMap<String, usize>, path: &str) -> bool {
    !closed.is_empty() && Path::new(path).ancestors().any(|above| above.to_str().is_some_and(|above| closed.contains_key(above)))
}

impl Walk {
    fn queue(&self) -> std::sync::MutexGuard<'_, WalkQueue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn done(&self) -> bool {
        self.queue().done
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.queue().todo.clear();
        self.wake.notify_all();
    }

    /// Take no more folders from the queue (`true`) or go on from it (`false`); a listing in hand still queues what
    /// it finds, so nothing is lost or listed twice. Whether that changed it.
    fn pause(&self, paused: bool) -> bool {
        let mut queue = self.queue();
        if queue.paused == paused {
            return false;
        }
        queue.paused = paused;
        self.wake.notify_all();
        true
    }

    /// Follow the folders drawn closed now: what is queued in them is dropped, and one opened again while the walk
    /// goes on is listed again, with what is below it.
    fn close(&self, closed: &HashMap<String, usize>) {
        let mut queue = self.queue();
        if queue.closed == *closed {
            return;
        }
        let reopened: Vec<(String, usize)> =
            queue.closed.iter().filter(|(path, _)| !in_closed(closed, path)).map(|(path, depth)| (path.clone(), *depth)).collect();
        let WalkQueue { todo, done, closed: now, .. } = &mut *queue;
        now.clone_from(closed);
        todo.retain(|(path, _)| !in_closed(now, path));
        if !*done && !self.stop.load(Ordering::Acquire) {
            todo.extend(reopened);
        }
        self.wake.notify_all();
    }

    /// A worker: list the next folder until none is left (or the walk is stopped or paused). It counts in
    /// [`WalkQueue::workers`] until it leaves; one that leaves as the walk pauses stops counting under the same lock,
    /// so a walk going on again at once starts a worker for it.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn work(&self, repaint: &egui::Context, list: fn(&str) -> Listing) {
        /// The worker counts until it leaves, also if a listing panics.
        struct Live<'a>(&'a Walk, bool);
        impl Drop for Live<'_> {
            fn drop(&mut self) {
                if self.1 {
                    let mut queue = self.0.queue();
                    queue.workers = queue.workers.saturating_sub(1);
                }
            }
        }
        let mut live = Live(self, true);
        /// A folder being listed; it stops counting as busy even if its listing panics.
        struct Busy<'a>(&'a Walk, Vec<(String, usize)>);
        impl Drop for Busy<'_> {
            fn drop(&mut self) {
                let mut queue = self.0.queue();
                if !self.0.stop.load(Ordering::Acquire) {
                    let WalkQueue { todo, closed, .. } = &mut *queue;
                    todo.extend(self.1.drain(..).filter(|(path, _)| !in_closed(closed, path)));
                }
                queue.busy = queue.busy.saturating_sub(1);
                self.0.wake.notify_all();
            }
        }
        loop {
            let (path, depth) = {
                let mut queue = self.queue();
                loop {
                    if self.stop.load(Ordering::Acquire) {
                        return;
                    }
                    if !queue.paused
                        && let Some(next) = queue.todo.pop_front()
                    {
                        queue.busy += 1;
                        break next;
                    }
                    if queue.busy == 0 && queue.todo.is_empty() {
                        queue.done = true;
                        self.wake.notify_all();
                        drop(queue);
                        repaint.request_repaint();
                        return;
                    }
                    if queue.paused {
                        // no thread waits while Local is not drawn
                        queue.workers = queue.workers.saturating_sub(1);
                        live.1 = false;
                        return;
                    }
                    queue = self.wake.wait(queue).unwrap_or_else(PoisonError::into_inner);
                }
            };
            let mut busy = Busy(self, Vec::new());
            let listed = list(&path);
            if self.stop.load(Ordering::Acquire) {
                return;
            }
            if let Ok(listed) = &listed
                && depth + 1 < MAX_ROW_DEPTH
            {
                busy.1 = listed.children.iter().map(|(_, child)| (child.clone(), depth + 1)).collect();
            }
            let first = {
                let mut found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
                found.push((path, listed));
                found.len() == 1
            };
            drop(busy);
            if first {
                // one repaint for all that lands before the next frame takes it
                repaint.request_repaint_after(std::time::Duration::from_millis(100));
            }
        }
    }
}

/// A walk that is stopped when it is dropped: when its expansion is collapsed or replaced, its place hidden, or the
/// app closes.
struct WalkHandle {
    at: u64,
    /// The place the origin hangs from: hiding it stops the walk even while it is paused ([`hold_walks_not_drawn`]).
    place: String,
    walk: Arc<Walk>,
}

impl Drop for WalkHandle {
    fn drop(&mut self) {
        self.walk.stop();
    }
}

/// The walks of the expansions drawn now, by origin row.
#[derive(Clone)]
struct Walks {
    running: Arc<Mutex<HashMap<egui::Id, WalkHandle>>>,
    /// Walk workers alive, of all walks: at most [`MAX_LOCAL_FS_WORKERS`] (a stopped walk's worker stays until the
    /// folder in hand answers).
    workers: Arc<std::sync::atomic::AtomicUsize>,
    /// How a walk lists a folder (tests stand in a listing that hangs).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    list: fn(&str) -> Listing,
    /// The UI pass that last drew Local's rows.
    drawn: Arc<AtomicU64>,
}

impl Default for Walks {
    fn default() -> Self {
        Self { running: Arc::default(), workers: Arc::default(), list: list_subfolders, drawn: Arc::default() }
    }
}

/// At the end of a UI pass: a walk lists only the folders drawn open, and none are drawn when Local's rows are not
/// (its section folded, the panel hidden or out of the layout, full screen). Each walk is then paused: its workers
/// take nothing more from its queue, and the next pass that draws the rows goes on from there ([`Walks::resume`]).
/// A walk whose place is hidden meanwhile is stopped, as the rows would stop it.
pub(crate) fn hold_walks_not_drawn(ctx: &egui::Context, hidden: &[String]) {
    let walks = walks(ctx);
    if walks.drawn.load(Ordering::Acquire) == ctx.cumulative_pass_nr() {
        return;
    }
    let mut running = walks.lock();
    running.retain(|_, walk| !hidden.iter().any(|h| same_folder(h, &walk.place)));
    for walk in running.values() {
        walk.walk.pause(true);
    }
}

fn walks(ctx: &egui::Context) -> Walks {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Walks>(egui::Id::unique("local-expansion-walks")).clone())
}

impl Walks {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<egui::Id, WalkHandle>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the walk of the expansion at `origin` is still listing.
    fn running(&self, origin: egui::Id) -> bool {
        self.lock().get(&origin).is_some_and(|walk| !walk.walk.done())
    }

    fn any_running(&self) -> bool {
        self.lock().values().any(|walk| !walk.walk.done())
    }

    /// Local's rows are drawn: paused walks go on from their queue, with workers started again for those that left
    /// ([`hold_walks_not_drawn`]).
    fn resume(&self, ctx: &egui::Context) {
        for walk in self.lock().values() {
            if walk.walk.pause(false) && !walk.walk.done() {
                self.staff(ctx, &walk.walk);
            }
        }
    }

    /// Walk the expansions drawn now and no others: a new expansion starts a walk, one said again starts it again,
    /// and the walk of one no longer drawn stops. Each walk follows the folders drawn closed below its origin.
    fn follow(&self, ctx: &egui::Context, origins: &HashMap<egui::Id, Origin>) {
        let mut running = self.lock();
        running.retain(|id, walk| origins.get(id).is_some_and(|origin| origin.at == walk.at));
        for (id, origin) in origins {
            match running.get(id) {
                Some(walk) => walk.walk.close(&origin.closed),
                None => {
                    running.insert(*id, WalkHandle { at: origin.at, place: origin.place.clone(), walk: self.start(ctx, origin) });
                }
            }
        }
    }

    fn start(&self, ctx: &egui::Context, origin: &Origin) -> Arc<Walk> {
        let todo = VecDeque::from([(origin.path.clone(), origin.depth)]);
        let walk = Arc::new(Walk {
            stop: AtomicBool::new(false),
            queue: Mutex::new(WalkQueue { todo, busy: 0, done: false, closed: origin.closed.clone(), paused: false, workers: 0 }),
            wake: Condvar::new(),
            found: Mutex::default(),
        });
        self.staff(ctx, &walk);
        walk
    }

    /// Start workers for `walk` up to [`EXPANSION_WORKERS`] alive; with none alive, the rows list themselves.
    fn staff(&self, ctx: &egui::Context, walk: &Arc<Walk>) {
        #[cfg(not(target_arch = "wasm32"))]
        let alive = walk.queue().workers;
        #[cfg(not(target_arch = "wasm32"))]
        for _ in alive..EXPANSION_WORKERS {
            // one more worker, while all walks together have fewer than the bound
            if self.workers.try_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < MAX_LOCAL_FS_WORKERS).then(|| n + 1)).is_err() {
                break;
            }
            struct Alive(Arc<std::sync::atomic::AtomicUsize>);
            impl Drop for Alive {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::AcqRel);
                }
            }
            let alive = Alive(self.workers.clone());
            let (worker, repaint, list) = (walk.clone(), ctx.clone(), self.list);
            walk.queue().workers += 1;
            // (a worker that cannot start gives its place back as `alive` drops with the closure)
            let spawned = std::thread::Builder::new().name("lc-fs-walk".into()).spawn(move || {
                let _alive = alive;
                worker.work(&repaint, list);
            });
            if spawned.is_err() {
                let mut queue = walk.queue();
                queue.workers = queue.workers.saturating_sub(1);
            }
        }
        // (no threads on the web, which has no Local)
        #[cfg(target_arch = "wasm32")]
        let _ = ctx;
        let mut queue = walk.queue();
        if queue.workers == 0 {
            // no worker: the rows list themselves, as rows opened one at a time do
            queue.todo.clear();
            queue.done = true;
        }
    }

    /// Keep what the walks found in the cache the rows read.
    fn take_found(&self, ctx: &egui::Context) {
        let found: Vec<(String, Listing)> =
            self.lock().values().flat_map(|walk| std::mem::take(&mut *walk.walk.found.lock().unwrap_or_else(PoisonError::into_inner))).collect();
        for (path, listing) in found {
            fs_cache_store(ctx, "subfolders", &path, listing);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::local_places;
    use crate::widgets::elide_head;
    use std::sync::Arc;

    #[test]
    fn a_listing_error_toasts_while_another_listing_is_still_pending() {
        let ctx = egui::Context::default();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        let failed = |paths: &[&str], pending| super::LocalListings {
            pending,
            errors: paths.iter().map(|p| ((*p).to_owned(), "denied".to_owned())).collect(),
        };
        failed(&["/a"], true).publish(&mut app, &ctx);
        assert!(app.ui.toast.take().is_some(), "a hung sibling listing does not hold back the toast");
        failed(&["/a"], true).publish(&mut app, &ctx);
        assert!(app.ui.toast.is_none(), "the same errors do not toast again");
        failed(&["/a", "/b"], true).publish(&mut app, &ctx);
        assert!(app.ui.toast.take().is_some(), "a new set of errors toasts again");
        failed(&["/a", "/b"], false).publish(&mut app, &ctx);
        assert!(app.ui.toast.is_none(), "settling with the same errors does not toast again");
        failed(&["/a"], false).publish(&mut app, &ctx);
        assert!(app.ui.toast.is_none(), "a failure clearing does not toast again");
        failed(&[], true).publish(&mut app, &ctx);
        assert!(app.ui.toast.is_none(), "no toast for an empty error set");
        failed(&["/a"], true).publish(&mut app, &ctx);
        assert!(app.ui.toast.take().is_some(), "an error returning after it cleared is reported again");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn focused_prefetch_does_not_block_direct_work_and_pending_targets_retry() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static RELEASE: AtomicBool = AtomicBool::new(false);
        fn slow_listing(_: &str) -> super::Listing {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !RELEASE.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                std::thread::yield_now();
            }
            Ok(std::sync::Arc::new(super::Subfolders::default()))
        }
        RELEASE.store(false, Ordering::Release);
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        assert!(super::fs_cached_with_lane(&ctx, "subfolders", path, 2.0, slow_listing, Some(super::ReadLane::FocusPrefetch)).is_none());
        assert_eq!(super::fs_cached_running(&ctx), 0, "prefetch is not a direct filesystem operation");
        assert_eq!(super::RecursiveLane::FirstListing.slot(&ctx).0.load(Ordering::Acquire), 0, "prefetch reserves no recursive listing capacity");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while matches!(super::require_listing(&ctx, path, super::Lookup::Named), Err(super::RowLookupError::Pending(_))) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(super::require_listing(&ctx, path, super::Lookup::Named).is_ok(), "an explicitly targeted empty folder remains valid");
        assert_eq!(super::RecursiveLane::FocusPrefetch.slot(&ctx).0.load(Ordering::Acquire), 1, "the command finished without the prefetch");
        assert_eq!(super::fs_cached_running(&ctx), 0, "command validation does not keep Headless busy");
        RELEASE.store(true, Ordering::Release);
        assert!(super::list_subfolders("/a-folder-that-does-not-exist-lightcraft-test").is_err());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn stalled_named_validation_does_not_own_interactive_or_recursive_reads() {
        use super::{Lookup, ReadLane, RecursiveLane, fs_cached_with_lane, require_listing};
        use std::sync::atomic::{AtomicBool, Ordering};
        static RELEASE: AtomicBool = AtomicBool::new(false);
        fn stalled(_: &str) -> super::Listing {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !RELEASE.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                std::thread::yield_now();
            }
            Err("stale named read".into())
        }

        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..RecursiveLane::Command.slot(&ctx).1)
            .map(|index| {
                let path = dir.path().join(index.to_string());
                std::fs::create_dir(&path).unwrap();
                path.to_string_lossy().into_owned()
            })
            .collect();
        for path in &paths {
            assert!(fs_cached_with_lane(&ctx, "subfolders", path, 2.0, stalled, Some(ReadLane::Command)).is_none());
        }

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let recursive = Some(ReadLane::Recursive(egui::Id::unique("accepted-expansion")));
        loop {
            if let Some(listed) = fs_cached_with_lane(&ctx, "subfolders", &paths[0], 2.0, super::list_subfolders, recursive) {
                assert!(listed.is_ok(), "the accepted expansion supplies the listing");
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        let healthy = dir.path().to_str().unwrap();
        while matches!(require_listing(&ctx, healthy, Lookup::Interactive), Err(super::RowLookupError::Pending(_))) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(require_listing(&ctx, healthy, Lookup::Interactive).is_ok());
        let (running, limit) = RecursiveLane::Command.slot(&ctx);
        assert_eq!(running.load(Ordering::Acquire), limit, "healthy work finished while named workers were stalled");
        RELEASE.store(true, Ordering::Release);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn stalled_recursive_first_listing_does_not_own_validation() {
        use super::{Lookup, ReadLane, RecursiveLane, fs_cached_with_lane, require_listing};
        use std::sync::atomic::{AtomicBool, Ordering};

        static RELEASE: AtomicBool = AtomicBool::new(false);
        fn stalled(_: &str) -> super::Listing {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !RELEASE.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Err("recursive read failed".into())
        }

        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        let recursive = Some(ReadLane::Recursive(egui::Id::unique("stalled-expansion")));
        assert!(fs_cached_with_lane(&ctx, "subfolders", path, 2.0, stalled, recursive).is_none());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        for lookup in [Lookup::Named, Lookup::Interactive] {
            loop {
                match require_listing(&ctx, path, lookup) {
                    Ok(()) => break,
                    Err(super::RowLookupError::Pending(_)) => {
                        assert!(std::time::Instant::now() < deadline, "validation never started");
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    Err(e) => panic!("validation failed: {e:?}"),
                }
            }
        }
        assert!(fs_cached_with_lane(&ctx, "subfolders", path, 2.0, stalled, recursive).is_none());
        assert_eq!(RecursiveLane::FirstListing.slot(&ctx).0.load(Ordering::Acquire), 1, "the recursive worker still owns its listing");
        RELEASE.store(true, Ordering::Release);
    }

    #[test]
    fn partial_listing_keeps_healthy_children_and_reports_the_error() {
        let listed = super::collect_subfolders(
            "/photos",
            [Ok(Some(("z".into(), "/photos/z".into()))), Err(std::io::Error::other("unreadable entry")), Ok(Some(("a".into(), "/photos/a".into())))],
        );
        assert_eq!(listed.children.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["a", "z"]);
        assert!(listed.error.unwrap().contains("unreadable entry"));
    }

    #[test]
    fn a_busy_filesystem_cache_retries_once_a_worker_slot_is_free() {
        use std::sync::atomic::Ordering;
        let ctx = egui::Context::default();
        let (first, first_limit) = super::RecursiveLane::FirstListing.slot(&ctx);
        let (refresh, refresh_limit) = super::RecursiveLane::Refresh.slot(&ctx);
        refresh.store(refresh_limit, Ordering::Release);
        let stalled = egui::Id::unique("stalled-origin");
        let healthy = Some(super::ReadLane::Recursive(egui::Id::unique("healthy-origin")));
        let stalled_count = super::first_listing_origin(&ctx, stalled);
        stalled_count.store(super::LOCAL_FIRST_LISTINGS_PER_ORIGIN, Ordering::Release);
        first.store(super::LOCAL_FIRST_LISTINGS_PER_ORIGIN, Ordering::Release);
        assert_eq!(super::fs_cached_with_lane(&ctx, "worker-limit-test", "stalled", 60.0, |_| true, Some(super::ReadLane::Recursive(stalled))), None);
        assert_eq!(first.load(Ordering::Acquire), super::LOCAL_FIRST_LISTINGS_PER_ORIGIN);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        // Even an exhausted refresh lane allows a first listing.
        while super::fs_cached_with_lane(&ctx, "worker-limit-test", "first", 60.0, |_| true, healthy).is_none() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        while first.load(Ordering::Acquire) != super::LOCAL_FIRST_LISTINGS_PER_ORIGIN {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        first.store(first_limit, Ordering::Release);
        assert_eq!(super::fs_cached_with_lane(&ctx, "worker-limit-test", "folder", 60.0, |_| true, healthy), None);
        // Even if both recursive lanes are full, unrelated checks still start.
        while super::fs_cached_ctx(&ctx, "worker-limit-test", "direct", 60.0, |_| true).is_none() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        first.store(first_limit - 1, Ordering::Release);
        while super::fs_cached_with_lane(&ctx, "worker-limit-test", "folder", 60.0, |_| true, healthy).is_none() {
            assert!(std::time::Instant::now() < deadline, "the skipped read should be immediately eligible to retry");
            std::thread::yield_now();
        }
    }
    #[test]
    fn the_standard_places_under_a_home_are_built_in_and_nothing_else_is() {
        let home = "/home/example";
        for path in [home, "/home/example/", "/home/example/Pictures", "/home/example/Pictures/", "/home/example/Desktop", "/home/example/Downloads"]
        {
            assert!(super::builtin_place_in(None, home, path), "{path}");
        }
        for path in ["/home/example/Pictures/Trip", "/home/example/Documents", "/home/other", "/home", "Pictures"] {
            assert!(!super::builtin_place_in(None, home, path), "{path}");
        }
        // no home: no standard places, and no relative ones
        assert!(!super::builtin_place_in(None, "", "Pictures") && !super::builtin_place_in(None, "", ""));
        // places the host listed replace the standard ones
        let injected = vec![("Sandbox".to_string(), "/lightcraft-test/home".to_string())];
        assert!(super::builtin_place_in(Some(&injected), home, "/lightcraft-test/home"));
        assert!(!super::builtin_place_in(Some(&injected), home, "/home/example/Pictures"));
    }

    #[test]
    fn injected_places_replace_the_machine_home() {
        let places = vec![("Sandbox".to_string(), "/lightcraft-test/home".to_string())];
        let services = crate::Services { local_places: Some(places.clone()), ..Default::default() };
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), services);
        let mut view = crate::headless::HeadlessView::new();
        let raw = crate::headless::HeadlessView::raw_input(egui::vec2(300.0, 200.0), 1.0, 0.0, vec![]);
        view.run(raw, |ui| {
            assert_eq!(super::local_now(&mut app, ui).unwrap().places.places, places);
        });
    }

    #[test]
    fn local_folder_rows_outside_the_viewport_skip_interactive_widgets() {
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        let mut view = crate::headless::HeadlessView::new();
        let places = (0..500).map(|index| (format!("Folder {index}"), format!("/lightcraft-test/folder-{index:04}"))).collect();
        let now =
            super::LocalNow { places: super::LocalPlaces { places, owner: None, browse_root: None }, current: None, visit: 0, hidden: Vec::new() };
        for frame in 0..3 {
            let raw = crate::headless::HeadlessView::raw_input(egui::vec2(300.0, 160.0), 1.0, frame as f64 / 60.0, vec![]);
            view.run(raw, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| super::local_rows(&mut app, ui, &now));
            });
            let widgets = crate::widgets::take_registry(&view.ctx);
            if frame == 2 {
                let rows = widgets.iter().filter(|(id, _)| id.starts_with("source:local:")).count();
                let toggles = widgets.iter().filter(|(id, _)| id.starts_with("folderToggle:")).count();
                assert_eq!(rows, 500, "offscreen rows remain available for scrolling");
                assert!((1..=10).contains(&toggles), "only visible rows build interactive widgets: {toggles}");
            }
        }
    }

    #[test]
    fn browsing_below_an_unlisted_folder_has_a_session_root() {
        let home = "/home/example";
        let hidden = format!("{home}/.hidden");
        let current = format!("{hidden}/Photos");
        let builtin = || vec![("Home".into(), home.into())];
        let unlisted = vec![hidden];
        let first = super::local_places_with_unlisted(builtin(), &[], Some(&current), None, &[], &unlisted);
        assert_eq!(first.browse_root.as_deref(), Some(current.as_str()));
        assert_eq!(first.owner, Some(1));
        let child = format!("{current}/Trip");
        let next = super::local_places_with_unlisted(builtin(), &[], Some(&child), first.browse_root.as_deref(), &[], &unlisted);
        assert_eq!(next.browse_root, first.browse_root);
        assert_eq!(next.owner, Some(1));
        let kept = super::local_places_with_unlisted(builtin(), std::slice::from_ref(&current), Some(&child), None, &[], &unlisted);
        assert_eq!(kept.browse_root, None);
        assert_eq!(kept.owner, Some(1));
        let deeper = format!("{current}/.private");
        let inside = format!("{deeper}/Trip");
        let unlisted = vec![unlisted[0].clone(), deeper];
        let moved = super::local_places_with_unlisted(builtin(), &[], Some(&inside), first.browse_root.as_deref(), &[], &unlisted);
        assert_eq!(moved.browse_root.as_deref(), Some(inside.as_str()));
        assert_eq!(moved.owner, Some(1));
    }

    #[test]
    fn subfolders_leave_out_hidden_folders() {
        let dir = std::env::temp_dir().join(format!("lc-ui-hidden-subfolders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for name in ["Shown", ".dot", "Hidden"] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
        }
        #[cfg(windows)]
        assert!(std::process::Command::new("attrib").arg("+h").arg(dir.join("Hidden")).status().unwrap().success());
        #[cfg(target_os = "macos")]
        assert!(std::process::Command::new("chflags").arg("hidden").arg(dir.join("Hidden")).status().unwrap().success());
        let expected = if cfg!(any(windows, target_os = "macos")) { vec!["Shown"] } else { vec!["Hidden", "Shown"] };
        let listed = super::list_subfolders(&dir.to_string_lossy()).unwrap();
        assert_eq!(listed.children.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), expected);
        let unlisted = super::unlisted_ancestors(&dir.join(".dot/Photos").to_string_lossy());
        assert!(unlisted.contains(&dir.join(".dot").to_string_lossy().to_string()));
        if cfg!(any(windows, target_os = "macos")) {
            let unlisted = super::unlisted_ancestors(&dir.join("Hidden/Photos").to_string_lossy());
            assert!(unlisted.contains(&dir.join("Hidden").to_string_lossy().to_string()));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Width = characters, so a limit of 12 is "12 characters".
    fn fit(text: &str, max: usize) -> String {
        elide_head(text, max as f32, |s| s.chars().count() as f32)
    }

    #[test]
    fn a_label_that_fits_is_left_alone() {
        assert_eq!(fit("/Users/me/Pictures", 18), "/Users/me/Pictures");
    }

    #[test]
    fn a_long_path_loses_its_leading_folders_not_its_end() {
        assert_eq!(fit("/Users/me/Pictures/Lightroom", 20), "…/Pictures/Lightroom");
        assert_eq!(fit("/Users/me/Pictures/Lightroom", 12), "…/Lightroom");
    }

    #[test]
    fn a_single_name_too_long_is_cut_at_the_end() {
        assert_eq!(fit("2024-summer-holiday", 8), "2024-su…");
        assert_eq!(fit("2024-summer-holiday", 1), "…");
        assert_eq!(fit("2024-summer-holiday", 0), "…");
    }

    #[test]
    fn multibyte_names_are_cut_on_character_boundaries() {
        assert_eq!(fit("/写真/夏休み旅行の記録", 6), "夏休み旅行…");
    }

    fn names(v: &[(String, String)]) -> Vec<&str> {
        v.iter().map(|(n, _)| n.as_str()).collect()
    }

    /// A built-in location browsed (or picked) under another spelling of its path is the same
    /// row, not a second root — for every built-in, not just named ones.
    #[test]
    fn equivalent_paths_are_one_local_location() {
        for (home, sep) in [("D:\\Example", '\\'), ("D:/Example", '/'), ("/home/example", '/')] {
            let builtin: Vec<(String, String)> =
                ["Pictures", "Desktop", "Downloads"].iter().map(|s| (s.to_string(), format!("{home}{sep}{s}"))).collect();
            for (_, p) in builtin.clone() {
                // the browsed spelling: other separators, a trailing one, a different drive-letter case
                let flipped = p.replace(['/', '\\'], if sep == '/' { "\\" } else { "/" });
                for browsing in [flipped.clone(), format!("{p}{sep}"), p.replacen("D:", "d:", 1)] {
                    let l = local_places(builtin.clone(), std::slice::from_ref(&browsing), Some(&browsing), None, &[]);
                    assert_eq!(names(&l.places), ["Pictures", "Desktop", "Downloads"], "{p} browsed as {browsing}");
                    assert_eq!(l.places[l.owner.unwrap()].1, p, "the built-in row is the one highlighted");
                }
                // hiding under one spelling hides the other
                let l = local_places(builtin.clone(), &[], None, None, std::slice::from_ref(&flipped));
                assert_eq!(l.places.len(), 2, "hidden {flipped}");
            }
        }
        // a different folder is still added
        let l = local_places(vec![("Pictures".into(), "/home/example/Pictures".into())], &[], Some("/home/example/Pictures2"), None, &[]);
        assert_eq!(names(&l.places), ["Pictures", "Pictures2"]);
    }

    /// A folder inside a kept root is shown inside that root's tree: the root stays (its other
    /// subfolders stay reachable) and no second root appears; other kept roots stay too.
    #[test]
    fn browsing_below_a_kept_root_keeps_the_root() {
        let photos = "/data/Photos".to_string();
        let other = "/data/Scans".to_string();
        let saved = [photos.clone(), other.clone()];
        let builtin = || vec![("Home".to_string(), "/home/example".to_string())];
        for browsing in ["/data/Photos/2026/20260101", "/data/Photos/2026", "/data/Photos", "D:\\x"] {
            let l = local_places(builtin(), &saved, Some(browsing), None, &[]);
            let roots: Vec<&str> = l.places.iter().map(|(_, p)| p.as_str()).collect();
            if browsing.starts_with("/data") {
                assert_eq!(roots, ["/home/example", "/data/Photos", "/data/Scans"], "{browsing}");
                assert_eq!(l.owner, Some(1), "the Photos tree opens down to {browsing}");
                assert_eq!(l.browse_root, None);
            } else {
                assert_eq!(roots, ["/home/example", "/data/Photos", "/data/Scans", "D:\\x"], "a folder outside them gets a row");
            }
        }
        // the innermost containing root is the one that opens
        let l = local_places(builtin(), &["/home/example/Pictures".into()], Some("/home/example/Pictures/Trip"), None, &[]);
        assert_eq!(l.owner, Some(1));
    }

    /// A browsed folder outside every kept root gets a session row, which stays while browsing
    /// below it and gives way when browsing moves elsewhere.
    #[test]
    fn session_root_stays_while_browsing_below_it() {
        let l = local_places(Vec::new(), &[], Some("/t/base"), None, &[]);
        assert_eq!(l.browse_root.as_deref(), Some("/t/base"));
        let l = local_places(Vec::new(), &[], Some("/t/base/Trip/Day 1"), l.browse_root.as_deref(), &[]);
        assert_eq!((l.places.len(), l.browse_root.as_deref(), l.owner), (1, Some("/t/base"), Some(0)), "{l:?}");
        let l = local_places(Vec::new(), &[], Some("/elsewhere"), l.browse_root.as_deref(), &[]);
        assert_eq!(l.browse_root.as_deref(), Some("/elsewhere"));
        // hidden: no row at all
        let l = local_places(Vec::new(), &[], Some("/t/base"), None, &["/t/base/".into()]);
        assert!(l.places.is_empty() && l.browse_root.is_none());
    }

    /// A hidden folder inside a listed one (a kept folder beneath Home) is not revealed in that
    /// one's tree while it is browsed, nor are the folders below it; hiding Home itself still
    /// lets Pictures open down to a folder browsed inside it.
    #[test]
    fn hidden_folder_is_not_revealed_in_an_outer_tree() {
        let builtin = || vec![("Pictures".to_string(), "/home/example/Pictures".to_string()), ("Home".to_string(), "/home/example".to_string())];
        let kept = ["/home/example/AppData/Temp/lc".to_string()];
        let l = local_places(builtin(), &kept, Some("/home/example/AppData/Temp/lc"), None, &[]);
        assert_eq!(l.owner, Some(2), "shown as its own kept row");
        for browsing in ["/home/example/AppData/Temp/lc", "/home/example/AppData/Temp/lc/Day 1"] {
            let l = local_places(builtin(), &kept, Some(browsing), None, &["/home/example/AppData/Temp/lc/".into()]);
            assert_eq!(names(&l.places), ["Pictures", "Home"], "{browsing}");
            assert_eq!((l.owner, l.browse_root.as_deref()), (None, None), "Home does not open down to {browsing}");
        }
        let l = local_places(builtin(), &[], Some("/home/example/Pictures/Trip"), None, &["/home/example".into()]);
        assert_eq!((names(&l.places), l.owner), (vec!["Pictures"], Some(0)));
    }

    #[test]
    fn a_local_folder_lines_up_with_the_rows_above_and_its_triangle_stays_left_of_the_icon() {
        use crate::Services;
        use crate::headless::HeadlessView;
        use crate::panels::left::rows::{SideRow, SideSpec, side_list};
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), Services::default());
        let mut view = HeadlessView::new();
        let path = "/lightcraft-test/Pictures";
        let now = super::LocalNow {
            places: super::LocalPlaces { places: vec![("Pictures".into(), path.into())], owner: None, browse_root: None },
            current: None,
            visit: 0,
            hidden: Vec::new(),
        };
        let mut widgets = vec![];
        for frame in 0..3 {
            let raw = HeadlessView::raw_input(egui::vec2(300.0, 200.0), 1.0, frame as f64 / 60.0, vec![]);
            view.run(raw, |ui| {
                side_list(ui, SideSpec::new("test-sources", "Sources", true).flat(), vec![SideRow::new("all", "image", "All Photos")]);
                super::local_rows(&mut app, ui, &now);
            });
            widgets = crate::widgets::take_registry(&view.ctx);
        }
        let rect = |id: &str| widgets.iter().find(|(w, _)| w == id).unwrap_or_else(|| panic!("{id} not registered")).1;
        let (all, local) = (rect("label:all"), rect(&format!("label:local:{path}")));
        assert_eq!(local.left(), all.left(), "a top-level Local folder's name starts where All Photos' does");
        let triangle = rect(&format!("folderToggle:{path}"));
        let row = rect(&format!("source:local:{path}"));
        // the triangle is the row's first part, in the gutter before the icon and the name
        assert!(triangle.left() >= row.left() && triangle.center().x < local.left() + 24.0, "triangle {triangle:?} in {row:?} before {local:?}");
    }

    #[test]
    fn a_saved_expansion_can_be_collapsed_after_it_disappears_from_a_listing() {
        let ctx = egui::Context::default();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        let place = "/photos";
        let path = "/photos/temporarily-missing";
        super::set_branch_open(&app, &ctx, place, path, true);
        assert!(super::requested_branch(&ctx, path, Some(place)).is_some());

        let result = super::super::folder_branch_command(&mut app, &ctx, false, &serde_json::json!({"kind": "local", "place": place, "path": path}))
            .expect("the previously accepted expansion can be canceled");
        assert_eq!(result["open"], false);
        assert!(super::requested_branch(&ctx, path, Some(place)).is_none(), "the saved instruction is removed");
        assert!(
            super::super::folder_branch_command(&mut app, &ctx, false, &serde_json::json!({"kind": "local", "place": place, "path": path}),).is_err(),
            "a path without an accepted instruction must still be validated"
        );
    }

    #[test]
    fn an_expansion_saved_under_another_place_does_not_skip_listing_validation() {
        let dir = tempfile::tempdir().unwrap();
        let place = dir.path().to_string_lossy().into_owned();
        let child = dir.path().join("child");
        std::fs::create_dir(&child).unwrap();
        let path = child.to_string_lossy().into_owned();
        let services =
            crate::Services { local_places: Some(vec![("outer".into(), place.clone()), ("inner".into(), path.clone())]), ..Default::default() };
        let app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), services);
        let ctx = egui::Context::default();
        super::set_branch_open(&app, &ctx, &place, &path, true);
        let nested = child.join("nested").to_string_lossy().into_owned();
        super::set_branch_open(&app, &ctx, &place, &nested, true);
        std::fs::remove_dir(&child).unwrap();

        assert!(
            super::super::local_target(&app, &ctx, &nested, None, false, super::Lookup::Named).is_err(),
            "an omitted inner listing must not cancel an expansion saved under the outer place"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match super::super::local_target(&app, &ctx, &path, None, false, super::Lookup::Named) {
                Err(super::RowLookupError::Pending(_)) => {
                    assert!(std::time::Instant::now() < deadline, "listing should finish");
                    std::thread::yield_now();
                }
                Err(super::RowLookupError::Failure(_)) => break,
                _ => panic!("the other place's missing listing must be reported"),
            }
        }
        assert!(super::requested_branch(&ctx, &path, Some(&place)).is_some(), "the other occurrence remains untouched");
    }

    #[test]
    fn a_hidden_saved_expansion_can_be_canceled_after_its_listing_fails() {
        let dir = tempfile::tempdir().unwrap();
        let place = dir.path().to_string_lossy().into_owned();
        let child = dir.path().join("child");
        std::fs::create_dir(&child).unwrap();
        let path = child.to_string_lossy().into_owned();
        let ctx = egui::Context::default();
        let app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        super::super::rows::set_tree_open_at(&ctx, super::open_key(&place, &place), true, false);
        super::set_branch_open(&app, &ctx, &place, &path, true);
        super::super::rows::set_tree_open_at(&ctx, super::open_key(&place, &place), false, false);
        std::fs::remove_dir(&child).unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match super::require_listing(&ctx, &path, super::Lookup::Named) {
                Err(super::RowLookupError::Pending(_)) => {
                    assert!(std::time::Instant::now() < deadline, "listing should finish");
                    std::thread::yield_now();
                }
                Err(super::RowLookupError::Failure(_)) => break,
                _ => panic!("the removed folder's listing should fail"),
            }
        }
        assert!(
            matches!(super::focused_target(&ctx, place, path, false, super::Lookup::Named), super::super::FocusedFolder::Local { .. }),
            "the saved expansion remains cancellable despite its failed listing"
        );
    }

    #[test]
    fn a_focused_empty_local_branch_can_cancel_its_saved_expansion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        let ctx = egui::Context::default();
        let app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        super::set_branch_open(&app, &ctx, path, path, true);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match super::require_listing(&ctx, path, super::Lookup::Interactive) {
                Ok(()) => break,
                Err(super::RowLookupError::Pending(_)) => {
                    assert!(std::time::Instant::now() < deadline, "empty listing should finish");
                    std::thread::yield_now();
                }
                Err(error) => panic!("empty listing failed: {error:?}"),
            }
        }
        assert!(
            matches!(
                super::focused_target(&ctx, path.to_owned(), path.to_owned(), false, super::Lookup::Interactive),
                super::super::FocusedFolder::Local { .. }
            ),
            "the open branch should remain collapsible after its empty listing arrives"
        );
    }

    #[test]
    fn recursive_expand_does_not_revoke_opened_siblings_when_listings_complete() {
        let dir = std::env::temp_dir().join(format!("lc-ui-expand-persist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("Root");
        for rel in ["a", "b", "c/leaf"] {
            std::fs::create_dir_all(root.join(rel)).unwrap();
        }
        let root_s = root.to_string_lossy().to_string();
        let services = crate::Services { png: None, local_places: Some(vec![("Root".into(), root_s.clone())]), ..Default::default() };
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), services);
        let mut view = crate::headless::HeadlessView::new();
        let now = super::LocalNow {
            places: super::LocalPlaces { places: vec![("Root".into(), root_s.clone())], owner: None, browse_root: None },
            current: None,
            visit: 0,
            hidden: Vec::new(),
        };
        super::super::rows::set_tree_open_at(&view.ctx, super::open_key(&root_s, &root_s), true, true);

        let view_ctx = view.ctx.clone();
        let mut time = 0.0;
        let mut settle = |time: &mut f64, app: &mut crate::LightcraftApp| -> Vec<(String, egui::Rect)> {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut prev: Option<Vec<String>> = None;
            let ctx = view.ctx.clone();
            let (first, _) = super::RecursiveLane::FirstListing.slot(&ctx);
            let (refresh, _) = super::RecursiveLane::Refresh.slot(&ctx);
            let pending = || {
                super::fs_cached_running(&ctx)
                    + first.load(std::sync::atomic::Ordering::Acquire)
                    + refresh.load(std::sync::atomic::Ordering::Acquire)
                    + usize::from(super::walks(&ctx).any_running())
            };
            loop {
                assert!(std::time::Instant::now() < deadline, "timed out waiting for folder listing");
                *time += 0.016;
                let raw = crate::headless::HeadlessView::raw_input(egui::vec2(300.0, 600.0), 1.0, *time, vec![]);
                view.run(raw, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| super::local_rows(app, ui, &now));
                });
                let widgets = crate::widgets::take_registry(&view.ctx);
                if pending() == 0 {
                    let ids: Vec<String> = widgets.iter().map(|(id, _)| id.clone()).collect();
                    if prev.as_ref() == Some(&ids) {
                        return widgets;
                    }
                    prev = Some(ids);
                } else {
                    prev = None;
                    while pending() > 0 && std::time::Instant::now() < deadline {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                }
            }
        };
        let has = |w: &[(String, egui::Rect)], p: &std::path::Path| w.iter().any(|(id, _)| id == &format!("source:local:{}", p.to_string_lossy()));

        let widgets = settle(&mut time, &mut app);
        assert!(has(&widgets, &root.join("c").join("leaf")), "c should expand and expose c/leaf");

        let deferred = root.join("a").join("grand").join("great");
        std::fs::create_dir_all(&deferred).unwrap();
        time += 3.0;
        let widgets = settle(&mut time, &mut app);
        assert!(has(&widgets, &root.join("a").join("grand")), "a's refreshed listing should show grand");
        assert!(has(&widgets, &root.join("c").join("leaf")), "completing a's listing must not revoke sibling c's expansion");
        assert!(has(&widgets, &deferred), "a folder added inside the expansion opens with it once its row is on screen");

        assert_eq!(super::listing_status(&view_ctx)["pending"], false);
        super::set_branch_open(&app, &view_ctx, &root_s, &root_s, true);
        assert_eq!(super::listing_status(&view_ctx)["pending"], true, "the previous draw cannot settle the new command");
        let widgets = settle(&mut time, &mut app);
        assert!(has(&widgets, &root.join("c").join("leaf")), "repeating Expand All keeps the sibling open");
        assert!(super::set_branch_open(&app, &view_ctx, &root_s, &deferred.to_string_lossy(), true), "every folder of the expansion is reachable");
        assert!(
            super::set_branch_open(&app, &view_ctx, &root_s, &root.join("c").join("leaf").to_string_lossy(), true),
            "opened ancestors are reachable"
        );

        // A manual ancestor is still a dependency of the accepted expansion beneath it.
        super::set_branch_open(&app, &view_ctx, &root_s, &root_s, false);
        super::super::rows::set_tree_open_at(&view_ctx, super::open_key(&root_s, &root_s), true, false);
        assert!(super::set_branch_open(&app, &view_ctx, &root_s, &root.join("c").to_string_lossy(), true));
        let widgets = settle(&mut time, &mut app);
        assert!(has(&widgets, &root.join("c").join("leaf")), "the ancestor need not be expanded recursively");
        std::fs::remove_dir_all(&root).unwrap();
        time += 3.0;
        let widgets = settle(&mut time, &mut app);
        assert!(!has(&widgets, &root.join("c")), "an unreadable ancestor hides its descendants");
        assert!(super::listing_status(&view_ctx)["errors"][&root_s].is_string(), "report the ancestor error that hid the expansion");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Local drawn in a side panel 600 points tall, frame after frame, on a clock the test moves.
    struct Panel {
        view: crate::headless::HeadlessView,
        app: crate::LightcraftApp,
        now: super::LocalNow,
        time: f64,
        scroll: f32,
        /// Local's section is folded: a pass draws none of its rows.
        folded: bool,
    }

    impl Panel {
        fn new(places: &[&std::path::Path]) -> Self {
            let places: Vec<(String, String)> =
                places.iter().map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), p.to_string_lossy().into_owned())).collect();
            let services = crate::Services { png: None, local_places: Some(places.clone()), ..Default::default() };
            let app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), services);
            let now = super::LocalNow {
                places: super::LocalPlaces { places, owner: None, browse_root: None },
                current: None,
                visit: 0,
                hidden: Vec::new(),
            };
            Self { view: crate::headless::HeadlessView::new(), app, now, time: 0.0, scroll: 0.0, folded: false }
        }

        /// Walks list folders with `list` instead of the disk's own listing.
        fn listing(self, list: fn(&str) -> super::Listing) -> Self {
            self.view.ctx.data_mut(|d| {
                d.insert_temp(egui::Id::unique("local-expansion-walks"), super::Walks { list, ..super::Walks::default() });
            });
            self
        }

        fn ctx(&self) -> egui::Context {
            self.view.ctx.clone()
        }

        fn frame(&mut self) {
            self.time += 0.016;
            let raw = crate::headless::HeadlessView::raw_input(egui::vec2(300.0, 600.0), 1.0, self.time, vec![]);
            let (app, now, scroll, folded) = (&mut self.app, &self.now, self.scroll, self.folded);
            self.view.run(raw, |ui| {
                if !folded {
                    egui::ScrollArea::vertical().vertical_scroll_offset(scroll).show(ui, |ui| super::local_rows(app, ui, now));
                }
                // (as the app does at the end of each pass)
                super::hold_walks_not_drawn(ui.ctx(), &[]);
            });
        }

        fn busy(&self) -> bool {
            let ctx = &self.view.ctx;
            super::listing_status(ctx)["pending"] == true
                || super::fs_cached_running(ctx) > 0
                || super::fs_lane_counters(ctx).iter().any(|count| count.load(std::sync::atomic::Ordering::Acquire) > 0)
                || super::walks(ctx).any_running()
        }

        /// Draw until nothing is listed or walked any more and two frames build the same rows.
        fn settle(&mut self) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            let mut last = None;
            loop {
                assert!(std::time::Instant::now() < deadline, "Local never settled");
                self.frame();
                if self.busy() {
                    last = None;
                    std::thread::yield_now();
                    continue;
                }
                let paths = self.paths();
                if last.as_ref() == Some(&paths) {
                    return;
                }
                last = Some(paths);
            }
        }

        fn tree(&self) -> super::LocalTree {
            self.view.ctx.data(|d| d.get_temp::<super::LocalTree>(super::local_tree_id())).unwrap_or_default()
        }

        /// The folders that have a row, in order.
        fn paths(&self) -> Vec<String> {
            let tree = self.tree();
            tree.rows.iter().filter_map(|row| tree.meta.get(&row.key)).map(|m| m.path.clone()).collect()
        }

        fn index_of(&self, path: &std::path::Path) -> usize {
            let path = path.to_string_lossy();
            self.paths().iter().position(|p| *p == path).unwrap()
        }

        /// Show the row at `index` near the panel's top.
        fn scroll_to(&mut self, index: usize) {
            self.scroll = index as f32 * super::super::rows::ROW_HEIGHT;
        }

        fn expand(&self, place: &std::path::Path, path: &std::path::Path) {
            super::set_branch_open(&self.app, &self.view.ctx, &place.to_string_lossy(), &path.to_string_lossy(), true);
        }

        fn open(&self, place: &std::path::Path, path: &std::path::Path) {
            super::super::rows::set_tree_open_at(&self.view.ctx, super::open_key(&place.to_string_lossy(), &path.to_string_lossy()), true, false);
        }

        fn listed_at(&self, path: &std::path::Path) -> Option<f64> {
            super::fs_cache_at::<super::Listing>(&self.view.ctx, "subfolders", &path.to_string_lossy())
        }
    }

    /// `Big` (600 empty folders `f000`… and 20 folders `g00`… of three each) and `Beside` (40 empty folders and 5 of
    /// two each) in `root`; every folder made, in no order.
    fn big_tree(root: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut made = Vec::new();
        let mut make = |path: std::path::PathBuf| {
            std::fs::create_dir_all(&path).unwrap();
            made.push(path);
        };
        let big = root.join("Big");
        for n in 0..600 {
            make(big.join(format!("f{n:03}")));
        }
        for n in 0..20 {
            for s in 0..3 {
                make(big.join(format!("g{n:02}")).join(format!("s{s}")));
            }
            make(big.join(format!("g{n:02}")));
        }
        let beside = root.join("Beside");
        for n in 0..40 {
            make(beside.join(format!("e{n:02}")));
        }
        for n in 0..5 {
            for s in 0..2 {
                make(beside.join(format!("h{n}")).join(format!("t{s}")));
            }
            make(beside.join(format!("h{n}")));
        }
        make(big);
        make(beside);
        made
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn an_expansion_of_hundreds_of_folders_opens_wholly_and_so_does_one_beside_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Lib");
        let made = big_tree(&root);
        assert!(made.len() > 700);
        let mut panel = Panel::new(&[&root]);
        panel.open(&root, &root);
        panel.expand(&root, &root.join("Big"));
        panel.expand(&root, &root.join("Beside"));
        panel.settle();
        let paths = panel.paths();
        for folder in &made {
            assert!(paths.contains(&folder.to_string_lossy().into_owned()), "{} has no row", folder.display());
        }
        assert_eq!(paths.len(), made.len() + 1, "each folder has one row (and the place its own)");
        let status = super::listing_status(&panel.ctx());
        assert_eq!(status["pending"], false, "{status}");
        assert!(status["errors"].as_object().unwrap().is_empty(), "{status}");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn after_the_walk_only_the_rows_on_screen_and_the_rows_above_them_are_listed_again() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Lib");
        big_tree(&root);
        let mut panel = Panel::new(&[&root]);
        panel.open(&root, &root);
        panel.expand(&root, &root.join("Big"));
        panel.settle();
        let big = root.join("Big");
        // off screen: the folders of g00… (below 600 rows of f…), and Beside after them
        let off: Vec<_> = (0..20).map(|n| big.join(format!("g{n:02}"))).collect();
        let before: Vec<_> = off.iter().map(|p| panel.listed_at(p).unwrap()).collect();
        let (root_at, big_at) = (panel.listed_at(&root).unwrap(), panel.listed_at(&big).unwrap());
        // several refresh periods, drawn at the top
        for _ in 0..4 {
            panel.time += 2.5;
            panel.settle();
        }
        for (path, at) in off.iter().zip(&before) {
            assert_eq!(panel.listed_at(path), Some(*at), "{} is off screen and is not read again", path.display());
        }
        assert!(panel.listed_at(&root).unwrap() > root_at + 9.0, "the place's row is on screen: read again");
        assert!(panel.listed_at(&big).unwrap() > big_at + 9.0, "Big's row is on screen: read again");
        // halfway down Big's folders: Big's own row is off screen, but its listing names the rows shown
        let big_at = panel.listed_at(&big).unwrap();
        let g00_at = panel.listed_at(&off[0]).unwrap();
        panel.scroll_to(300);
        panel.settle();
        panel.time += 2.5;
        panel.settle();
        assert!(panel.listed_at(&big).unwrap() > big_at, "the row above the rows on screen is read again");
        assert_eq!(panel.listed_at(&off[0]), Some(g00_at), "g00 is still off screen");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_folder_added_outside_appears_when_its_row_comes_on_screen() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Lib");
        big_tree(&root);
        let mut panel = Panel::new(&[&root]);
        panel.open(&root, &root);
        panel.expand(&root, &root.join("Big"));
        panel.settle();
        let g19 = root.join("Big").join("g19");
        let added = g19.join("added");
        std::fs::create_dir(&added).unwrap();
        for _ in 0..3 {
            panel.time += 2.5;
            panel.settle();
        }
        assert!(!panel.paths().contains(&added.to_string_lossy().into_owned()), "g19 is off screen: not read again yet");
        panel.scroll_to(panel.index_of(&g19).saturating_sub(3));
        panel.time += 2.5;
        panel.settle();
        assert!(panel.paths().contains(&added.to_string_lossy().into_owned()), "g19 came on screen: its new folder shows");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_folder_that_hangs_holds_up_only_its_own_worker() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static RELEASE: AtomicBool = AtomicBool::new(false);
        fn hangs(path: &str) -> super::Listing {
            if path.ends_with("m-stuck") {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
                while !RELEASE.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                    std::thread::yield_now();
                }
            }
            super::list_subfolders(path)
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let others: Vec<_> = (0..30).map(|n| root.join(format!("{}{n:02}", if n < 15 { "a" } else { "z" })).join("below")).collect();
        for path in &others {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::create_dir_all(root.join("m-stuck").join("below")).unwrap();
        let ctx = egui::Context::default();
        let walks = super::Walks { list: hangs, ..super::Walks::default() };
        let origin = egui::Id::unique("hung-walk");
        let path = root.to_string_lossy().into_owned();
        walks.follow(
            &ctx,
            &std::collections::HashMap::from([(origin, super::Origin { at: 1, path, depth: 0, place: String::new(), closed: Default::default() })]),
        );
        let listed = |p: &std::path::Path| super::fs_cache_peek::<super::Listing>(&ctx, "subfolders", &p.to_string_lossy()).is_some();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !others.iter().all(|p| listed(p)) {
            assert!(std::time::Instant::now() < deadline, "the other folders were not all listed while one hung");
            walks.take_found(&ctx);
            std::thread::yield_now();
        }
        assert!(walks.running(origin), "the walk waits for the folder that hangs");
        assert!(!listed(&root.join("m-stuck")));
        RELEASE.store(true, Ordering::Release);
        while walks.running(origin) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        walks.take_found(&ctx);
        assert!(listed(&root.join("m-stuck").join("below")), "the walk goes on below it once it answers");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn collapsing_an_expansion_while_it_is_walked_stops_the_walk() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static RELEASE: AtomicBool = AtomicBool::new(false);
        fn gated(path: &str) -> super::Listing {
            if path.ends_with("g05") {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
                while !RELEASE.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                    std::thread::yield_now();
                }
            }
            super::list_subfolders(path)
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Lib");
        big_tree(&root);
        let big = root.join("Big");
        let mut panel = Panel::new(&[&root]).listing(gated);
        panel.open(&root, &root);
        panel.expand(&root, &big);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        // the walk has reached the level below g05, which it lists while g05 hangs
        while panel.listed_at(&big.join("g04").join("s0")).is_none() {
            assert!(std::time::Instant::now() < deadline, "the walk did not get past g04");
            panel.frame();
            std::thread::yield_now();
        }
        let ctx = panel.ctx();
        let walk = super::walks(&ctx).lock().values().next().map(|w| w.walk.clone()).unwrap();
        super::set_branch_open(&panel.app, &ctx, &root.to_string_lossy(), &big.to_string_lossy(), false);
        panel.frame();
        assert!(super::walks(&ctx).lock().is_empty(), "the collapsed expansion has no walk");
        assert!(super::listing_status(&ctx)["pending"] == false);
        RELEASE.store(true, Ordering::Release);
        // every worker has ended (they hold the walk)
        while Arc::strong_count(&walk) > 1 {
            assert!(std::time::Instant::now() < deadline, "a worker went on after the walk was stopped");
            std::thread::yield_now();
        }
        assert!(!walk.found.lock().unwrap().iter().any(|(path, _)| path.contains("g05")), "the listing in hand when the walk stopped is dropped");
        assert!(walk.queue().todo.is_empty(), "nothing more is queued");
        panel.frame();
        assert!(panel.listed_at(&big.join("g05").join("s0")).is_none(), "nothing below the folder in hand is listed after the stop");
        assert!(panel.listed_at(&big.join("g05")).is_none(), "the listing in hand when the walk stopped is dropped");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn collapsing_a_folder_below_an_expansion_that_stays_open_stops_the_walk_in_it() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static HOLD_G05: AtomicBool = AtomicBool::new(true);
        static HOLD_S: AtomicBool = AtomicBool::new(true);
        // g05 hangs, and so does every folder one level below a g folder: all workers end up held, with the rest
        // of that level queued
        fn held(path: &str) -> super::Listing {
            let p = std::path::Path::new(path);
            let below_g = p.parent().and_then(|up| up.file_name()).is_some_and(|name| name.to_string_lossy().starts_with('g'));
            let gate = if path.ends_with("g05") { Some(&HOLD_G05) } else { below_g.then_some(&HOLD_S) };
            if let Some(gate) = gate {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
                while gate.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                    std::thread::yield_now();
                }
            }
            super::list_subfolders(path)
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Lib");
        big_tree(&root);
        let big = root.join("Big");
        let (g05, g18, g19) = (big.join("g05"), big.join("g18"), big.join("g19"));
        let mut panel = Panel::new(&[&root]).listing(held);
        panel.open(&root, &root);
        panel.expand(&root, &big);
        let ctx = panel.ctx();
        // (no walk before the first frame)
        let walk = || super::walks(&ctx).lock().values().next().map(|w| w.walk.clone());
        let queued =
            |path: &std::path::Path| walk().is_some_and(|walk| walk.queue().todo.iter().any(|(p, _)| std::path::Path::new(p).starts_with(path)));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        // g05 is in hand and g19's folders are queued behind the held ones
        while !(queued(&g19.join("s0")) && panel.paths().contains(&g19.to_string_lossy().into_owned())) {
            assert!(std::time::Instant::now() < deadline, "the walk did not queue the folders in g19");
            panel.frame();
            std::thread::yield_now();
        }
        assert!(panel.listed_at(&g05).is_none(), "g05 is still in hand");
        let close = |path: &std::path::Path, open: bool| {
            super::super::rows::set_tree_open_at(&ctx, super::open_key(&root.to_string_lossy(), &path.to_string_lossy()), open, false);
        };
        // collapse g05 and g19 while Big stays expanded
        close(&g05, false);
        close(&g19, false);
        panel.frame();
        assert!(super::walks(&ctx).running(super::open_key(&root.to_string_lossy(), &big.to_string_lossy())), "Big's walk goes on");
        assert!(!queued(&g19), "what was queued in the collapsed g19 is dropped");
        // g05 answers: the folders it names are not queued, as it is collapsed
        HOLD_G05.store(false, Ordering::Release);
        while panel.listed_at(&g05).is_none() {
            assert!(std::time::Instant::now() < deadline, "g05 never answered");
            panel.frame();
            std::thread::yield_now();
        }
        assert!(!queued(&g05), "nothing found in the collapsed g05 is queued");
        // opened again while the walk goes on: the walk lists it again, with what is below it
        close(&g05, true);
        panel.frame();
        assert!(queued(&g05), "g05, opened again, is queued again");
        HOLD_S.store(false, Ordering::Release);
        panel.settle();
        assert!(panel.listed_at(&g05.join("s0")).is_some(), "the folders in the reopened g05 are listed");
        assert!(panel.listed_at(&g18.join("s0")).is_some(), "the open folders are listed");
        assert!(panel.listed_at(&g19.join("s0")).is_none(), "nothing in the collapsed g19 is listed");
        // opened again after the walk ended: its rows list themselves
        close(&g19, true);
        panel.settle();
        assert!(panel.listed_at(&g19.join("s0")).is_some(), "the folders in the reopened g19 are listed");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn folding_local_holds_an_expansion_walk_and_unfolding_goes_on() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static HOLD_G05: AtomicBool = AtomicBool::new(true);
        static READ: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        fn held(path: &str) -> super::Listing {
            if path.ends_with("g05") {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
                while HOLD_G05.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                    std::thread::yield_now();
                }
            }
            READ.lock().unwrap().push(path.to_owned());
            super::list_subfolders(path)
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Lib");
        let made = big_tree(&root);
        let big = root.join("Big");
        let g05 = big.join("g05");
        let mut panel = Panel::new(&[&root]).listing(held);
        panel.open(&root, &root);
        panel.expand(&root, &big);
        let ctx = panel.ctx();
        let walk = || super::walks(&ctx).lock().values().next().map(|w| w.walk.clone()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        // all is listed but g05, which is in hand, and the rows hold what was found
        while !(panel.listed_at(&big.join("g19").join("s2")).is_some() && walk().queue().busy == 1 && walk().queue().todo.is_empty()) {
            assert!(std::time::Instant::now() < deadline, "the walk did not get past g05");
            panel.frame();
            std::thread::yield_now();
        }
        panel.frame();
        let paused = || walk().queue().paused;
        panel.folded = true;
        panel.frame();
        assert!(paused(), "the walk is paused while Local is folded");
        // unfolded while g05 is still in hand (nothing new found): the walk goes on at once
        panel.folded = false;
        panel.frame();
        assert!(!paused(), "the walk is no longer paused");
        panel.folded = true;
        panel.frame();
        HOLD_G05.store(false, Ordering::Release);
        while walk().queue().busy > 0 {
            assert!(std::time::Instant::now() < deadline, "the listing in hand did not answer while Local was folded");
            panel.frame();
            std::thread::yield_now();
        }
        panel.frame();
        let read = READ.lock().unwrap().clone();
        assert!(read.iter().any(|p| std::path::Path::new(p) == g05), "the listing in hand answered");
        assert!(!read.iter().any(|p| std::path::Path::new(p).starts_with(&g05) && std::path::Path::new(p) != g05), "nothing below it is read");
        assert!(!walk().queue().todo.is_empty() && !walk().done(), "what it found waits in the queue");
        let (found, read_before) = (walk().found.lock().unwrap().len(), read.len());
        panel.frame();
        assert_eq!(READ.lock().unwrap().len(), read_before, "nothing more is read while Local is folded");
        assert_eq!(walk().found.lock().unwrap().len(), found, "nothing piles up while Local is folded");
        // unfolded: the walk follows the rows drawn again, and the tree completes without another click
        panel.folded = false;
        panel.settle();
        for path in made.iter().filter(|p| p.starts_with(&big)) {
            assert!(panel.listed_at(path).is_some(), "{} is listed once Local is unfolded", path.display());
        }
    }

    /// The walk's reads of folders read more than once.
    #[cfg(not(target_arch = "wasm32"))]
    fn read_twice(read: &[String]) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        read.iter().filter(|p| !seen.insert(p.as_str())).cloned().collect()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn folding_local_while_a_listing_is_held_reads_no_folder_twice() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static HOLD_G05: AtomicBool = AtomicBool::new(true);
        static READ: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        fn held(path: &str) -> super::Listing {
            if path.ends_with("g05") {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
                while HOLD_G05.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                    std::thread::yield_now();
                }
            }
            READ.lock().unwrap().push(path.to_owned());
            super::list_subfolders(path)
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Lib");
        let made = big_tree(&root);
        let big = root.join("Big");
        let mut panel = Panel::new(&[&root]).listing(held);
        panel.open(&root, &root);
        panel.expand(&root, &big);
        let ctx = panel.ctx();
        let walk = || super::walks(&ctx).lock().values().next().map(|w| w.walk.clone()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !(panel.listed_at(&big.join("g19").join("s2")).is_some() && walk().queue().busy == 1 && walk().queue().todo.is_empty()) {
            assert!(std::time::Instant::now() < deadline, "the walk did not get past g05");
            panel.frame();
            std::thread::yield_now();
        }
        // folded and unfolded while g05 is in hand, then folded while it answers
        for folded in [true, false, true, false, true] {
            panel.folded = folded;
            panel.frame();
        }
        HOLD_G05.store(false, Ordering::Release);
        while walk().queue().busy > 0 {
            assert!(std::time::Instant::now() < deadline, "g05 did not answer");
            panel.frame();
            std::thread::yield_now();
        }
        panel.folded = false;
        panel.settle();
        for path in made.iter().filter(|p| p.starts_with(&big)) {
            assert!(panel.listed_at(path).is_some(), "{} is listed once Local is unfolded", path.display());
        }
        let read = READ.lock().unwrap().clone();
        assert_eq!(read_twice(&read), Vec::<String>::new(), "no folder is read twice");
        for path in made.iter().filter(|p| p.starts_with(&big)) {
            assert!(read.iter().any(|p| std::path::Path::new(p) == path), "the walk read {}", path.display());
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn folding_local_many_times_quickly_reads_no_folder_twice() {
        static READ: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        fn counted(path: &str) -> super::Listing {
            // slow enough that the folds land while listings are in hand
            std::thread::sleep(std::time::Duration::from_millis(1));
            READ.lock().unwrap().push(path.to_owned());
            super::list_subfolders(path)
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Lib");
        let made = big_tree(&root);
        let big = root.join("Big");
        let mut panel = Panel::new(&[&root]).listing(counted);
        panel.open(&root, &root);
        panel.expand(&root, &big);
        for n in 0..200 {
            panel.folded = n % 2 == 1;
            panel.frame();
        }
        panel.folded = false;
        panel.settle();
        for path in made.iter().filter(|p| p.starts_with(&big)) {
            assert!(panel.listed_at(path).is_some(), "{} is listed", path.display());
        }
        let read = READ.lock().unwrap().clone();
        assert_eq!(read_twice(&read), Vec::<String>::new(), "no folder is read twice");
        for path in made.iter().filter(|p| p.starts_with(&big)) {
            assert!(read.iter().any(|p| std::path::Path::new(p) == path), "the walk read {}", path.display());
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_paused_walk_keeps_no_thread_and_ends_when_dropped_or_its_place_is_hidden() {
        use std::sync::atomic::Ordering;
        fn slow(path: &str) -> super::Listing {
            std::thread::sleep(std::time::Duration::from_millis(2));
            super::list_subfolders(path)
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Lib");
        big_tree(&root);
        let big = root.join("Big");
        for hide in [false, true] {
            let mut panel = Panel::new(&[&root]).listing(slow);
            panel.open(&root, &root);
            panel.expand(&root, &big);
            let ctx = panel.ctx();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            // folded once the walk has listed Big, with its 620 folders still to list
            while panel.listed_at(&big).is_none() {
                assert!(std::time::Instant::now() < deadline, "the walk did not list Big");
                panel.frame();
                std::thread::yield_now();
            }
            panel.folded = true;
            panel.frame();
            let walk = super::walks(&ctx).lock().values().next().map(|w| w.walk.clone()).unwrap();
            // the workers leave once their listings in hand are queued: none waits while Local is folded
            while super::walks(&ctx).workers.load(Ordering::Acquire) > 0 {
                assert!(std::time::Instant::now() < deadline, "a paused walk's workers did not leave");
                std::thread::yield_now();
            }
            let queue = walk.queue();
            assert!(queue.paused && queue.workers == 0 && !queue.todo.is_empty() && !queue.done, "the walk is paused with its queue kept");
            drop(queue);
            if hide {
                // its place hidden while Local is folded (as the local.hide command does)
                super::hold_walks_not_drawn(&ctx, &[root.to_string_lossy().into_owned()]);
            } else {
                // the walks dropped, as when the app's context goes
                super::walks(&ctx).lock().clear();
            }
            assert!(walk.stop.load(Ordering::Acquire) && walk.queue().todo.is_empty(), "the paused walk is stopped");
            assert!(super::walks(&ctx).lock().is_empty(), "no walk is left");
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_rows_do_not_depend_on_the_order_the_listings_come_in() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static RELEASE: AtomicBool = AtomicBool::new(false);
        // the walk lists nothing itself: the test hands the answers in
        fn never(_: &str) -> super::Listing {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while !RELEASE.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                std::thread::yield_now();
            }
            Err("released".into())
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Lib");
        let made = big_tree(&root);
        let mut folders: Vec<_> = made.iter().chain([&root]).map(|p| p.to_string_lossy().into_owned()).collect();
        folders.sort();
        let rows_for = |order: &[String]| {
            let mut panel = Panel::new(&[&root]).listing(never);
            panel.expand(&root, &root);
            panel.frame();
            for path in order {
                super::fs_cache_store(&panel.ctx(), "subfolders", path, super::list_subfolders(path));
                panel.frame();
            }
            panel.paths()
        };
        let forward = rows_for(&folders);
        folders.reverse();
        let backward = rows_for(&folders);
        RELEASE.store(true, Ordering::Release);
        assert_eq!(forward.len(), made.len() + 1, "every folder has a row");
        assert_eq!(forward, backward);
    }

    /// Frame times of Local over a made-up tree shaped like a real library (33 folders at the top, most folders on the
    /// second level, a few of those with folders of their own), expanded wholly from its place. A measurement, run by
    /// hand in a release build:
    /// `LOCAL_BENCH_FOLDERS=20000 cargo test --release -p lightcraft-ui-egui --lib local_frame_times -- --ignored --nocapture`.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    #[ignore = "a measurement, run by hand in a release build"]
    fn local_frame_times() {
        use std::time::{Duration, Instant};
        let total: usize = std::env::var("LOCAL_BENCH_FOLDERS").ok().and_then(|n| n.parse().ok()).unwrap_or(5397);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Lib");
        let (top, second) = (33, total * 88 / 100);
        let third = total - top - second;
        let holders = (second / 50).max(1);
        let second_path = |s: usize| root.join(format!("t{:02}", s % top)).join(format!("s{s:05}"));
        for s in 0..second {
            std::fs::create_dir_all(second_path(s)).unwrap();
        }
        for x in 0..third {
            std::fs::create_dir_all(second_path(x % holders).join(format!("x{x:05}"))).unwrap();
        }
        let root_s = root.to_string_lossy().into_owned();
        let places = vec![("Lib".to_owned(), root_s.clone())];
        let services = crate::Services { png: None, local_places: Some(places.clone()), ..Default::default() };
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), services);
        let now =
            super::LocalNow { places: super::LocalPlaces { places, owner: None, browse_root: None }, current: None, visit: 0, hidden: Vec::new() };
        let mut view = crate::headless::HeadlessView::new();
        let ctx = view.ctx.clone();
        let mut time = 0.0;
        let mut frame = |scroll: f32, time: &mut f64| -> (Duration, usize) {
            *time += 0.016;
            let raw = crate::headless::HeadlessView::raw_input(egui::vec2(300.0, 900.0), 1.0, *time, vec![]);
            let t0 = Instant::now();
            view.run(raw, |ui| {
                egui::ScrollArea::vertical().vertical_scroll_offset(scroll).show(ui, |ui| super::local_rows(&mut app, ui, &now));
            });
            let spent = t0.elapsed();
            let rows = crate::widgets::take_registry(&view.ctx).iter().filter(|(id, _)| id.starts_with("source:local:")).count();
            (spent, rows)
        };
        let busy = || {
            super::listing_status(&ctx)["pending"] == true
                || super::fs_cached_running(&ctx) > 0
                || super::fs_lane_counters(&ctx).iter().any(|count| count.load(std::sync::atomic::Ordering::Acquire) > 0)
        };
        let rss = || {
            std::fs::read_to_string("/proc/self/status")
                .ok()
                .and_then(|status| status.lines().find(|l| l.starts_with("VmRSS:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok()))
                .unwrap_or(0.0)
        };
        let _ = frame(0.0, &mut time);
        let rss_before = rss();
        super::super::rows::set_tree_open_at(&ctx, super::open_key(&root_s, &root_s), true, true);
        let start = Instant::now();
        let (mut frames, mut worst, mut last) = (0usize, Duration::ZERO, 0usize);
        loop {
            let (spent, rows) = frame(0.0, &mut time);
            frames += 1;
            worst = worst.max(spent);
            if !busy() && rows == last {
                break;
            }
            last = rows;
            assert!(start.elapsed() < Duration::from_secs(1200), "never settled");
            std::thread::yield_now();
        }
        println!(
            "folders {total}: rows {last}, opened in {:.0} ms over {frames} frames, worst frame meanwhile {:.1} ms",
            start.elapsed().as_secs_f64() * 1e3,
            worst.as_secs_f64() * 1e3
        );
        println!(
            "folders {total}: resident memory grew {:.1} MB, {:.0} bytes per open folder",
            (rss() - rss_before) / 1024.0,
            (rss() - rss_before) * 1024.0 / last.max(1) as f64
        );
        for (name, scroll) in [("top", 0.0), ("middle", last as f32 * 14.5)] {
            let mut builds = 0;
            let mut built = None;
            let mut spent: Vec<f64> = (0..400)
                .map(|_| {
                    let spent = frame(scroll, &mut time).0.as_secs_f64() * 1e3;
                    let now = ctx.data(|d| d.get_temp::<super::LocalTree>(super::local_tree_id())).map(|tree| Arc::as_ptr(&tree.rows));
                    builds += usize::from(built.is_some() && built != now);
                    built = now;
                    spent
                })
                .collect();
            spent.sort_by(f64::total_cmp);
            let mean = spent.iter().sum::<f64>() / spent.len() as f64;
            println!(
                "folders {total}, {name}: 400 frames (6.4 s of refreshes), rows built again {builds} times, mean {mean:.2} ms, median {:.2} ms, 99th {:.2} ms, worst {:.2} ms",
                spent[200], spent[396], spent[399]
            );
        }
    }
}
