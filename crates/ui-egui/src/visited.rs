//! Back and Forward (`view.historyBack`, `view.historyForward`): the albums, folders and views visited, each with the
//! photos that were selected there (issue #7302).

use lightcraft_engine::{Browse, LibrarySource, Selection};
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::state::ViewMode;

/// How many places are kept each way.
const KEPT: usize = 50;
/// A larger selection is remembered by its active photo alone.
const SELECTED: usize = 1000;

/// What is on show: a source, and the view it is shown in. Stepping between its photos stays in one place.
#[derive(Clone, Debug, PartialEq)]
struct Place {
    source: LibrarySource,
    /// The path of a [`LibrarySource::LibraryFolder`].
    folder: Option<String>,
    /// The folder of a [`LibrarySource::Folder`].
    browse: Option<Browse>,
    /// (both grids are one place: Photo Grid)
    view: ViewMode,
    /// The person whose page the People view shows.
    person: Option<String>,
}

impl Place {
    fn of(app: &LightcraftApp) -> Self {
        let (s, view) = (&app.session, app.ui.view);
        Self {
            source: s.source,
            folder: s.library_folder.clone().filter(|_| s.source == LibrarySource::LibraryFolder),
            browse: s.browse.clone().filter(|_| s.source == LibrarySource::Folder),
            view: if view.is_grid() { ViewMode::PhotoGrid } else { view },
            person: app.ui.person_page.clone().filter(|_| view == ViewMode::People),
        }
    }

    fn same_source(&self, other: &Self) -> bool {
        (self.source, &self.folder, &self.browse) == (other.source, &other.folder, &other.browse)
    }
}

/// A place, and how it was left.
#[derive(Clone, Debug)]
struct Visit {
    place: Place,
    selection: Selection,
    /// The photos of Compare.
    compared: Option<(u64, u64)>,
}

impl Visit {
    fn of(app: &LightcraftApp) -> Self {
        let mut visit = Self { place: Place::of(app), selection: Selection::default(), compared: None };
        visit.keep(app);
        visit
    }

    /// Note what is selected now.
    fn keep(&mut self, app: &LightcraftApp) {
        let now = &app.session.selection;
        if now.ids.len() > SELECTED {
            self.selection = now.active.map(Selection::single).unwrap_or_default();
        } else if self.selection != *now {
            self.selection = now.clone();
        }
        self.compared = app.ui.compare;
    }
}

/// The places visited in the open library, before and after the one on show.
#[derive(Debug, Default)]
pub(crate) struct Visited {
    /// The library they are of ([`lightcraft_engine::Session::library_generation`]).
    library: u64,
    now: Option<Visit>,
    back: Vec<Visit>,
    forward: Vec<Visit>,
}

impl Visited {
    pub fn can_go(&self, forward: bool) -> bool {
        !if forward { &self.forward } else { &self.back }.is_empty()
    }

    fn side(&mut self, forward: bool) -> &mut Vec<Visit> {
        if forward { &mut self.forward } else { &mut self.back }
    }

    /// The Local folder `from` goes by the name `to`, as its reader found it on the disk.
    pub fn respell(&mut self, from: &str, to: &str) {
        for visit in self.back.iter_mut().chain(&mut self.forward).chain(&mut self.now) {
            if let Some(browse) = visit.place.browse.as_mut().filter(|b| b.path == from) {
                browse.path = to.to_owned();
            }
        }
    }

    /// The person `from` is called `to` now.
    pub fn rename_person(&mut self, from: &str, to: &str) {
        for visit in self.back.iter_mut().chain(&mut self.forward).chain(&mut self.now) {
            if visit.place.person.as_deref().is_some_and(|name| name.trim().to_lowercase() == from.trim().to_lowercase()) {
                visit.place.person = Some(to.to_owned());
            }
        }
    }
}

/// Look at what is on show: another place than last time goes into the history, however it was reached. Called every
/// frame, and after each command of a script, so that places visited within one frame count as well.
pub(crate) fn note(app: &mut LightcraftApp) {
    let library = app.session.library_generation();
    if app.visited.library != library {
        app.visited = Visited { library, ..Default::default() };
    }
    let here = Place::of(app);
    let mut visited = std::mem::take(&mut app.visited);
    match visited.now.as_mut() {
        Some(now) if now.place == here => now.keep(app),
        _ => {
            let left = visited.now.replace(Visit::of(app));
            // Escape from a photo to the grid it was opened from goes back, too: the way there isn't kept twice
            let returned =
                left.as_ref().is_some_and(|left| left.place.same_source(&here) && visited.back.last().is_some_and(|last| last.place == here));
            if returned {
                visited.back.pop();
                visited.forward.extend(left);
            } else if let Some(left) = left {
                visited.back.push(left);
                visited.forward.clear();
                if visited.back.len() > KEPT {
                    visited.back.remove(0);
                }
            }
        }
    }
    app.visited = visited;
}

/// Go one place back or forward. A place that is gone (a deleted album, a folder without photos) is passed over.
pub(crate) fn go(app: &mut LightcraftApp, forward: bool) -> Result<Value, String> {
    // (a slider still held must not go on with another photo)
    app.try_end_drag()?;
    note(app);
    while let Some(visit) = app.visited.side(forward).pop() {
        // (what lay between is gone)
        if visit.place == Place::of(app) {
            continue;
        }
        match open_source(app, &visit) {
            Ok(()) => {}
            // (a Local folder isn't gone: another job is reading files, and it can be opened later)
            Err(why) if visit.place.source == LibrarySource::Folder => {
                app.visited.side(forward).push(visit);
                return Err(why);
            }
            Err(_) => continue,
        }
        if app.ui.fullscreen {
            crate::panels::slideshow::end(app);
        }
        open_view(app, &visit);
        let left = app.visited.now.replace(Visit::of(app));
        app.visited.side(!forward).extend(left);
        let (back, forward) = (app.visited.back.len(), app.visited.forward.len());
        return Ok(json!({"source": app.session.source, "view": app.ui.view, "back": back, "forward": forward}));
    }
    Err(crate::i18n::tr(if forward { "There is nothing to go forward to" } else { "There is nothing to go back to" }).to_owned())
}

/// Show the source of `visit`, with the photos that were selected in it. In the source on show already the
/// selection stays: the photo stepped to in Detail is the active one in the grid.
fn open_source(app: &mut LightcraftApp, visit: &Visit) -> Result<(), String> {
    let place = &visit.place;
    let same = place.same_source(&Place::of(app));
    if !same {
        let source = |kind: &str| json!({"kind": kind});
        let params = match place.source {
            LibrarySource::All => source("all"),
            LibrarySource::RecentlyAdded => source("recentlyAdded"),
            LibrarySource::RecentlyDeleted => source("recentlyDeleted"),
            LibrarySource::Picks => source("picks"),
            LibrarySource::Missing => source("missing"),
            LibrarySource::Album(id) => json!({"kind": "album", "id": id.0}),
            LibrarySource::LibraryFolder => json!({"kind": "libraryFolder", "path": place.folder}),
            LibrarySource::Folder => json!(place.browse),
        };
        app.run(if place.source == LibrarySource::Folder { "library.browse" } else { "library.source" }, params)?;
    }
    if !same || matches!(place.view, ViewMode::Compare | ViewMode::Survey) {
        let shown: std::collections::HashSet<_> = app.session.visible().iter().copied().collect();
        let ids: Vec<u64> = visit.selection.ids.iter().filter(|id| shown.contains(id)).map(|id| id.0).collect();
        if !ids.is_empty() {
            let active = visit.selection.active.filter(|id| shown.contains(id)).map(|id| id.0);
            app.run("library.select", json!({"ids": ids, "active": active.or(ids.last().copied())}))?;
        }
    }
    Ok(())
}

/// Show the view of `visit`, or its photo in Detail when the photos to compare are gone.
fn open_view(app: &mut LightcraftApp, visit: &Visit) {
    app.ui.view = match visit.place.view {
        ViewMode::PhotoGrid | ViewMode::SquareGrid => app.ui.grid(),
        ViewMode::Compare => {
            app.ui.compare = visit.compared;
            if crate::panels::compare::compare_pair(app).is_some() { ViewMode::Compare } else { ViewMode::Detail }
        }
        ViewMode::Reference if app.run("view.reference", json!({})).is_err() => ViewMode::Detail,
        view => view,
    };
    if app.ui.view == ViewMode::People {
        app.ui.person_from = None;
        app.ui.person_page = visit.place.person.clone();
    }
}
