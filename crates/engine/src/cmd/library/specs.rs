use super::filters::{covers_other_disks, merge_rules, moved_loop_in, smart_loop_in, view_rules};
use super::gps::parse_gps;
use super::import::{import_batch_done, import_finished, import_params, list_auto_import_folder, missing_date, organization};
use super::selection::{
    album_param, album_targets, album_targets_or_err, change_flag, change_rating, cull, custom_album, flip, for_targets, has_library,
    in_custom_album, mark_deleted, mark_deleted_with, move_before, move_step, opt_album_param, order_ids, rotate, row_step, select_after_deletion,
    select_by, set_custom_order, shown_order, step, strs,
};
use super::{
    Album, AlbumId, ColorLabel, CommandSpec, CopyrightStatus, Filter, Flag, GroupBy, LibrarySource, Op, PhotoId, Result, Selection, Session, Sort,
    SortKey, Value, always, bad, bool_or, cmd, has_active, has_library_selection, has_selection, json, ok, str_param,
};

/// Seeds stay exactly representable as a JSON double, so web and agent clients read back what they wrote.
const MAX_SEED: u64 = 1 << 53;

/// `seed` as an integer in `0..2^53`, or `default` when absent or null; anything else is an error.
fn seed_param(p: &Value, cmd: &str, default: u64) -> Result<u64> {
    match p.get("seed") {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v.as_u64().filter(|n| *n < MAX_SEED).ok_or_else(|| bad(cmd, "seed must be an integer from 0 to 2^53 - 1")),
    }
}

/// The seed after `prev` at time `now`: a mix of `prev` and the clock text, so repeated reshuffles
/// within one clock tick still differ (barring a 2^-53 collision). Kept below 2^53 so JSON
/// clients that read numbers as doubles (web, MCP agents) get the same seed back.
fn next_seed(prev: u64, now: &str) -> u64 {
    let t = now.bytes().fold(0u64, |h, b| lightcraft_catalog::mix64(h ^ u64::from(b)));
    (lightcraft_catalog::mix64(prev.wrapping_add(1)) ^ t) & (MAX_SEED - 1)
}

/// `album.move` for several albums and folders (`ids`) at once: everything is checked first, then
/// they move as one undo step.
fn move_albums(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "album.move";
    let ids = album_ids(p.get("ids").unwrap_or(&Value::Null), C)?;
    if ids.is_empty() {
        return Err(bad(C, "`ids` names no album"));
    }
    if let Some(gone) = ids.iter().find(|a| s.catalog.album(**a).is_none()) {
        return Err(bad(C, format!("no such album {}", gone.0)));
    }
    let parent = opt_album_param(p, "parent", C)?;
    if let Some(folder) = parent
        && !s.catalog.album(folder).is_some_and(|a| a.folder)
    {
        return Err(bad(C, format!("album {} is not a folder of albums", folder.0)));
    }
    // where `parent` sits: itself and the folders above it (a ring, in a damaged library, ends the walk)
    let mut above: Vec<AlbumId> = Vec::new();
    let mut cur = parent;
    while let Some(c) = cur.filter(|c| !above.contains(c)) {
        above.push(c);
        cur = s.catalog.album(c).and_then(|a| a.parent);
    }
    // of a folder and what is inside it, the folder moves
    let inside_another = |id: AlbumId| {
        let mut seen: Vec<AlbumId> = Vec::new();
        let mut cur = s.catalog.album(id).and_then(|a| a.parent);
        while let Some(c) = cur.filter(|c| !seen.contains(c)) {
            if ids.contains(&c) {
                return true;
            }
            seen.push(c);
            cur = s.catalog.album(c).and_then(|a| a.parent);
        }
        false
    };
    let moving: Vec<AlbumId> = ids.iter().copied().filter(|id| !inside_another(*id)).collect();
    for id in &moving {
        let name = s.catalog.album(*id).map(|a| a.name.clone()).unwrap_or_default();
        if above.contains(id) {
            return Err(bad(C, format!("“{name}” can't go inside itself")));
        }
        // a smart album that moves (or one inside a folder that does) must not include itself there
        if let Some(why) = moved_loop_in(&s.catalog, *id, parent) {
            return Err(bad(C, why));
        }
    }
    let ops: Vec<Op> = moving.iter().map(|id| Op::MoveAlbum { id: *id, parent }).collect();
    let label = if moving.len() == 1 { "Move Album".to_string() } else { format!("Move {} Albums", moving.len()) };
    s.commit(&label, Op::Batch { ops })?;
    Ok(json!({"moved": moving.len()}))
}

/// How many albums or folders one call may name: far more than a person
/// chooses in a sidebar, and a bound on what one call can make the engine check.
pub(crate) const MAX_SOURCES: usize = 1000;

/// A command's `ids`: album ids, each once (named twice, the last naming counts).
fn album_ids(v: &Value, c: &str) -> Result<Vec<AlbumId>> {
    let list = v.as_array().ok_or_else(|| bad(c, "`ids` must be a list of album ids"))?;
    if list.len() > MAX_SOURCES {
        return Err(bad(c, format!("`ids` names more than {MAX_SOURCES} albums")));
    }
    let mut out: Vec<AlbumId> = Vec::new();
    for x in list {
        let id = AlbumId(x.as_u64().ok_or_else(|| bad(c, format!("`ids` must be a list of album ids, not {x}")))?);
        out.retain(|o| *o != id);
        out.push(id);
    }
    Ok(out)
}

/// A command's `paths`: folder paths, each folder once (named twice, the last counts).
fn folder_paths(v: &Value, c: &str) -> Result<Vec<String>> {
    let list = v.as_array().ok_or_else(|| bad(c, "`paths` must be a list of folder paths"))?;
    if list.len() > MAX_SOURCES {
        return Err(bad(c, format!("`paths` names more than {MAX_SOURCES} folders")));
    }
    let mut out: Vec<String> = Vec::new();
    for x in list {
        let path = x.as_str().ok_or_else(|| bad(c, format!("`paths` must be a list of folder paths, not {x}")))?;
        let key = lightcraft_catalog::query::folder_key(path);
        out.retain(|o| lightcraft_catalog::query::folder_key(o) != key);
        out.push(path.to_string());
    }
    Ok(out)
}

/// Compare source spellings without opening files or waiting on offline volumes. Path equality
/// handles separators and interior dots. Resolve relative paths and parent components as the
/// browser does before its worker checks links. This is a count of paths, not file identities.
#[cfg(any(test, not(target_arch = "wasm32")))]
fn source_path_key(path: &str, fold: bool) -> std::borrow::Cow<'_, std::path::Path> {
    use std::{borrow::Cow, path::Path};
    let mut key = Cow::Borrowed(Path::new(path));
    if (key.is_relative() || path.contains(".."))
        && let Ok(absolute) = crate::import::browse_spelling(&key)
    {
        key = Cow::Owned(absolute);
    }
    // On Windows and macOS undercount on case-sensitive volumes rather than suggest a
    // surviving source is unused. Use the same Unicode equivalences as export.
    if fold && let Some(name) = key.to_str() {
        let folded = if name.is_ascii() { name.to_ascii_uppercase() } else { crate::export::fold_key(name) };
        return Cow::Owned(folded.into());
    }
    key
}

#[test]
fn source_keys_respect_case_and_unicode_policy() {
    let a = "/photos/Café.NEF";
    let b = "/photos/cafe\u{301}.nef";
    assert_eq!(source_path_key(a, true), source_path_key(b, true));
    assert_ne!(source_path_key(a, false), source_path_key(b, false));
    assert_ne!(source_path_key(a, true), source_path_key("/other/Café.NEF", true));
}

/// The photos in Recently Deleted and the recorded spellings of the distinct source paths the library
/// will stop using, sorted. The confirmation and the command must list the same paths.
pub fn recently_deleted_files(catalog: &lightcraft_catalog::Catalog) -> (Vec<PhotoId>, Vec<String>) {
    let mut ids = Vec::new();
    let mut files = std::collections::HashMap::new();
    // Browser storage uses opaque keys, not native paths.
    #[cfg(target_arch = "wasm32")]
    let key = String::as_str;
    #[cfg(not(target_arch = "wasm32"))]
    fn key(path: &str) -> std::borrow::Cow<'_, std::path::Path> {
        source_path_key(path, cfg!(any(windows, target_os = "macos")))
    }
    for p in catalog.photos().filter(|p| p.deleted) {
        ids.push(p.id);
        if let lightcraft_catalog::Source::File { path } = &p.source {
            files.entry(key(path)).or_insert(path.as_str());
        }
    }
    // A surviving original, virtual copy or independently imported record can
    // still need a file. Compare recorded paths even for offline photos. Keep
    // only trash candidates in memory, regardless of the size of the library.
    if !files.is_empty() {
        for p in catalog.photos().filter(|p| !p.deleted) {
            if let lightcraft_catalog::Source::File { path } = &p.source {
                files.remove(&key(path));
                if files.is_empty() {
                    break;
                }
            }
        }
    }
    let mut paths: Vec<String> = files.into_values().map(str::to_owned).collect();
    paths.sort_unstable();
    (ids, paths)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        // ---- view source / filter / sort
        cmd!(
            "library.source",
            "Show Source",
            [],
            None,
            "{kind: all|recentlyAdded|album|recentlyDeleted|picks|missing|libraryFolder, id?: albumId (an album, a smart album, or a folder of albums: the photos of every album inside it, each once), path?: a path from library.folders (for libraryFolder)}",
            always,
            |s, p| {
                let kind = str_param(p, "kind").unwrap_or("all");
                s.source = match kind {
                    "all" => LibrarySource::All,
                    "recentlyAdded" => LibrarySource::RecentlyAdded,
                    "recentlyDeleted" => LibrarySource::RecentlyDeleted,
                    "picks" => LibrarySource::Picks,
                    "missing" => LibrarySource::Missing,
                    "album" => {
                        let a = album_param(p, "id", "library.source")?;
                        // a folder of albums is a source too: what the albums inside it hold
                        if s.catalog.album(a).is_none() {
                            return Err(bad("library.source", "no such album"));
                        }
                        // one album at a time: `to_filter` makes the album shown replace the filter's, and the
                        // filter bar has no album chip, so a left-over one would narrow the next source unseen
                        s.filter.album = None;
                        LibrarySource::Album(a)
                    }
                    "libraryFolder" => {
                        let path = str_param(p, "path").filter(|d| !d.trim().is_empty() && !lightcraft_catalog::query::folder_key(d).is_empty());
                        let path = path.ok_or_else(|| bad("library.source", "libraryFolder needs the `path` of a folder from library.folders"))?;
                        if lightcraft_catalog::folders::is_startup_disk(path) {
                            return Err(bad("library.source", "the startup disk's path covers every disk: choose a folder in it"));
                        }
                        let f = Filter { library_folder: Some(path.to_string()), ..Default::default() };
                        let ids = s.catalog.query(&f, &Sort::default());
                        if ids.is_empty() && !s.catalog.holds_made_folder(path) {
                            return Err(bad("library.source", format!("{path}: no photo in the library was imported from it")));
                        }
                        if covers_other_disks(s, path, &ids) {
                            return Err(bad("library.source", format!("{path} holds other disks as well: choose a disk or a folder on one")));
                        }
                        s.library_folder = Some(path.to_string());
                        // one folder at a time: a folder filter left over would be ignored
                        s.filter.library_folder = None;
                        LibrarySource::LibraryFolder
                    }
                    other => return Err(bad("library.source", format!("unknown source `{other}`"))),
                };
                s.keep_active_in_view();
                Ok(json!({"count": s.visible().len()}))
            }
        ),
        cmd!(
            "library.filter",
            "Filter",
            [],
            None,
            "partial Filter: {text?: search (keyword:Travel includes a keyword and all descendants, -keyword:Travel excludes them, kw: and -kw: are shorter forms, quote names with spaces), rating?, ratingOp?: atLeast|exactly|atMost, flag?: pick|reject|none|null, flags?: [pick|reject|none] (any of them; [] = no constraint), label?, labels?: [red|yellow|green|blue|purple] (any of them; [] = no constraint), unlabeled?: bool (the photos without a label, one more choice of `labels`), kind?: image|raw|video|null (replaces a previous JPEG choice), jpegOnly?: bool (true alone replaces the previous kind, incompatible with raw, video or merged; true alone also clears a previous merged choice), merged?: hdr|panorama|hdrPanorama|any (replaces a previous JPEG choice), edited?, virtualCopy?: bool (true: only virtual copies, false: only originals), date?, libraryFolder?: a path from library.folders, keyword?, person?, camera?, filmStock?, filmCamera?, filmLens? (case-insensitive substrings of the film notes), missing?: gps|keywords|title|caption|camera|lens|creator|copyright|rating|flag|label|null}",
            always,
            |s, p| {
                let mut f = crate::cmd::filters::command_filter("library.filter", p, Some(&s.filter))?;
                // The kind picker and automation share one choice. Leave both
                // fields alone when updating unrelated filters such as rating.
                // The same picker also owns the merged choice (HDR, Panoramas): JPEG and a merged
                // result exclude each other, so the one set by this call replaces the other.
                let sets_jpeg = p.get("jpegOnly").is_some();
                let sets_merged = p.get("merged").is_some_and(|m| !m.is_null());
                if sets_jpeg && sets_merged && f.jpeg_only {
                    return Err(bad("library.filter", "JPEG photos cannot be merged HDR or panorama results"));
                }
                match (p.get("kind"), p.get("jpegOnly")) {
                    (Some(_), None) => f.jpeg_only = false,
                    (None, Some(_)) if f.jpeg_only => f.kind = None,
                    (Some(_), Some(_)) if f.jpeg_only && f.kind.is_some_and(|k| k != lightcraft_catalog::MediaKind::Image) => {
                        return Err(bad("library.filter", "JPEG photos cannot be raw files or videos"));
                    }
                    _ => {}
                }
                if sets_merged && !sets_jpeg {
                    f.jpeg_only = false;
                } else if sets_jpeg && f.jpeg_only {
                    f.merged = None;
                }
                // a blank folder is no folder: no hidden "filters active" state
                f.library_folder = f.library_folder.filter(|d| !d.trim().is_empty());
                if f.library_folder.is_some() && s.source == LibrarySource::LibraryFolder {
                    return Err(bad("library.filter", "a folder is already shown (library.source): show another source first"));
                }
                // checked like a smart album's rules when this call sets them: an unknown field or a value
                // that can't match is an error, not an empty grid. Rules that stopped checking since
                // (their album was deleted) don't block other filter changes.
                let sets_rules = p.get("ruleSet").is_some_and(|r| !r.is_null());
                if let Some(problems) = f.rule_set.as_ref().filter(|_| sets_rules).map(|rs| rs.check(&s.catalog)).filter(|p| !p.is_empty()) {
                    return Err(bad("library.filter", problems.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")));
                }
                // an album this call names is one the library has (one named before and since
                // deleted is let go of, `Session::reconcile_view`)
                if p.get("album").is_some_and(|a| !a.is_null()) && f.album.is_some_and(|a| s.catalog.album(a).is_none()) {
                    return Err(bad("library.filter", "no such album"));
                }
                s.filter = f;
                s.shelved_filter = None;
                Ok(json!({"count": s.visible().len()}))
            }
        ),
        cmd!(
            query "library.folders",
            "Library Folders",
            [],
            None,
            "{} → [{name, path, count, own, volume, selectable, label?, children}] the disks and the folders the library's photos were imported from (and the folders made with folder.create, empty), with photo counts (subfolders included in `count`); show one with library.source {kind: libraryFolder, path} (rows with selectable false only open)",
            always,
            |s, _| Ok(serde_json::to_value(s.catalog.folder_tree()).unwrap_or_default())
        ),
        cmd!(
            "library.removeFolder",
            "Remove Folder from Library",
            [],
            None,
            "{path, disk?: bool} — move the library photos imported from this folder (and the folders inside it) to Recently Deleted, and take a folder made with folder.create (empty or not) off the list (`removed` may be 0); one undo step, no file is touched. A whole disk or share (`/Volumes/nas`, `C:\\`, `\\\\srv\\share`) goes only with `disk: true`, the startup disk never → {removed}. Several at once: {paths: [path]}, still one undo step; one that can't be removed refuses the whole call",
            always,
            |s, p| {
                const C: &str = "library.removeFolder";
                let several = p.get("paths").is_some_and(|v| !v.is_null());
                let paths = match p.get("paths") {
                    Some(v) if several => folder_paths(v, C)?,
                    _ => vec![str_param(p, "path").filter(|d| !d.trim().is_empty()).ok_or_else(|| bad(C, "missing `path`"))?.to_string()],
                };
                if paths.is_empty() {
                    return Err(bad(C, "`paths` names no folder"));
                }
                // every folder is checked before a photo leaves; a photo in two of them leaves once
                let mut ids: Vec<PhotoId> = Vec::new();
                let mut seen = std::collections::HashSet::new();
                // a folder made through LightCraft leaves the list too (undo brings the row back), once
                let mut unmade = Vec::new();
                let mut unmade_seen = std::collections::HashSet::new();
                for path in &paths {
                    let path = path.as_str();
                    if path.trim().is_empty() || lightcraft_catalog::query::folder_key(path).is_empty() {
                        return Err(bad(C, format!("{path}: not a folder")));
                    }
                    if lightcraft_catalog::folders::is_startup_disk(path) {
                        return Err(bad(C, "choose a folder, not the whole startup disk"));
                    }
                    if lightcraft_catalog::folders::is_disk_root(path) && !bool_or(p, "disk", false) {
                        return Err(bad(C, format!("{path} is a whole disk or share: pass `disk: true` to remove everything on it")));
                    }
                    let f = Filter { library_folder: Some(path.to_string()), ..Default::default() };
                    let found = s.catalog.query(&f, &Sort::default());
                    let made = s.catalog.folders_unmade_ops(path, bool_or(p, "disk", false));
                    if found.is_empty() && made.is_empty() {
                        return Err(bad(C, format!("{path}: no photo in the library was imported from it")));
                    }
                    if covers_other_disks(s, path, &found) && !bool_or(p, "disk", false) {
                        return Err(bad(C, format!("{path} holds whole disks: pass `disk: true` to remove everything on them")));
                    }
                    ids.extend(found.into_iter().filter(|id| seen.insert(*id)));
                    unmade.extend(made.into_iter().filter(|op| match op {
                        Op::SetFolderRecord { folder, .. } => unmade_seen.insert(folder.clone()),
                        _ => true,
                    }));
                }
                let label =
                    if paths.len() == 1 { "Remove Folder from Library".to_string() } else { format!("Remove {} Folders from Library", paths.len()) };
                mark_deleted_with(s, &ids, unmade, &label)?;
                let within = |c: &str| paths.iter().any(|path| lightcraft_catalog::query::folder_within(c, path));
                let filter_changed = s.filter.library_folder.as_deref().is_some_and(within);
                if filter_changed {
                    s.filter.library_folder = None;
                }
                // a filter put aside by Enable Filters must not bring the removed folder back
                if let Some(f) = s.shelved_filter.as_mut()
                    && f.library_folder.as_deref().is_some_and(within)
                {
                    f.library_folder = None;
                }
                if s.shelved_filter.as_ref() == Some(&Filter::default()) {
                    s.shelved_filter = None;
                }
                // the folder being shown is gone: back to everything, as for a deleted album (a folder left again
                // stays remembered in `library_folder` and is forgotten, but it was not the view)
                let source_before = s.source;
                if s.library_folder.as_deref().is_some_and(within) {
                    s.library_folder = None;
                    if s.source == LibrarySource::LibraryFolder {
                        s.source = LibrarySource::All;
                    }
                }
                // (also drops a shown folder that is no longer listed: it held only the folder just removed)
                let vis = s.visible_cloned();
                // photos went to Recently Deleted or the grid shows something else now: select afresh; an empty made
                // folder that no view showed leaves the selection alone
                if !ids.is_empty() || filter_changed || s.source != source_before {
                    s.selection = vis.first().map(|f| Selection::single(*f)).unwrap_or_default();
                }
                Ok(json!({"removed": ids.len()}))
            }
        ),
        cmd!(
            "folder.label",
            "Set Folder Color Label",
            [],
            None,
            "{path, label: red|yellow|green|blue|purple|none} — give a folder of the library (one its photos were imported from, or one made with folder.create; see library.folders) a colour label, or take it off (also once its photos are gone); one undo step. The label follows the folder when it is renamed or moved with folder.rename / folder.move → {path, label}. Several at once: {paths: [path], label}, as one undo step",
            always,
            |s, p| {
                const C: &str = "folder.label";
                let several = p.get("paths").is_some_and(|v| !v.is_null());
                let paths = match p.get("paths") {
                    Some(v) if several => folder_paths(v, C)?,
                    _ => vec![str_param(p, "path").filter(|d| !d.trim().is_empty()).ok_or_else(|| bad(C, "missing `path`"))?.to_string()],
                };
                if paths.is_empty() {
                    return Err(bad(C, "`paths` names no folder"));
                }
                let label = match str_param(p, "label").ok_or_else(|| bad(C, "missing `label` (red|yellow|green|blue|purple|none)"))? {
                    "none" => None,
                    x => Some(ColorLabel::parse(x).ok_or_else(|| bad(C, format!("unknown label {x:?}")))?),
                };
                let mut ops = Vec::new();
                for path in &paths {
                    if path.trim().is_empty() {
                        return Err(bad(C, "missing `path`"));
                    }
                    // taking a label off always works, also once the folder's photos are gone
                    let f = Filter { library_folder: Some(path.clone()), ..Default::default() };
                    if label.is_some() && !s.catalog.holds_made_folder(path) && s.catalog.query(&f, &Sort::default()).is_empty() {
                        return Err(bad(C, format!("{path}: no photo in the library was imported from it")));
                    }
                    if label.is_some() || s.catalog.folder_record(path).is_some() {
                        ops.push(s.catalog.folder_label_op(path, label));
                    }
                }
                let name = if label.is_some() { "Set Folder Color Label" } else { "Remove Folder Color Label" };
                match (ops.len(), ops.pop()) {
                    (0, _) | (_, None) => {}
                    (1, Some(op)) => s.commit(name, op)?,
                    (_, Some(last)) => {
                        ops.push(last);
                        s.commit(name, Op::Batch { ops })?
                    }
                }
                if several { Ok(json!({"paths": paths, "label": label})) } else { Ok(json!({"path": paths.first(), "label": label})) }
            }
        ),
        cmd!("library.clearFilter", "Clear Filters", ["View"], None, "{}", always, |s, _| {
            s.filter = Default::default();
            s.shelved_filter = None;
            Ok(json!({"count": s.visible().len()}))
        }),
        // Classic: Library > Enable Filters (Cmd+L) switches the filter off and on again as it was
        cmd!(
            "library.toggleFilters",
            "Enable Filters",
            ["View"],
            Some("Cmd+L"),
            "{} — with a filter set, puts it aside and shows everything; with one put aside, brings it back as it was (stars, flag, text… together). Setting or clearing a filter while it is off forgets the one put aside → {enabled, count}",
            always,
            |s, _| {
                if s.filter != Filter::default() {
                    s.shelved_filter = Some(std::mem::take(&mut s.filter));
                } else if let Some(mut f) = s.shelved_filter.take() {
                    // one folder at a time: the folder shown now wins over the one the filter had
                    if s.source == LibrarySource::LibraryFolder {
                        f.library_folder = None;
                    }
                    s.filter = f;
                }
                Ok(json!({"enabled": s.shelved_filter.is_none(), "count": s.visible().len()}))
            }
        ),
        cmd!(
            "library.sort",
            "Sort",
            ["View", "Sort"],
            None,
            "{key?: captureDate|importDate|editDate|fileName|rating|flag|fileSize|random|custom (Custom Order: a regular album's order set by hand)|deleteDate (when photos moved to Recently Deleted; only there, where it is the default, newest first, and where the key and direction chosen are kept apart from the library's; the date grouping is shared), ascending?: bool (flag: descending puts picks first, then unflagged, then rejected), group?: auto|none|day|month|year, seed?: u64 (the shuffle `random` gives)}",
            always,
            |s, p| {
                let current = s.chosen_sort();
                let key: SortKey = match p.get("key") {
                    Some(k) => serde_json::from_value(k.clone()).map_err(|e| bad("library.sort", e.to_string()))?,
                    None => current.key,
                };
                if key == SortKey::DeleteDate && p.get("key").is_some() && s.source != LibrarySource::RecentlyDeleted {
                    return Err(bad("library.sort", "Date Deleted sorts Recently Deleted: open it first"));
                }
                let group = match str_param(p, "group") {
                    Some(g) => GroupBy::parse(g).ok_or_else(|| bad("library.sort", "group must be auto|none|day|month|year"))?,
                    None => current.group,
                };
                let mut seed = seed_param(p, "library.sort", current.seed)?;
                let explicit = p.get("seed").is_some_and(|v| !v.is_null());
                let mut ascending = bool_or(p, "ascending", current.ascending);
                // asked for by name, Custom Order needs a regular album shown, whatever the sort was
                // (a direction change alone keeps a Custom Order left over from an album, as capture date)
                if key == SortKey::Custom && p.get("key").is_some() {
                    let Some(a) = custom_album(s) else {
                        return Err(bad("library.sort", "Custom Order sorts a regular album: open one first"));
                    };
                    if s.sort.key != SortKey::Custom {
                        // no order of its own yet: it starts from what is shown now
                        // (nothing to save when that is the order it has anyway, an empty album too)
                        if s.catalog.album(a).is_some_and(|al| al.photo_order.is_empty()) {
                            let order = shown_order(s, a);
                            if order != s.catalog.album_photo_order(a) {
                                s.commit("Custom Order", Op::SetAlbumPhotoOrder { id: a, order })?;
                            }
                        }
                        ascending = bool_or(p, "ascending", true);
                    }
                }
                if key == SortKey::Random && current.key != SortKey::Random && !explicit {
                    // switching to Random is a fresh shuffle, not whatever seed was left behind
                    seed = next_seed(seed, &(s.clock)());
                }
                s.choose_sort(Sort { key, ascending, group, seed });
                ok()
            }
        ),
        cmd!(
            "library.refresh",
            "Refresh View",
            ["View", "Sort"],
            None,
            "{} — show what matches now: a view that holds its photos (`library.holdView`) lets go of the ones that stopped matching a smart album's rules, Picks or the filter bar since it was opened, sorted or last refreshed",
            always,
            |s, _| {
                s.refresh_view();
                ok()
            }
        ),
        cmd!(
            "library.holdView",
            "Hold View Until Refreshed",
            ["View", "Sort"],
            None,
            "{on?: bool (toggles when omitted)} → {hold} — when on, an edit that makes a photo stop matching the view (a keyword given in a smart album of photos without keywords, a flag taken off in Picks, a rating under the filter bar's) keeps it in the view until `library.refresh`, Reshuffle, or another source, filter or sort; photos that start matching still appear at once, and deleting a photo or taking it out of the album or folder shown still takes it out of the view. Changing a smart album's rules is another view too. Off (the default): the view follows every edit. Kept with the library's preferences; asking for the state it already has changes nothing",
            always,
            |s, p| {
                let on = match p.get("on") {
                    None | Some(Value::Null) => !s.hold_view,
                    Some(Value::Bool(on)) => *on,
                    Some(_) => return Err(bad("library.holdView", "on must be true or false")),
                };
                if on != s.hold_view {
                    let was = s.hold_view;
                    s.hold_view = on;
                    // not kept: not changed either, so asking again does what was asked
                    s.save_prefs_or_undo(|s| s.hold_view = was)?;
                    s.refresh_view();
                }
                Ok(json!({"hold": s.hold_view}))
            }
        ),
        cmd!(
            "library.shuffle",
            "Reshuffle",
            ["View", "Sort"],
            None,
            "{seed?: 0..2^53-1} — sort at random; without `seed` a new shuffle each time",
            always,
            |s, p| {
                let current = s.chosen_sort();
                let seed = match seed_param(p, "library.shuffle", current.seed)? {
                    given if p.get("seed").is_some_and(|v| !v.is_null()) => given,
                    // derived from the previous seed and the session clock: reproducible under a test
                    // clock, and no RNG needed
                    prev => next_seed(prev, &(s.clock)()),
                };
                s.choose_sort(Sort { key: SortKey::Random, seed, ..current });
                ok()
            }
        ),
        cmd!(
            query "library.groups",
            "Date Groups",
            [],
            None,
            "{by?: auto|day|month|year (default: the sort's grouping; auto = days, with neighbouring days of one or two photos folded under their month)} → [{key, label, start, count}] date headers of the grid (Recently Added groups by import date, Recently Deleted has none); key is a day, a month, a year or, for a fold of part of a month, an interval like 2026-09-01/2026-09-18",
            always,
            |s, p| {
                let by = match str_param(p, "by") {
                    Some(g) => GroupBy::parse(g).ok_or_else(|| bad("library.groups", "by must be auto|none|day|month|year"))?,
                    None => s.sort.group,
                };
                let Some(key) = s.source.group_key(s.view_sort().key) else {
                    return Ok(serde_json::json!([]));
                };
                let vis = s.visible_cloned();
                Ok(serde_json::to_value(s.catalog.date_runs(&vis, key, by)).unwrap_or_default())
            }
        ),
        cmd!(
            query "library.dateHistogram",
            "Capture Date Timeline",
            [],
            None,
            "{by?: year (default) | month | day} → {by, counts: {ISO date prefix: photos}, undated} in the current view, regardless of sort",
            always,
            |s, p| {
                let by = match p.get("by") {
                    None | Some(serde_json::Value::Null) => GroupBy::Year,
                    Some(v) => v.as_str().and_then(GroupBy::parse)
                        .filter(|by| matches!(by, GroupBy::Year | GroupBy::Month | GroupBy::Day))
                        .ok_or_else(|| bad("library.dateHistogram", "by must be year, month or day"))?,
                };
                let ids = s.visible_shared().1;
                Ok(json!(s.catalog.date_histogram(&ids, by)))
            }
        ),
        // ---- selection
        cmd!(
            "library.select",
            "Select Photos",
            [],
            None,
            "{ids: [id], active?: id, mode?: replace|add|toggle|range} — every id must be a photo of the library",
            always,
            |s, p| {
                let ids = crate::cmd::photo_ids(p, "library.select")?.unwrap_or_default();
                let active = p.get("active").and_then(Value::as_u64).map(PhotoId);
                let mode = str_param(p, "mode").unwrap_or("replace");
                // An id that is not in the library is an error, and the selection stays as it was:
                // selecting it would otherwise report success and leave the session with no usable
                // active photo (#182).
                if let Some(id) = ids.iter().chain(active.as_ref()).find(|id| s.catalog.photo(**id).is_none()) {
                    return Err(bad("library.select", format!("no such photo {}", id.0)));
                }
                s.end_interaction()?;
                match mode {
                    "replace" => {
                        // a repeated id is one photo: keep the first of each, in the order given
                        let mut seen = std::collections::HashSet::with_capacity(ids.len());
                        let ids: Vec<PhotoId> = ids.into_iter().filter(|id| seen.insert(*id)).collect();
                        s.selection = Selection { active: active.or(ids.first().copied()), ids };
                    }
                    "add" => {
                        for id in ids {
                            if !s.selection.contains(id) {
                                s.selection.ids.push(id);
                            }
                            s.selection.active = Some(id);
                        }
                    }
                    "toggle" => ids.into_iter().for_each(|id| s.selection.toggle(id)),
                    "range" => {
                        let vis = s.visible_cloned();
                        if let Some(id) = ids.first() {
                            s.selection.extend_to(*id, &vis);
                        }
                    }
                    other => return Err(bad("library.select", format!("unknown mode `{other}`"))),
                }
                s.active_mask = None;
                s.active_spot = None;
                Ok(json!({"selected": s.selection.ids.len()}))
            }
        ),
        cmd!("library.selectAll", "Select All", ["Edit"], Some("Cmd+A"), "{}", always, |s, _| {
            let vis = s.visible_cloned();
            s.selection = Selection { active: s.selection.active.filter(|a| vis.contains(a)).or(vis.first().copied()), ids: vis };
            Ok(json!({"selected": s.selection.ids.len()}))
        }),
        cmd!(read "library.devices", "Cameras and Cards", [], None, "{} → [{name, path (its DCIM folder), root, camera}] — mounted volumes with a DCIM folder, and cameras/phones that don't mount as a disk (`camera`: their id, `path` empty; Windows and macOS)", always, |_, _| {
            Ok(serde_json::to_value(crate::devices::devices_now()).unwrap_or_default())
        }),
        cmd!(query "library.fetchCamera", "Fetch from Camera", [], None, "{camera: id from library.devices, name?: for the staging folder} — copy the camera's photos the library doesn't have yet into a staging folder outside the library (blocking, for headless use: in the desktop app `file.addFromDevice {camera}` does this in the background and opens the review; read-only on the camera; a file with the same name, size and a capture time within 2 min of the camera's date is skipped unread, a cancelled or repeated fetch reuses what is already staged; of two files with one name, size and date, as on a camera with two card slots, one is taken and counted in `copies`; the desktop app refuses this command, as it would block the window) → {staged: [paths], fetched, reused, known, unsupported, copies, failed: [{name, error}], bytes, folder}. Then import them with `library.import {paths: staged, mode: \"move\"}` (or copy; staged files can't be added in place)", always, |s, p| {
            let id = p.get("camera").and_then(Value::as_str).filter(|x| !x.is_empty()).ok_or_else(|| bad("library.fetchCamera", "`camera` (an id from library.devices) is required"))?;
            let name = p.get("name").and_then(Value::as_str).filter(|x| !x.trim().is_empty()).unwrap_or("Camera");
            let known = crate::camera_import::Known::of(&s.catalog);
            let dir = crate::camera_import::staging_dir(name).map_err(|e| bad("library.fetchCamera", e.to_string()))?;
            let progress = crate::camera_import::Progress::default();
            let r = crate::camera_import::fetch_camera(id, &known, &dir, &progress).map_err(|e| bad("library.fetchCamera", e.to_string()))?;
            Ok(serde_json::to_value(r).unwrap_or_default())
        }),
        cmd!(query "photo.copyMetadata", "Copy Metadata", ["Photo", "Metadata"], Some("Cmd+Alt+Shift+C"), "{} — title, caption, copyright (notice, status, usage terms, info URL), creator, film stock, film camera, film lens, location and keywords of the active photo", has_active, |s, _| {
            let id = s.active().ok_or_else(|| bad("photo.copyMetadata", "no active photo"))?;
            let m = &s.catalog.photo(id).ok_or_else(|| bad("photo.copyMetadata", "no photo"))?.meta;
            let v = json!({"title": m.title, "caption": m.caption, "altText": m.alt_text, "extendedDescription": m.extended_description,
                "copyright": m.copyright, "copyrightStatus": m.copyright_status.id(), "usageTerms": m.usage_terms, "copyrightUrl": m.copyright_url,
                "creator": m.creator, "filmStock": m.film_stock, "filmCamera": m.film_camera, "filmLens": m.film_lens,
                "location": m.location, "city": m.city, "state": m.state, "country": m.country, "countryCode": m.country_code,
                "keywords": m.keywords});
            s.meta_clipboard = Some(v.clone());
            Ok(v)
        }),
        cmd!(
            "photo.pasteMetadata",
            "Paste Metadata",
            ["Photo", "Metadata"],
            Some("Cmd+Alt+Shift+V"),
            "{ids?, fields?: [title|caption|copyright|copyrightStatus|usageTerms|copyrightUrl|creator|filmStock|filmCamera|filmLens|location|keywords] (default: all copied)}",
            has_selection,
            |s, p| {
                let c = "photo.pasteMetadata";
                let clip = s.meta_clipboard.clone().ok_or_else(|| bad(c, "nothing copied (photo.copyMetadata)"))?;
                let fields: Option<Vec<String>> =
                    p.get("fields").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect());
                let mut params = serde_json::Map::new();
                for (k, v) in clip.as_object().into_iter().flatten() {
                    if fields.as_ref().is_none_or(|f| f.iter().any(|x| x == k)) {
                        params.insert(k.clone(), v.clone());
                    }
                }
                if let Some(ids) = p.get("ids") {
                    params.insert("ids".into(), ids.clone());
                }
                s.execute("photo.setMeta", &Value::Object(params))
            }
        ),
        cmd!(
            "library.selectBy",
            "Select by Flag, Rating or Label",
            [],
            None,
            "{flag?: pick|reject|none, rating?: 0..5, ratingOp?: gte|eq|lte (default gte), label?: red|…|none, add?: bool (extend the selection)} — among the photos in view",
            always,
            select_by
        ),
        cmd!("library.selectNone", "Deselect All", ["Edit"], Some("Cmd+Shift+A"), "{}", always, |s, _| {
            let a = s.selection.active;
            s.selection = Selection { ids: a.into_iter().collect(), active: a };
            ok()
        }),
        cmd!("library.next", "Next Photo", [], Some("Right"), "{}", always, |s, _| step(s, 1)),
        cmd!("library.previous", "Previous Photo", [], Some("Left"), "{}", always, |s, _| step(s, -1)),
        cmd!(
            "library.down",
            "Photo Below",
            [],
            Some("Down"),
            "{rows?: n (photos to move forward; default 1, the grid passes the distance to the cell below)}",
            always,
            |s, p| { step(s, row_step(p)) }
        ),
        cmd!(
            "library.up",
            "Photo Above",
            [],
            Some("Up"),
            "{rows?: n (photos to move back; default 1, the grid passes the distance to the cell above)}",
            always,
            |s, p| { step(s, -row_step(p)) }
        ),
        // ---- rating / flags / labels
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.rate",
                "Set Rating",
                ["Photo", "Set Rating"],
                None,
                "{rating: 0..5, ids?, advance?: bool} — without `ids`, the selection moves on when this takes the active photo out of the view",
                has_selection,
                |s, p| {
                    let r = crate::cmd::index_req(p, "rating", "photo.rate")
                        .ok()
                        .filter(|r| *r <= 5)
                        .ok_or_else(|| bad("photo.rate", "rating must be a whole number 0..5"))?;
                    cull(s, p, |s| for_targets(s, p, "Set Rating", |id| Some(Op::SetRating { id, rating: r as u8 })))
                }
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.decreaseRating",
                "Decrease Rating",
                [],
                None,
                "{ids?, advance?: bool} — without `ids`, the selection moves on when this takes the active photo out of the view",
                has_selection,
                |s, p| { cull(s, p, |s| change_rating(s, p, -1, "Decrease Rating")) }
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.increaseRating",
                "Increase Rating",
                [],
                None,
                "{ids?, advance?: bool} — without `ids`, the selection moves on when this takes the active photo out of the view",
                has_selection,
                |s, p| { cull(s, p, |s| change_rating(s, p, 1, "Increase Rating")) }
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.flag",
                "Set Flag",
                ["Photo", "Set Flag"],
                None,
                "{flag: pick|reject|none, ids?, advance?: bool} — without `ids`, the selection moves on when this takes the active photo out of the view",
                has_selection,
                |s, p| {
                    let f = str_param(p, "flag").and_then(Flag::parse).ok_or_else(|| bad("photo.flag", "flag must be pick|reject|none"))?;
                    cull(s, p, |s| for_targets(s, p, "Set Flag", |id| Some(Op::SetFlag { id, flag: f })))
                }
            )
        },
        // Classic: ` cycles the flag; Cmd+Up / Cmd+Down raise / lower it (Ctrl on Windows and Linux)
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.cycleFlag",
                "Cycle Flag",
                ["Photo", "Set Flag"],
                Some("`"),
                "{ids?, advance?: bool} — each photo's own flag: unflagged -> pick -> reject -> unflagged; without `ids`, the selection moves on when this takes the active photo out of the view",
                has_selection,
                |s, p| {
                    cull(s, p, |s| {
                        change_flag(s, p, "Cycle Flag", |f| match f {
                            Flag::None => Flag::Pick,
                            Flag::Pick => Flag::Reject,
                            Flag::Reject => Flag::None,
                        })
                    })
                }
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.increaseFlag",
                "Increase Flag Status",
                ["Photo", "Set Flag"],
                Some("Cmd+Up"),
                "{ids?, advance?: bool} — reject -> unflagged -> pick (stops at pick); without `ids`, the selection moves on when this takes the active photo out of the view",
                has_selection,
                |s, p| { cull(s, p, |s| change_flag(s, p, "Increase Flag Status", |f| if f == Flag::Reject { Flag::None } else { Flag::Pick })) }
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.decreaseFlag",
                "Decrease Flag Status",
                ["Photo", "Set Flag"],
                Some("Cmd+Down"),
                "{ids?, advance?: bool} — pick -> unflagged -> reject (stops at reject); without `ids`, the selection moves on when this takes the active photo out of the view",
                has_selection,
                |s, p| { cull(s, p, |s| change_flag(s, p, "Decrease Flag Status", |f| if f == Flag::Pick { Flag::None } else { Flag::Reject })) }
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.pick",
                "Flag as Pick",
                ["Photo", "Set Flag"],
                Some("P"),
                "{ids?, advance?: bool} — without `ids`, the selection moves on when this takes the active photo out of the view",
                has_selection,
                |s, p| { cull(s, p, |s| for_targets(s, p, "Flag as Pick", |id| Some(Op::SetFlag { id, flag: Flag::Pick }))) }
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.reject",
                "Flag as Reject",
                ["Photo", "Set Flag"],
                Some("X"),
                "{ids?, advance?: bool} — without `ids`, the selection moves on when this takes the active photo out of the view",
                has_selection,
                |s, p| { cull(s, p, |s| for_targets(s, p, "Flag as Reject", |id| Some(Op::SetFlag { id, flag: Flag::Reject }))) }
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.unflag",
                "Unflag",
                ["Photo", "Set Flag"],
                Some("U"),
                "{ids?, advance?: bool} — without `ids`, the selection moves on when this takes the active photo out of the view",
                has_selection,
                |s, p| { cull(s, p, |s| for_targets(s, p, "Unflag", |id| Some(Op::SetFlag { id, flag: Flag::None }))) }
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.label",
                "Set Color Label",
                ["Photo", "Set Color Label"],
                None,
                "{label: red|yellow|green|blue|purple|none, ids?, advance?: bool} — without `ids`, the selection moves on when this takes the active photo out of the view",
                has_selection,
                |s, p| {
                    // `none` (or null) clears; a missing label or one that isn't text is an error, not a clear
                    let l = match p.get("label") {
                        Some(Value::Null) => None,
                        Some(Value::String(x)) if x == "none" => None,
                        Some(Value::String(x)) => Some(ColorLabel::parse(x).ok_or_else(|| bad("photo.label", "unknown label"))?),
                        None => return Err(bad("photo.label", "missing `label` (red|yellow|green|blue|purple|none)")),
                        Some(_) => return Err(bad("photo.label", "label must be red|yellow|green|blue|purple|none")),
                    };
                    cull(s, p, |s| for_targets(s, p, "Set Color Label", |id| Some(Op::SetLabel { id, label: l })))
                }
            )
        },
        // `photo.label` takes the colour as a parameter, so a key can't be given to "none" alone
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.clearLabel",
                "Clear Color Label",
                ["Photo", "Set Color Label"],
                None,
                "{ids?, advance?: bool} — `photo.label` with `none`; without `ids`, the selection moves on when this takes the active photo out of the view",
                has_selection,
                |s, p| { cull(s, p, |s| for_targets(s, p, "Set Color Label", |id| Some(Op::SetLabel { id, label: None }))) }
            )
        },
        // ---- orientation
        CommandSpec {
            explicit_targets: true,
            ..cmd!("photo.rotateLeft", "Rotate Left", ["Photo"], Some("Cmd+["), "{ids?}", has_selection, |s, p| rotate(s, p, false))
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!("photo.rotateRight", "Rotate Right", ["Photo"], Some("Cmd+]"), "{ids?}", has_selection, |s, p| rotate(s, p, true))
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!("photo.flipHorizontal", "Flip Horizontal", ["Photo"], None, "{ids?}", has_selection, |s, p| flip(s, p, true))
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!("photo.flipVertical", "Flip Vertical", ["Photo"], None, "{ids?}", has_selection, |s, p| flip(s, p, false))
        },
        // ---- face / pet regions
        cmd!(
            "photo.removeRegion",
            "Remove Face Box",
            [],
            None,
            "{id?, index} — remove one face / pet region (by its position in the photo's regions) from the photo in the catalog; undoable. The XMP sidecar is never rewritten for this, even with auto-write on, so reading the metadata from the file brings the region back",
            always,
            |s, p| {
                let id =
                    crate::cmd::photo_id(p, "photo.removeRegion")?.or_else(|| s.active()).ok_or_else(|| bad("photo.removeRegion", "no photo"))?;
                let index = p
                    .get("index")
                    .and_then(Value::as_u64)
                    .and_then(|i| usize::try_from(i).ok())
                    .ok_or_else(|| bad("photo.removeRegion", "missing or invalid `index`"))?;
                let mut meta = s.catalog.photo(id).ok_or_else(|| bad("photo.removeRegion", "no such photo"))?.meta.clone();
                if index >= meta.regions.len() {
                    return Err(bad("photo.removeRegion", "no such region"));
                }
                let gone = meta.regions.remove(index);
                s.commit("Remove Face Box", Op::SetMeta { id, meta: Box::new(meta) })?;
                s.skip_auto_write = true;
                Ok(json!({"removed": gone.name}))
            }
        ),
        cmd!(
            "photo.setRegion",
            "Resize Face Box",
            [],
            None,
            "{id?, index, rect: {x0, y0, x1, y1}} — set one face / pet region's box in the catalog (normalized in the upright frame, clamped to the photo). Each dimension must be at least 0.5 % unless already smaller, in which case it can stay the same or grow. Undoable. Like photo.removeRegion it never rewrites the XMP sidecar",
            always,
            |s, p| {
                const C: &str = "photo.setRegion";
                // a drag is one undo step however many frames it took: the caller commits once, on release
                let id = crate::cmd::photo_id(p, C)?.or_else(|| s.active()).ok_or_else(|| bad(C, "no photo"))?;
                let index = p
                    .get("index")
                    .and_then(Value::as_u64)
                    .and_then(|i| usize::try_from(i).ok())
                    .ok_or_else(|| bad(C, "missing or invalid `index`"))?;
                let r = p.get("rect").ok_or_else(|| bad(C, "missing `rect`"))?;
                let num = |k: &str| {
                    r.get(k).and_then(Value::as_f64).filter(|v| v.is_finite()).ok_or_else(|| bad(C, format!("`rect.{k}` must be a finite number")))
                };
                let (a, b, c, d) = (num("x0")?, num("y0")?, num("x1")?, num("y1")?);
                let (x0, x1) = (a.min(c).clamp(0.0, 1.0), a.max(c).clamp(0.0, 1.0));
                let (y0, y1) = (b.min(d).clamp(0.0, 1.0), b.max(d).clamp(0.0, 1.0));
                let mut meta = s.catalog.photo(id).ok_or_else(|| bad(C, "no such photo"))?.meta.clone();
                let region = meta.regions.get_mut(index).ok_or_else(|| bad(C, "no such region"))?;
                // Inverting a rotation or flip can round either edge by a few ulps,
                // both at the minimum size and when moving a smaller imported box.
                let fits = |size: f64, old: f64| {
                    let minimum = if old > 0.0 { old.min(0.005) } else { 0.005 };
                    size > 0.0 && size + 4.0 * f64::EPSILON >= minimum
                };
                if !fits(x1 - x0, region.rect.width()) || !fits(y1 - y0, region.rect.height()) {
                    return Err(bad(C, "the box would be too small"));
                }
                region.rect = lightcraft_geom::Rect { x0, y0, x1, y1 };
                s.commit("Resize Face Box", Op::SetMeta { id, meta: Box::new(meta) })?;
                s.skip_auto_write = true;
                Ok(json!({"rect": {"x0": x0, "y0": y0, "x1": x1, "y1": y1}}))
            }
        ),
        // ---- delete / restore
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.delete",
                "Delete Photo",
                ["Photo"],
                Some("Delete"),
                "{ids?} — moves to Recently Deleted and records when (`deleted_at`; a photo already there keeps its date). Without ids, a selected RAW+JPEG pair in a collapsed stack goes whole",
                has_selection,
                |s, p| {
                    let before = s.visible_cloned();
                    let targets = s.delete_targets(p)?;
                    // an open drag ends first, as its own undo step (the selection moves on)
                    s.end_interaction()?;
                    let n = mark_deleted(s, &targets, "Delete")?;
                    select_after_deletion(s, &before);
                    Ok(json!({"changed": n}))
                }
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.deletePairJpegs",
                "Delete JPEGs, Keep Raws",
                ["Photo", "Stack"],
                None,
                "{ids?, reviewed?: [[jpegId, rawId]] (no other pair loses its JPEG)} — of each RAW+JPEG pair (see stack.rawJpegPairs; stacked or not) with a photo among the targets, moves the JPEG or HEIF to Recently Deleted and keeps the raw; every other photo is left alone, and so is a pair whose raw shows only its embedded preview, was not checked by this version yet, or has a file that is missing, is no longer the one in the library or does not decode, as its JPEG may be the better picture, and a pair whose JPEG has edits or saved versions of its own. Redo is refused when a raw can't stand in any more. One undo step; no file is touched → {changed, kept: pairs left whole for one of those reasons, notChecked?: pairs left whole because the time ran out before their raw was read (a session without the app's window reads for 60 s in all, and any session stops at a disk that gives nothing; run the command again to go on; Redo is refused then too)}. The raws are read before anything goes; in the app's window that is a background job (activity kind checkRaws, cancellable), and a control request is answered when it ends",
                has_selection,
                |s, p| {
                    let before = s.visible_cloned();
                    s.end_interaction()?;
                    let reviewed = match p.get("reviewed").filter(|v| !v.is_null()) {
                        Some(v) => Some(
                            serde_json::from_value::<Vec<(PhotoId, PhotoId)>>(v.clone())
                                .map_err(|_| crate::cmd::bad("photo.deletePairJpegs", "`reviewed` is a list of [jpegId, rawId]"))?,
                        ),
                        None => None,
                    };
                    let (delete, kept, not_checked) = s.pair_jpegs(p, reviewed.as_deref())?;
                    let jpegs: Vec<PhotoId> = delete.iter().map(|pair| pair.jpeg).collect();
                    let n = mark_deleted(s, &jpegs, crate::KEEP_RAWS_LABEL)?;
                    if n > 0 {
                        if let Some(step) = s.undo.last_mut() {
                            step.kept_raws.clone_from(&delete);
                        }
                        // where only the JPEG was selected, its raw is what is left of the picture
                        for pair in &delete {
                            for id in s.selection.ids.iter_mut().chain(s.selection.active.as_mut()) {
                                if *id == pair.jpeg {
                                    *id = pair.raw;
                                }
                            }
                        }
                        let mut seen = std::collections::HashSet::new();
                        s.selection.ids.retain(|id| seen.insert(*id));
                        select_after_deletion(s, &before);
                    }
                    let mut out = json!({"changed": n, "kept": kept});
                    if not_checked > 0 {
                        out["notChecked"] = json!(not_checked);
                    }
                    Ok(out)
                }
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.restore",
                "Restore",
                ["Photo"],
                None,
                "{ids?} → {changed, paired?: RAW+JPEG pairs stacked in the same undo step, with stack.keepRawJpegPairs on, pairError?: why they could not be}",
                has_selection,
                |s, p| {
                    // a photo restored while its file is on the way to the Trash would be taken out again
                    s.refuse_while_trashing("photo.restore")?;
                    let back: Vec<PhotoId> = s.targets(p)?.into_iter().filter(|id| s.catalog.photo(*id).is_some_and(|p| p.deleted)).collect();
                    let mut out = for_targets(s, p, "Restore", |id| Some(Op::SetDeleted { id, deleted: false, deleted_at: None }))?;
                    crate::import::stack_joined_pairs(s, &back, 1, "Restore", &mut out);
                    Ok(out)
                }
            )
        },
        cmd!(
            "library.emptyRecentlyDeleted",
            "Empty Recently Deleted",
            ["Photo"],
            None,
            "{files?: keep|trash, noTrash?: keep|delete, retryOf?: string} → {deleted, filesKept, keptPaths, notSaved?} — removes every photo in Recently Deleted from the library by default. All files stay on disk unless files is \"trash\". keptPaths lists, sorted, the distinct recorded source paths no remaining photo uses, including unavailable paths. filesKept counts them. With files: \"trash\", use the same file handling and result as photo.trashFiles, with deleted equal to removed. A direct call with files: \"trash\" and noTrash: \"delete\" targets the whole bin; where the system cannot tell in advance that a disk has no Trash (as on Linux), that first call erases nothing and returns the photos in noTrash with a retryOf, and erasing needs a second call with that report. To retry a report, also pass its retryOf to target only its photos still in Recently Deleted. An empty Recently Deleted returns zero counts and an empty keptPaths list for a direct call.",
            always,
            |s, p| {
                use crate::cmd::trash::{NoTrash, recently_deleted_retry_ids, trash_files};

                const C: &str = "library.emptyRecentlyDeleted";
                let params = p.as_object().ok_or_else(|| bad(C, "expected an object"))?;
                if let Some(key) = params.keys().find(|key| !matches!(key.as_str(), "files" | "noTrash" | "retryOf")) {
                    return Err(bad(C, format!("unknown parameter `{key}`")));
                }
                let trash = match p.get("files").filter(|v| !v.is_null()).map(Value::as_str) {
                    None | Some(Some("keep")) => false,
                    Some(Some("trash")) => true,
                    _ => return Err(bad(C, "`files` is \"keep\" (the default) or \"trash\"")),
                };
                let no_trash = NoTrash::read(p, C)?;
                let (ids, files_kept) = if let NoTrash::Retry(report) = no_trash {
                    if !trash {
                        return Err(bad(C, "`retryOf` requires `files: \"trash\"`"));
                    }
                    (recently_deleted_retry_ids(s, report, C)?, Vec::new())
                } else if trash {
                    (s.catalog.photos().filter(|p| p.deleted).map(|p| p.id).collect(), Vec::new())
                } else {
                    recently_deleted_files(&s.catalog)
                };
                if ids.is_empty() {
                    return Ok(json!({"deleted": 0, "filesKept": 0, "keptPaths": []}));
                }
                if trash {
                    let mut result = trash_files(s, &ids, no_trash, C)?;
                    result["deleted"] = result["removed"].clone();
                    return Ok(result);
                }
                let op = s.catalog.delete_photos_permanently_ops(&ids);
                s.commit("Empty Recently Deleted", op)?;
                s.selection = Selection::default();
                Ok(json!({"deleted": ids.len(), "filesKept": files_kept.len(), "keptPaths": files_kept}))
            }
        ),
        CommandSpec {
            explicit_targets: true,
            ..cmd!("photo.deletePermanently", "Delete Permanently", ["Photo"], None, "{ids?}", has_selection, |s, p| {
                let before = s.visible_cloned();
                let t = s.targets(p)?;
                // before the inverse ops are taken, so undo brings the photo back with its edit
                s.end_interaction()?;
                let op = s.catalog.delete_photos_permanently_ops(&t);
                s.commit("Delete Permanently", op)?;
                select_after_deletion(s, &before);
                Ok(json!({"deleted": t.len()}))
            })
        },
        // ---- metadata
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.setMeta",
                "Edit Info",
                [],
                None,
                "{ids?, title?, caption?, altText?, extendedDescription?, copyright?, copyrightStatus?: unknown|copyrighted|publicDomain, usageTerms?, copyrightUrl?, creator?, filmStock?, filmCamera?, filmLens?, location?, city?, state?, country?, countryCode?: two letters (ISO 3166-1, e.g. FR; \"\" clears), gps?: \"lat, lon\" | [lat, lon] | null, keywords?: [..], addKeywords?: [..], removeKeywords?: [..]} → {changed, note?} (note: countryCode is kept in the library only)",
                has_selection,
                |s, p| {
                    let strs = |k: &str| {
                        p.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>())
                    };
                    let targets = s.targets(p)?;
                    if targets.is_empty() {
                        has_selection(s).map_err(|why| crate::EngineError::Disabled("photo.setMeta".into(), why))?;
                    }
                    // GPS: "lat, lon" (decimal or 51°30'26"N 0°7'39"W), [lat, lon], or null / "" to clear
                    let gps: Option<Option<(f64, f64)>> = match p.get("gps") {
                        None => None,
                        Some(Value::Null) => Some(None),
                        Some(Value::String(t)) if t.trim().is_empty() => Some(None),
                        Some(Value::String(t)) => Some(Some(
                            parse_gps(t).ok_or_else(|| bad("photo.setMeta", format!("can't read `{t}` as coordinates (e.g. 51.5072, -0.1276)")))?,
                        )),
                        Some(Value::Array(a)) if a.len() == 2 => match (a[0].as_f64(), a[1].as_f64()) {
                            (Some(la), Some(lo)) if la.abs() <= 90.0 && lo.abs() <= 180.0 => Some(Some((la, lo))),
                            _ => return Err(bad("photo.setMeta", "gps is [latitude, longitude] in degrees")),
                        },
                        Some(_) => return Err(bad("photo.setMeta", "gps is \"lat, lon\", [lat, lon] or null")),
                    };
                    // absent: left alone; "" clears; anything but a string is refused before any photo changes
                    let country_code = match p.get("countryCode") {
                        None => None,
                        Some(Value::String(t)) => Some(
                            lightcraft_catalog::Meta::country_code_of(t)
                                .ok_or_else(|| bad("photo.setMeta", format!("countryCode `{t}`: two letters (ISO 3166-1, e.g. FR)")))?,
                        ),
                        Some(_) => return Err(bad("photo.setMeta", "countryCode is two letters (ISO 3166-1, e.g. FR), or \"\" to clear")),
                    };
                    let status = match str_param(p, "copyrightStatus") {
                        Some(t) => Some(
                            CopyrightStatus::parse(t)
                                .ok_or_else(|| bad("photo.setMeta", format!("copyrightStatus `{t}`: unknown, copyrighted or publicDomain")))?,
                        ),
                        None => None,
                    };
                    // the keywords given that the library refuses as new names, each checked once
                    let refused: Vec<(String, String)> = strs("keywords")
                        .into_iter()
                        .flatten()
                        .chain(strs("addKeywords").unwrap_or_default())
                        .map(|k| lightcraft_catalog::keywords::clean(&k))
                        .filter_map(|k| s.catalog.check_keyword_name(&k).err().map(|e| (k, e.to_string())))
                        .collect();
                    let code_only =
                        country_code.is_some() && p.as_object().is_some_and(|o| o.keys().all(|k| matches!(k.as_str(), "ids" | "id" | "countryCode")));
                    let mut ops = Vec::new();
                    let mut owned = Vec::new();
                    let mut gives_code = false;
                    for id in targets {
                        let Some(ph) = s.catalog.photo(id) else { continue };
                        let mut m = ph.meta.clone();
                        if let Some(g) = gps {
                            m.gps = g;
                            // the position typed in is LightCraft's: its sidecar follows it, cleared too
                            owned.push(id);
                        }
                        if let Some(st) = status {
                            m.copyright_status = st;
                        }
                        if let Some(cc) = &country_code {
                            m.country_code.clone_from(cc);
                        }
                        for (k, field) in [
                            ("title", &mut m.title),
                            ("caption", &mut m.caption),
                            ("copyright", &mut m.copyright),
                            ("usageTerms", &mut m.usage_terms),
                            ("copyrightUrl", &mut m.copyright_url),
                            ("creator", &mut m.creator),
                            ("filmStock", &mut m.film_stock),
                            ("filmCamera", &mut m.film_camera),
                            ("filmLens", &mut m.film_lens),
                            ("location", &mut m.location),
                            ("city", &mut m.city),
                            ("state", &mut m.state),
                            ("country", &mut m.country),
                            ("altText", &mut m.alt_text),
                            ("extendedDescription", &mut m.extended_description),
                        ] {
                            if let Some(v) = str_param(p, k) {
                                *field = v.to_string();
                            }
                        }
                        // keywords are stored cleaned (`a | b ` is `a|b`), each once whatever its case
                        use lightcraft_catalog::keywords::{clean, same};
                        // (a set of the lower-cased keywords keeps this linear however many are supplied)
                        let mut seen: std::collections::HashSet<String> = m.keywords.iter().map(|x| x.to_lowercase()).collect();
                        let add = |m: &mut lightcraft_catalog::Meta, seen: &mut std::collections::HashSet<String>, k: &str| {
                            let k = clean(k);
                            if !k.is_empty() && seen.insert(k.to_lowercase()) {
                                m.keywords.push(k);
                            }
                        };
                        // a keyword the photo or the library doesn't have yet can't end in `*`
                        if let Some((_, e)) = refused.iter().find(|(k, _)| !m.keywords.iter().any(|x| same(&clean(x), k))) {
                            return Err(bad("photo.setMeta", e.clone()));
                        }
                        if let Some(k) = strs("keywords") {
                            m.keywords.clear();
                            seen.clear();
                            for k in k {
                                add(&mut m, &mut seen, &k);
                            }
                        }
                        for k in strs("addKeywords").unwrap_or_default() {
                            add(&mut m, &mut seen, &k);
                        }
                        let removed: std::collections::HashSet<String> =
                            strs("removeKeywords").unwrap_or_default().iter().map(|k| clean(k).to_lowercase()).collect();
                        if !removed.is_empty() {
                            m.keywords.retain(|x| !removed.contains(&clean(x).to_lowercase()));
                        }
                        if code_only && m == ph.meta {
                            // the code it already has: no empty undo step, which would clear the redo history
                            continue;
                        }
                        gives_code |= !m.country_code.is_empty() && m.country_code != ph.meta.country_code;
                        // (a position given is written to the sidecar even when the library already holds it)
                        if gps.is_none() && country_code.as_ref().is_some_and(|cc| *cc != ph.meta.country_code) {
                            ops.push(Op::set_meta(ph, m));
                        } else {
                            ops.push(Op::SetMeta { id, meta: Box::new(m) });
                        }
                    }
                    let n = ops.len();
                    if n == 0 {
                        return Ok(json!({"changed": 0}));
                    }
                    // refused while the library can't be upgraded to hold the code: queued, it would hold back every later save
                    if gives_code {
                        s.prepare_country_code_save()?;
                    }
                    s.commit("Edit Info", Op::Batch { ops })?;
                    // marked once the commit landed (a refused one marks nothing)
                    s.own_gps(owned);
                    // keywords just added become the Recent Keywords set
                    let added: Vec<String> =
                        strs("addKeywords").unwrap_or_default().into_iter().chain(strs("keywords").unwrap_or_default()).collect();
                    if !added.is_empty() {
                        crate::cmd::keywords::note_recent(s, &added);
                    }
                    let mut out = json!({"changed": n});
                    if country_code.is_some_and(|cc| !cc.is_empty())
                        && let Some(note) = lightcraft_catalog::Meta::COUNTRY_CODE_LIBRARY_ONLY
                    {
                        out["note"] = json!(format!("countryCode {note}: kept in the library, not saved in files yet"));
                    }
                    Ok(out)
                }
            )
        },
        // ---- albums
        cmd!(
            "album.create",
            "New Album",
            ["File"],
            None,
            "{name, parent?: folderId, folder?: bool, addSelected?: bool (a collapsed stack brings all its photos), ids?: photo ids (instead of the selection, exactly these)} → {id, skipped} (skipped: Local photos of the selection, which albums can't hold)",
            always,
            |s, p| {
                let name = str_param(p, "name").unwrap_or("Untitled Album").trim().to_string();
                if name.is_empty() {
                    return Err(bad("album.create", "empty name"));
                }
                let folder = bool_or(p, "folder", false);
                let parent = p.get("parent").and_then(Value::as_u64).map(AlbumId);
                let (photos, skipped) = if folder {
                    (vec![], 0)
                } else if let Some(ids) = crate::cmd::photo_ids(p, "album.create")? {
                    album_targets(s, ids)
                } else if bool_or(p, "addSelected", false) {
                    // in the order they are shown (a Custom Order or sort carries over), not selection order
                    let (photos, skipped) = album_targets(s, s.selected_with_stacks());
                    (s.in_shown_order(photos), skipped)
                } else {
                    (vec![], 0)
                };
                let id = s.catalog.alloc_album_id();
                let cover = photos.first().copied();
                // a descending Custom Order is shown reversed: the new album keeps the shown order by saving it forward
                let photo_order = if s.sort.key == SortKey::Custom && !s.sort.ascending && photos.len() > 1 {
                    photos.iter().rev().copied().collect()
                } else {
                    vec![]
                };
                s.commit(
                    if folder { "New Folder" } else { "New Album" },
                    Op::AddAlbum { album: Album { id, name, parent, folder, photos, cover, smart: None, quick: false, order: None, photo_order } },
                )?;
                Ok(json!({"id": id.0, "skipped": skipped}))
            }
        ),
        cmd!(
            "album.duplicate",
            "Duplicate Album",
            [],
            None,
            "{id, name?} — a new regular album with the same photos and Custom Order (a second order of the same photos), in the same folder: right after it when the folder is ordered by hand, else where its name sorts → {id}",
            always,
            |s, p| {
                const C: &str = "album.duplicate";
                let id = p.get("id").and_then(Value::as_u64).map(AlbumId).ok_or_else(|| bad(C, "missing `id`"))?;
                let a = s.catalog.album(id).cloned().ok_or_else(|| bad(C, format!("no album {}", id.0)))?;
                if a.folder || a.smart.is_some() || a.quick {
                    return Err(bad(C, "only a regular album can be duplicated"));
                }
                let name =
                    str_param(p, "name").map(str::trim).filter(|n| !n.is_empty()).map(str::to_string).unwrap_or_else(|| format!("{} copy", a.name));
                let new = s.catalog.alloc_album_id();
                let photo_order = s.catalog.album_photo_order(id);
                // in a folder ordered by hand the copy takes the place right after the album, the later ones
                // moving down one (listed by name, it goes where its name sorts)
                let mut places = Vec::new();
                let mut order = None;
                if s.catalog.album_children_are_ordered(a.parent) {
                    let mut siblings: Vec<AlbumId> = s.catalog.album_children(a.parent).iter().map(|x| x.id).collect();
                    let at = siblings.iter().position(|x| *x == id).map_or(siblings.len(), |i| i + 1);
                    siblings.insert(at, new);
                    for (i, sib) in siblings.iter().enumerate() {
                        let want = u32::try_from(i).ok();
                        if *sib == new {
                            order = want;
                        } else if s.catalog.album(*sib).and_then(|x| x.order) != want {
                            places.push(Op::SetAlbumOrder { id: *sib, order: want });
                        }
                    }
                }
                let album = Album {
                    id: new,
                    name,
                    parent: a.parent,
                    folder: false,
                    photos: a.photos.clone(),
                    cover: a.cover,
                    smart: None,
                    quick: false,
                    order,
                    photo_order,
                };
                let op = if places.is_empty() {
                    Op::AddAlbum { album }
                } else {
                    Op::Batch { ops: std::iter::once(Op::AddAlbum { album }).chain(places).collect() }
                };
                s.commit("Duplicate Album", op)?;
                Ok(json!({"id": new.0}))
            }
        ),
        cmd!(
            "album.createSmart",
            "New Smart Album…",
            [],
            None,
            "{name, rules?: partial Filter (rating, ratingOp, flag, flags, label, labels, unlabeled, kind, jpegOnly, edited, virtualCopy?: bool (true: only virtual copies, false: only originals), keyword, camera, lens, filmStock, filmCamera, filmLens (film notes; text also takes film:, filmcamera: and filmlens: tokens), dateFrom, dateTo, date, text, album, missing?: gps|keywords|title|caption|camera|lens|creator|copyright|rating|flag|label (only photos without a value for it), ruleSet: {match: all|any|none, rules: [{field, op, value} | {group: ruleSet}]} — see album.ruleFields), parent?: folderId} — without `rules`, saves the current view (source + filter)",
            always,
            |s, p| {
                let name = str_param(p, "name").unwrap_or("Smart Album").trim().to_string();
                if name.is_empty() {
                    return Err(bad("album.createSmart", "empty name"));
                }
                let rules = match p.get("rules") {
                    Some(r) => merge_rules(&lightcraft_catalog::Filter::default(), r, "album.createSmart", &s.catalog, None)?,
                    None => view_rules(s),
                };
                s.prepare_filter_save(&rules)?;
                let parent = p.get("parent").and_then(Value::as_u64).map(AlbumId);
                // the view of a folder, saved inside that folder, would be limited to itself
                if let Some(folder) = parent {
                    smart_loop_in(&s.catalog, &name, &rules, folder).map_or(Ok(()), |why| Err(bad("album.createSmart", why)))?;
                }
                let id = s.catalog.alloc_album_id();
                let album = Album { parent, smart: Some(Box::new(rules)), ..Album::new(id, name) };
                s.commit("New Smart Album", Op::AddAlbum { album })?;
                Ok(json!({"id": id.0, "count": s.catalog.album_count(id)}))
            }
        ),
        cmd!(read "album.ruleFields", "Smart Album Rule Fields", [], None, "{} → [{field, label, kind (text|keywords|number|date|choice|bool|album: an album id|area: {south, west, north, east} in degrees, east < west wraps across ±180°|circle: {lat, lon, radius} in degrees and metres, 1 m–1000 km), group (field-menu submenu, null at the top level), ops: [{op, label}], choices? (ids), choiceLabels? ({id: label})}] for ruleSet rules, in menu order", always, |_, _| {
            use lightcraft_catalog::rules::{FIELDS, Kind, field_group, ops_for};
            Ok(json!(FIELDS
                .iter()
                .map(|(id, label, kind)| {
                    let k = match kind {
                        Kind::Text => "text",
                        Kind::Keywords => "keywords",
                        Kind::Number => "number",
                        Kind::Album => "album",
                        Kind::Date => "date",
                        Kind::Choice(_) => "choice",
                        Kind::Bool => "bool",
                        Kind::Area => "area",
                        Kind::Circle => "circle",
                    };
                    let mut v = json!({"field": id, "label": label, "kind": k, "group": field_group(id), "ops": ops_for(*kind).iter().map(|(o, l)| json!({"op": o, "label": l})).collect::<Vec<_>>()});
                    if let Kind::Choice(c) = kind {
                        v["choices"] = json!(c.iter().map(|c| c.0).collect::<Vec<_>>());
                        v["choiceLabels"] = c.iter().map(|(id, label)| (id.to_string(), json!(label))).collect::<serde_json::Map<_, _>>().into();
                    }
                    v
                })
                .collect::<Vec<_>>()))
        }),
        cmd!(
            "album.setRules",
            "Edit Smart Album",
            [],
            None,
            "{id, rules?: partial Filter merged onto the current rules (null clears an optional field), replace?: bool (keeps saved album, libraryFolder, missing and jpegOnly unless specified, plus kind on a JPEG-only view), fromView?: bool (use the current view), name?: also rename it (blank keeps the name) — one undo step, both or neither}. Clear the JPEG restriction with jpegOnly: false and the media kind with kind: null.",
            always,
            |s, p| {
                let id = album_param(p, "id", "album.setRules")?;
                let cur = s.catalog.album(id).and_then(|a| a.smart.as_deref().cloned()).ok_or_else(|| bad("album.setRules", "not a smart album"))?;
                let rules = if bool_or(p, "fromView", false) {
                    // the view is saved as it is, but never as a loop (showing A, which tests this
                    // album, and saving that view here would make it test itself)
                    let view = view_rules(s);
                    let loops: Vec<String> = view
                        .rule_set
                        .as_ref()
                        .map(|r| r.check_for(&s.catalog, Some(id)))
                        .unwrap_or_default()
                        .into_iter()
                        .chain(s.catalog.album_filter_problem(&view, Some(id)))
                        .filter(|p| p.issue == lightcraft_catalog::rules::Issue::AlbumLoop)
                        .map(|p| p.to_string())
                        .collect();
                    if !loops.is_empty() {
                        return Err(bad("album.setRules", loops.join("; ")));
                    }
                    view
                } else {
                    let base = if bool_or(p, "replace", false) {
                        let mut scope = cur.album_rule_scope(&s.catalog);
                        // Legacy callers replace a plain media filter by omitting kind.
                        // A JPEG intersection keeps its other half when clearing just JPEG.
                        if !cur.jpeg_only {
                            scope.kind = None;
                        }
                        scope
                    } else {
                        cur
                    };
                    merge_rules(&base, p.get("rules").unwrap_or(&Value::Null), "album.setRules", &s.catalog, Some(id))?
                };
                s.prepare_filter_save(&rules)?;
                let set = Op::SetAlbumRules { id, rules: Box::new(rules) };
                // a new name goes with the rules: one step, applied (and undone) together
                let rename = str_param(p, "name").map(str::trim).filter(|n| !n.is_empty() && s.catalog.album(id).is_some_and(|a| a.name != *n));
                match rename {
                    Some(name) => s.commit("Edit Smart Album", Op::Batch { ops: vec![Op::RenameAlbum { id, name: name.to_string() }, set] })?,
                    None => s.commit("Edit Smart Album", set)?,
                };
                Ok(json!({"count": s.catalog.album_count(id)}))
            }
        ),
        cmd!("album.rename", "Rename Album", [], None, "{id, name}", always, |s, p| {
            let id = album_param(p, "id", "album.rename")?;
            let name = str_param(p, "name").ok_or_else(|| bad("album.rename", "missing name"))?.to_string();
            s.commit("Rename Album", Op::RenameAlbum { id, name })?;
            ok()
        }),
        cmd!(
            "album.delete",
            "Delete Album",
            [],
            None,
            "{id} — deletes the album or folder and its descendants, keeping photos in the library; one undo step. Several at once: {ids: [albumId]} → {deleted}, still one undo step; one that does not exist refuses the whole call",
            always,
            |s, p| {
                const C: &str = "album.delete";
                let several = p.get("ids").is_some_and(|v| !v.is_null());
                let ids = match p.get("ids") {
                    Some(v) if several => album_ids(v, C)?,
                    _ => vec![album_param(p, "id", C)?],
                };
                if ids.is_empty() {
                    return Err(bad(C, "`ids` names no album"));
                }
                if let Some(gone) = ids.iter().find(|a| s.catalog.album(**a).is_none()) {
                    return Err(bad(C, if several { format!("no such album {}", gone.0) } else { "no such album".into() }));
                }
                let folder = ids.first().and_then(|id| s.catalog.album(*id)).is_some_and(|a| a.folder);
                let mut children = std::collections::BTreeMap::<AlbumId, Vec<AlbumId>>::new();
                for album in s.catalog.albums() {
                    if let Some(parent) = album.parent {
                        children.entry(parent).or_default().push(album.id);
                    }
                }
                // Iterative traversal: even a malformed cycle is rejected before any change.
                // Reverse parent-first order removes children first; the batch inverse restores
                // parents first, including memberships, smart rules, covers and manual ordering.
                let mut order = Vec::new();
                let mut removed = std::collections::BTreeSet::new();
                for id in &ids {
                    // inside one named before it: it goes with that one
                    if removed.contains(id) {
                        continue;
                    }
                    let mut pending = vec![*id];
                    let mut seen = std::collections::BTreeSet::new();
                    while let Some(next) = pending.pop() {
                        if !seen.insert(next) {
                            return Err(bad(C, "cycle in album folders"));
                        }
                        // one named before, now found inside this one: it is listed once, here
                        if removed.insert(next) {
                            order.push(next);
                        } else if let Some(at) = order.iter().position(|o| *o == next) {
                            let moved = order.remove(at);
                            order.push(moved);
                        }
                        if let Some(nested) = children.get(&next) {
                            pending.extend(nested.iter().copied());
                        }
                    }
                }
                let ops = order.into_iter().rev().map(|id| Op::RemoveAlbum { id }).collect();
                let label = match (ids.len(), folder) {
                    (1, true) => "Delete Folder".to_string(),
                    (1, false) => "Delete Album".to_string(),
                    (n, _) => format!("Delete {n} Albums"),
                };
                // a deleted album that was being shown gives way to All Photos, as after any
                // other way it goes (`Session::reconcile_view`)
                s.commit(&label, Op::Batch { ops })?;
                if several { Ok(json!({"deleted": ids.len()})) } else { ok() }
            }
        ),
        cmd!(
            "album.move",
            "Move Album",
            [],
            None,
            "{id, parent?: folderId|null} — into a folder, or to the top level. Several at once: {ids: [albumId], parent} as one undo step (of a folder and an album inside it the folder moves); one that can't go there refuses the whole call",
            always,
            |s, p| {
                if p.get("ids").is_some_and(|v| !v.is_null()) {
                    return move_albums(s, p);
                }
                let id = album_param(p, "id", "album.move")?;
                let parent = p.get("parent").and_then(Value::as_u64).map(AlbumId);
                moved_loop_in(&s.catalog, id, parent).map_or(Ok(()), |why| Err(bad("album.move", why)))?;
                s.commit("Move Album", Op::MoveAlbum { id, parent })?;
                ok()
            }
        ),
        cmd!(
            "album.reorder",
            "Reorder Album",
            [],
            None,
            "{id, parent?: folderId|null, before?: albumId|null} — places the album (or folder) in `parent` (default: where it is; null: the top level) before the sibling `before` (folders and albums mix: either can go before the other), or last; the folder is then ordered by hand. One undo step. → {changed}: how many edits it took (0: already there)",
            always,
            |s, p| {
                let id = album_param(p, "id", "album.reorder")?;
                let me = s.catalog.album(id).ok_or_else(|| bad("album.reorder", "no such album"))?;
                let parent = if p.get("parent").is_some() { opt_album_param(p, "parent", "album.reorder")? } else { me.parent };
                let before = opt_album_param(p, "before", "album.reorder")?;
                if before == Some(id) {
                    // before itself: where it is
                    return Ok(json!({"changed": 0}));
                }
                let mut order: Vec<AlbumId> = s.catalog.album_children(parent).into_iter().filter(|a| a.id != id).map(|a| a.id).collect();
                let at = match before {
                    Some(b) => order.iter().position(|x| *x == b).ok_or_else(|| bad("album.reorder", "`before` is not inside that folder"))?,
                    None => order.len(),
                };
                order.insert(at.min(order.len()), id);
                let moved = me.parent != parent;
                if moved {
                    moved_loop_in(&s.catalog, id, parent).map_or(Ok(()), |why| Err(bad("album.reorder", why)))?;
                }
                let mut ops = Vec::new();
                if moved {
                    ops.push(Op::MoveAlbum { id, parent });
                }
                for (i, aid) in order.iter().enumerate() {
                    let want = u32::try_from(i).ok();
                    // a moved album starts without a place in its new folder
                    let have = if moved && *aid == id { None } else { s.catalog.album(*aid).and_then(|a| a.order) };
                    if have != want {
                        ops.push(Op::SetAlbumOrder { id: *aid, order: want });
                    }
                }
                if ops.is_empty() {
                    return Ok(json!({"changed": 0}));
                }
                let changed = ops.len();
                s.commit("Reorder Album", Op::Batch { ops })?;
                Ok(json!({"changed": changed}))
            }
        ),
        cmd!(
            "album.orderPhotos",
            "Move in Custom Order",
            [],
            None,
            "{album?: albumId (default: the album shown), ids: [photoIds], before?: photoId (default: to the end)} — moves the photos, in their current order, to just left of `before` in the grid, or to the end of the grid (the right end) without it; when the album is shown in a descending Custom Order, left is later in the saved order, which is saved reversed; `before` a photo of an expanded stack other than the first one the grid shows lands after the stack; sorts the view by Custom Order → {order}",
            always,
            |s, p| {
                const C: &str = "album.orderPhotos";
                let a = match opt_album_param(p, "album", C)? {
                    Some(a) => a,
                    None => custom_album(s).ok_or_else(|| bad(C, "missing `album` (no album is shown)"))?,
                };
                if !s.catalog.has_custom_order(a) {
                    return Err(bad(C, "only regular albums have a custom order"));
                }
                let moved = order_ids(s, a, p, C)?;
                if moved.is_empty() {
                    return Err(bad(C, "missing `ids`"));
                }
                let before = match p.get("before") {
                    None | Some(Value::Null) => None,
                    Some(v) => {
                        let b = v.as_u64().map(PhotoId).ok_or_else(|| bad(C, "`before` must be a photo id or null"))?;
                        if !s.catalog.album(a).is_some_and(|al| al.photos.contains(&b)) {
                            return Err(bad(C, format!("photo {} is not in the album", b.0)));
                        }
                        Some(b)
                    }
                };
                // `before` means "left of it in the grid" (see `move_before`)
                move_before(s, a, &moved, before, "Move in Custom Order")
            }
        ),
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "album.moveEarlier",
                "Move Earlier in Album",
                ["View", "Sort"],
                Some("Cmd+Shift+Left"),
                "{ids?} — the selected photos (or `ids`) one place earlier in the shown album's Custom Order, as the grid shows it; photos that weren't side by side end up together; a photo that isn't in the album is an error; sorts the view by Custom Order when something moves → {order, moved: false when they were already first, and nothing changes}",
                in_custom_album,
                |s, p| move_step(s, p, false)
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "album.moveLater",
                "Move Later in Album",
                ["View", "Sort"],
                Some("Cmd+Shift+Right"),
                "{ids?} — the selected photos (or `ids`) one place later in the shown album's Custom Order, as the grid shows it; photos that weren't side by side end up together; a photo that isn't in the album is an error; sorts the view by Custom Order when something moves → {order, moved: false when they were already last, and nothing changes}",
                in_custom_album,
                |s, p| move_step(s, p, true)
            )
        },
        cmd!(
            "album.setPhotoOrder",
            "Set Custom Order",
            [],
            None,
            "{album: albumId, ids: [photoIds]} — the album's Custom Order (repeats ignored; members not listed follow in their current order) → {order}",
            always,
            |s, p| {
                const C: &str = "album.setPhotoOrder";
                let a = album_param(p, "album", C)?;
                if !s.catalog.has_custom_order(a) {
                    return Err(bad(C, "only regular albums have a custom order"));
                }
                let mut order = order_ids(s, a, p, C)?;
                let listed: std::collections::HashSet<PhotoId> = order.iter().copied().collect();
                order.extend(s.catalog.album_photo_order(a).into_iter().filter(|x| !listed.contains(x)));
                set_custom_order(s, a, order, "Set Custom Order")
            }
        ),
        cmd!(
            "album.sort",
            "Sort Albums by Name",
            [],
            None,
            "{parent?: folderId|null} — drops the hand order of the albums inside the folder (default: the top level), so they are listed by name → {changed}: how many albums lost their place",
            always,
            |s, p| {
                let parent = opt_album_param(p, "parent", "album.sort")?;
                let ops: Vec<Op> = s
                    .catalog
                    .album_children(parent)
                    .into_iter()
                    .filter(|a| a.order.is_some())
                    .map(|a| Op::SetAlbumOrder { id: a.id, order: None })
                    .collect();
                if ops.is_empty() {
                    return Ok(json!({"changed": 0}));
                }
                let changed = ops.len();
                s.commit("Sort Albums by Name", Op::Batch { ops })?;
                Ok(json!({"changed": changed}))
            }
        ),
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "album.addPhotos",
                "Add to Album",
                ["Photo"],
                None,
                "{id: albumId, ids?: [photoIds]} (default: selection, where a collapsed stack brings all its photos) → {added, skipped}; Local photos are skipped (albums hold library photos), only Local ones is an error; ids the library doesn't have are dropped; nothing new to add changes nothing (no undo step)",
                has_library_selection,
                |s, p| {
                    crate::cmd::enabled_unless_ids(s, p, "album.addPhotos", has_library_selection)?;
                    let id = album_param(p, "id", "album.addPhotos")?;
                    // a collapsed stack in the selection is all its photos: else the album would show the stack
                    // with only its top photo in it (issue #4977)
                    let targets = crate::cmd::photo_ids(p, "album.addPhotos")?.unwrap_or_else(|| s.selected_with_stacks());
                    let al = s.catalog.album(id).ok_or_else(|| bad("album.addPhotos", "no such album"))?;
                    if al.is_smart() || al.folder {
                        return Err(bad("album.addPhotos", "smart albums and folders can't hold photos"));
                    }
                    let (targets, skipped) = album_targets_or_err(s, "album.addPhotos", targets)?;
                    // nothing left to add: the album is unchanged, so no undo step
                    if targets.is_empty() {
                        return Ok(json!({"added": 0, "skipped": skipped}));
                    }
                    let mut photos = al.photos.clone();
                    let before = photos.len();
                    // looked up, not searched for: adding thousands to a big album stays linear
                    let mut held: std::collections::HashSet<PhotoId> = photos.iter().copied().collect();
                    for t in targets {
                        if held.insert(t) {
                            photos.push(t);
                        }
                    }
                    let added = photos.len() - before;
                    // all of them were there already (or none was left to add): the album is unchanged,
                    // so no undo step, and redo stays
                    if added == 0 {
                        return Ok(json!({"added": 0, "skipped": skipped}));
                    }
                    let cover = al.cover.or(photos.first().copied());
                    s.commit("Add to Album", Op::Batch { ops: vec![Op::SetAlbumPhotos { id, photos }, Op::SetAlbumCover { id, cover }] })?;
                    Ok(json!({"added": added, "skipped": skipped}))
                }
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "album.toggleTarget",
                "Add to Target Album",
                [],
                None,
                "{ids?} (default: selection, where a collapsed stack brings all its photos) — B: adds the photos to the target album (the Quick Collection unless one is set), or removes them when they're all in it → {album, added, toggled, skipped}; Local photos are skipped, ids the library doesn't have are dropped (none left: nothing changes and `added` is null)",
                has_library_selection,
                |s, p| {
                    crate::cmd::enabled_unless_ids(s, p, "album.toggleTarget", has_library_selection)?;
                    let targets = album_targets_or_err(
                        s,
                        "album.toggleTarget",
                        crate::cmd::photo_ids(p, "album.toggleTarget")?.unwrap_or_else(|| s.selected_with_stacks()),
                    )?;
                    let (targets, skipped) = targets;
                    // nothing left to toggle (every id named is gone): no album is made or changed
                    if targets.is_empty() {
                        let existing = s
                            .target_album
                            .filter(|a| s.catalog.album(*a).is_some_and(|al| !al.is_smart() && !al.folder))
                            .or_else(|| s.catalog.quick_collection());
                        let al = existing.and_then(|a| s.catalog.album(a));
                        return Ok(
                            json!({"album": al.map(|a| a.id.0), "name": al.map(|a| a.name.clone()), "added": null, "toggled": 0, "count": al.map_or(0, |a| s.catalog.album_count(a.id)), "skipped": skipped}),
                        );
                    }
                    let target = s.target_album.filter(|a| s.catalog.album(*a).is_some_and(|al| !al.is_smart() && !al.folder));
                    let id = match target.or_else(|| s.catalog.quick_collection()) {
                        Some(id) => id,
                        None => {
                            let id = s.catalog.alloc_album_id();
                            let album = Album { quick: true, ..Album::new(id, "Quick Collection") };
                            s.commit("New Quick Collection", Op::AddAlbum { album })?;
                            id
                        }
                    };
                    let al = s.catalog.album(id).ok_or_else(|| bad("album.toggleTarget", "no target album"))?;
                    // looked up, not searched for: thousands toggled in a big album stay linear
                    let mut held: std::collections::HashSet<PhotoId> = al.photos.iter().copied().collect();
                    let all_in = targets.iter().all(|t| held.contains(t));
                    let photos: Vec<PhotoId> = if all_in {
                        let targets: std::collections::HashSet<PhotoId> = targets.iter().copied().collect();
                        al.photos.iter().copied().filter(|x| !targets.contains(x)).collect()
                    } else {
                        al.photos.iter().copied().chain(targets.iter().copied().filter(|t| held.insert(*t))).collect()
                    };
                    let name = al.name.clone();
                    // photos that went in or came out: what a toast can say (not the ones that were in already)
                    let toggled = al.photos.len().abs_diff(photos.len());
                    let cover = al.cover.filter(|c| photos.contains(c)).or(photos.first().copied());
                    s.commit(
                        if all_in { "Remove from Target Album" } else { "Add to Target Album" },
                        Op::Batch { ops: vec![Op::SetAlbumPhotos { id, photos }, Op::SetAlbumCover { id, cover }] },
                    )?;
                    Ok(
                        json!({"album": id.0, "name": name, "added": !all_in, "toggled": toggled, "count": s.catalog.album_count(id), "skipped": skipped}),
                    )
                }
            )
        },
        cmd!("album.setTarget", "Set as Target Album", [], None, "{id: albumId | null} (null = the Quick Collection)", always, |s, p| {
            s.target_album = match p.get("id").and_then(Value::as_u64) {
                Some(a) => {
                    let id = AlbumId(a);
                    let al = s.catalog.album(id).ok_or_else(|| bad("album.setTarget", "no such album"))?;
                    if al.is_smart() || al.folder {
                        return Err(bad("album.setTarget", "smart albums and folders can't hold photos"));
                    }
                    Some(id)
                }
                None => None,
            };
            Ok(json!({"target": s.target_album.map(|a| a.0)}))
        }),
        cmd!("album.clearQuick", "Clear Quick Collection", [], None, "{}", always, |s, _| {
            let Some(id) = s.catalog.quick_collection() else { return ok() };
            s.commit(
                "Clear Quick Collection",
                Op::Batch { ops: vec![Op::SetAlbumPhotos { id, photos: vec![] }, Op::SetAlbumCover { id, cover: None }] },
            )?;
            ok()
        }),
        cmd!(
            "library.autoImport",
            "Auto Import Settings",
            [],
            None,
            "{folder?: path | null (off), copy?: bool (copy into the library's Originals, else add in place), organize?: date | month | yearMonth | flat | a folder template as for library.import (except {event}), missingDate?: file | unknown | zero, album?: name | null} — a watched folder whose new photos are added as they arrive. Date presets support linked calendar folders. Custom templates must stay within the resolved Originals folder (library.autoImportScan; the app scans every few seconds) → the settings",
            always,
            |s, p| {
                if let crate::import::Organize::Template(t) = organization("library.autoImport", p)?
                    && crate::import::folder_substitutes_event(&t, "")
                {
                    return Err(bad("library.autoImport", "the {event} tag requires a manual import"));
                }
                let missing = missing_date("library.autoImport", p)?;
                let before = s.import_defaults.clone();
                if let Some(f) = p.get("folder") {
                    s.import_defaults.auto_folder = match f.as_str().map(str::trim).filter(|f| !f.is_empty()) {
                        Some(f) if std::path::Path::new(f).is_dir() || cfg!(target_arch = "wasm32") => Some(f.to_string()),
                        Some(f) => return Err(bad("library.autoImport", format!("`{f}` is not a folder"))),
                        None => None,
                    };
                }
                if let Some(c) = p.get("copy").and_then(Value::as_bool) {
                    s.import_defaults.auto_copy = c;
                }
                if p.get("organize").is_some() {
                    s.import_defaults.auto_organize = str_param(p, "organize").map(str::to_owned);
                }
                if p.get("missingDate").is_some() {
                    s.import_defaults.auto_missing_date = missing;
                }
                if let Some(a) = p.get("album") {
                    s.import_defaults.auto_album = a.as_str().map(str::trim).filter(|a| !a.is_empty()).map(str::to_string);
                }
                s.save_prefs_or_undo(|s| s.import_defaults = before)?;
                let d = &s.import_defaults;
                Ok(json!({"folder": d.auto_folder, "copy": d.auto_copy, "album": d.auto_album,
                          "organize": d.auto_organize.as_deref().unwrap_or("date"), "missingDate": d.auto_missing_date}))
            }
        ),
        cmd!(
            "library.autoImportScan",
            "Auto Import Now",
            [],
            None,
            "{listing?: [[path, size]] (the folder as listed by the caller, e.g. on a worker thread), start?: bool (false: return `import` to pass unchanged to `library.import` in this session, including the watchBatch reservation for copies)} — add the watched folder's new photos (partial files wait, failed copies can be retried) → {imported, folder, failed?: [[path, error]], warnings?: [{path, code, profile?, mode?, fields?}], import?}",
            always,
            |s, p| {
                let Some(folder) = s.import_defaults.auto_folder.clone() else { return Ok(json!({"imported": [], "folder": null})) };
                // only files that stopped growing: a file still being written is left for later
                let known: std::collections::HashSet<String> = s
                    .catalog
                    .photos()
                    .filter_map(|p| match &p.source {
                        lightcraft_catalog::Source::File { path } => Some(path.clone()),
                        _ => None,
                    })
                    .collect();
                // the folder's files and sizes: listed here, or already listed on a worker thread (the app)
                let listing: Vec<(String, u64)> = match p.get("listing").and_then(Value::as_array) {
                    Some(l) => l.iter().filter_map(|e| Some((e.get(0)?.as_str()?.to_string(), e.get(1)?.as_u64()?))).collect(),
                    None => list_auto_import_folder(&folder).map_err(|e| bad("library.autoImportScan", e))?,
                };
                let mut fresh = Vec::new();
                for (ps, size) in listing {
                    if known.contains(&ps) || s.watched_copies.pending(&ps) {
                        continue;
                    }
                    // A completed or deliberately skipped file is not tried again.
                    if s.auto_import_seen.get(&ps) == Some(&u64::MAX) {
                        continue;
                    }
                    let seen = s.auto_import_seen.insert(ps.clone(), size);
                    if size > 0 && seen == Some(size) {
                        fresh.push(ps);
                    }
                }
                if fresh.is_empty() {
                    return Ok(json!({"imported": [], "folder": folder}));
                }
                let mode = if s.import_defaults.auto_copy { "copy" } else { "add" };
                // a photo deleted from the library doesn't come back on its own because its file
                // is still in the watched folder (a copy's source is not a known path)
                let mut params = json!({"paths": fresh, "mode": mode, "onDeleted": "skip"});
                if s.import_defaults.auto_copy {
                    params["watchBatch"] = json!(s.watched_copies.reserve(&fresh));
                    if let Some(organize) = &s.import_defaults.auto_organize {
                        params["organize"] = json!(organize);
                    }
                    params["missingDate"] = json!(s.import_defaults.auto_missing_date);
                }
                if let Some(a) = s.import_defaults.auto_album.clone() {
                    match s.catalog.albums().find(|al| al.name.eq_ignore_ascii_case(&a) && !al.folder && !al.is_smart()) {
                        Some(al) => params["album"] = json!(al.id.0),
                        None => params["albumName"] = json!(a),
                    }
                }
                for f in &fresh {
                    // A copy becomes final only after commit_prepared handles it.
                    // Keep the stable size until then, including for worker imports.
                    if !s.import_defaults.auto_copy || !crate::import::is_supported(std::path::Path::new(f)) {
                        s.auto_import_seen.insert(f.clone(), u64::MAX);
                    }
                }
                if p.get("start").and_then(Value::as_bool) == Some(false) {
                    // the caller imports them (the app: on a worker thread)
                    return Ok(json!({"imported": [], "folder": folder, "import": params}));
                }
                let sel = s.selection.clone();
                let r = s.execute("library.import", &params);
                // arriving photos don't take over the selection (but a JPEG they stacked under its raw leaves it)
                s.selection = sel;
                let r = r?;
                crate::cmd::fix_selection(s);
                let mut result = json!({"imported": r["imported"], "folder": folder});
                if r["failed"].as_array().is_some_and(|files| !files.is_empty()) {
                    result["failed"] = r["failed"].clone();
                }
                for key in ["warnings", "paired", "pairError"] {
                    if let Some(said) = r.get(key) {
                        result[key] = said.clone();
                    }
                }
                Ok(result)
            }
        ),
        cmd!(
            "album.removePhotos",
            "Remove from Album",
            ["Photo"],
            None,
            "{id?: albumId (default: the album on screen), ids?} — takes the photos out of the album only: they stay in the library and in their folders (issue #1805; photo.delete removes them from the library) → {removed, album: name}",
            has_selection,
            |s, p| {
                let id = match p.get("id") {
                    Some(_) => album_param(p, "id", "album.removePhotos")?,
                    None => match s.source {
                        LibrarySource::Album(a) => a,
                        _ => return Err(bad("album.removePhotos", "no album: pass `id` or show an album")),
                    },
                };
                let targets = crate::cmd::photo_ids(p, "album.removePhotos")?.unwrap_or_else(|| s.selected());
                let al = s.catalog.album(id).ok_or_else(|| bad("album.removePhotos", "no such album"))?;
                if al.is_smart() {
                    return Err(bad("album.removePhotos", "smart albums update automatically: change their rules"));
                }
                if al.folder {
                    return Err(bad("album.removePhotos", "a folder shows the photos of the albums in it: remove them from those albums"));
                }
                let name = al.name.clone();
                let targets: std::collections::HashSet<PhotoId> = targets.into_iter().collect();
                let photos: Vec<PhotoId> = al.photos.iter().copied().filter(|x| !targets.contains(x)).collect();
                let removed = al.photos.len().saturating_sub(photos.len());
                if removed > 0 {
                    s.commit("Remove from Album", Op::SetAlbumPhotos { id, photos })?;
                }
                Ok(json!({"removed": removed, "album": name}))
            }
        ),
        cmd!("album.setCover", "Set as Album Cover", [], None, "{id: albumId, photo?: photoId}", has_active, |s, p| {
            let id = album_param(p, "id", "album.setCover")?;
            if s.catalog.album(id).is_some_and(|a| a.folder) {
                return Err(bad("album.setCover", "a folder has no cover: set one on an album in it"));
            }
            let photo = p.get("photo").and_then(Value::as_u64).map(PhotoId).or(s.active());
            s.commit("Set Album Cover", Op::SetAlbumCover { id, cover: photo })?;
            ok()
        }),
        // ---- import
        cmd!(query "library.inspectLightroom", "Inspect Lightroom Catalog", [], None,
        "{path: .lrcat, or a Lightroom catalog backup .zip, typesOnly?: bool} → {photos, collections, fileTypes: counts per extension, missing?, warnings}; typesOnly skips checks on originals and omits missing",
        always, |s, p| {
            let path = str_param(p,"path").ok_or_else(|| bad("library.inspectLightroom","missing path"))?;
            let types_only = crate::lightroom_catalog::types_only(p).map_err(|why| bad("library.inspectLightroom", why))?;
            let (cancel, total, done) = Default::default();
            let temp = crate::lightroom_catalog::backup_temp_root(s);
            let data = crate::lightroom_catalog::read_source(std::path::Path::new(path), temp.as_deref(), &cancel, &total, &done)
                .map_err(|e| bad("library.inspectLightroom",e))?;
            Ok(data.inspection(types_only))
        }),
        cmd!(
            "library.importLightroom",
            "Import Lightroom Catalog",
            [],
            None,
            "{path: .lrcat, or a Lightroom catalog backup .zip (unpacked to a temporary folder in the library, removed after reading; the zip is not changed), updateExisting?: false, fileTypes?: [extension, ...]}; only matching originals and their virtual copies are read and imported. Reports excludedImages. Direct import of paths, ratings, flags, metadata, keywords, collections, virtual copies & mapped edits. Archives source settings/history first. Existing edited photos are preserved unless updateExisting=true; source catalog is read-only. → {source, photos, imported, library, collections, preservedExistingEdits, inRecentlyDeleted, missing, failed, warnings, skipped, unmapped, archive, mapping, keptOwnProfile?: photos that kept their own profile and Amount, the one the default preset, the sidecar or the catalog gave being made for another camera, paired?: RAW+JPEG pairs stacked, with stack.keepRawJpegPairs on, pairError?: why they could not be}",
            always,
            |s, p| {
                let path = str_param(p, "path").ok_or_else(|| bad("library.importLightroom", "missing path"))?;
                let types = crate::lightroom_catalog::parse_file_types(p).map_err(|why| bad("library.importLightroom", why))?;
                crate::lightroom_catalog::import_selected(s, std::path::Path::new(path), bool_or(p, "updateExisting", false), types)
            }
        ),
        cmd!(
            query "library.importPreview",
            "Review Import",
            [],
            None,
            "{paths: [file or folder (recursive)]} → {candidates: [{path, name, format, kind, width, height, fileSize, captured, duplicate?: path|content, existing?, restoreRefused?: why restoring the deleted photo at this path would fail (its file is not the recorded one; importing the file as new is not affected), error?, previewOnly?: why a raw can only be shown from its embedded preview}], duplicates, scanned, scanLimited: bool (the folder walk stopped at its scan limit: there may be more photos), skipped: {unreadable (folders that could not be listed), inaccessible? (links whose target metadata could not be read, excluding missing targets; they are still tried and reported as failed; omitted when zero), unsupported (files in the folders that are not a supported photo type, XMP sidecars not counted; a file named in paths is always tried)}} — nothing is added. Folder scans skip the library's managed folders; explicitly selected files are still attempted.",
            always,
            |s, p| {
                let paths = strs(p, "paths");
                if paths.is_empty() {
                    return Err(bad("library.importPreview", "no paths"));
                }
                let out = crate::import::scan_report(s, &paths);
                let dups = out.candidates.iter().filter(|c| c.duplicate.is_some()).count();
                let skipped = crate::import::Skipped { unreadable: out.unreadable, unsupported: out.unsupported, inaccessible: out.inaccessible };
                Ok(json!({
                    "scanned": out.candidates.len(),
                    "duplicates": dups,
                    "candidates": out.candidates,
                    "scanLimited": out.truncated,
                    "skipped": skipped,
                }))
            }
        ),
        cmd!(
            "library.import",
            "Import Photos",
            ["File"],
            Some("Cmd+Shift+I"),
            "{paths: [file or folder (recursive)], mode?: add|copy|move (add = reference the files in place; copy = into the library's Originals/YYYY/YYYY-MM-DD/; move = as copy, then each original and its XMP sidecars are removed from the source — only after the copy is verified (a hard link on the same volume, else copied, synced and compared byte for byte) and its catalog record is saved; failed, duplicate and unchecked files keep their sources; a taken name gets -1, -2…; undo removes the photos from the library but leaves the files at the destination), destination?: folder for copies / moves, organize?: date (YYYY/YYYY-MM-DD) | month (YYYY/YYYY-MM) | yearMonth (YYYY-MM) | flat | a folder template, e.g. `{date:%Y}/{date:%Y%m%d}` → 2026/20260114 (the template's `/` make the folders, each level expanded with the rename tokens and made a safe folder name: never outside the destination; must be relative, no `..`; a level with missing metadata is `unknown`) — missingDate?: file (default, use file date then import date when no capture date is available) | unknown (Unknown Date folder) | zero (0000-00 folder). Flat ignores this setting. The catalog and file names keep their dates, rename?: file-name template for copies, original extension added (tokens: {name} {num} {seq} {seq:N} {date} {date:%Y%m%d} {folder} {camera} {lens} {iso} {rating} {title} {creator} {ext}; photo.renameTokens explains shared tags. Import also supports {camera_serial_number} (camera body), {camera_make}, {lens_make} and {event} in both templates, e.g. {camera_serial_number}_{date:%Y%m%d%H%M%S}_{num}. Missing metadata leaves an empty gap. Blank = keep names), event?: text for this import only (required when organize or rename uses {event}, for example organize = {date:%Y}/{event} and rename = {event}-{seq:3}. Its text cannot add path levels or tags), renameStart?: 1 (must fit this platform; later files are reported failed if the sequence runs out), metadataPreset?: name, dng?: bool (copy raws as DNG; copy only), backup?: folder (copy or move: each file the import copies or moves is also copied here, under the same folders and name as in the destination — a mirror of it — and verified like the main copy; a bad backup copy is removed and reported, a different file already at its place is left alone and reported; must be outside the destination and not contain it; a move keeps the original of a photo with no backup copy), local?: bool (browsing: the photos stay out of the library, like library.browse; not with move), album?: albumId, albumName?: new album, preset?: presetId, recipe?: [{id: a plain develop control (develop.controls; no white balance, geometry or crop), value}] (a batch-edit recipe: each control is set to its value, clamped to the control's range, on every photo this import adds, after its sidecar, camera default and preset, as one extra History step named Import adjustments; a photo the library already has — a duplicate, one restored from Recently Deleted, one joined from a browsed folder — is not changed; a control a recipe may not name is refused before anything is imported; preset.saveRecipe keeps a recipe for reuse), keywords?: [..], pairRawJpeg?: bool (treat a JPEG or HEIF next to a raw of the same name as one photo: each pair is stacked, collapsed, the raw on top — the JPEG when only it is edited, or the raw can only be shown from its embedded preview; default: the library preference import.pairRawJpeg; never when browsing), onDeleted?: restore|skip|fresh (a file that is in Recently Deleted: restore (default) = bring the photo back with its edits — relinked to the file when its own is gone, skip = leave it there and say so, fresh = delete the trashed record and import the file as new)} → {imported, duplicates: [{path, existing, reason, existingDeleted?}], restored?: [photoId], paired?: number of RAW+JPEG pairs stacked, pairError?: why they could not be stacked (the photos are imported; stack.rawJpegPairs stacks them), failed, skipped: {unreadable, unsupported, inaccessible?} (what the folder walk left out, as library.importPreview counts it; a file named in paths is always tried, so it is never counted here), warnings?: [{path, code: cameraProfile|uprightGeometry|unmappedXmp|skippedXmpMetadata, profile?, mode?: off|auto|level|vertical|full|guided|unknown, fields?}], moved?: [{from, to, sidecars?}], kept?: [{path, reason}] (move: sources left in place and why), backups?: [{path, to}] (backup: the copy in the destination and its backup), backupFailed?: [{path, reason}] (backup: imported photos with no backup copy, and why), notConverted?: [{path, reason}] (dng: raws copied as they are instead, and why), notMeasured?: [{id, reason}] (imported photos whose settings convert a negative and have no measurement of the scan, and why: the film preset's levels apply), album?}. Folder scans skip the library's managed folders; explicitly selected files are still attempted.",
            always,
            |s, p| {
                let req = import_params(s, p).inspect_err(|_| {
                    // A deferred command can become invalid before it runs
                    // (for example its album was deleted). Release only the
                    // reservation that still belongs to this handoff.
                    if let Some(id) = p["watchBatch"].as_u64()
                        && s.watched_copies.batch(id, &strs(p, "paths")).is_some()
                    {
                        s.finish_auto_import(Some(id));
                    }
                })?;
                if req.paths.is_empty() {
                    return Err(bad("library.import", "no paths"));
                }
                let commit0 = s.commits();
                let report = crate::import::import_with(s, &req.paths, &req.opts);
                s.finish_auto_import(p["watchBatch"].as_u64());
                let report = import_batch_done(s, report?, req.album, req.album_name.as_deref())?;
                import_finished(s, commit0, report)
            }
        ),
        // ---- persistence
        cmd!(query "library.info", "Library Info", [], None, "{}", always, |s, _| {
            // the answer of a free-space read that ran on a worker (lowDiskSpace below)
            s.poll_disk_space();
            let photos = s.catalog.len();
            let albums = s.catalog.albums().count();
            let (rendered_n, rendered_bytes) = s.media.rendered.mem_usage();
            let (sources_n, sources_bytes) = s.media.source_usage();
            let disk = s.media.rendered.disk().map(|d| {
                use std::sync::atomic::Ordering::Relaxed;
                json!({
                    "path": d.dir().display().to_string(),
                    "bytes": d.size(),
                    "hits": d.hits.load(Relaxed),
                    "misses": d.misses.load(Relaxed),
                    "writes": d.writes.load(Relaxed),
                })
            });
            let cache = json!({
                "renderedInMemory": rendered_n, "renderedBytes": rendered_bytes,
                "sourcesInMemory": sources_n, "sourceBytes": sources_bytes,
                "disk": disk,
            });
            let Some(lib) = &s.library else {
                return Ok(json!({"persistent": false, "photos": photos, "albums": albums, "cache": cache}));
            };
            let j = lib.journal();
            Ok(json!({
                "persistent": true,
                "path": lib.dir.display().to_string(),
                "photos": photos,
                "albums": albums,
                "seq": j.seq(),
                "snapshotSeq": j.snapshot_seq(),
                "logRecords": j.log_records(),
                "logBytes": j.log_bytes(),
                "lastError": lib.last_error,
                // settings files that were unreadable or damaged at open (kept, defaults used)
                "settingsWarnings": lib.settings_warnings.iter().map(|w| &w.text).collect::<Vec<_>>(),
                // the drive holding the preview cache ran low this session (warned once)
                "lowDiskSpace": s.disk_space_alert_raised(),
                // changes applied in memory whose write failed (retried by every save)
                "unsavedOps": s.unsaved().map_or(0, |u| u.0),
                "unsavedError": s.unsaved().map(|u| u.1),
                // untouched Local records forgotten when the library opened
                "forgotLocal": lib.forgot_local.as_ref().map(|p| json!({"forgotten": p.evict.len(), "local": p.local, "keptRecent": p.kept_recent, "keptTouched": p.kept_touched, "keptInUse": p.kept_in_use})),
                "persistence": j.stats(),
                "cache": cache,
                "load": {
                    "created": lib.report.created,
                    "replayed": lib.report.replayed,
                    "tornBytes": lib.report.torn_bytes,
                    "damaged": lib.report.damaged,
                },
            }))
        }),
        cmd!("library.compact", "Optimize Library", ["File"], None, "{}", has_library, |s, _| {
            s.compact_library()?;
            ok()
        }),
        cmd!("library.clearPreviews", "Discard Preview Cache", ["File"], None, "{}", always, |s, _| {
            s.media.rendered.clear();
            s.media.clear_pixels();
            s.forget_preview_sizes();
            ok()
        }),
    ]
}
