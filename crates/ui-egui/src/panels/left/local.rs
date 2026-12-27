use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use super::folders::{FolderRow, disk_folder_menu};
use super::rows::{
    MAX_DEPTH, MenuAt, Said, SideEvent, SideOut, SideRow, SideSpec, entry, host_menu, rule, set_tree_open, set_tree_open_at, set_tree_open_with,
    side_list, tree_open,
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
}

/// The key of the Browse Folder… row, and of the one that brings hidden places back.
const BROWSE: &str = "local:browse";
const RESTORE: &str = "local:restoreHidden";

/// Maximum descendant folders opened automatically by a recursive expand in Local so expanding
/// a huge OS root like Home cannot spawn unbounded directory-listing threads (#3629).
pub(super) const MAX_LOCAL_EXPAND_DIRS: usize = 256;
/// Bound concurrent filesystem work even when several recursive expansions overlap.
const MAX_LOCAL_FS_WORKERS: usize = 32;
// Refreshes cannot take these slots, even if they are encountered first in the tree.
const LOCAL_FIRST_LISTING_SLOTS: usize = 8;
// A stalled branch must leave room for another origin. Key this by row, not
// the expansion timestamp, so closing and reopening a branch shares its limit.
const LOCAL_FIRST_LISTINGS_PER_ORIGIN: usize = LOCAL_FIRST_LISTING_SLOTS / 2;

/// How many levels below its place a Local folder still gets a row.
const MAX_ROW_DEPTH: usize = if MAX_DEPTH < 8 { MAX_DEPTH } else { 8 };

#[derive(Clone)]
struct LocalExpandAdmitted {
    limit: usize,
    /// One admission set per origin row. A new recursive instruction at a row replaces its
    /// previous instruction everywhere it could be inherited, even in folded branches.
    by_origin: HashMap<egui::Id, (u64, Arc<HashSet<egui::Id>>)>,
    /// Accepted roots, so an unreadable ancestor can report the expansion it hides.
    requested: Arc<HashMap<egui::Id, (String, String)>>,
}

impl Default for LocalExpandAdmitted {
    fn default() -> Self {
        Self { limit: MAX_LOCAL_EXPAND_DIRS, by_origin: HashMap::new(), requested: Arc::default() }
    }
}

impl LocalExpandAdmitted {
    #[cfg(test)]
    fn with_limit(limit: usize) -> Self {
        Self { limit, ..Self::default() }
    }

    fn contains(&self, said: Said, id: egui::Id) -> bool {
        self.by_origin.get(&said.origin()).is_some_and(|(stamp, set)| *stamp == said.at() && set.contains(&id))
    }

    fn admit(&mut self, said: Said, id: egui::Id) -> bool {
        let (stamp, set) = self.by_origin.entry(said.origin()).or_default();
        if *stamp != said.at() {
            *stamp = said.at();
            *set = Arc::default();
        }
        // A frame takes a snapshot for measuring; only copy the set when it changes.
        set.contains(&id) || (set.len() < self.limit && Arc::make_mut(set).insert(id))
    }
}

fn local_expand_admitted_id() -> egui::Id {
    egui::Id::unique("local-expand-admitted")
}

fn expansion_admissions(ctx: &egui::Context) -> LocalExpandAdmitted {
    ctx.data(|d| d.get_temp::<LocalExpandAdmitted>(local_expand_admitted_id())).unwrap_or_default()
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

/// The effective recursive instruction inherited by a row whose ancestors are open.
/// Only count admissions the renderer has confirmed for this instruction.
fn open_ancestors(ctx: &egui::Context, place: &str, path: &str, admitted: &LocalExpandAdmitted) -> Option<LocalAbove> {
    let names = folder_rest(path, place)?;
    let mut row = Path::new(place).to_path_buf();
    let mut above = LocalAbove::default();
    for name in names {
        let key = open_key(place, &row.to_string_lossy());
        let allowed = above.allowed(ctx, key, |said| admitted.contains(said, key));
        if !super::rows::tree_open_at(ctx, key, false, allowed) {
            return None;
        }
        above = above.inside(ctx, key, allowed);
        row.push(name);
    }
    Some(above)
}

/// Whether disclosure state already opens this branch, including an inherited expansion.
pub(super) fn branch_is_open(ctx: &egui::Context, place: &str, path: &str) -> bool {
    let admitted = expansion_admissions(ctx);
    let key = open_key(place, path);
    open_ancestors(ctx, place, path, &admitted).is_some_and(|above| {
        let allowed = above.allowed(ctx, key, |said| admitted.contains(said, key));
        super::rows::tree_open_at(ctx, key, false, allowed)
    })
}

fn revealed_key(place: &str, path: &str) -> egui::Id {
    egui::Id::unique(("folder-revealed", folder_key(place), folder_key(path)))
}

/// A previously accepted expansion remains addressable even while an ancestor listing hides it.
pub(super) fn requested_branch(ctx: &egui::Context, path: &str, place: Option<&str>) -> Option<(String, String)> {
    expansion_admissions(ctx)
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
    let admitted = expansion_admissions(ctx);
    let ancestors = open_ancestors(ctx, place, path, &admitted);
    // A plain disclosure close hides a branch without invalidating its recursive instruction.
    // Find the winning instruction through collapsed ancestors independently of reachability.
    let previous = if open && let Some(names) = folder_rest(path, place) {
        let mut row = Path::new(place).to_path_buf();
        let mut inherited = None;
        for name in names {
            inherited = super::rows::tree_inside_at(ctx, open_key(place, &row.to_string_lossy()), inherited);
            row.push(name);
        }
        super::rows::tree_inside_at(ctx, key, inherited).filter(|said| said.is_open() && said.origin() == key)
    } else {
        None
    };
    set_tree_open_at(ctx, key, open, true);
    let replacement = previous.zip(super::rows::tree_inside_at(ctx, key, None));
    ctx.data_mut(|d| {
        // Inspect may run before the next draw has seen the changed tree.
        d.insert_temp(LocalListings::id(), LocalListings { pending: true, ..LocalListings::default() });
        let admitted = d.get_temp_mut_or_default::<LocalExpandAdmitted>(local_expand_admitted_id());
        let requested = Arc::make_mut(&mut admitted.requested);
        if open {
            requested.insert(key, (place.to_owned(), path.to_owned()));
        } else {
            requested.retain(|_, (root, branch)| !(same_folder(root, place) && folder_within(branch, path)));
        }
        if let Some((old, new)) = replacement
            && let Some((stamp, _)) = admitted.by_origin.get_mut(&key)
            && *stamp == old.at()
        {
            *stamp = new.at();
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

/// A folder on disk with a disclosure triangle: click browses it, the triangle lists its
/// subfolders. In the tree that holds the folder being browsed (`reveal`), the folders on the
/// way down to it open whenever the browsed folder changes, so it shows highlighted in place.
/// `transient`: a top-level row listed for this session only (it offers Keep in Local).
/// `place`: the top-level folder this tree hangs from. A folder can be listed in more than one
/// tree (Pictures on its own and inside Home): each row opens and closes by itself, and has a key
/// of its own (#1093).
#[derive(Clone, Copy, Default)]
struct LocalAbove {
    open: Option<Said>,
    close: Option<Said>,
}

impl LocalAbove {
    fn allowed(self, ctx: &egui::Context, key: egui::Id, admit: impl FnOnce(Said) -> bool) -> Option<Said> {
        match self.open {
            Some(said)
                if said.is_open()
                    && super::rows::tree_open_at(ctx, key, false, self.open)
                    && !super::rows::tree_open_at(ctx, key, false, self.close)
                    && !admit(said) =>
            {
                self.close
            }
            _ => self.open,
        }
    }

    fn inside(self, ctx: &egui::Context, key: egui::Id, allowed: Option<Said>) -> Self {
        Self { open: super::rows::tree_inside_at(ctx, key, allowed), close: super::rows::tree_inside_close_at(ctx, key, self.close) }
    }
}

fn expansion_below(ctx: &egui::Context, place: &str, path: &str, admitted: &LocalExpandAdmitted) -> bool {
    admitted.requested.iter().any(|(&key, (root, branch))| {
        if !same_folder(place, root) || !is_descendant(branch, path) {
            return false;
        }
        // The saved expansion can still be active even when the filesystem listing
        // hides it. Disclosure and admission state can be checked without that listing.
        open_ancestors(ctx, place, branch, admitted).is_some_and(|above| {
            let allowed = above.allowed(ctx, key, |said| admitted.contains(said, key));
            super::rows::tree_open_at(ctx, key, false, allowed)
                && super::rows::tree_inside_at(ctx, key, allowed).is_some_and(|said| said.is_open() && said.origin() == key)
        })
    })
}

#[allow(clippy::too_many_arguments)]
fn flatten(
    ui: &egui::Ui,
    place: &str,
    name: &str,
    path: &str,
    depth: usize,
    now: &LocalNow,
    reveal: bool,
    transient: bool,
    rows: &mut Vec<SideRow>,
    meta: &mut HashMap<String, Meta>,
    above: LocalAbove,
    admitted: &mut LocalExpandAdmitted,
    listings: &mut LocalListings,
) {
    let open_id = open_key(place, path);
    let current = now.current.as_deref();
    let sel = current.is_some_and(|c| same_folder(c, path));
    let on_the_way = !sel && current.is_some_and(|c| folder_within(c, path));
    let can_disclose = depth < MAX_ROW_DEPTH;
    let allowed_above = if can_disclose {
        above.allowed(ui.ctx(), open_id, |said| {
            let admitted = admitted.admit(said, open_id);
            if !admitted {
                // the expansion that said to open this row has used its folder budget
                listings.capped_origins.insert(said.origin(), said.at());
            }
            admitted
        })
    } else {
        above.open
    };
    let mut open = can_disclose && tree_open(ui, open_id, false, allowed_above);
    // what an Alt-click on this folder's triangle (or folder.expandAll/collapseAll) said of the folders inside it
    let inside = above.inside(ui.ctx(), open_id, allowed_above);
    if can_disclose && reveal && on_the_way {
        // opened once per browsed folder: collapsing it again afterwards sticks
        let revealed_id = revealed_key(place, path);
        if ui.data(|d| d.get_temp::<u64>(revealed_id)) != Some(now.visit) {
            open = true;
            set_tree_open(ui, open_id, true);
            ui.data_mut(|d| d.insert_temp(revealed_id, now.visit));
        }
    }
    let key = format!("local:{place}\u{1f}{path}");
    let id = format!("local:{path}");
    rows.push(SideRow::new(id, "folder", name).key(key.clone()).depth(depth).group(open, format!("folderToggle:{path}")).tip(path));
    meta.insert(key, Meta { path: path.to_string(), depth, transient, place: place.to_string() });
    if open {
        // An expansion owns the listing at its origin as well as the rows it opened.
        // Rows opened independently by navigation still use the ordinary filesystem lane.
        let own_expansion = inside.open.filter(|said| said.is_open() && said.origin() == open_id && admitted.requested.contains_key(&open_id));
        let recursive = own_expansion
            .or_else(|| allowed_above.filter(|_| !tree_open(ui, open_id, false, above.close)))
            .map(|said| ReadLane::Recursive(said.origin()));
        let listing = fs_cached_with_lane(ui.ctx(), "subfolders", path, 2.0, list_subfolders, recursive);
        let affects_expansion =
            || inside.open.is_some_and(Said::is_open) || allowed_above.is_some_and(Said::is_open) || expansion_below(ui.ctx(), place, path, admitted);
        match &listing {
            None if affects_expansion() => listings.pending = true,
            Some(result) => {
                let error = match result {
                    Ok(listed) => listed.error.as_ref(),
                    Err(error) => Some(error),
                };
                if let Some(error) = error.filter(|_| affects_expansion()) {
                    listings.errors.insert(path.to_owned(), error.clone());
                }
            }
            None => {}
        }
        match listing {
            Some(Ok(listed)) => {
                for (n, p) in &listed.children {
                    flatten(ui, place, n, p, depth + 1, now, reveal, false, rows, meta, inside, admitted, listings);
                }
            }
            None if !super::rows::measuring(ui) => {
                ui.data_mut(|d| d.insert_temp(local_listing_pending_id(), true));
            }
            _ => {}
        }
    }
    // Visited after the rows below it, so any refusal inside this expansion is already known.
    if let Some(&request) = listings.capped_origins.get(&open_id) {
        listings.capped.insert(CappedExpansion { place: place.to_owned(), path: path.to_owned(), request });
    }
}

/// Local's rows: each place as a folder tree, Browse Folder…, and the way back for hidden places.
pub(super) fn local_rows(app: &mut LightcraftApp, ui: &mut egui::Ui, now: &LocalNow) {
    let (local, current) = (&now.places, now.current.as_deref());
    let mut rows = Vec::new();
    let mut meta = HashMap::new();
    let mut listings = LocalListings::default();
    let mut admitted = expansion_admissions(ui.ctx());
    for (i, (name, path)) in local.places.iter().enumerate() {
        let transient = local.browse_root.as_deref() == Some(path.as_str());
        let reveal = local.owner == Some(i);
        flatten(ui, path, name, path, 0, now, reveal, transient, &mut rows, &mut meta, LocalAbove::default(), &mut admitted, &mut listings);
    }
    if !super::rows::measuring(ui) {
        ui.data_mut(|d| d.insert_temp(local_expand_admitted_id(), admitted));
        listings.publish(app, ui.ctx());
    }
    let browse = app.services.pick_folder.is_some();
    if browse {
        rows.push(SideRow::new("local:browse", "plus", crate::i18n::tr("Browse Folder…")).key(BROWSE));
    }
    // the way back for hidden places: one comes back from the row itself; several are listed, so
    // each comes back on its own, or all at once (issue #2114: the row used to bring every one back)
    let hidden = now.hidden.len();
    if hidden > 0 {
        let label = crate::i18n::tr_format!("Show {hidden} hidden location{}", if hidden == 1 { "" } else { "s" }, hidden = hidden);
        rows.push(
            SideRow::new("local:restoreHidden", "folder", label)
                .key(RESTORE)
                .tip(crate::i18n::tr("Put the locations you removed from Local back (no files change)")),
        );
    }
    let selected = meta.iter().find(|(_, m)| current.is_some_and(|c| same_folder(c, &m.path))).map(|(key, _)| key.clone());
    let spec = SideSpec::new("local", crate::i18n::tr("Local"), app.ui.show_counts).selected(selected.as_deref());
    let out = side_list(ui, spec, rows);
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
    let request = apply_row_events(app, ui, &out, &meta, &now.hidden);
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
#[derive(Default)]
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

/// A recursive expansion that stopped at [`MAX_LOCAL_EXPAND_DIRS`] and left subfolders closed.
/// One folder can be a row under several places (Pictures on its own and inside Home), each
/// expanded by itself, so the row is its place and path; `request` is the instruction's stamp.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CappedExpansion {
    place: String,
    path: String,
    request: u64,
}

#[derive(Clone, Default)]
struct LocalListings {
    pending: bool,
    /// Failed listings by folder. A listing belongs to the folder, not to a place: every
    /// place showing that folder shares it, so its error is the same in each.
    errors: std::collections::BTreeMap<String, String>,
    capped: std::collections::BTreeSet<CappedExpansion>,
    /// The rows (by open key) whose expansion was refused a folder in this draw, with that
    /// expansion's stamp.
    capped_origins: HashMap<egui::Id, u64>,
}

impl LocalListings {
    fn id() -> egui::Id {
        egui::Id::unique("local-expansion-listings")
    }

    fn publish(self, app: &mut LightcraftApp, ctx: &egui::Context) {
        let (notify, notify_cap) = ctx.data_mut(|d| {
            let noticed = d.get_temp_mut_or_default::<std::collections::BTreeMap<String, String>>(Self::id().with("noticed"));
            // A listing that hangs keeps `pending` set, so the toast follows the errors alone: one for each newly failing folder.
            let notify = self.errors.keys().any(|path| !noticed.contains_key(path));
            if *noticed != self.errors {
                noticed.clone_from(&self.errors);
            }
            // The request last told for each row (place and path). Kept while the row is out of the tree: closing a
            // capped expansion (or a folder above it) keeps its request, so reopening it is the same cap, told once.
            let told = d.get_temp_mut_or_default::<std::collections::BTreeMap<(String, String), u64>>(Self::id().with("capped"));
            // One toast for each expansion (row and request) that newly reaches the cap, not one per frame.
            let mut notify_cap = false;
            for row in &self.capped {
                let key = (row.place.clone(), row.path.clone());
                if told.get(&key) != Some(&row.request) {
                    told.insert(key, row.request);
                    notify_cap = true;
                }
            }
            d.insert_temp(Self::id(), self);
            (notify, notify_cap)
        });
        // Listings arrive in the background, so an error and a cap often land a draw or two apart: each
        // sentence joins a toast still on screen instead of replacing it before it is read.
        if notify {
            tell(app, crate::i18n::tr("Some Local folders could not be listed").to_string());
        }
        if notify_cap {
            tell(
                app,
                crate::i18n::tr_format!("Only the first {count} subfolders were opened; expand the rest separately", count = MAX_LOCAL_EXPAND_DIRS),
            );
        }
    }
}

/// Show `text` as a toast, after the one still on screen if there is one (a toast only holds one text). It is a
/// notice ([`LightcraftApp::set_toast_text`]): a save that first fails joins it, and a save that lands keeps it. A
/// notice says what to do next, so it stays as long as an error toast, and the joined toast drops a colour label's
/// styling (the notice is not label feedback).
fn tell(app: &mut LightcraftApp, text: String) {
    let now = app.tick_now();
    match app.ui.toast.clone() {
        Some((shown, until, _label)) if until >= now => {
            let joined = crate::app::join_notice(&shown, &text);
            app.set_toast_text(joined, until.max(now + crate::ERROR_TOAST_SECONDS), None, true, Some(&text));
        }
        _ => app.set_toast_text(text.clone(), now + crate::ERROR_TOAST_SECONDS, None, false, Some(&text)),
    }
}

/// Status of recursive listings in the last drawn Local tree. The command
/// acknowledges expansion immediately; callers can inspect the partial result.
pub(in crate::panels) fn listing_status(ctx: &egui::Context) -> serde_json::Value {
    let status = ctx.data(|d| d.get_temp::<LocalListings>(LocalListings::id())).unwrap_or_default();
    // One draw holds one instruction per row, so place and path name each entry.
    let capped: Vec<_> = status.capped.iter().map(|row| serde_json::json!({"place": row.place, "path": row.path})).collect();
    serde_json::json!({"pending": status.pending, "errors": status.errors, "capped": capped})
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
pub(crate) fn fs_cached<T: Clone + Send + 'static>(ui: &egui::Ui, kind: &'static str, path: &str, every: f64, f: fn(&str) -> T) -> Option<T> {
    fs_cached_ctx(ui.ctx(), kind, path, every, f)
}

/// [`fs_cached`] without a `Ui`: the same answers, kept and refreshed the same way, for code that
/// runs between frames (a command) and must not read the disk itself.
fn fs_cached_ctx<T: Clone + Send + 'static>(ctx: &egui::Context, kind: &'static str, path: &str, every: f64, f: fn(&str) -> T) -> Option<T> {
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

pub(crate) fn fs_lane_counters(ctx: &egui::Context) -> [Arc<std::sync::atomic::AtomicUsize>; 6] {
    use RecursiveLane::*;
    [FirstListing, Refresh, FocusPrefetch, Command, Interactive, PlaceValidation].map(|lane| lane.slot(ctx).0)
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

fn fs_cached_with_lane<T: Clone + Send + 'static>(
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

fn fs_cached_read<T: Clone + Send + 'static>(
    ctx: &egui::Context,
    kind: &'static str,
    path: &str,
    every: f64,
    f: fn(&str) -> T,
    work: Option<ReadLane>,
) -> Result<Option<T>, ReadUnavailable> {
    use std::sync::atomic::Ordering;
    struct Entry<T> {
        value: Option<T>,
        at: Option<f64>,
        running: bool,
        priority: u8,
        generation: u64,
    }
    type Cell<T> = std::sync::Arc<std::sync::Mutex<Entry<T>>>;
    let id = egui::Id::unique(("fs-cached", kind, path.to_string()));
    let now = ctx.input(|i| i.time);
    let cell: Cell<T> = match ctx.data(|d| d.get_temp::<Cell<T>>(id)) {
        Some(c) => c,
        None => {
            let c: Cell<T> = std::sync::Arc::new(std::sync::Mutex::new(Entry { value: None, at: None, running: false, priority: 0, generation: 0 }));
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
    let work = move || {
        let settle = Settle { cell: worker_cell, generation, _reservation: reservation };
        let v = f(&path);
        let mut entry = settle.cell.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if entry.generation == generation {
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

#[cfg(test)]
mod tests {
    use super::local_places;
    use crate::widgets::elide_head;

    #[test]
    fn a_listing_error_toasts_while_another_listing_is_still_pending() {
        let ctx = egui::Context::default();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        let failed = |paths: &[&str], pending| super::LocalListings {
            pending,
            errors: paths.iter().map(|p| ((*p).to_owned(), "denied".to_owned())).collect(),
            ..super::LocalListings::default()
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

    fn capped_row(place: &str, path: &str, request: u64) -> super::CappedExpansion {
        super::CappedExpansion { place: place.to_owned(), path: path.to_owned(), request }
    }

    #[test]
    fn a_capped_expansion_is_told_once_per_row_and_request() {
        let ctx = egui::Context::default();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        let mut told = |rows: &[super::CappedExpansion]| {
            super::LocalListings { capped: rows.iter().cloned().collect(), ..super::LocalListings::default() }.publish(&mut app, &ctx);
            app.ui.toast.take().is_some()
        };
        let under_home = capped_row("/home", "/home/Pictures", 1);
        assert!(told(std::slice::from_ref(&under_home)), "a capped expansion is told");
        assert!(!told(std::slice::from_ref(&under_home)), "the same expansion is not told again on the next draw");
        let own_place = capped_row("/home/Pictures", "/home/Pictures", 1);
        assert!(told(&[under_home.clone(), own_place]), "the same folder capped under another place is a row of its own");
        assert!(told(&[capped_row("/home", "/home/Pictures", 2)]), "a new request at the row that caps again is told again");
        let status = super::listing_status(&ctx);
        assert_eq!(
            status["capped"],
            serde_json::json!([{"place": "/home", "path": "/home/Pictures"}]),
            "automation sees the place and path of each capped expansion"
        );
    }

    /// Closing a capped expansion (or a folder above it) drops it from the draw but keeps its request: reopening it
    /// is the same cap, not told again. Before, the draw without it forgot it had been told.
    #[test]
    fn a_capped_expansion_closed_and_reopened_is_not_told_again() {
        let ctx = egui::Context::default();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        let mut told = |rows: &[super::CappedExpansion]| {
            super::LocalListings { capped: rows.iter().cloned().collect(), ..super::LocalListings::default() }.publish(&mut app, &ctx);
            app.ui.toast.take().is_some()
        };
        let row = capped_row("/home", "/home/Pictures", 1);
        assert!(told(std::slice::from_ref(&row)), "a capped expansion is told");
        assert!(!told(&[]), "closing it tells nothing");
        assert!(!told(std::slice::from_ref(&row)), "reopening the same request is not told again");
        assert!(told(&[capped_row("/home", "/home/Pictures", 2)]), "a new request is told");
    }

    /// A cap notice joining a toast that also tells of a failed save: the save that lands takes off only its error,
    /// and the earlier message and the notice both stay. Before, the toast no longer matched what the save recovery
    /// expected, and it was replaced whole with "Library saved".
    #[test]
    fn a_cap_joining_a_toast_a_save_will_trim_stays_after_the_save() {
        let ctx = egui::Context::default();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        let (shown, rest) = ("Couldn't open the editor: gone · disk full", "Couldn't open the editor: gone");
        app.toast_error_until_saved(shown.to_owned(), Some(rest.to_owned()));
        super::LocalListings { capped: [capped_row("/c", "/c", 1)].into(), ..super::LocalListings::default() }.publish(&mut app, &ctx);
        let joined = app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        let kept = app.ui.toast_once_saved.clone().unwrap_or_default();
        assert_eq!(kept.shown, joined, "the recovery knows the joined toast");
        assert_eq!(kept.rest, rest, "and keeps what Edit In keeps");
        assert!(!kept.notices.is_empty() && !kept.notices.contains("disk full") && joined.ends_with(&kept.notices), "and the notice: {kept:?}");
    }

    /// A cap notice joining the ordinary failed-save toast stays once the save lands: the recovery leaves "Library
    /// saved" and the notice. Before, the save toast had no `toast_once_saved` entry, so the recovery replaced the
    /// whole toast and the notice, already recorded as told, was never shown again.
    #[test]
    fn a_cap_joining_the_failed_save_toast_stays_after_the_save_recovers() {
        use std::sync::atomic::Ordering;
        let t = std::time::Duration::from_secs(20);
        let store = crate::tests::unsaved::Flaky::default();
        let mut s = lightcraft_engine::Session::new();
        let stores = lightcraft_engine::library::LibraryStores {
            dir: "flaky".into(),
            catalog: Box::new(store.clone()),
            files: Box::new(lightcraft_catalog::MemStore::new()),
            on_disk: false,
        };
        s.open_library_in(stores, false).unwrap();
        let app = crate::LightcraftApp::new(s, crate::Services { png: None, ..Default::default() });
        let mut h = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);
        h.step();
        store.fail.store(true, Ordering::SeqCst);
        let r = h.request("engine.execute", serde_json::json!({"command": "album.create", "params": {"name": "Kept"}}), t);
        assert_eq!(r["ok"], false, "{r}");
        h.step();
        h.step();
        let failed = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
        assert!(failed.contains("not written to disk"), "the failed save is told: {failed}");
        let ctx = egui::Context::default();
        super::LocalListings { capped: [capped_row("/c", "/c", 1)].into(), ..super::LocalListings::default() }.publish(&mut h.app, &ctx);
        let joined = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
        let notice = joined.strip_prefix(failed.as_str()).unwrap_or_default().trim_start_matches(['.', ' ']).to_owned();
        assert!(!notice.is_empty(), "the cap joins the save toast: {joined}");
        store.fail.store(false, Ordering::SeqCst);
        let r = h.request("engine.execute", serde_json::json!({"command": "library.info"}), t);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
        let (text, until, _) = h.app.ui.toast.clone().unwrap_or_default();
        assert!(!text.contains("not written to disk"), "the save error is gone: {text}");
        assert!(text.contains(crate::i18n::tr("Library saved")) && text.contains(notice.as_str()), "the notice stays: {text}");
        assert!(until > h.app.tick_now(), "and is still on screen");
    }

    /// The app on a library whose saves fail while `fail` is set.
    fn flaky_app(session: lightcraft_engine::Session, services: crate::Services) -> (crate::headless::Headless, crate::tests::unsaved::Flaky) {
        let store = crate::tests::unsaved::Flaky::default();
        let mut s = session;
        let stores = lightcraft_engine::library::LibraryStores {
            dir: "flaky".into(),
            catalog: Box::new(store.clone()),
            files: Box::new(lightcraft_catalog::MemStore::new()),
            on_disk: false,
        };
        s.open_library_in(stores, false).unwrap();
        let mut h = crate::headless::Headless::new(crate::LightcraftApp::new(s, services), [1200.0, 800.0], 1.0);
        h.step();
        (h, store)
    }

    /// Saving works again (a command writes the queue) and the app notices; returns the toast then on screen.
    fn recover(h: &mut crate::headless::Headless, store: &crate::tests::unsaved::Flaky) -> String {
        store.fail.store(false, std::sync::atomic::Ordering::SeqCst);
        let r = h.request("engine.execute", serde_json::json!({"command": "library.info"}), std::time::Duration::from_secs(20));
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
        let (text, until, _) = h.app.ui.toast.clone().unwrap_or_default();
        assert!(until > h.app.tick_now(), "a toast is on screen: {text}");
        text
    }

    fn cap_notice(h: &mut crate::headless::Headless, request: u64) -> String {
        let ctx = egui::Context::default();
        super::LocalListings { capped: [capped_row("/c", "/c", request)].into(), ..super::LocalListings::default() }.publish(&mut h.app, &ctx);
        crate::i18n::tr_format!("Only the first {count} subfolders were opened; expand the rest separately", count = super::MAX_LOCAL_EXPAND_DIRS)
    }

    /// The failed-save toast expired before a cap notice came: the notice is a toast of its own, and the save that
    /// lands keeps it. Before, the recovery still looked for the expired warning and replaced the notice with
    /// "Library saved"; the expansion, already told, never said it again.
    #[test]
    fn a_cap_told_after_the_save_warning_expired_stays_after_the_save() {
        let (mut h, store) = flaky_app(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        store.fail.store(true, std::sync::atomic::Ordering::SeqCst);
        let r = h.request(
            "engine.execute",
            serde_json::json!({"command": "album.create", "params": {"name": "Kept"}}),
            std::time::Duration::from_secs(20),
        );
        assert_eq!(r["ok"], false, "{r}");
        h.step();
        h.step();
        let now = h.app.tick_now();
        let warning = h.app.ui.toast.as_mut().expect("the failed save is told");
        assert!(warning.0.contains("not written to disk"), "{}", warning.0);
        warning.1 = now - 1.0; // its time is up
        let notice = cap_notice(&mut h, 1);
        assert_eq!(h.app.ui.toast.clone().map(|t| t.0).as_deref(), Some(notice.as_str()), "the notice is a toast of its own");
        let after = recover(&mut h, &store);
        assert!(after.contains(notice.as_str()) && after.contains(crate::i18n::tr("Library saved")), "the notice stays: {after}");
    }

    /// Edit In opened and stacked its copy but the library could not be saved; a cap notice joins that toast. The
    /// save that lands takes off only its error: "Library saved" and the notice stay. Before, Edit In's toast had no
    /// recovery entry, so the recovery replaced the notice with "Library saved".
    #[test]
    fn a_cap_joining_edit_ins_failed_save_toast_stays_after_the_save() {
        let dir = std::env::temp_dir().join(format!("lc-ui-local-edit-in-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let img = lightcraft_raster::Rgba8 { width: 32, height: 24, data: vec![[90, 120, 150, 255]; 32 * 24] };
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(dir.join("a.png"), png).unwrap();
        let services = crate::Services { png: None, open_with: Some(Box::new(|_: &str, _: &str| Ok(()))), ..Default::default() };
        let (mut h, store) = flaky_app(lightcraft_engine::Session::new().with_fs(), services);
        h.app.ui.settings.external_editor = "PhotoCraft".into();
        let t = std::time::Duration::from_secs(20);
        let r = h.request(
            "engine.execute",
            serde_json::json!({"command": "library.import", "params": {"paths": [dir.join("a.png").to_string_lossy()]}}),
            t,
        );
        assert_eq!(r["ok"], true, "{r}");
        let file = h.app.session.catalog.photos().find(|p| p.file_name == "a.png").expect("imported").id.0;
        store.fail.store(true, std::sync::atomic::Ordering::SeqCst);
        let r = h.request("engine.execute", serde_json::json!({"command": "photo.editInExternal", "params": {"ids": [file]}}), t);
        assert_eq!(r["ok"], true, "{r}");
        let unsaved = r["result"]["notSaved"].as_str().expect("the save's error").to_owned();
        assert!(r["result"]["notMade"].as_array().is_none_or(Vec::is_empty) && r["result"]["stacked"] != false, "only the save failed: {r}");
        h.step();
        let notice = cap_notice(&mut h, 1);
        let joined = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
        assert!(joined.contains(unsaved.as_str()) && joined.contains(notice.as_str()), "the notice joins: {joined}");
        let after = recover(&mut h, &store);
        assert!(!after.contains(unsaved.as_str()), "the save error is gone: {after}");
        assert!(after.contains(notice.as_str()) && after.contains(crate::i18n::tr("Library saved")), "the notice stays: {after}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Makes saves fail and runs a command whose save fails, so the warning is on screen. Returns the warning.
    fn fail_saves(h: &mut crate::headless::Headless, store: &crate::tests::unsaved::Flaky, name: &str) -> String {
        store.fail.store(true, std::sync::atomic::Ordering::SeqCst);
        let r =
            h.request("engine.execute", serde_json::json!({"command": "album.create", "params": {"name": name}}), std::time::Duration::from_secs(20));
        assert_eq!(r["ok"], false, "{r}");
        h.step();
        h.step();
        let warning = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
        assert!(warning.contains("not written to disk"), "the failed save is told: {warning}");
        warning
    }

    /// Seconds the toast on screen has left.
    fn toast_left(h: &crate::headless::Headless) -> f64 {
        h.app.ui.toast.as_ref().map_or(0.0, |t| t.1 - h.app.tick_now())
    }

    /// The save lands while its warning is still on screen and nothing joined it: "Library saved" is told as briefly
    /// as any confirmation. Before, it took over the warning's deadline and stayed up to six seconds.
    #[test]
    fn library_saved_after_a_plain_recovery_is_told_briefly() {
        let (mut h, store) = flaky_app(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        fail_saves(&mut h, &store, "Kept");
        assert!(toast_left(&h) > crate::TOAST_SECONDS, "the warning has longer than a confirmation left");
        let after = recover(&mut h, &store);
        assert_eq!(after, crate::i18n::tr("Library saved"));
        assert!(toast_left(&h) <= crate::TOAST_SECONDS, "told as briefly as a confirmation: {}", toast_left(&h));
    }

    /// A notice joined the save warning: once the save lands the notice stays as long as a notice, not only as long
    /// as the "Library saved" before it.
    #[test]
    fn a_notice_joined_to_the_save_warning_keeps_its_time_after_the_recovery() {
        let (mut h, store) = flaky_app(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        fail_saves(&mut h, &store, "Kept");
        let notice = cap_notice(&mut h, 1);
        let after = recover(&mut h, &store);
        assert!(after.contains(notice.as_str()) && after.contains(crate::i18n::tr("Library saved")), "the notice stays: {after}");
        // what the test itself took since the notice was told, never close to a whole second
        assert!(toast_left(&h) > crate::ERROR_TOAST_SECONDS - 1.0, "for as long as a notice: {}", toast_left(&h));
    }

    /// Edit In while saves already fail, and the save is all that went wrong: when it lands the toast reads "Library
    /// saved" as briefly as any confirmation. Before, it kept Edit In's error deadline, up to six seconds.
    #[test]
    fn library_saved_after_edit_ins_failed_save_is_told_briefly() {
        let dir = std::env::temp_dir().join(format!("lc-ui-local-edit-in-brief-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let img = lightcraft_raster::Rgba8 { width: 32, height: 24, data: vec![[90, 120, 150, 255]; 32 * 24] };
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(dir.join("a.png"), png).unwrap();
        let services = crate::Services { png: None, open_with: Some(Box::new(|_: &str, _: &str| Ok(()))), ..Default::default() };
        let (mut h, store) = flaky_app(lightcraft_engine::Session::new().with_fs(), services);
        h.app.ui.settings.external_editor = "PhotoCraft".into();
        let t = std::time::Duration::from_secs(20);
        let r = h.request(
            "engine.execute",
            serde_json::json!({"command": "library.import", "params": {"paths": [dir.join("a.png").to_string_lossy()]}}),
            t,
        );
        assert_eq!(r["ok"], true, "{r}");
        let file = h.app.session.catalog.photos().find(|p| p.file_name == "a.png").expect("imported").id.0;
        fail_saves(&mut h, &store, "Kept");
        let r = h.request("engine.execute", serde_json::json!({"command": "photo.editInExternal", "params": {"ids": [file]}}), t);
        assert_eq!(r["ok"], true, "{r}");
        let unsaved = r["result"]["notSaved"].as_str().expect("the save's error").to_owned();
        assert!(r["result"]["notMade"].as_array().is_none_or(Vec::is_empty) && r["result"]["stacked"] != false, "only the save failed: {r}");
        h.step();
        let shown = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
        assert!(shown.contains(unsaved.as_str()) && shown.contains("opened for editing"), "Edit In's toast is on screen: {shown}");
        assert!(toast_left(&h) > crate::TOAST_SECONDS, "an error toast, longer than a confirmation");
        let after = recover(&mut h, &store);
        assert_eq!(after, crate::i18n::tr("Library saved"));
        assert!(toast_left(&h) <= crate::TOAST_SECONDS, "told as briefly as a confirmation: {}", toast_left(&h));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// When a Local notice is told around a failed save, and what reaches the toast meanwhile.
    #[derive(Clone, Copy, Debug)]
    enum Told {
        /// before the app sees the save fail: the warning joins the notice
        BeforeTheFailure,
        /// while the save warning is up
        DuringTheFailure,
        /// after an earlier save landed, before saving fails again
        AfterARecovery,
        /// while saves fail; the save lands, then fails again before the notice expires
        BeforeASecondFailure,
    }

    #[derive(Clone, Copy, Debug)]
    enum Meanwhile {
        Nothing,
        /// a mask added past the photo's limit joins its sentence to the toast
        MaskLimitJoins,
        /// the person's own new toast replaces the one on screen
        OwnToast,
    }

    /// Every way a notice meets a failed save: it stays on screen through the warning and after the save lands,
    /// unless the person's own toast replaced it (as any toast is replaced). Before, a notice told just before the
    /// first failure was replaced by the warning, and a mask-limit sentence joining the toast left the save recovery
    /// looking for the old text, so it replaced the notice with "Library saved".
    #[test]
    fn a_notice_around_a_failed_save_stays_unless_replaced() {
        let img = lightcraft_raster::Rgba8 { width: 32, height: 24, data: vec![[90, 120, 150, 255]; 32 * 24] };
        let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
        let dir = std::env::temp_dir().join(format!("lc-ui-local-notice-table-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.png"), png).unwrap();
        let ctx = egui::Context::default();
        let saved = crate::i18n::tr("Library saved");
        let mut failures = Vec::new();
        for told in [Told::BeforeTheFailure, Told::DuringTheFailure, Told::AfterARecovery, Told::BeforeASecondFailure] {
            for meanwhile in [Meanwhile::Nothing, Meanwhile::MaskLimitJoins, Meanwhile::OwnToast] {
                let case = format!("{told:?} / {meanwhile:?}");
                let (mut h, store) = flaky_app(lightcraft_engine::Session::new().with_fs(), crate::Services { png: None, ..Default::default() });
                let r = h.request(
                    "engine.execute",
                    serde_json::json!({"command": "library.import", "params": {"paths": [dir.join("a.png").to_string_lossy()]}}),
                    std::time::Duration::from_secs(20),
                );
                assert_eq!(r["ok"], true, "{r}");
                let photo = h.app.session.catalog.photos().next().expect("imported").id;
                h.app.session.selection.active = Some(photo);
                let mut notice = String::new();
                let mut tell = |h: &mut crate::headless::Headless| {
                    notice = cap_notice(h, 1);
                    match meanwhile {
                        Meanwhile::Nothing => {}
                        Meanwhile::MaskLimitJoins => h.app.mask_limit_notice(None),
                        Meanwhile::OwnToast => h.app.toast(&ctx, "Exported 1 photo"),
                    }
                };
                match told {
                    Told::BeforeTheFailure => {
                        tell(&mut h);
                        fail_saves(&mut h, &store, "One");
                    }
                    Told::DuringTheFailure => {
                        fail_saves(&mut h, &store, "One");
                        tell(&mut h);
                    }
                    Told::AfterARecovery => {
                        fail_saves(&mut h, &store, "One");
                        recover(&mut h, &store);
                        tell(&mut h);
                        fail_saves(&mut h, &store, "Two");
                    }
                    Told::BeforeASecondFailure => {
                        fail_saves(&mut h, &store, "One");
                        tell(&mut h);
                        recover(&mut h, &store);
                        fail_saves(&mut h, &store, "Two");
                    }
                }
                let warning = h.app.ui.toast.clone().map(|t| t.0).unwrap_or_default();
                let after = recover(&mut h, &store);
                let left = toast_left(&h);
                let wrong = match meanwhile {
                    Meanwhile::OwnToast => (after != saved).then(|| format!("the person's own toast replaced the notice, as any toast: {after}")),
                    _ if !warning.contains(notice.as_str()) => Some(format!("the save warning keeps the notice: {warning}")),
                    _ if !after.starts_with(saved) || !after.contains(notice.as_str()) => Some(format!("the notice stays: {after}")),
                    _ if after.contains("not written to disk") => Some(format!("the save error is gone: {after}")),
                    _ if left <= crate::TOAST_SECONDS => Some(format!("still a notice's time: {left}")),
                    _ => None,
                };
                failures.extend(wrong.map(|w| format!("{case}: {w}")));
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// A Local notice says what to do next: it stays as long as an error toast, alone or joining a short toast.
    /// Before, it got the short confirmation time.
    #[test]
    fn a_local_notice_stays_long_enough_to_read() {
        let ctx = egui::Context::default();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        let left = |app: &crate::LightcraftApp| app.ui.toast.as_ref().map_or(0.0, |t| t.1 - app.tick_now());
        super::LocalListings { capped: [capped_row("/c", "/c", 1)].into(), ..super::LocalListings::default() }.publish(&mut app, &ctx);
        // what the test itself took since the toast was set, never close to a whole second
        let full = crate::ERROR_TOAST_SECONDS - 1.0;
        assert!(left(&app) > full, "a notice alone stays as long as an error toast: {}", left(&app));
        app.toast(&ctx, "Flag changed");
        super::LocalListings { capped: [capped_row("/c", "/c", 2)].into(), ..super::LocalListings::default() }.publish(&mut app, &ctx);
        assert!(left(&app) > full, "and so does one joining a confirmation: {}", left(&app));
    }

    /// A Local notice joining a colour-label toast is not drawn in that label's colours. Before, the joined toast
    /// kept the label, so the notice read as part of the label feedback.
    #[test]
    fn a_local_notice_joining_a_label_toast_drops_the_label_colours() {
        let ctx = egui::Context::default();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        let until = app.tick_now() + crate::TOAST_SECONDS;
        app.ui.toast = Some(("Label Red".to_owned(), until, Some(lightcraft_catalog::ColorLabel::Red)));
        super::LocalListings { capped: [capped_row("/c", "/c", 1)].into(), ..super::LocalListings::default() }.publish(&mut app, &ctx);
        let (text, _, label) = app.ui.toast.clone().unwrap_or_default();
        assert!(text.starts_with("Label Red") && text.len() > "Label Red".len(), "the notice joins: {text}");
        assert!(label.is_none(), "without the label's colours");
    }

    #[test]
    fn a_cap_in_the_next_draw_does_not_hide_a_listing_error_still_on_screen() {
        let ctx = egui::Context::default();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        let error = [("/a".to_owned(), "denied".to_owned())];
        super::LocalListings { errors: error.clone().into(), ..super::LocalListings::default() }.publish(&mut app, &ctx);
        let error_text = app.ui.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        assert!(!error_text.is_empty(), "the listing error is told");
        // the next draw: the same error (already told) and a newly capped expansion
        super::LocalListings { errors: error.into(), capped: [capped_row("/c", "/c", 1)].into(), ..super::LocalListings::default() }
            .publish(&mut app, &ctx);
        let text = app.ui.toast.take().map(|t| t.0).unwrap_or_default();
        assert!(text.contains(error_text.as_str()), "the error still on screen stays: {text}");
        assert!(text.len() > error_text.len(), "and the cap is told after it: {text}");
    }

    #[test]
    fn a_listing_error_and_a_capped_expansion_in_one_draw_are_both_told() {
        let ctx = egui::Context::default();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services { png: None, ..Default::default() });
        let only_error = super::LocalListings { errors: [("/a".to_owned(), "denied".to_owned())].into(), ..super::LocalListings::default() };
        only_error.publish(&mut app, &ctx);
        let error_text = app.ui.toast.take().map(|t| t.0).unwrap_or_default();
        let only_capped = super::LocalListings { capped: [capped_row("/c", "/c", 1)].into(), ..super::LocalListings::default() };
        only_capped.publish(&mut app, &ctx);
        let cap_text = app.ui.toast.take().map(|t| t.0).unwrap_or_default();
        assert!(!error_text.is_empty() && !cap_text.is_empty() && error_text != cap_text, "each condition alone is told");
        let both = super::LocalListings {
            errors: [("/b".to_owned(), "denied".to_owned())].into(),
            capped: [capped_row("/d", "/d", 1)].into(),
            ..super::LocalListings::default()
        };
        both.publish(&mut app, &ctx);
        let text = app.ui.toast.take().map(|t| t.0).unwrap_or_default();
        assert!(text.contains(error_text.as_str()), "the listing error is still told: {text}");
        let cap_core = cap_text.split(';').next().unwrap_or_default().trim().to_lowercase();
        assert!(text.to_lowercase().contains(&cap_core), "and so is the cap: {text}");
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
    fn expanding_other_local_trees_does_not_reset_a_live_expansion_budget() {
        use super::super::rows::{set_tree_open_at, tree_inside_at};
        let ctx = egui::Context::default();
        let mut admitted = super::LocalExpandAdmitted::with_limit(1);
        let root = egui::Id::unique("first-place");
        let first = root.with("first-child");
        set_tree_open_at(&ctx, root, true, true);
        let stamp = tree_inside_at(&ctx, root, None).unwrap();
        assert!(admitted.admit(stamp, first));

        for n in 0..64 {
            let place = egui::Id::unique(("other-place", n));
            set_tree_open_at(&ctx, place, true, true);
            assert!(admitted.admit(tree_inside_at(&ctx, place, None).unwrap(), place.with("child")));
        }
        assert!(!admitted.admit(stamp, root.with("new-child")), "the original budget is still exhausted");
        assert!(admitted.admit(stamp, first), "a previously opened child stays open");
    }

    #[test]
    fn only_drawn_admissions_make_inherited_ancestors_reachable() {
        use super::super::rows::set_tree_open_at;
        let ctx = egui::Context::default();
        // The renderer builds child paths with native separators on each platform.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy();
        let child = dir.path().join("child");
        let path = child.join("target");
        let child = child.to_string_lossy();
        let path = path.to_string_lossy();
        let root_key = super::open_key(&root, &root);
        let child_key = super::open_key(&root, &child);
        let mut admissions = super::LocalExpandAdmitted::with_limit(1);
        set_tree_open_at(&ctx, root_key, true, true);
        assert!(super::open_ancestors(&ctx, &root, &path, &admissions).is_none(), "an undrawn expansion cannot promise a child a slot");
        assert!(admissions.admit(super::super::rows::tree_inside_at(&ctx, root_key, None).unwrap(), child_key));
        assert!(super::open_ancestors(&ctx, &root, &path, &admissions).is_some(), "the renderer has admitted the child");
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
    fn a_plain_parent_close_preserves_the_hidden_expansions_admissions() {
        use super::super::rows::{set_tree_open_at, tree_inside_at};
        let ctx = egui::Context::default();
        let app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        let root = "/photos";
        let child = "/photos/child";
        let root_key = super::open_key(root, root);
        let child_key = super::open_key(root, child);
        let admitted = child_key.with("earlier-child");
        set_tree_open_at(&ctx, root_key, true, false);
        assert!(super::set_branch_open(&app, &ctx, root, child, true));
        let stamp = tree_inside_at(&ctx, child_key, None).unwrap();
        let mut admissions = super::LocalExpandAdmitted::with_limit(1);
        assert!(admissions.admit(stamp, admitted));
        ctx.data_mut(|d| d.insert_temp(super::local_expand_admitted_id(), admissions));

        set_tree_open_at(&ctx, root_key, false, false);
        assert!(!super::set_branch_open(&app, &ctx, root, child, true));
        let mut admissions = super::expansion_admissions(&ctx);
        let renewed = tree_inside_at(&ctx, child_key, None).unwrap();
        assert!(!admissions.admit(renewed, child_key.with("new-child")));
        assert!(admissions.admit(renewed, admitted));

        set_tree_open_at(&ctx, root_key, false, true);
        set_tree_open_at(&ctx, root_key, true, false);
        assert!(super::set_branch_open(&app, &ctx, root, child, true));
        let fresh = tree_inside_at(&ctx, child_key, None).unwrap();
        assert!(super::expansion_admissions(&ctx).admit(fresh, child_key.with("new-child")), "recursive collapse resets the admission budget");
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
        view.ctx.data_mut(|d| d.insert_temp(super::local_expand_admitted_id(), super::LocalExpandAdmitted::with_limit(3)));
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
                super::fs_cached_running(&ctx) + first.load(std::sync::atomic::Ordering::Acquire) + refresh.load(std::sync::atomic::Ordering::Acquire)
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
        let capped = |ctx: &egui::Context| super::listing_status(ctx)["capped"].as_array().cloned().unwrap_or_default();
        assert!(
            capped(&view_ctx).iter().any(|row| row["place"] == root_s.as_str() && row["path"] == root_s.as_str()),
            "the expansion that ran out of its folder budget is reported"
        );
        assert!(app.ui.toast.take().is_some(), "the person is told the expansion stopped at its cap");

        let deferred = root.join("a").join("grand").join("great");
        std::fs::create_dir_all(&deferred).unwrap();
        time += 3.0;
        let widgets = settle(&mut time, &mut app);
        assert!(has(&widgets, &root.join("a").join("grand")), "a's refreshed listing should show grand");
        assert!(has(&widgets, &root.join("c").join("leaf")), "completing a's listing must not revoke sibling c's expansion");
        assert!(!has(&widgets, &deferred), "the full budget leaves grand's children hidden");

        assert_eq!(super::listing_status(&view_ctx)["pending"], false);
        super::set_branch_open(&app, &view_ctx, &root_s, &root_s, true);
        assert_eq!(super::listing_status(&view_ctx)["pending"], true, "the previous draw cannot settle the new command");
        let widgets = settle(&mut time, &mut app);
        assert!(has(&widgets, &root.join("c").join("leaf")), "repeating Expand All keeps the admitted sibling open");
        assert!(
            !super::set_branch_open(&app, &view_ctx, &root_s, &deferred.to_string_lossy(), true),
            "expansion below the budget boundary is deferred"
        );
        assert!(
            super::set_branch_open(&app, &view_ctx, &root_s, &root.join("c").join("leaf").to_string_lossy(), true),
            "admitted ancestors are reachable"
        );

        // A manual ancestor is still a dependency of the accepted expansion beneath it.
        super::set_branch_open(&app, &view_ctx, &root_s, &root_s, false);
        super::super::rows::set_tree_open_at(&view_ctx, super::open_key(&root_s, &root_s), true, false);
        assert!(super::set_branch_open(&app, &view_ctx, &root_s, &root.join("c").to_string_lossy(), true));
        let widgets = settle(&mut time, &mut app);
        assert!(has(&widgets, &root.join("c").join("leaf")), "the ancestor need not be expanded recursively");
        assert!(capped(&view_ctx).is_empty(), "an expansion within its budget is not reported as capped");
        std::fs::remove_dir_all(&root).unwrap();
        time += 3.0;
        let widgets = settle(&mut time, &mut app);
        assert!(!has(&widgets, &root.join("c")), "an unreadable ancestor hides its descendants");
        assert!(super::listing_status(&view_ctx)["errors"][&root_s].is_string(), "report the ancestor error that hid the expansion");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_capped_expansion_names_its_place_when_places_overlap() {
        let dir = std::env::temp_dir().join(format!("lc-ui-expand-overlap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("Home");
        let pictures = home.join("Pictures");
        for rel in ["x", "y"] {
            std::fs::create_dir_all(pictures.join(rel)).unwrap();
        }
        let (home_s, pictures_s) = (home.to_string_lossy().to_string(), pictures.to_string_lossy().to_string());
        let places = vec![("Home".to_owned(), home_s.clone()), ("Pictures".to_owned(), pictures_s.clone())];
        let services = crate::Services { png: None, local_places: Some(places.clone()), ..Default::default() };
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), services);
        let mut view = crate::headless::HeadlessView::new();
        let now =
            super::LocalNow { places: super::LocalPlaces { places, owner: None, browse_root: None }, current: None, visit: 0, hidden: Vec::new() };
        // Pictures has two subfolders; an expansion may open one.
        view.ctx.data_mut(|d| d.insert_temp(super::local_expand_admitted_id(), super::LocalExpandAdmitted::with_limit(1)));
        let open =
            |place: &str, path: &str, recursive| super::super::rows::set_tree_open_at(&view.ctx, super::open_key(place, path), true, recursive);
        open(&home_s, &home_s, false);
        open(&home_s, &pictures_s, true);
        open(&pictures_s, &pictures_s, false);

        let view_ctx = view.ctx.clone();
        let mut time = 0.0;
        let (first, _) = super::RecursiveLane::FirstListing.slot(&view_ctx);
        let (refresh, _) = super::RecursiveLane::Refresh.slot(&view_ctx);
        let pending = || {
            super::fs_cached_running(&view_ctx)
                + first.load(std::sync::atomic::Ordering::Acquire)
                + refresh.load(std::sync::atomic::Ordering::Acquire)
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut prev: Option<Vec<String>> = None;
        loop {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for folder listing");
            time += 0.016;
            let raw = crate::headless::HeadlessView::raw_input(egui::vec2(300.0, 600.0), 1.0, time, vec![]);
            view.run(raw, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| super::local_rows(&mut app, ui, &now));
            });
            let ids: Vec<String> = crate::widgets::take_registry(&view.ctx).into_iter().map(|(id, _)| id).collect();
            if pending() == 0 {
                if prev.as_ref() == Some(&ids) {
                    break;
                }
                prev = Some(ids);
            } else {
                prev = None;
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }

        let capped = super::listing_status(&view_ctx)["capped"].clone();
        assert_eq!(
            capped,
            serde_json::json!([{"place": home_s, "path": pictures_s}]),
            "only Pictures under Home was capped, not the Pictures place showing the same folder"
        );
        assert!(app.ui.toast.take().is_some(), "the person is told the expansion stopped at its cap");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Each expansion has a budget of its own, and a row the person collapsed before the expansion reached it uses none:
    /// a later place still opens after a large expansion used all of its own, and the folders after that collapsed row
    /// get its slot. A row the expansion already opened keeps its slot when collapsed later (not covered here).
    #[test]
    fn a_later_place_and_the_folders_after_a_row_collapsed_before_the_expansion_keep_their_budget() {
        let dir = std::env::temp_dir().join(format!("lc-ui-expand-budget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (big, later) = (dir.join("Big"), dir.join("Later"));
        for rel in ["a/leaf", "b/leaf", "c/leaf", "d/leaf"] {
            std::fs::create_dir_all(big.join(rel)).unwrap();
        }
        std::fs::create_dir_all(later.join("z").join("leaf")).unwrap();
        let (big_s, later_s) = (big.to_string_lossy().to_string(), later.to_string_lossy().to_string());
        let places = vec![("Big".to_owned(), big_s.clone()), ("Later".to_owned(), later_s.clone())];
        let services = crate::Services { png: None, local_places: Some(places.clone()), ..Default::default() };
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), services);
        let mut view = crate::headless::HeadlessView::new();
        let now =
            super::LocalNow { places: super::LocalPlaces { places, owner: None, browse_root: None }, current: None, visit: 0, hidden: Vec::new() };
        // Big's expansion has three slots: b, c and d, listed together, once the collapsed a takes none; their leaves are
        // past the cap.
        view.ctx.data_mut(|d| d.insert_temp(super::local_expand_admitted_id(), super::LocalExpandAdmitted::with_limit(3)));
        let open = |place: &str, path: &std::path::Path, recursive| {
            super::super::rows::set_tree_open_at(&view.ctx, super::open_key(place, &path.to_string_lossy()), true, recursive);
        };
        open(&big_s, &big, true);
        open(&later_s, &later, true);
        super::super::rows::set_tree_open_at(&view.ctx, super::open_key(&big_s, &big.join("a").to_string_lossy()), false, false);

        let view_ctx = view.ctx.clone();
        let mut time = 0.0;
        let (first, _) = super::RecursiveLane::FirstListing.slot(&view_ctx);
        let (refresh, _) = super::RecursiveLane::Refresh.slot(&view_ctx);
        let pending = || {
            super::fs_cached_running(&view_ctx)
                + first.load(std::sync::atomic::Ordering::Acquire)
                + refresh.load(std::sync::atomic::Ordering::Acquire)
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut prev: Option<Vec<String>> = None;
        let ids = loop {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for folder listing");
            time += 0.016;
            let raw = crate::headless::HeadlessView::raw_input(egui::vec2(300.0, 600.0), 1.0, time, vec![]);
            view.run(raw, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| super::local_rows(&mut app, ui, &now));
            });
            let ids: Vec<String> = crate::widgets::take_registry(&view.ctx).into_iter().map(|(id, _)| id).collect();
            if pending() == 0 {
                if prev.as_ref() == Some(&ids) {
                    break ids;
                }
                prev = Some(ids);
            } else {
                prev = None;
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        let has = |p: std::path::PathBuf| ids.iter().any(|id| id == &format!("source:local:{}", p.to_string_lossy()));
        assert!(!has(big.join("a").join("leaf")), "the collapsed row stays collapsed");
        assert!(has(big.join("b").join("leaf")) && has(big.join("c").join("leaf")), "b and c open: {ids:?}");
        assert!(has(big.join("d").join("leaf")), "the collapsed row left its slot to d: {ids:?}");
        assert!(has(later.join("z").join("leaf")), "the later place opens with a budget of its own: {ids:?}");
        let capped = super::listing_status(&view_ctx)["capped"].clone();
        assert_eq!(capped, serde_json::json!([{"place": big_s, "path": big_s}]), "only Big's expansion reached its cap");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
