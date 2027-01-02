use super::{LightcraftApp, Value, json};

// ------------------------------------------------------------------------------- Open Library…

/// Switching libraries is refused while an import (or the folder scan before one) is running: its
/// remaining batches would be committed into the new library (issue #1509). So is a switch while
/// Move Folder To… waits for its destination: the move runs when the dialog closes, and in another
/// library it would move the folder on disk with nothing to relink, leaving this library's photos
/// missing (issue #3140). A final merge or HDR batch must finish in the library it started in.
pub(crate) fn can_switch_library(app: &LightcraftApp) -> Result<(), String> {
    if app.trash_run.is_some() || app.session.trash_busy() {
        return Err(crate::i18n::tr("Wait for Move Files to Trash to finish before switching libraries").to_string());
    }
    if crate::lightroom_import::is_running(app) {
        return Err("wait for Lightroom catalog import to finish before switching libraries".into());
    }
    if app.import.is_some() || app.scan.is_some() {
        return Err("wait for the import to finish before switching libraries".into());
    }
    #[cfg(not(target_arch = "wasm32"))]
    if app.session.immich_import.as_ref().is_some_and(|job| job.finished.is_none()) {
        return Err("wait for the Immich import to finish before switching libraries".into());
    }
    // the fetch skips what this library has and opens its review here (issue #1005)
    if crate::camera_import::reading(app) {
        return Err("wait for the camera to be read before switching libraries".into());
    }
    if app.merge.final_task.is_some() {
        return Err(crate::i18n::tr("wait for the photo merge to finish before switching libraries").into());
    }
    if app.pending_picks.iter().any(|p| p.command == "folder.move") {
        return Err("wait for Move Folder To… to finish before switching libraries".into());
    }
    // they were meant for the library open now (issue #2779), those the host still holds too; with
    // no library open the chooser takes the host's
    let host_held = app.host_import == crate::panels::notices::HostImport::Pending && !crate::panels::library_problem::holds_drops(app);
    if !app.waiting_import.files.is_empty() || host_held || crate::panels::notices::GivenUp::needs_library(app) {
        return Err("wait for the photos waiting to be imported before switching libraries".into());
    }
    Ok(())
}

/// `app.openLibrary {path?}`: close the current library and open (or create) the one at `path`,
/// or a folder chosen in a dialog. Remembered as the library to open at launch.
///
/// A Lightroom Classic catalog (its folder, an `.lrdata` / `.lrcat-data` folder or the `.lrcat`
/// itself, see [`lightcraft_engine::lightroom_folder`]) is not opened: the current library stays
/// and a dialog offers Import Lightroom Catalog… instead; returns `{opened: false,
/// lightroomCatalog: <.lrcat path or null>, path}`.
pub fn open_library(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    can_switch_library(app)?;
    let path = match p.get("path").and_then(Value::as_str) {
        Some(x) => x.to_string(),
        None => {
            let req = crate::pick::PickRequest::folder(crate::i18n::tr("Open Library"));
            match crate::pick::ask(app, "app.openLibrary", p, "path", req, |s| s.pick_folder.as_mut().and_then(|f| f()).map(|x| vec![x])) {
                crate::pick::Picked::Now(v) => match v.into_iter().next() {
                    Some(x) => x,
                    None => return Ok(Value::Null),
                },
                crate::pick::Picked::Later => return Ok(Value::Null),
                crate::pick::Picked::Unavailable | crate::pick::Picked::Failed(_) => return Err("no folder dialog on this platform".into()),
            }
        }
    };
    // A Lightroom catalog folder (or part of one) is not a library: before closing the library
    // open now, offer to import it instead (issue #891). The engine refuses it too.
    if let Some(place) = lightcraft_engine::lightroom_folder::lightroom_catalog_at(std::path::Path::new(&path)) {
        let catalog = place.catalog.map(|c| c.to_string_lossy().into_owned());
        let err = lightcraft_engine::EngineError::LightroomCatalog { path: path.clone().into(), catalog: catalog.clone().map(Into::into) };
        // the library problem window (no library could be opened) shows the error instead
        if app.library_problem.is_some() {
            return Err(err.to_string());
        }
        app.ui.dialog = Some(crate::state::Dialog::LightroomCatalog { folder: path.clone(), catalog: catalog.clone() });
        return Ok(json!({"opened": false, "lightroomCatalog": catalog, "path": path}));
    }
    // a remembered library that is gone: say so (and forget it) instead of creating an empty one there
    if app.ui.settings.recent_libraries.contains(&path) && !std::path::Path::new(&path).exists() {
        app.ui.settings.recent_libraries.retain(|r| r != &path);
        return Err(format!("{path}: the library is no longer there (moved, renamed or on a disconnected drive); removed from Open Recent Library"));
    }
    switch_library(app, &path)
}

/// Check the destination first. Even a catalog that passes the check can fail to load.
/// Leave the open library and its preview work in place until the switch succeeds.
fn switch_library(app: &mut LightcraftApp, path: &str) -> Result<Value, String> {
    let dir = app.session.check_library(std::path::Path::new(path)).map_err(|e| format!("{path}: {e}"))?;
    let path = dir.to_string_lossy().into_owned();
    // the library being left goes in the list too (also when it was opened at launch)
    let previous = app.session.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.to_string_lossy().into_owned());
    // an edit under way in a box (the Info panel's, Settings') is for this library's photos: saved first
    app.save_edits_before_library_closes()?;
    app.session.switch_library(&dir).map_err(|e| format!("{path}: {e}"))?;
    crate::panels::library_problem::library_opened(app);
    crate::merge::library_switched(app);
    app.lightroom_last = None;
    app.lightroom_results.clear();
    if matches!(app.ui.dialog.as_ref(), Some(crate::state::Dialog::LightroomResult { .. })) {
        app.ui.dialog = None;
    }
    app.renderer.forget_all();
    // photo ids are local to a catalog: a survey tile of the next library must not glide from a
    // cell of this one, nor keep its render slot
    app.survey_motion = Default::default();
    // Photo IDs are local to a catalog: pins cannot follow them into another library.
    app.ui.reference = None;
    app.ui.compare = None;
    app.ui.brief_info = crate::state::BriefInfo::default();
    // (masks hidden with O, and the hovered mask, are keyed by photo ID too)
    app.ui.mask_overlay_hidden.clear();
    app.ui.mask_hover = None;
    app.ui.mask_hover_prev = None;
    // copies opened in an external editor, and the read failures reported for them, are the library's too
    app.ui.external_edits.clear();
    app.ui.external_failed.clear();
    // a keyword picked in the Keyword List belongs to the library being left
    app.ui.keyword_list_selected = None;
    // a pin's Create Album… draft holds photo IDs of the library being left, and one opened in a folder that folder's number
    if matches!(
        app.ui.dialog.as_ref(),
        Some(
            crate::state::Dialog::NewAlbum { ids: Some(_), .. }
                | crate::state::Dialog::NewAlbum { parent: Some(_), .. }
                | crate::state::Dialog::NewSmartAlbum { parent: Some(_), .. }
                | crate::state::Dialog::SmartRules { id: None, parent: Some(_), .. }
        )
    ) {
        app.ui.dialog = None;
    }
    // the Map view's saved-location and pin state, and Show Map approvals, are for the library being
    // left (ids are per library)
    app.ui.map.library_changed();
    // photos carried while the library changed: let go, their ids would land on the new library's photos
    app.ui.dragging_photos = None;
    if app.ui.view == crate::state::ViewMode::Reference {
        app.ui.view = app.ui.grid();
    }
    // (opened again, a remembered default library is still that; one another computer remembered is a choice once the
    // user switches to it)
    let elsewhere = app.ui.settings.default_library_computer != lightcraft_engine::config::computer_name();
    if app.ui.settings.library_path != path || (elsewhere && previous.as_deref() != Some(path.as_str())) {
        app.ui.settings.default_library_computer.clear();
    }
    app.ui.settings.library_path = path.clone();
    if let Some(prev) = previous.filter(|p| p != &path && !app.ui.settings.recent_libraries.contains(p)) {
        remember_library(&mut app.ui.settings.recent_libraries, &prev);
    }
    remember_library(&mut app.ui.settings.recent_libraries, &path);
    // this open is newer than one a menu or the Open Library dialog left waiting for its message
    // (#2718): that one must not replace it a frame later (a failed open above leaves it waiting)
    if !app.opening_library.as_ref().is_some_and(|p| p.opened) {
        app.opening_library = None;
    }
    Ok(json!({"path": path, "name": library_name(&dir), "photos": app.session.catalog.len()}))
}

/// Put `path` first in the recent list, without duplicates, capped at [`RECENT_LIBRARIES`].
pub fn remember_library(recent: &mut Vec<String>, path: &str) {
    recent.retain(|r| r != path);
    recent.insert(0, path.to_string());
    recent.truncate(crate::state::RECENT_LIBRARIES);
}

/// A library's name as people see it: its folder's name.
pub fn library_name(dir: &std::path::Path) -> String {
    dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| dir.display().to_string())
}

/// What File ▸ Open Recent Library calls each of the `recent` libraries, in order: the shortest end
/// of its path that no other entry's path ends in, written with `/` like the grid's folder titles
/// (`2025/work`, see `lightcraft_catalog::folders::folder_label`). A library whose name no other
/// entry has is shown by its name alone. A path in `home` starts at `~`; one that is the end of
/// another entry's path is shown whole (`/x/work` beside `/y/x/work`). Issue #4000.
pub fn recent_library_labels(recent: &[String], home: Option<&str>) -> Vec<String> {
    let home = home.map(path_names).filter(|h| !h.is_empty());
    // each entry's names from the top, `~` in place of the home folder's
    let entries: Vec<Vec<String>> = recent
        .iter()
        .map(|path| {
            let n = path_names(path);
            match &home {
                Some(h) if n.starts_with(h) => std::iter::once("~".to_string()).chain(n.iter().skip(h.len()).cloned()).collect(),
                _ => n,
            }
        })
        .collect();
    recent
        .iter()
        .zip(&entries)
        .enumerate()
        .map(|(i, (path, n))| {
            let shared = |end: &[String]| entries.iter().enumerate().any(|(j, other)| j != i && other.ends_with(end));
            let unique = (1..=n.len()).filter_map(|k| n.get(n.len().saturating_sub(k)..)).find(|end| !shared(end));
            match unique {
                Some(end) => end.join("/"),
                // no end of it is its own (it is the end of another path, or listed twice): all of it
                None if n.first().is_some_and(|f| f == "~") => n.join("/"),
                None => path.clone(),
            }
        })
        .collect()
}

/// The folder names of a recent library's path, from the top. A path written the Windows way (a
/// drive letter or `\\server`) is split at `\` and `/` on every host; any other path at this
/// host's separators, so `\` stays part of a name on macOS and Linux (`/photos/Client\Work` is
/// named `Client\Work`, as [`library_name`] names it).
fn path_names(path: &str) -> Vec<String> {
    let bytes = path.as_bytes();
    let drive =
        bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':') && bytes.get(2).is_some_and(|b| matches!(b, b'\\' | b'/'));
    if drive || path.starts_with(r"\\") {
        return path.split(['/', '\\']).filter(|n| !n.is_empty()).map(str::to_string).collect();
    }
    use std::path::Component;
    std::path::Path::new(path)
        .components()
        .filter_map(|c| match c {
            Component::RootDir => None,
            Component::Prefix(p) => Some(p.as_os_str().to_string_lossy().into_owned()),
            Component::CurDir | Component::ParentDir | Component::Normal(_) => Some(c.as_os_str().to_string_lossy().into_owned()),
        })
        .collect()
}

/// The open library's name (`None`: in memory, nothing is saved).
pub fn open_library_name(app: &LightcraftApp) -> Option<String> {
    app.session.library.as_ref().filter(|l| l.on_disk).map(|l| library_name(&l.dir))
}

/// `app.newLibrary {path?, name?}`: create a library and switch to it. With `name`, the library
/// is the folder `name` inside `path` (or inside a location chosen in a dialog); without it,
/// `path` itself, or a new folder named after the default library. The folder must not hold a
/// library already, nor anything else.
pub fn new_library(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    can_switch_library(app)?;
    let name = match p.get("name") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(valid_library_name(s)?),
        Some(_) => return Err("app.newLibrary: name must be a string".into()),
    };
    // from the menu: ask for the name first (default prefilled), then for the location
    if name.is_none() && p.get("path").is_none() && app.services.pick_folder.is_some() {
        crate::panels::dialogs::prompt(
            app,
            "New Library",
            "Library name",
            lightcraft_engine::library::DEFAULT_NAME,
            "app.newLibrary",
            json!({}),
            "name",
        );
        return Ok(Value::Null);
    }
    let (location, picked) = match p.get("path").and_then(Value::as_str) {
        Some(x) => (std::path::PathBuf::from(x), false),
        None => {
            let req = crate::pick::PickRequest::folder(crate::i18n::tr("New Library: Choose Where to Put It"));
            match crate::pick::ask(app, "app.newLibrary", p, "path", req, |s| s.pick_folder.as_mut().and_then(|f| f()).map(|x| vec![x])) {
                crate::pick::Picked::Now(v) => match v.into_iter().next() {
                    Some(x) => (std::path::PathBuf::from(x), true),
                    None => return Ok(Value::Null),
                },
                crate::pick::Picked::Later => return Ok(Value::Null),
                crate::pick::Picked::Unavailable | crate::pick::Picked::Failed(_) => return Err("no folder dialog on this platform".into()),
            }
        }
    };
    let dir = match name {
        Some(n) => location.join(n),
        // a chosen location gets a new folder in it, named after the default library
        None if picked => free_name(&location, lightcraft_engine::library::DEFAULT_NAME),
        None => location,
    };
    check_library_folder(&dir)?;
    app.save_edits_before_library_closes()?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: can't create the library folder: {e}", dir.display()))?;
    switch_library(app, &dir.to_string_lossy())
}

/// What `app.newLibrary {path: location, name}` would refuse, checked without making anything: for
/// a caller that has other work to do before it makes the library.
pub(crate) fn check_new_library(app: &LightcraftApp, location: &std::path::Path, name: &str) -> Result<(), String> {
    can_switch_library(app)?;
    check_library_folder(&location.join(valid_library_name(name)?))
}

/// A new library's folder must not hold a library already, nor anything else.
fn check_library_folder(dir: &std::path::Path) -> Result<(), String> {
    if lightcraft_engine::library::is_library(dir) {
        return Err(format!("{}: there is a library here already; open it with File → Open Library…", dir.display()));
    }
    if dir.is_file() {
        return Err(format!("{}: is a file; a library is a folder", dir.display()));
    }
    if std::fs::read_dir(dir).is_ok_and(|mut d| d.next().is_some()) {
        return Err(format!("{}: the folder isn't empty; choose an empty folder or a new name", dir.display()));
    }
    Ok(())
}

/// Characters a folder name can't hold on Windows (and `/`, which no system allows).
const RESERVED_NAME_CHARS: [char; 9] = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

fn valid_library_name(s: &str) -> Result<&str, String> {
    let n = s.trim();
    // Windows drops trailing dots and spaces from a folder name: refuse them rather than
    // creating a folder whose name differs from the one asked for (spaces around the name
    // are trimmed first)
    let bad = n.is_empty() || n == "." || n == ".." || n.ends_with(['.', ' ']) || n.contains(RESERVED_NAME_CHARS) || n.chars().any(char::is_control);
    if bad {
        return Err(format!(
            "app.newLibrary: {s:?} can't be a library name (a folder name without < > : \" / \\ | ? * and not ending in a dot or space)"
        ));
    }
    Ok(n)
}

/// `base` inside `location`, or `base 2`, `base 3`… if that is taken.
pub(crate) fn free_name(location: &std::path::Path, base: &str) -> std::path::PathBuf {
    let first = location.join(base);
    if !first.exists() {
        return first;
    }
    (2..1000u32).map(|i| location.join(format!("{base} {i}"))).find(|p| !p.exists()).unwrap_or(first)
}

/// `app.recentLibraries {remove?: path, clear?: bool}`: the recently opened libraries, newest
/// first, as `[{path, name, exists, checking, open, lastOpened}]`. `exists` is what the last
/// background check found (`false`: moved, on a disconnected drive, not a folder or no longer a
/// library; `null`: not checked yet, or the check couldn't tell — a folder that can't be listed, an
/// unreadable catalog, a lookup or check that failed; `checking` says whether a check is running): the command never
/// looks at a folder itself, as one on an offline network share can take seconds to answer.
/// `lastOpened`: ISO 8601 time, `null` when not known. `remove` forgets that
/// one entry (an error if the list doesn't hold it) and `clear` forgets them all; neither touches
/// anything on disk (issue #1290).
pub fn recent_libraries(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    match p.get("remove") {
        None | Some(Value::Null) => {}
        Some(Value::String(path)) => {
            if !forget_library(&mut app.ui.settings, path) {
                return Err(format!("app.recentLibraries: {path:?} is not in the recent libraries"));
            }
            app.recent_checks.forget(path);
        }
        Some(_) => return Err("app.recentLibraries: remove must be a library path (a string)".into()),
    }
    if p.get("clear").and_then(Value::as_bool) == Some(true) {
        for path in std::mem::take(&mut app.ui.settings.recent_libraries) {
            app.recent_checks.forget(&path);
        }
        app.ui.settings.recent_opened.clear();
    }
    let open = app.session.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone());
    let (settings, checks) = (&app.ui.settings, &app.recent_checks);
    let list: Vec<Value> = settings
        .recent_libraries
        .iter()
        .map(|r| {
            let d = std::path::Path::new(r);
            let exists = checks.exists(r);
            json!({"path": r, "name": library_name(d), "exists": exists, "checking": checks.is_checking(r), "open": open.as_deref() == Some(d), "lastOpened": settings.recent_opened.get(r)})
        })
        .collect();
    Ok(Value::Array(list))
}

/// Forget `path` in File ▸ Open Recent Library (and when it was opened); the library itself is
/// left where it is. False if the list didn't hold it.
pub fn forget_library(settings: &mut crate::state::AppSettings, path: &str) -> bool {
    let before = settings.recent_libraries.len();
    settings.recent_libraries.retain(|r| r != path);
    settings.recent_opened.remove(path);
    settings.recent_libraries.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn app_with_import() -> LightcraftApp {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        app.run("photo.setReference", json!({})).unwrap();
        app.import = Some(crate::import::ImportTask::new(vec!["a.jpg".into()], json!({"mode": "add"}), 0, false));
        app
    }

    fn labels(recent: &[&str], home: Option<&str>) -> Vec<String> {
        recent_library_labels(&recent.iter().map(|p| p.to_string()).collect::<Vec<_>>(), home)
    }

    /// Issue #4000: names no other entry has are shown alone; shared ones get just enough of the
    /// folders above them, written as a path.
    #[test]
    fn recent_libraries_are_named_by_the_shortest_end_of_their_path_that_is_their_own() {
        assert_eq!(labels(&["/photos/holiday", "/Volumes/NAS/clients"], None), ["holiday", "clients"]);
        assert_eq!(labels(&["/clients/2025/work", "/clients/2026/work"], None), ["2025/work", "2026/work"]);
        // the folder above is shared too
        assert_eq!(labels(&["/a/x/lib", "/b/x/lib"], None), ["a/x/lib", "b/x/lib"]);
        // only the two that share a name get folders
        assert_eq!(labels(&["/p/one", "/q/lib", "/r/lib"], None), ["one", "q/lib", "r/lib"]);
        // one path is the end of the other: that one is shown whole
        assert_eq!(labels(&["/x/lib", "/y/x/lib"], None), ["/x/lib", "y/x/lib"]);
        // Windows paths are written with `/` too
        assert_eq!(labels(&[r"C:\Users\me\2025\work", r"D:\2026\work"], None), ["2025/work", "2026/work"]);
    }

    #[test]
    fn recent_libraries_in_the_home_folder_start_at_a_tilde() {
        let home = Some("/Users/me");
        assert_eq!(labels(&["/Users/me/lib", "/Volumes/Disk/lib"], home), ["~/lib", "Disk/lib"]);
        assert_eq!(labels(&["/Users/me/a/lib", "/Users/me/b/lib"], home), ["a/lib", "b/lib"]);
        // `/Users/meg` is not inside `/Users/me`
        assert_eq!(labels(&["/Users/meg/lib", "/Users/me/lib"], home), ["meg/lib", "~/lib"]);
        // shown whole: from the home folder
        assert_eq!(labels(&["/Users/me/lib", "/Users/me/x/lib"], home), ["~/lib", "x/lib"]);
    }

    /// Odd entries from a hand-edited settings file still get a label, and nothing panics.
    #[test]
    fn recent_library_labels_cope_with_odd_entries() {
        assert_eq!(labels(&[], None), Vec::<String>::new());
        assert_eq!(labels(&["/", "", "lib"], Some("")), ["/", "", "lib"]);
        assert_eq!(labels(&["/x/lib", "/x/lib"], None), ["/x/lib", "/x/lib"], "listed twice");
        assert_eq!(labels(&["/Users/me"], Some("/Users/me/")), ["~"]);
    }

    /// On macOS and Linux `\` is a character in a folder name, not a separator: the menu names
    /// such a library as the open library's own label does.
    #[cfg(unix)]
    #[test]
    fn a_backslash_in_a_unix_folder_name_stays_in_its_label() {
        let path = r"/photos/Client\Work";
        let own_name = library_name(std::path::Path::new(path));
        assert_eq!(labels(&[path, "/photos/holiday"], None)[0], own_name);
    }

    #[test]
    fn open_library_is_refused_while_an_import_runs() {
        let mut app = app_with_import();
        let pin = app.ui.reference;
        let err = open_library(&mut app, &json!({"path": "other"})).unwrap_err();
        assert!(err.contains("import to finish"), "{err}");
        assert!(app.import.is_some());
        assert_eq!(app.ui.reference, pin, "a refused Open Library keeps the reference pin");
    }

    #[test]
    fn new_library_is_refused_while_an_import_runs() {
        let mut app = app_with_import();
        let pin = app.ui.reference;
        let err = new_library(&mut app, &json!({"path": "other"})).unwrap_err();
        assert!(err.contains("import to finish"), "{err}");
        assert!(app.import.is_some());
        assert_eq!(app.ui.reference, pin, "a refused New Library keeps the reference pin");
    }

    #[test]
    fn open_library_is_refused_while_the_host_holds_opens() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        app.host_import = crate::panels::notices::HostImport::Pending;
        let err = open_library(&mut app, &json!({"path": "other"})).unwrap_err();
        assert!(err.contains("waiting to be imported"), "{err}");
        app.library_problem = Some(crate::panels::library_problem::LibraryProblem::choose_later(&app.ui.settings));
        assert!(can_switch_library(&app).is_ok(), "with no library open the chooser takes them");
    }

    /// Files a quit gave up come back when it is cancelled, so their library stays open until then (review of #6964).
    #[test]
    fn open_library_is_refused_while_a_quit_holds_files_of_this_library() {
        use crate::panels::notices::{GivenUp, HostImport};
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        app.waiting_import.files = vec!["a.jpg".into()];
        GivenUp::take(&mut app);
        assert!(app.waiting_import.files.is_empty() && can_switch_library(&app).is_err());
        GivenUp::restore(&mut app);
        assert_eq!(std::mem::take(&mut app.waiting_import.files), ["a.jpg"]);
        assert!(can_switch_library(&app).is_ok());
        // an import that has its files but has not started, with the choices made for it (issue #7455)
        app.import = Some(crate::import::ImportTask::new(vec!["a.jpg".into()], json!({"mode": "copy"}), 0, false));
        GivenUp::take(&mut app);
        assert!(app.import.is_none() && can_switch_library(&app).is_err());
        assert!(crate::import::start_paths(&mut app, vec!["b.jpg".into()]).is_err(), "no other import takes its place");
        let folder = std::env::temp_dir();
        assert!(crate::import::browse(&mut app, &folder.to_string_lossy(), None).is_err() && app.scan.is_none(), "nor one of a Local folder");
        // (a camera's fetch cleans away staged files that the import may name)
        let read = crate::camera_import::start(&mut app, "x", "X100T", None);
        assert!(read.is_err() && app.camera.is_none(), "{read:?}");
        app.ui.known_cards = Some(Vec::new());
        let card = lightcraft_engine::devices::Device { name: "X100T".into(), path: String::new(), root: String::new(), camera: Some("x".into()) };
        crate::import::cards_seen(&mut app, vec![card]);
        assert_eq!(app.ui.known_cards.take(), Some(Vec::new()), "a camera connected now is asked about later");
        GivenUp::restore(&mut app);
        let import = format!("{:?}", app.import.take());
        assert!(import.contains("a.jpg") && import.contains("copy"), "{import}");
        assert!(can_switch_library(&app).is_ok());
        // the host's own opens
        app.host_import = HostImport::Pending;
        GivenUp::take(&mut app);
        app.host_import = HostImport::Idle;
        assert!(can_switch_library(&app).is_err());
        GivenUp::restore(&mut app);
        assert!(app.host_import == HostImport::Restore && can_switch_library(&app).is_err());
    }

    /// The menu items that switch libraries are greyed out meanwhile, like during a Lightroom import.
    #[test]
    fn library_switching_menu_items_are_disabled_while_an_import_runs() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        app.services.pick_folder = Some(Box::new(|| None));
        assert!(crate::menus::ui_enabled(&app, "app.openLibrary"));
        assert!(crate::menus::ui_enabled(&app, "app.newLibrary"));
        app.import = Some(crate::import::ImportTask::new(vec!["a.jpg".into()], json!({"mode": "add"}), 0, false));
        assert!(!crate::menus::ui_enabled(&app, "app.openLibrary"));
        assert!(!crate::menus::ui_enabled(&app, "app.newLibrary"));
    }

    /// The folder scan before an import's review counts too: it ends in an import into the open library.
    #[test]
    fn open_library_is_refused_while_an_import_scan_runs() {
        let dir = std::env::temp_dir().join(format!("lc-ui-switchscan-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        app.run("photo.setReference", json!({})).unwrap();
        let pin = app.ui.reference;
        crate::import::open(&mut app, vec![dir.to_string_lossy().into_owned()]).unwrap();
        assert!(app.scan.is_some());
        let err = open_library(&mut app, &json!({"path": "other"})).unwrap_err();
        assert!(err.contains("import to finish"), "{err}");
        assert_eq!(app.ui.reference, pin, "a refused Open Library during a scan keeps the reference pin");
        let err = new_library(&mut app, &json!({"path": "other"})).unwrap_err();
        assert!(err.contains("import to finish"), "{err}");
        assert_eq!(app.ui.reference, pin, "a refused New Library during a scan keeps the reference pin");
        assert!(app.scan.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
